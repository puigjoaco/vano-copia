use super::{
    jitter::{Block, Buffer, adjust},
    speaker::{Speaker, log},
};
use anyhow::{Result, ensure};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

struct Packet {
    surface: u16,
    block: Block,
}

fn active() -> u16 {
    crate::app().audio
}

pub async fn receive(conn: &quinn::Connection, mut sound: transport::video::Audio) -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(12);
    let mut player = tokio::task::spawn_blocking(move || play(rx));
    let mut interval = None;
    let mut last = None;
    let mut gap = Duration::ZERO;
    let (mut received, mut inactive, mut full) = (0u64, 0u64, 0u64);
    let mut first = None;
    loop {
        let data = tokio::select! {
            result = &mut player => return result?,
            data = sound.next(conn) => data?,
        };
        let frame = protocol::Audio::decode(&data)?;
        let now = Instant::now();
        let start = interval.get_or_insert(now);
        let first = first.get_or_insert(frame.index);
        if let Some(prev) = last.replace(now) {
            gap = gap.max(now - prev);
        }
        received += 1;
        if active() == frame.surface {
            let block = Block {
                index: frame.index,
                age_us: frame.age_us,
                received: now,
                payload: frame.payload.to_vec(),
            };
            let packet = Packet {
                surface: frame.surface,
                block,
            };
            if let Err(mpsc::TrySendError::Full(_)) = tx.try_send(packet) {
                full += 1;
            }
        } else {
            inactive += 1;
        }
        if now - *start >= Duration::from_secs(5) {
            log(format!(
                "rx first={first} index={} received={received} inactive={inactive} full={full} gap_us={} quic_rx={}",
                frame.index,
                gap.as_micros(),
                conn.stats().frame_rx.datagram,
            ));
            *start = now;
            gap = Duration::ZERO;
        }
    }
}

fn play(rx: Receiver<Packet>) -> Result<()> {
    // En frío, abrir AAudio en el S26 puede llevar más de 100 ms.
    // Preparar la salida mientras se crea la superficie. Arrancarla solo
    // al reunir la reserva, con la reapertura habitual si cambió la ruta.
    let mut prepared = Speaker::open().ok();
    let mut retry_after = None;
    loop {
        let Ok(first) = rx.recv() else { return Ok(()) };
        let id = first.surface;
        if id != active() || retry_after.is_some_and(|t| first.block.received < t) {
            continue;
        }
        let mut buffer = Buffer::default();
        buffer.insert(first.block);
        let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo)?;
        let mut output = None;
        let mut last = Instant::now();
        let mut interval = Instant::now();
        let mut due = Instant::now();
        let (mut n, mut us, mut timestamps) = (0i64, 0i64, 0u32);
        let mut pcm = [0i16; 960];
        let mut scratch = [0i16; 970];
        #[cfg(all(feature = "test-tone", target_arch = "x86_64", debug_assertions))]
        let mut probe = super::tone::Tone::default();

        'playing: while id == active() {
            if output.is_none() && !buffer.ready() {
                match rx.recv_timeout(Duration::from_millis(80)) {
                    Ok(p) if p.surface == id => {
                        last = p.block.received;
                        buffer.insert(p.block);
                    }
                    _ => break,
                }
                continue;
            }
            // El dispositivo puede aceptar decenas de ms de golpe. No consumir
            // antes de tiempo un bloque que todavía está viajando por la red.
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            for _ in 0..12 {
                match rx.try_recv() {
                    Ok(p) if p.surface == id => {
                        last = p.block.received;
                        buffer.insert(p.block);
                    }
                    Err(TryRecvError::Disconnected) => break 'playing,
                    _ => break,
                }
            }

            let stream = match &mut output {
                Some(s) => s,
                None => {
                    // Una ruta que caducó antes del primer bloque no debe
                    // consumir el reintento de apertura de la ruta actual.
                    let stream = match prepared.take().map(Speaker::start) {
                        Some(Ok(s)) => Ok(s),
                        _ => Speaker::open().and_then(Speaker::start),
                    };
                    let speaker = match stream {
                        Ok(s) => output.insert(s),
                        Err(e) if retry_after.is_none() => {
                            log(format!("Cambio de salida: {e}"));
                            retry_after = Some(Instant::now() + Duration::from_millis(200));
                            break;
                        }
                        Err(e) => return Err(e),
                    };
                    due = Instant::now();
                    speaker
                }
            };
            if last.elapsed() > Duration::from_millis(180) {
                buffer.interrupt();
            }
            let playing = buffer.ready();
            let (block, frames) = if playing {
                buffer.pull_or_wait()
            } else {
                (None, 480)
            };
            if block
                .as_ref()
                .is_some_and(|b| b.received.elapsed() > Duration::from_millis(150))
            {
                break;
            }
            let data = block.as_ref().map_or(&[][..], |b| b.payload.as_slice());
            // Opus cubre huecos breves. Después mantener abierto AAudio
            // con silencio, sin reproducir varios segundos de audio viejo.
            if !playing {
                pcm.fill(0);
            } else {
                ensure!(
                    decoder.decode(data, &mut pcm, false)? == 480,
                    "duración Opus"
                );
            }
            if id != active() {
                break;
            }
            let Some((queued, timestamp)) = stream.write(adjust(&pcm, frames, &mut scratch))?
            else {
                log("AAudio sin salida, reabriendo".into());
                break;
            };
            retry_after = None;
            due += stream.period(frames);
            if due.elapsed() > Duration::from_millis(50) {
                due = Instant::now();
            }
            #[cfg(all(feature = "test-tone", target_arch = "x86_64", debug_assertions))]
            probe.sample(&pcm);
            if let Some(b) = block {
                us += b.received.elapsed().as_micros() as i64 + queued + i64::from(b.age_us);
                n += 1;
                timestamps += u32::from(timestamp);
            }
            if interval.elapsed() >= Duration::from_secs(5) {
                log(format!(
                    "audio surface={id} packets={n} local_us={} timestamp={timestamps} jitter_ms={} plc={} skipped={} underruns={} evicted={}",
                    us / n.max(1),
                    buffer.target * 10,
                    buffer.missing,
                    buffer.skipped,
                    stream.underruns(),
                    buffer.evicted
                ));
                n = 0;
                us = 0;
                timestamps = 0;
                interval = Instant::now();
            }
        }
        if let Some(stream) = output {
            log(format!(
                "AAudio fin surface={id} plc={} skipped={} underruns={}",
                buffer.missing,
                buffer.skipped,
                stream.underruns()
            ));
        }
    }
}
