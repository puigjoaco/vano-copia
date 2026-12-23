//! Vídeo /4. El emisor abre el primer flujo bidireccional de su lado
//! antes del permiso de entrada (y por tanto antes del portapapeles).
//! Solo lleva números de cuadro. Tras pérdidas sostenidas una IDR permite
//! pasar de flujos fiables a datagramas sin esperar referencias antiguas.
mod chain;
pub(crate) mod congestion;
mod fec;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use chain::{Action, Chain, DELTA_TIME, KEY_TIME};
use fec::{Frame, MAX_PACKET};
use quinn::{Connection, PathStats, RecvStream, SendStream};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::timeout,
};

const KEY: u32 = 1 << 31;

// Un bloque Opus dura 10 ms. Descartarlo al llegar el siguiente antes
// que expulsar de la cola de Quinn un fragmento de vídeo ya aceptado.
pub async fn send_audio(conn: &Connection, data: Vec<u8>, remaining: Duration) -> Result<bool> {
    let wait = remaining.min(Duration::from_millis(10));
    Ok(timeout(wait, conn.send_datagram_wait(data.into()))
        .await
        .ok()
        .transpose()?
        .is_some())
}

// read_exact no es cancelable dentro de select. Conservar cualquier prefijo.
struct Numbers {
    rx: RecvStream,
    buf: [u8; 4],
    offset: usize,
}

impl Numbers {
    fn new(rx: RecvStream) -> Self {
        Self {
            rx,
            buf: [0; 4],
            offset: 0,
        }
    }

    async fn next(&mut self) -> Result<u32> {
        while self.offset < 4 {
            self.offset += self
                .rx
                .read(&mut self.buf[self.offset..])
                .await?
                .context("fin de vídeo")?;
        }
        self.offset = 0;
        Ok(u32::from_be_bytes(self.buf))
    }
}

struct Protection {
    path: PathStats,
    last: Instant,
    percent: u8,
    clean: u8,
    losses: u8,
}

impl Protection {
    fn sample(&mut self, path: PathStats, now: Instant) {
        if now - self.last < Duration::from_millis(250) {
            return;
        }
        let sent = path.sent_packets.saturating_sub(self.path.sent_packets);
        let lost = path.lost_packets.saturating_sub(self.path.lost_packets);
        if now - self.last > Duration::from_secs(1) {
            self.losses = 0;
        }
        self.path = path;
        self.last = now;
        // Tres muestras con pérdida entre las últimas ocho. No esperar
        // tres seguidas si el escritorio apenas cambia entre pulsaciones.
        self.losses = (self.losses << 1) | u8::from(lost > 0);
        if lost > 0 {
            self.clean = 0;
            self.percent = if lost.saturating_mul(50) >= sent {
                24
            } else {
                21
            };
        } else {
            self.clean = self.clean.saturating_add(u8::from(sent >= 24));
            if self.clean >= 12 {
                self.percent = 0;
            }
        }
    }
}

pub struct Sender {
    tx: SendStream,
    requests: Numbers,
    batch: u8,
    resume: tokio::time::Instant,
    capacity: usize,
    pub datagrams: Arc<AtomicBool>,
    refresh: Arc<AtomicBool>,
    id: u32,
    key: u32,
    key_sent: Instant,
    waiting: bool,
    protection: Protection,
}

impl Sender {
    pub async fn open(conn: &Connection, refresh: Arc<AtomicBool>) -> Result<Option<Self>> {
        if !super::tls::fec_negotiated(conn) {
            return Ok(None);
        }
        ensure!(
            conn.max_datagram_size().is_some_and(|n| n >= MAX_PACKET),
            "MTU de vídeo insuficiente"
        );
        let (mut tx, rx) = conn.open_bi().await?;
        // 0 anuncia el canal antes de la primera imagen, que puede ser grande.
        tx.write_all(&0u32.to_be_bytes()).await?;
        Ok(Some(Self {
            tx,
            requests: Numbers::new(rx),
            batch: 0,
            resume: tokio::time::Instant::now(),
            capacity: conn.datagram_send_buffer_space(),
            datagrams: Arc::default(),
            refresh,
            id: 0,
            key: 0,
            key_sent: Instant::now(),
            waiting: false,
            protection: Protection {
                path: conn.stats().path,
                last: Instant::now(),
                percent: 0,
                clean: 0,
                losses: 0,
            },
        }))
    }

    fn recover(&mut self) {
        self.waiting = true;
        self.refresh.store(true, Ordering::Relaxed);
    }

    pub async fn requested(&mut self) -> Result<()> {
        // El flujo puede tener MiB de peticiones duplicadas ya legibles.
        // Conservar el plazo aunque gane la captura en select!.
        if self.batch == 8 {
            tokio::time::sleep_until(self.resume).await;
            self.batch = 0;
        }
        let id = self.requests.next().await?;
        ensure!(id > 0 && id <= self.id, "referencia desconocida");
        if id >= self.key && !self.waiting {
            self.recover();
        }
        self.batch += 1;
        if self.batch == 8 {
            self.resume = tokio::time::Instant::now() + Duration::from_millis(10);
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    pub fn percent(&self) -> u8 {
        if self.id == 0 {
            0
        } else {
            self.protection.percent
        }
    }

    pub fn active(&mut self, path: PathStats, key: bool) -> bool {
        self.protection.sample(path, Instant::now());
        if self.id != 0 {
            return true;
        }
        // Mantener el cambio pedido aunque al llegar la IDR haya salido
        // de la ventana la primera muestra con pérdida.
        if self.waiting {
            return key;
        }
        if self.protection.losses.count_ones() < 3 {
            return false;
        }
        if !key {
            self.recover();
        }
        key
    }

    pub async fn send(
        &mut self,
        conn: &Connection,
        surface: u16,
        key: bool,
        captured: Instant,
        data: &[u8],
    ) -> Result<()> {
        ensure!(key || self.id != 0, "el primer cuadro no es independiente");
        if self.waiting && !key {
            return Ok(());
        }
        // Un cambio aislado durante la IDR no se puede codificar hasta
        // terminar de enviarla. Esa retención no consume el plazo de la P.
        let deadline = if key {
            KEY_TIME
        } else if let Some(left) = DELTA_TIME.checked_sub(captured.max(self.key_sent).elapsed()) {
            left
        } else {
            self.recover();
            return Ok(());
        };
        if self.id == 0 {
            congestion::activate(conn);
        }
        self.id += 1;
        ensure!(self.id < KEY, "se agotó la secuencia de vídeo");
        if key {
            self.key = self.id;
            self.waiting = false;
        }
        let frame = Frame {
            id: self.id,
            surface,
            key,
            len: data.len(),
            percent: if key { 25 } else { self.percent() },
        };
        let result = timeout(deadline, async {
            let mut packets = frame.packets(data)?;
            // Menos de 128 B protegidos. Repetir el mismo índice sin
            // modificar el formato ni dar doble crédito al ensamblador.
            if frame.percent > 0 && packets.len() == 1 {
                packets.push(packets[0].clone());
            }
            let last = packets.len() - 1;
            for (index, packet) in packets.into_iter().enumerate() {
                // Sin espaciar, Quinn puede poner todos los fragmentos de
                // una imagen pequeña en el mismo paquete UDP. Ceder el
                // turno al emisor QUIC primero y dormir solo si sigue lleno.
                let small = packet.len() < 730 && frame.percent > 0 && index != last;
                // No expulsar datagramas anteriores de voz, vídeo o control.
                conn.send_datagram_wait(packet.into()).await?;
                if self.id == 1 && index == 0 {
                    self.datagrams.store(true, Ordering::Relaxed);
                }
                if small {
                    let queued = Instant::now();
                    while conn.datagram_send_buffer_space() < self.capacity {
                        if queued.elapsed() >= Duration::from_micros(40) {
                            tokio::time::sleep(Duration::ZERO).await;
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                }
            }
            Ok::<_, anyhow::Error>(())
        })
        .await;
        if let Ok(sent) = result {
            sent?;
            let number = self.id | if key { KEY } else { 0 };
            timeout(KEY_TIME, self.tx.write_all(&number.to_be_bytes())).await??;
            if key {
                self.key_sent = Instant::now();
            }
        } else {
            self.recover();
        }
        Ok(())
    }
}

type Picture = (u16, Vec<u8>, Duration);
struct Reference {
    key: u32,
    queued: Instant,
    expired: watch::Sender<u32>,
}

pub struct Ready {
    pub picture: Picture,
    reference: Option<Reference>,
}

impl Ready {
    // La cola de Android puede detenerse después de abandonar transporte.
    // Invalidar una sola vez todas las P que dependan de la misma IDR.
    pub fn fresh(&self) -> bool {
        let Some(r) = &self.reference else {
            return true;
        };
        if r.queued.elapsed() >= DELTA_TIME {
            r.expired.send_if_modified(|last| {
                if *last >= r.key {
                    return false;
                }
                *last = r.key;
                true
            });
            return false;
        }
        *r.expired.borrow() < r.key
    }
}

pub struct Video {
    frames: mpsc::Receiver<Ready>,
    switched: bool,
    pump: JoinHandle<Result<()>>,
}

impl Drop for Video {
    fn drop(&mut self) {
        self.pump.abort();
    }
}

impl Video {
    async fn next(&mut self) -> Result<Ready> {
        while let Some(frame) = self.frames.recv().await {
            if frame.fresh() {
                return Ok(frame);
            }
        }
        (&mut self.pump).await??;
        anyhow::bail!("fin de vídeo")
    }
}

pub async fn next(conn: &Connection, video: &mut Option<Video>, mobile: bool) -> Result<Picture> {
    Ok(next_queued(conn, video, mobile).await?.picture)
}

pub async fn next_queued(
    conn: &Connection,
    video: &mut Option<Video>,
    mobile: bool,
) -> Result<Ready> {
    let switched = video.as_ref().is_some_and(|v| v.switched);
    let reliable = async {
        // Al ganar la IDR puede quedar algún flujo anterior en tránsito.
        // Soltarlo devuelve el crédito a QUIC en vez de acumularlo.
        loop {
            let mut stream = conn.accept_uni().await?;
            if switched {
                continue;
            }
            let now = Instant::now();
            let mut header = [0; 2];
            if mobile {
                stream.read_exact(&mut header).await?;
            }
            let seconds = if mobile {
                12
            } else if super::local(conn.remote_address()).is_ok() {
                1
            } else {
                4
            };
            let data = timeout(
                Duration::from_secs(seconds),
                stream.read_to_end(protocol::MAX_FRAME),
            )
            .await??;
            return Ok(Ready {
                picture: (u16::from_be_bytes(header), data, now.elapsed()),
                reference: None,
            });
        }
    };
    let Some(receiver) = video else {
        return reliable.await;
    };
    tokio::select! {
        biased;
        result=receiver.next()=>{ receiver.switched=true; result }
        result=reliable=>result,
    }
}

pub struct Audio(Option<mpsc::Receiver<Bytes>>);

impl Audio {
    pub async fn next(&mut self, conn: &Connection) -> Result<Bytes> {
        match &mut self.0 {
            None => Ok(conn.read_datagram().await?),
            Some(rx) => rx.recv().await.context("fin de audio"),
        }
    }
}

pub async fn incoming(conn: &Connection) -> Result<(Option<Video>, Audio)> {
    if !super::tls::fec_negotiated(conn) {
        return Ok((None, Audio(None)));
    }
    let (tx, rx) = conn.accept_bi().await?;
    let (output, frames) = mpsc::channel(6);
    let (sound, audio) = mpsc::channel(12);
    let pump = tokio::spawn(receive(conn.clone(), tx, rx, output, sound));
    Ok((
        Some(Video {
            frames,
            switched: false,
            pump,
        }),
        Audio(Some(audio)),
    ))
}

async fn receive(
    conn: Connection,
    mut tx: SendStream,
    rx: RecvStream,
    output: mpsc::Sender<Ready>,
    audio: mpsc::Sender<Bytes>,
) -> Result<()> {
    let (expired, mut stale) = watch::channel(0);
    let mut numbers = Numbers::new(rx);
    let mut chain = Chain::default();
    let mut refresh: Option<u32> = None;
    loop {
        let action = match chain.poll(Instant::now())? {
            Action::Wait(deadline) => {
                tokio::select! {
                    // No llenar la red de IDR mientras el códec siga parado.
                    // El audio y los anuncios siguen avanzando en paralelo.
                    slot = output.reserve(), if refresh.is_some() => {
                        let _slot = slot?;
                        let id = refresh.take().unwrap();
                        timeout(KEY_TIME, tx.write_all(&id.to_be_bytes())).await??;
                        continue;
                    }
                    result = stale.changed() => {
                        result?;
                        if !chain.expired(*stale.borrow_and_update()) { continue; }
                        chain.break_chain()
                    },
                    number = numbers.next() => {
                        let n = number?;
                        chain.announce(n & !KEY, n & KEY != 0);
                        continue;
                    },
                    data = conn.read_datagram() => {
                        let packet = data?;
                        if packet.starts_with(&[0,0]) {
                            chain.insert(&packet,Instant::now())?;
                        } else {
                            let _ = audio.try_send(packet);
                        }
                        continue;
                    },
                    _ = async { tokio::time::sleep_until(deadline.unwrap().into()).await }, if deadline.is_some() => continue,
                }
            }
            Action::Deliver(frame, data, elapsed) => {
                let ready = Ready {
                    reference: Some(Reference {
                        key: chain.key,
                        queued: Instant::now(),
                        expired: expired.clone(),
                    }),
                    picture: (frame.surface, data, elapsed),
                };
                if output.try_send(ready).is_ok() {
                    if frame.key {
                        refresh = None;
                    }
                    continue;
                }
                chain.break_chain()
            }
            action => action,
        };
        if let Action::Refresh(id) = action {
            refresh = Some(id);
        }
    }
}
