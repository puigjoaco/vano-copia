//! Una selección por sesión. Flujo fiable separado del teclado, los cuadros y la voz.
//! Cada extremo numera sus cambios en orden de flujo. La oferta lleva la última
//! versión del destino observada por el emisor, no una hora de otro reloj.
use anyhow::{Context, Result, ensure};
use protocol::{Input, Kind};
use quinn::{Connection, RecvStream, SendStream};
use ring::digest::{SHA256, digest};
use std::{
    future::pending,
    io::Cursor,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::timeout,
};

pub const MAX_TEXT: usize = 256 * 1024;
pub const MAX_PNG: usize = 4 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub enum Clip {
    Text(Vec<u8>),
    Png(Vec<u8>),
}

impl Clip {
    pub fn valid(&self) -> bool {
        match self {
            Self::Text(b) => !b.is_empty() && b.len() <= MAX_TEXT && std::str::from_utf8(b).is_ok(),
            Self::Png(b) => {
                if !(45..=MAX_PNG).contains(&b.len()) {
                    return false;
                }
                let width = u32::from_be_bytes(b[16..20].try_into().unwrap());
                let height = u32::from_be_bytes(b[20..24].try_into().unwrap());
                b.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
                    && b.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82")
                    && (1..=8192).contains(&width)
                    && (1..=8192).contains(&height)
                    && width * height <= 16_777_216
            }
        }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Self::Text(b) | Self::Png(b) => b,
        }
    }

    fn id(&self) -> [u8; 32] {
        digest(&SHA256, self.bytes()).as_ref().try_into().unwrap()
    }
}

type Offer = (u64, Option<Clip>);

pub enum Command {
    Read(oneshot::Sender<Option<Clip>>),
    Set(Clip, oneshot::Sender<bool>, watch::Receiver<Offer>),
}

pub struct Device {
    pub changes: watch::Sender<Offer>,
    revision: Arc<AtomicU64>,
    pub commands: mpsc::Receiver<Command>,
}

impl Device {
    // Registrar la versión al empezar la lectura. Si una imagen tarda en
    // codificarse, una copia simultánea del otro equipo ya no es su base.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
    pub fn changed(&self, clip: Option<Clip>) {
        self.changes.send_replace((self.revision(), clip));
    }
}

pub struct Port {
    revision: Arc<AtomicU64>,
    changes: watch::Receiver<Offer>,
    commands: mpsc::Sender<Command>,
    paste: mpsc::Receiver<oneshot::Sender<bool>>,
}

pub struct Paste {
    request: mpsc::Sender<oneshot::Sender<bool>>,
    modifiers: std::collections::BTreeSet<u16>,
    skipped: bool,
    edge: u64,
}

pub fn channel() -> (Device, Port, Paste) {
    let revision = Arc::new(AtomicU64::new(0));
    let (change, changes) = watch::channel((0, None));
    let (commands, receive) = mpsc::channel(1);
    let (request, paste) = mpsc::channel(1);
    (
        Device {
            revision: revision.clone(),
            changes: change,
            commands: receive,
        },
        Port {
            revision,
            changes,
            commands,
            paste,
        },
        Paste {
            request,
            modifiers: Default::default(),
            skipped: false,
            edge: 0,
        },
    )
}

impl Paste {
    // Linux numera los eventos antes de saber si se confirmará el pegado.
    // Los movimientos solo pueden depender de una transición enviada.
    pub async fn filter(&mut self, mut input: Input) -> Option<Input> {
        if !self.allow(input.kind).await {
            return None;
        }
        if input.kind.orders_motion() {
            self.edge = input.sequence;
        } else if input.kind == Kind::Move {
            input.after = self.edge;
        }
        Some(input)
    }

    pub async fn allow(&mut self, kind: Kind) -> bool {
        match kind {
            Kind::Down(k @ (29 | 97 | 56 | 100 | 125 | 126)) => {
                self.modifiers.insert(k);
            }
            Kind::Up(k) if k != 47 => {
                self.modifiers.remove(&k);
            }
            Kind::Surface(_) => {
                self.modifiers.clear();
                self.skipped = false;
            }
            Kind::Up(47) if std::mem::take(&mut self.skipped) => return false,
            Kind::Down(47)
                if !self.modifiers.is_empty()
                    && self.modifiers.iter().all(|&k| matches!(k, 29 | 97)) =>
            {
                // El control caduca a los 500 ms y el visor lo renueva cada 100.
                // Si el destino no confirmó, nunca pegar la selección anterior.
                let (reply, ack) = oneshot::channel();
                // Una pérdida de foco puede cancelar esta espera.
                self.skipped = true;
                self.skipped = match self.request.try_send(reply) {
                    // Sin servicio de portapapeles, Ctrl+V sigue siendo una
                    // tecla normal en la torre.
                    Err(mpsc::error::TrySendError::Closed(_)) => false,
                    Err(mpsc::error::TrySendError::Full(_)) => true,
                    Ok(()) => {
                        !matches!(timeout(Duration::from_millis(300), ack).await, Ok(Ok(true)))
                    }
                };
                return !self.skipped;
            }
            _ => (),
        }
        true
    }
}

const INVALIDATE: u8 = 0;
const TEXT: u8 = 1;
const PNG: u8 = 2;
const ACCEPT: u8 = 3;
const REFUSE: u8 = 4;
const REPEAT: u8 = 5;
const VERIFY: u8 = 6;

enum Message {
    Repeat,
    Verify(u64, [u8; 32]),
    Ack(bool),
    Invalid,
    Change(u64, Option<Clip>),
}

async fn read(rx: &mut RecvStream) -> Result<Message> {
    let mut tag = [0];
    rx.read_exact(&mut tag).await?;
    match tag[0] {
        ACCEPT | REFUSE => return Ok(Message::Ack(tag[0] == ACCEPT)),
        INVALIDATE => return Ok(Message::Change(0, None)),
        REPEAT => return Ok(Message::Repeat),
        TEXT | PNG | VERIFY => (),
        _ => anyhow::bail!("tipo de selección"),
    }
    let mut revision = [0; 8];
    let mut length = [0; 4];
    rx.read_exact(&mut revision).await?;
    if tag[0] == VERIFY {
        let mut id = [0; 32];
        rx.read_exact(&mut id).await?;
        return Ok(Message::Verify(u64::from_be_bytes(revision), id));
    }
    rx.read_exact(&mut length).await?;
    let n = u32::from_be_bytes(length) as usize;
    ensure!(
        n <= if tag[0] == TEXT { MAX_TEXT } else { MAX_PNG },
        "selección excesiva"
    );
    let mut bytes = vec![0; n];
    rx.read_exact(&mut bytes).await?;
    let clip = if tag[0] == TEXT {
        Clip::Text(bytes)
    } else {
        Clip::Png(bytes)
    };
    if !clip.valid() {
        return Ok(Message::Invalid);
    }
    let clip = if matches!(clip, Clip::Png(_)) {
        let Ok(clip) = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut decoder = png::Decoder::new(Cursor::new(clip.bytes()));
            decoder.set_limits(png::Limits {
                bytes: 8 * 1024 * 1024,
            });
            decoder.set_ignore_text_chunk(true);
            decoder.set_ignore_iccp_chunk(true);
            let mut reader = decoder.read_info()?;
            ensure!(reader.info().animation_control.is_none(), "PNG animado");
            while reader.next_row()?.is_some() {}
            reader.finish()?;
            Ok(clip)
        })
        .await?
        else {
            return Ok(Message::Invalid);
        };
        clip
    } else {
        clip
    };
    Ok(Message::Change(u64::from_be_bytes(revision), Some(clip)))
}

impl Port {
    async fn current(&self) -> Option<Option<Clip>> {
        let (request, read) = oneshot::channel();
        self.commands.try_send(Command::Read(request)).ok()?;
        timeout(Duration::from_millis(250), read).await.ok()?.ok()
    }
}

async fn sync(mut port: Port, mut tx: SendStream, mut rx: RecvStream) -> Result<()> {
    // Leer incluso mientras se escribe una imagen grande en sentido contrario.
    let (send, mut incoming) = mpsc::channel(1);
    let reader = async {
        loop {
            send.send(read(&mut rx).await?)
                .await
                .context("fin de selección")?;
        }
    };
    let exchange = async {
        let mut local = 0u64;
        let mut known = None;
        // Una copia privada en la torre se pega allí sin transferirla.
        // En cambio, si la copia local falló nunca pegar la anterior.
        enum Selection {
            Normal,
            Remote,
            Failed,
        }
        use Selection::*;
        let mut selection = Normal;
        let mut sent: Option<(_, Option<oneshot::Sender<bool>>, bool)> = None;
        loop {
            let (base, clip, reply) = tokio::select! {
                Some(msg) = incoming.recv() => {
                    match msg {
                        Message::Repeat => { port.revision.fetch_add(1,Ordering::Release); },
                        Message::Verify(base,id) => {
                            let ok = base == local && known == Some(id)
                                && port.current().await.flatten().is_some_and(|clip| clip.id() == id)
                                && !port.changes.has_changed()?;
                            tx.write_all(&[if ok { ACCEPT } else { REFUSE }]).await?;
                        }
                        Message::Invalid => {
                            selection = Remote;
                            port.revision.fetch_add(1,Ordering::Release);
                            known = None;
                            tx.write_all(&[REFUSE]).await?;
                        }
                        Message::Ack(ok) => {
                            let (id, reply, verify) = sent.take().context("acuse inesperado")?;
                            selection = if ok {Normal} else if verify {Remote} else {Failed};
                            known = ok.then_some(id);
                            if let Some(reply) = reply { let _ = reply.send((ok || verify) && !port.changes.has_changed()?); }
                        }
                        Message::Change(base, clip) => {
                            port.revision.fetch_add(1,Ordering::Release);
                            let Some(clip) = clip else { known = None; selection = Remote; continue };
                            let id = clip.id();
                            let ok = if base != local || port.changes.has_changed()? {
                                false
                            } else if known == Some(id) {
                                true
                            } else {
                                let (confirm, applied) = oneshot::channel();
                                // En Inicio Android no despacha hasta recuperar el foco.
                                // Solo se detiene este flujo y nunca se acumulan ofertas.
                                port.commands.send(Command::Set(clip,confirm,port.changes.clone())).await.is_ok()
                                    && applied.await.unwrap_or(false)
                            };
                            // Una oferta anterior a nuestra copia no autoriza
                            // su pegado, ni siquiera si llegó después del REFUSE.
                            selection = if ok {Normal} else if base != local {Failed} else {Remote};
                            known = ok.then_some(id);
                            tx.write_all(&[if ok {ACCEPT} else {REFUSE}]).await?;
                        }
                    }
                    continue;
                }
                changed = port.changes.changed(), if sent.is_none() => {
                    changed?;
                    selection = Normal;
                    let (base,clip) = port.changes.borrow_and_update().clone();
                    (base,clip, None)
                }
                Some(reply) = port.paste.recv(), if sent.is_none() => {
                    if reply.is_closed() {continue}
                    let Some(clip) = port.current().await else {continue};
                    if reply.is_closed() {continue}
                    // Read también puede completar la oferta que acabamos de observar.
                    let mut base = port.revision.load(Ordering::Acquire);
                    if port.changes.has_changed()? {
                        if clip.is_none() {continue}
                        let mut seen = port.changes.clone();
                        {
                            let current = seen.borrow_and_update();
                            if current.1 != clip {continue}
                            base = current.0;
                        }
                        port.changes = seen;
                        selection = Normal;
                    }
                    if matches!(selection,Remote) || (local==0 && clip.is_none()) {
                        let _ = reply.send(true);
                        continue;
                    }
                    if matches!(selection,Failed) {continue}
                    (base,clip,Some(reply))
                }
            };
            let Some(clip) = clip.filter(Clip::valid) else {
                if reply.is_none() {
                    local += 1;
                    known = None;
                    tx.write_all(&[INVALIDATE]).await?;
                }
                continue;
            };
            let id = clip.id();
            if known == Some(id) {
                if reply.is_some() {
                    tx.write_all(&[VERIFY]).await?;
                    tx.write_all(&base.to_be_bytes()).await?;
                    tx.write_all(&id).await?;
                    sent = Some((id, reply, true));
                } else {
                    // Mismos bytes, pero una nueva selección invalida ofertas anteriores.
                    local += 1;
                    tx.write_all(&[REPEAT]).await?;
                }
                continue;
            }
            local += 1;
            let tag = if matches!(clip, Clip::Text(_)) {
                TEXT
            } else {
                PNG
            };
            tx.write_all(&[tag]).await?;
            tx.write_all(&base.to_be_bytes()).await?;
            tx.write_all(&(clip.bytes().len() as u32).to_be_bytes())
                .await?;
            tx.write_all(clip.bytes()).await?;
            sent = Some((id, reply, false));
        }
    };
    tokio::select! { result=reader => result, result=exchange => result }
}

async fn connect(
    conn: &Connection,
    grant: [u8; 16],
    host: bool,
) -> Result<(SendStream, RecvStream)> {
    let (mut tx, mut rx) = if host {
        conn.open_bi().await?
    } else {
        conn.accept_bi().await?
    };
    tx.set_priority(-1)?;
    let mut peer = [0; 16];
    if host {
        tx.write_all(&grant).await?;
    }
    rx.read_exact(&mut peer).await?;
    ensure!(peer == grant, "portapapeles anterior al permiso");
    if !host {
        tx.write_all(&grant).await?;
    }
    Ok((tx, rx))
}

async fn run(conn: &Connection, grant: [u8; 16], port: Port, host: bool) -> Result<()> {
    let (tx, rx) = timeout(Duration::from_secs(2), connect(conn, grant, host)).await??;
    sync(port, tx, rx).await
}

pub async fn client(conn: &Connection, grant: [u8; 16], port: Port) {
    let _ = run(conn, grant, port, false).await;
    pending().await
}

pub async fn host(conn: &Connection, grant: [u8; 16], port: Port) {
    let _ = run(conn, grant, port, true).await;
    pending().await
}
