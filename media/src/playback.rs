//! El reloj del altavoz manda. Cada ciclo puede pedir una fracción de un
//! bloque de Opus, o varios bloques si cambia el dispositivo o su frecuencia.
use anyhow::{Context, Result, ensure};
use pipewire::{
    self as pw,
    properties::properties,
    spa,
    stream::{Stream, StreamBox, StreamFlags, StreamState},
};
use protocol::jitter::{Block, Buffer, adjust};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc::Receiver;

pub(crate) type Packets = Receiver<(u16, Block)>;
const FRESH: Duration = Duration::from_millis(180);

pub(crate) struct Player {
    voice: bool,
    surface: u16,
    wan: bool,
    buffer: Buffer,
    decoder: opus::Decoder,
    pcm: [i16; 970],
    rest: std::ops::Range<usize>,
    last: Option<Instant>,
    signal: Option<Instant>,
    next_tick: Option<u64>,
    underruns: u32,
    packets: u64,
    latency: u64,
}

impl Player {
    fn new(wan: bool) -> Result<Self> {
        Ok(Self {
            voice: false,
            surface: 0,
            wan,
            buffer: Buffer::default(),
            decoder: opus::Decoder::new(48000, opus::Channels::Stereo)?,
            pcm: [0; 970],
            rest: 0..0,
            last: None,
            signal: None,
            next_tick: None,
            underruns: 0,
            packets: 0,
            latency: 0,
        })
    }

    pub(crate) fn microphone() -> Result<Self> {
        Ok(Self {
            voice: true,
            ..Self::new(false)?
        })
    }

    fn expired(&self, now: Instant) -> bool {
        self.last.is_some_and(|t| now.duration_since(t) > FRESH)
    }

    pub(crate) fn has_signal(&self, request: u16, now: Instant) -> bool {
        request >= 2
            && self.surface == request
            && self.signal.is_some_and(|t| now.duration_since(t) <= FRESH)
    }

    pub(crate) fn receive(&mut self, id: u16, rx: &mut Packets, now: Instant) -> Result<()> {
        if id != self.surface || self.expired(now) {
            self.surface = id;
            self.buffer.interrupt();
            if self.wan {
                self.buffer.target = 6;
            }
            self.decoder.reset_state()?;
            self.rest = 0..0;
            self.last = None;
            self.signal = None;
            self.next_tick = None;
        }
        while let Ok((epoch, block)) = rx.try_recv() {
            if epoch == id && id >= 2 && now.duration_since(block.received) <= FRESH {
                self.last = Some(block.received);
                self.buffer.insert(block);
            }
        }
        Ok(())
    }

    pub(crate) fn render(&mut self, bytes: &mut [u8]) -> Result<()> {
        let mut written = 0;
        while written < bytes.len() {
            if self.rest.is_empty() {
                if !self.buffer.ready() {
                    bytes[written..].fill(0);
                    break;
                }
                let (block, frames) = self.buffer.pull_or_wait();
                if self.wan {
                    self.buffer.target = self.buffer.target.max(4);
                }
                // Una muestra por bloque (0,21 %) limita el cambio de tono
                // mientras la reserva converge después de un cambio de ruta.
                let frames = frames.clamp(479, 481);
                let repair = if self.voice && block.is_none() {
                    self.buffer.following()
                } else {
                    None
                };
                let data = if let Some(b) = &block {
                    self.latency += b.received.elapsed().as_micros() as u64
                        + u64::from(b.age_us)
                        + (written / 4) as u64 * 1_000_000 / 48000;
                    self.packets += 1;
                    b.payload.as_slice()
                } else {
                    repair.unwrap_or_default() // Sin redundancia, Opus hace PLC.
                };
                let mut raw = [0; 960];
                ensure!(
                    self.decoder.decode(data, &mut raw, repair.is_some())? == 480,
                    "duración Opus"
                );
                // No cuentan el relleno de arranque, la ocultación de pérdidas
                // ni el ruido de cuantización de Opus sobre silencio digital.
                if self.voice
                    && let Some(packet) = &block
                    && raw.iter().any(|s| s.unsigned_abs() > 8)
                {
                    self.signal = Some(packet.received);
                }
                if frames == 480 {
                    self.pcm[..960].copy_from_slice(&raw);
                } else {
                    adjust(&raw, frames, &mut self.pcm);
                }
                self.rest = 0..frames * 2;
            }
            let n = self.rest.len().min((bytes.len() - written) / 2);
            for &sample in &self.pcm[self.rest.start..self.rest.start + n] {
                bytes[written..written + 2].copy_from_slice(&sample.to_le_bytes());
                written += 2;
            }
            self.rest.start += n;
        }
        Ok(())
    }

    pub(crate) fn process(&mut self, stream: &Stream) -> Result<()> {
        let Some(mut buffer) = stream.dequeue_buffer() else {
            self.underruns += 1;
            return Ok(());
        };
        let requested = buffer.requested() as usize;
        let data = buffer.datas_mut().first_mut().context("sin plano PCM")?;
        let bytes = data.data().context("sin memoria PCM")?;
        let frames = (if requested == 0 { 480 } else { requested }).min(bytes.len() / 4);
        ensure!(frames != 0, "búfer de salida vacío");
        // Un salto en el reloj del grafo indica ciclos sin servir. No contar
        // como underrun los paquetes de red que cubrió el decodificador.
        if let Ok(time) = stream.time() {
            let rate = time.rate();
            let ticks =
                frames as u64 * u64::from(rate.denom) / (48000 * u64::from(rate.num.max(1)));
            if self.next_tick.is_some_and(|t| time.ticks() > t + ticks / 2) {
                self.underruns += 1;
            }
            self.next_tick = Some(time.ticks() + ticks);
        }
        self.render(&mut bytes[..frames * 4])?;
        let chunk = data.chunk_mut();
        *chunk.offset_mut() = 0;
        *chunk.stride_mut() = 4;
        *chunk.size_mut() = (frames * 4) as u32;
        Ok(())
    }

    pub(crate) fn log(&mut self) {
        eprintln!(
            "{} surface={} packets={} local_us={} jitter_ms={} plc={} skipped={} underruns={}",
            if self.voice { "mic" } else { "audio" },
            self.surface,
            self.packets,
            self.latency / self.packets.max(1),
            self.buffer.target * 10,
            self.buffer.missing,
            self.buffer.skipped,
            self.underruns
        );
        self.packets = 0;
        self.latency = 0;
    }
}

pub fn play(rx: Packets, active: Arc<AtomicU16>, wan: bool) -> Result<()> {
    pw::init();
    let main = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main, None)?;
    let core = context.connect_rc(None)?;
    let stream = StreamBox::new(
        &core,
        "Vano",
        properties! {
            "media.type" => "Audio",
            "media.category" => "Playback",
            "media.name" => "Vano",
            "node.name" => "VanoVisor",
            "node.latency" => "480/48000",
        },
    )?;
    let mut report = Instant::now();
    // Sin RT_PROCESS, el callback corre en este mismo hilo de PipeWire.
    let state = Rc::new(RefCell::new((Player::new(wan)?, rx, report, None)));
    let callback = state.clone();
    let _listener = stream
        .add_local_listener::<()>()
        .process(move |stream, _| {
            let (player, rx, last, error) = &mut *callback.borrow_mut();
            *last = Instant::now();
            let id = active.load(Ordering::Acquire);
            if let Err(e) = player
                .receive(id, rx, *last)
                .and_then(|_| player.process(stream))
            {
                *error = Some(e);
            }
        })
        .register()?;
    let bytes = crate::audio::pcm(2)?;
    stream.connect(
        spa::utils::Direction::Output,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
        &mut [spa::pod::Pod::from_bytes(&bytes).context("audio")?],
    )?;
    loop {
        let n = main
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(20)));
        let (player, rx, last, error) = &mut *state.borrow_mut();
        if let Some(e) = error.take() {
            return Err(e);
        }
        if rx.is_closed() {
            player.log();
            return Ok(());
        }
        ensure!(n >= 0 || n == -4, "PipeWire audio {n}");
        ensure!(
            last.elapsed() < Duration::from_secs(2)
                && !matches!(
                    stream.state(),
                    StreamState::Error(_) | StreamState::Unconnected
                ),
            "altavoz sin salida {:?}",
            stream.state()
        );
        if report.elapsed() >= Duration::from_secs(5) {
            player.log();
            report = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;
    use tokio::sync::mpsc;

    fn tone() -> Result<Vec<Block>> {
        let mut encoder =
            opus::Encoder::new(48000, opus::Channels::Stereo, opus::Application::LowDelay)?;
        let pcm: [i16; 960] = std::array::from_fn(|i| {
            let frequency = if i % 2 == 0 { 500. } else { 900. };
            (8192. * (TAU * frequency * (i / 2) as f64 / 48000.).sin()) as i16
        });
        (0..10)
            .map(|index| {
                Ok(Block {
                    index,
                    received: Instant::now(),
                    age_us: 800,
                    payload: encoder.encode_vec(&pcm, 1000)?,
                })
            })
            .collect()
    }

    fn queue(data: impl IntoIterator<Item = Block>, id: u16) -> Packets {
        let (tx, rx) = mpsc::channel(12);
        for block in data {
            tx.try_send((id, block)).unwrap();
        }
        rx
    }

    fn energy(pcm: &[u8]) -> f64 {
        let samples = pcm.as_chunks::<2>().0;
        (samples
            .iter()
            .map(|s| f64::from(i16::from_le_bytes(*s)).powi(2))
            .sum::<f64>()
            / samples.len() as f64)
            .sqrt()
    }

    #[test]
    fn stereo_is_identical_for_partial_and_multiple_blocks() -> Result<()> {
        let play = |sizes: &[usize]| -> Result<Vec<u8>> {
            let mut p = Player::new(false)?;
            p.receive(2, &mut queue(tone()?, 2), Instant::now())?;
            let mut result = Vec::new();
            for &frames in sizes {
                let from = result.len();
                result.resize(from + frames * 4, 0);
                p.render(&mut result[from..])?;
            }
            assert_eq!(p.buffer.missing, 0);
            assert!(p.latency >= p.packets * 800);
            Ok(result)
        };
        let bytes = play(&[4096])?;
        assert_eq!(bytes, play(&[1, 128, 255, 640, 1024, 2048])?);
        for channel in 0..2 {
            let samples = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|f| {
                    let i = 2 * channel;
                    i16::from_le_bytes([f[i], f[i + 1]])
                })
                .collect::<Vec<_>>();
            let cycles = samples.windows(2).filter(|s| s[0] < 0 && s[1] >= 0).count();
            assert!(cycles.abs_diff([42, 75][channel]) < 5, "{cycles}");
        }
        Ok(())
    }

    #[test]
    fn opus_conceals_a_missing_block_and_recovers() -> Result<()> {
        let mut p = Player::new(false)?;
        let mut data = tone()?;
        data.remove(5);
        p.receive(2, &mut queue(data, 2), Instant::now())?;
        let mut pcm = [0; 9 * 480 * 4];
        p.render(&mut pcm)?;
        assert_eq!((p.packets, p.buffer.missing, p.buffer.skipped), (9, 1, 0));
        assert_eq!(p.buffer.target, 4);
        for samples in pcm.as_chunks::<{ 480 * 4 }>().0 {
            assert!(energy(samples) > 1500.);
        }
        Ok(())
    }

    #[test]
    fn microphone_requires_fresh_decoded_signal_from_this_request() -> Result<()> {
        let mut p = Player::microphone()?;
        let mut pcm = [0; 480 * 4];
        let mut enc = opus::Encoder::new(48000, opus::Channels::Mono, opus::Application::Voip)?;
        let mut silence = tone()?;
        for b in &mut silence {
            b.payload = enc.encode_vec(&[0; 480], 1000)?;
        }
        let now = Instant::now();
        p.receive(2, &mut queue(silence, 2), now)?;
        for _ in 0..10 {
            p.render(&mut pcm)?;
            assert!(!p.has_signal(2, now));
        }
        p.receive(3, &mut queue(tone()?, 2), now)?;
        p.render(&mut pcm)?;
        assert!(!p.has_signal(3, now));
        p.receive(3, &mut queue(tone()?, 3), now)?;
        assert!(!p.has_signal(3, now));
        p.render(&mut pcm)?;
        assert!(p.has_signal(3, now));
        assert!(!p.has_signal(0, now));
        assert!(!p.has_signal(4, now));
        assert!(!p.has_signal(3, Instant::now() + FRESH));
        p.receive(0, &mut queue(tone()?, 3), now)?;
        assert!(!p.has_signal(3, now));
        Ok(())
    }

    #[test]
    fn voice_repair_keeps_the_following_block_and_a_stall_forgets_partial_pcm() -> Result<()> {
        let mut player = Player::microphone()?;
        let mut enc = opus::Encoder::new(48000, opus::Channels::Mono, opus::Application::Voip)?;
        enc.set_inband_fec(true)?;
        enc.set_packet_loss_perc(10)?;
        let mut blocks = tone()?;
        for b in &mut blocks {
            let pcm: [i16; 480] =
                std::array::from_fn(|i| (9000. * (TAU * 300. * i as f64 / 48000.).sin()) as i16);
            b.payload = enc.encode_vec(&pcm, 1000)?;
        }
        blocks.remove(4);
        let now = Instant::now();
        player.receive(2, &mut queue(blocks, 2), now)?;
        let mut pcm = [0; 8 * 480 * 4 + 64];
        player.render(&mut pcm)?;
        assert_eq!((player.buffer.missing, player.packets), (1, 8));
        assert!(energy(&pcm[5 * 480 * 4..]) > 1500.);
        assert!(!player.rest.is_empty());
        let later = now + FRESH + Duration::from_millis(1);
        assert!(player.expired(later));
        player.receive(2, &mut queue(tone()?, 2), later + FRESH)?;
        player.render(&mut pcm)?;
        assert_eq!(energy(&pcm), 0.);
        assert!(!player.expired(later));
        // La misma petición acepta el siguiente bloque fresco tras el corte.
        let mut fresh = tone()?;
        for b in &mut fresh {
            b.received = later + FRESH;
        }
        player.receive(2, &mut queue(fresh, 2), later + FRESH)?;
        player.render(&mut pcm)?;
        assert!(energy(&pcm) > 1500.);
        Ok(())
    }

    #[test]
    fn pause_drops_pcm_and_queued_datagrams_before_resuming() -> Result<()> {
        let mut p = Player::new(false)?;
        let mut pcm = [0xff; 256 * 4];
        p.receive(2, &mut queue(tone()?, 2), Instant::now())?;
        p.render(&mut pcm)?;
        assert!(energy(&pcm) > 1500.);
        assert!(!p.rest.is_empty());
        for id in [0, 3] {
            p.receive(id, &mut queue(tone()?, 2), Instant::now())?;
            p.render(&mut pcm)?;
            assert_eq!(energy(&pcm), 0.);
        }
        p.receive(3, &mut queue(tone()?, 3), Instant::now())?;
        p.render(&mut pcm)?;
        assert!(energy(&pcm) > 1500.);
        assert_eq!(p.buffer.missing, 0);
        Ok(())
    }

    #[test]
    fn wan_primes_longer_and_restarts_after_a_stall() -> Result<()> {
        let mut p = Player::new(true)?;
        let mut pcm = [0xff; 256 * 4];
        let mut data = tone()?.into_iter();
        p.receive(2, &mut queue(data.by_ref().take(5), 2), Instant::now())?;
        p.render(&mut pcm)?;
        assert_eq!(p.buffer.target, 6);
        assert_eq!(energy(&pcm), 0.);
        p.receive(2, &mut queue(data, 2), Instant::now())?;
        p.render(&mut pcm)?;
        assert!(energy(&pcm) > 1500.);
        let mut stale = queue(tone()?, 2);
        p.receive(
            2,
            &mut stale,
            Instant::now() + FRESH + Duration::from_millis(1),
        )?;
        p.render(&mut pcm)?;
        assert_eq!(energy(&pcm), 0.);
        assert_eq!((p.buffer.target, p.buffer.missing), (6, 0));
        Ok(())
    }
}
