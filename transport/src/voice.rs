//! Voz en sentido visor → torre. Una petición fiable por apertura de la
//! fuente, tras el permiso de entrada. Sin petición no se abre el dispositivo.
use anyhow::{Result, ensure};
use protocol::Audio;
use quinn::{Connection, RecvStream};
use std::time::{Duration, Instant};
use tokio::sync::watch;

// Incluso con un byte Opus, el datagrama supera las dos longitudes de Move.
const TAG: &[u8] = b"Vano microphone v1\0";

pub fn decode(data: &[u8], request: u16) -> Result<Option<Audio<'_>>> {
    ensure!(data.starts_with(TAG), "tipo de datagrama");
    let packet = Audio::decode(&data[TAG.len()..])?;
    Ok((request >= 2 && packet.surface == request).then_some(packet))
}

// El cambio local corta de inmediato la captura. La torre tiene que
// confirmar cada reactivación con una petición nueva antes de enviar PCM.
pub struct Switch {
    last: u16,
    state: watch::Sender<u16>,
}

impl Default for Switch {
    fn default() -> Self {
        Self {
            last: 1,
            state: watch::channel(0).0,
        }
    }
}

impl Switch {
    pub fn set(&mut self, on: bool) {
        if on != (*self.state.borrow() != 0) {
            let id = if on {
                self.last = self.last.wrapping_add(1).max(2);
                self.last
            } else {
                0
            };
            self.state.send_replace(id);
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<u16> {
        self.state.subscribe()
    }
}

pub async fn permission(
    conn: &Connection,
    grant: [u8; 16],
    current: watch::Sender<u16>,
) -> Result<()> {
    let mut stream = conn.accept_uni().await?;
    let mut prefix = [0; 16];
    stream.read_exact(&mut prefix).await?;
    ensure!(prefix == grant, "micrófono anterior al permiso");
    loop {
        let mut buf = [0; 2];
        match stream.read_exact(&mut buf).await {
            // Al salir del visor puede llegar FIN antes del cierre de QUIC.
            // Cortar la voz y dejar que el canal principal decida el final.
            Err(quinn::ReadExactError::FinishedEarly(0)) => {
                current.send_replace(0);
                return std::future::pending().await;
            }
            result => result?,
        }
        current.send_replace(u16::from_be_bytes(buf));
    }
}

pub struct Capture {
    demand: watch::Receiver<(u16, u16)>,
    enabled: watch::Receiver<u16>,
    acks: u64,
    last_ack: Instant,
    conn: Connection,
    grant: [u8; 16],
    encoder: opus::Encoder,
    pcm: [i16; 480],
    len: usize,
    first: Instant,
    index: u32,
}

impl Capture {
    pub fn requested(&self) -> u16 {
        let (surface, request) = *self.demand.borrow();
        if !self.closed() && surface >= 2 && surface == *self.enabled.borrow() {
            request
        } else {
            0
        }
    }

    pub fn closed(&self) -> bool {
        self.demand.has_changed().is_err() || self.enabled.has_changed().is_err()
    }

    pub fn restart(&mut self) -> Result<()> {
        self.len = 0;
        self.encoder.reset_state()?;
        Ok(())
    }

    pub fn push(&mut self, request: u16, mut pcm: &[i16]) -> Result<()> {
        while !pcm.is_empty() {
            if request < 2 || request != self.requested() {
                return self.restart();
            }
            if self.len == 0 {
                self.first = Instant::now();
            }
            let n = pcm.len().min(self.pcm.len() - self.len);
            self.pcm[self.len..self.len + n].copy_from_slice(&pcm[..n]);
            self.len += n;
            pcm = &pcm[n..];
            if self.len == self.pcm.len() {
                let mut bytes = [0; 1000];
                let size = self.encoder.encode(&self.pcm, &mut bytes)?;
                let packet = Audio {
                    surface: request,
                    index: self.index,
                    age_us: self.first.elapsed().as_micros().min(65535) as u16,
                    payload: &bytes[..size],
                };
                // send_datagram no espera a la red ni al hilo de vídeo.
                let acks = self.conn.stats().frame_rx.acks;
                if acks != self.acks {
                    self.acks = acks;
                    self.last_ack = Instant::now();
                }
                if self.requested() == request
                    && self.last_ack.elapsed() < Duration::from_millis(180)
                {
                    self.conn.send_datagram(
                        [self.grant.as_slice(), TAG, &packet.encode()]
                            .concat()
                            .into(),
                    )?;
                }
                self.index = self.index.wrapping_add(1);
                self.len = 0;
            }
        }
        Ok(())
    }
}

fn encoder() -> Result<opus::Encoder> {
    let mut enc = opus::Encoder::new(48000, opus::Channels::Mono, opus::Application::Voip)?;
    enc.set_signal(opus::Signal::Voice)?;
    enc.set_bitrate(opus::Bitrate::Bits(24_000))?;
    enc.set_inband_fec(true)?;
    enc.set_packet_loss_perc(10)?;
    Ok(enc)
}

pub async fn send(
    conn: &Connection,
    rx: &mut RecvStream,
    grant: [u8; 16],
    mut enabled: watch::Receiver<u16>,
    capture: impl FnOnce(Capture) -> Result<()> + Send + 'static,
) -> Result<()> {
    let (tx, demand) = watch::channel((0, 0));
    let voice = Capture {
        demand,
        enabled: enabled.clone(),
        acks: 0,
        last_ack: Instant::now(),
        conn: conn.clone(),
        grant,
        encoder: encoder()?,
        pcm: [0; 480],
        len: 0,
        first: Instant::now(),
        index: 0,
    };
    // Al cancelar este futuro se cierra tx. La captura deja de enviar
    // antes de soltar el dispositivo, incluso con una lectura en curso.
    tokio::task::spawn_blocking(move || {
        if capture(voice).is_err() {
            eprintln!("mic capture_errors=1");
        }
    });
    let consent = async {
        let mut stream = conn.open_uni().await?;
        stream.write_all(&grant).await?;
        loop {
            let id = *enabled.borrow_and_update();
            stream.write_all(&id.to_be_bytes()).await?;
            enabled.changed().await?;
        }
    };
    let requests = async {
        loop {
            let mut buf = [0; 4];
            rx.read_exact(&mut buf).await?;
            tx.send_replace((
                u16::from_be_bytes([buf[0], buf[1]]),
                u16::from_be_bytes([buf[2], buf[3]]),
            ));
        }
    };
    tokio::select! {
        result = consent => result,
        result = requests => result,
    }
}

#[test]
fn datagrams_cannot_be_mistaken_for_pointer_motion() {
    let minimum = [TAG, &[0, 2, 0, 0, 0, 0, 0, 0, 1]].concat();
    assert!(minimum.len() > protocol::INPUT_LEN + 2);
    assert!(decode(&minimum, 2).unwrap().is_some());
    assert!(decode(&minimum, 3).unwrap().is_none());
    assert!(decode(&minimum, 0).unwrap().is_none());
    assert!(decode(&minimum[1..], 2).is_err());
    assert!(decode(&minimum[..minimum.len() - 1], 2).is_err());
    assert!(decode(&[TAG, &[1; 1009]].concat(), 2).is_err());
}

#[test]
fn voice_preserves_level_and_carries_in_band_repair() -> Result<()> {
    let mut enc = encoder()?;
    assert!(enc.get_inband_fec()?);
    assert_eq!(enc.get_packet_loss_perc()?, 10);
    let decoder = || opus::Decoder::new(48000, opus::Channels::Mono);
    let mut normal = decoder()?;
    let mut repair = decoder()?;
    let mut conceal = decoder()?;
    let mut total = 0.;
    let mut difference = 0u64;
    for n in 0..90 {
        let pcm: [i16; 480] = std::array::from_fn(|i| {
            let t = (n * 480 + i) as f64 * std::f64::consts::TAU / 48000.;
            (9000. * (t * 270.).sin() + 3000. * (t * 540.).sin()) as i16
        });
        let packet = enc.encode_vec(&pcm, 1000)?;
        let mut raw = [0; 480];
        assert_eq!(normal.decode(&packet, &mut raw, false)?, 480);
        if n >= 10 {
            total += raw.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>();
        }
        if n % 6 == 3 {
            continue;
        }
        if n % 6 == 4 {
            let mut plc = [0; 480];
            conceal.decode(&[], &mut plc, false)?;
            repair.decode(&packet, &mut raw, true)?;
            difference += raw
                .iter()
                .zip(plc)
                .map(|(a, b)| u64::from(a.abs_diff(b)))
                .sum::<u64>();
        }
        conceal.decode(&packet, &mut raw, false)?;
        repair.decode(&packet, &mut raw, false)?;
    }
    let gain = 10. * (total / (80. * 480. * 45_000_000.)).log10();
    assert!(gain.abs() < 1., "{gain} dB");
    assert!(
        difference > 0,
        "ningún bloque reparado se diferenció de PLC"
    );
    Ok(())
}
