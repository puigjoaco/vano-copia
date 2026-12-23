//! H.264 de retorno. La torre renueva la petición mientras hay consumidores.
//! El eco de su reloj permite descartar vídeo atrasado sin sincronizar relojes.
use anyhow::{Context, Result, ensure};
use protocol::CameraFrame;
use quinn::Connection;
use std::{
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

pub const MAX_PACKET: usize = 512 * 1024;
const LEASE: Duration = Duration::from_millis(350);

pub async fn host(
    conn: &Connection,
    grant: [u8; 16],
    mut demand: watch::Receiver<u32>,
    frames: mpsc::Sender<CameraFrame>,
) -> Result<()> {
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let mut prefix = [0; 16];
    rx.read_exact(&mut prefix).await?;
    ensure!(prefix == grant, "cámara anterior al permiso");
    let start = Instant::now();
    let now = || start.elapsed().as_millis() as u32;
    let current = demand.clone();
    let requests = async {
        loop {
            let id = *demand.borrow_and_update();
            tx.write_all(&[id.to_be_bytes(), now().to_be_bytes()].concat())
                .await?;
            tokio::select! {
                change=demand.changed()=>change?,
                _=tokio::time::sleep(Duration::from_millis(75)), if id!=0=>(),
            }
        }
    };
    let receive = async {
        loop {
            let mut header = [0; 12];
            rx.read_exact(&mut header).await?;
            let [id, issued, size] = header
                .as_chunks::<4>()
                .0
                .first_chunk::<3>()
                .unwrap()
                .map(u32::from_be_bytes);
            let len = size & 0x3fff_ffff;
            let rotation = (size >> 30) as u8;
            ensure!(
                len as usize <= MAX_PACKET,
                "cuadro de cámara demasiado grande"
            );
            let mut data = vec![0; len as usize];
            rx.read_exact(&mut data).await?;
            if id != 0
                && id == *current.borrow()
                && now().wrapping_sub(issued) < LEASE.as_millis() as u32
            {
                frames
                    .send(CameraFrame {
                        request: id,
                        rotation,
                        data,
                    })
                    .await
                    .context("cámara cerrada")?;
            }
        }
    };
    tokio::select! {r=requests=>r,r=receive=>r}
}

#[derive(Clone, Copy)]
struct Request {
    id: u32,
    issued: u32,
    received: Instant,
    generation: u32,
}
impl Request {
    fn token(self, enabled: u16) -> u64 {
        if self.id == 0 || enabled == 0 || self.received.elapsed() >= LEASE {
            0
        } else {
            (u64::from(self.generation) << 16) | u64::from(enabled)
        }
    }
}

pub struct Capture {
    demand: watch::Receiver<Request>,
    enabled: watch::Receiver<u16>,
    sender: mpsc::Sender<(u64, u32, u8, Vec<u8>)>,
}

impl Capture {
    pub fn closed(&self) -> bool {
        self.sender.is_closed() || self.enabled.has_changed().is_err()
    }
    pub fn requested(&self) -> u64 {
        if self.closed() {
            return 0;
        }
        self.demand.borrow().token(*self.enabled.borrow())
    }
    // Vacío indica que el dispositivo se cerró o falló. El siguiente
    // arranque del codificador siempre comienza con un cuadro independiente.
    pub fn push(&self, token: u64, rotation: u8, data: Vec<u8>) -> Result<()> {
        let request = *self.demand.borrow();
        ensure!(
            rotation <= 3
                && token != 0
                && !self.closed()
                && request.token(*self.enabled.borrow()) == token
                && data.len() <= MAX_PACKET,
            "cuadro sin permiso"
        );
        self.sender
            .try_send((token, request.issued, rotation, data))
            .context("cola de cámara llena")
    }
}

pub fn channel(enabled: watch::Receiver<u16>) -> (Capture, Client) {
    let (sender, packets) = mpsc::channel(3);
    let (requests, demand) = watch::channel(Request {
        id: 0,
        issued: 0,
        received: Instant::now(),
        generation: 0,
    });
    (
        Capture {
            demand,
            enabled: enabled.clone(),
            sender,
        },
        Client {
            enabled,
            requests,
            packets,
        },
    )
}

pub struct Client {
    enabled: watch::Receiver<u16>,
    requests: watch::Sender<Request>,
    packets: mpsc::Receiver<(u64, u32, u8, Vec<u8>)>,
}

impl Client {
    pub async fn send(self, conn: &Connection, grant: [u8; 16]) {
        let _ = self.run(conn, grant).await;
        std::future::pending::<()>().await
    }

    async fn run(mut self, conn: &Connection, grant: [u8; 16]) -> Result<()> {
        let (mut tx, mut rx) = conn.open_bi().await?;
        tx.write_all(&grant).await?;
        tx.set_priority(-1)?;
        let read = async {
            static NEXT: AtomicU32 = AtomicU32::new(1);
            loop {
                let mut b = [0; 4];
                rx.read_exact(&mut b).await?;
                let id = u32::from_be_bytes(b);
                rx.read_exact(&mut b).await?;
                let previous = *self.requests.borrow();
                let generation = if id != previous.id || previous.received.elapsed() >= LEASE {
                    NEXT.fetch_add(1, Ordering::Relaxed)
                } else {
                    previous.generation
                };
                self.requests.send(Request {
                    id,
                    generation,
                    issued: u32::from_be_bytes(b),
                    received: Instant::now(),
                })?;
            }
        };
        let write = async {
            loop {
                let (token, issued, rotation, data) = tokio::select! {
                    biased;
                    change=self.enabled.changed()=>{change?;(0,self.requests.borrow().issued,0,Vec::new())},
                    packet=self.packets.recv()=>packet.context("cámara cerrada")?,
                };
                let request = *self.requests.borrow();
                if request.id == 0 || (token != 0 && token != request.token(*self.enabled.borrow()))
                {
                    continue;
                }
                tx.write_all(
                    &[
                        request.id.to_be_bytes(),
                        issued.to_be_bytes(),
                        ((u32::from(rotation) << 30) | data.len() as u32).to_be_bytes(),
                    ]
                    .concat(),
                )
                .await?;
                tx.write_all(&data).await?;
            }
        };
        tokio::select! {r=read=>r,r=write=>r}
    }
}
