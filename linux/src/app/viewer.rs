//! El visor sigue siendo un proceso autónomo. El cierre del gestor anula
//! el intento solo hasta el primer cuadro presentado, incluso si falla el bus.
use super::model::{self, Preferences};
use crate::update::Paths;
use anyhow::{Context, Result, ensure};
use session::{AccessError, Installation, Peer, Role};
use std::{
    io::Write,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::Stdio,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{io::AsyncReadExt, process::Command, sync::Notify};
use zbus::{Connection, Proxy};

const NAME: &str = "app.vano.Visor";
const PATH: &str = "/app/vano/Visor";
const EXPECTED: &str = "VANO_DESTINO";
static WINDOW: Mutex<Weak<winit::window::Window>> = Mutex::new(Weak::new());
static PHASE: AtomicU8 = AtomicU8::new(0);
pub const CONNECTED: u8 = 2;
pub const RETRY: u8 = 3;
pub const HANDOFF: u8 = 4;

pub fn presented() {
    PHASE.store(CONNECTED, Ordering::Relaxed);
}

pub fn reconnecting(handoff: bool) {
    // Un reintento por CPU sin haber mostrado un solo cuadro aún es cancelable.
    let next = if handoff { HANDOFF } else { RETRY };
    let _ = PHASE.compare_exchange(CONNECTED, next, Ordering::Relaxed, Ordering::Relaxed);
}

struct Viewer {
    id: u64,
    pin: String,
    stop: Arc<Notify>,
}

pub type State = (u64, String, u8);

#[zbus::interface(name = "app.vano.Visor")]
impl Viewer {
    fn estado(&self) -> State {
        (self.id, self.pin.clone(), PHASE.load(Ordering::Relaxed))
    }

    async fn volver(&self, id: u64, token: String) -> zbus::fdo::Result<()> {
        let window = WINDOW
            .lock()
            .unwrap()
            .upgrade()
            .filter(|_| self.id == id)
            .ok_or_else(|| zbus::fdo::Error::Failed("La sesión ya terminó".into()))?;
        window.set_minimized(false);
        super::activation::activate(&*window, Some(token))
            .await
            .map(|_| ())
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    fn cerrar(&self, id: u64) -> zbus::fdo::Result<()> {
        if self.id != id {
            return Err(zbus::fdo::Error::Failed("La sesión ya terminó".into()));
        }
        self.stop.notify_one();
        Ok(())
    }
}

pub async fn proxy(bus: &Connection) -> zbus::Result<Proxy<'_>> {
    Proxy::new(bus, NAME, PATH, NAME).await
}

pub(super) fn request(bus: Connection, id: u64, token: Option<String>, tx: super::Sender) {
    tokio::spawn(async move {
        let call = async {
            let proxy = proxy(&bus).await?;
            match token {
                Some(token) => proxy.call::<_, _, ()>("Volver", &(id, token)).await,
                None => proxy.call::<_, _, ()>("Cerrar", &id).await,
            }
        };
        if !matches!(
            tokio::time::timeout(Duration::from_secs(3), call).await,
            Ok(Ok(()))
        ) {
            let _ = tx.send(super::Event::Unresponsive(id));
        }
    });
}

pub fn managed() -> bool {
    std::env::var_os(EXPECTED).is_some()
}

async fn detached() -> Result<()> {
    if managed() {
        let input = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
        input.set_nonblocking(true)?;
        let mut socket = tokio::net::UnixStream::from_std(input)?;
        let n = socket.read(&mut [0]).await?;
        if n > 0 || PHASE.load(Ordering::Relaxed) < CONNECTED {
            return Ok(());
        }
    }
    std::future::pending().await
}

pub async fn run(app: &Installation, cpu: bool, wake: bool) -> Result<()> {
    let pin = app.peer(Role::Viewer)?.context(AccessError::Revoked)?;
    let id = if managed() {
        let expected = std::env::var(EXPECTED)?;
        let (target, id) = expected.split_once(' ').context(AccessError::Revoked)?;
        ensure!(target == pin, AccessError::Revoked);
        id.parse()?
    } else {
        getrandom::u64()?.max(1)
    };
    PHASE.store(u8::from(wake), Ordering::Relaxed);
    let stop = Arc::new(Notify::new());
    let viewer = Viewer {
        id,
        pin,
        stop: stop.clone(),
    };
    let registration = async {
        zbus::connection::Builder::session()?
            .serve_at(PATH, viewer)?
            .name(NAME)?
            .build()
            .await
    };
    let _bus = match registration.await {
        Ok(bus) => bus,
        // Conservar la apertura directa de la CLI en Wayland sin bus de sesión.
        Err(_) if !managed() => {
            return crate::open_desktop(app, cpu, wake, std::future::pending()).await;
        }
        Err(e) => return Err(e.into()),
    };
    crate::open_desktop(app, cpu, wake, async {
        tokio::select! {
            _ = stop.notified() => Ok(()),
            result = detached() => result,
        }
    })
    .await
}

pub fn window() -> Result<linux::window::Viewer> {
    let prefs = Preferences::load(&crate::state_dir()?)?;
    let mut window = linux::window::Viewer::new()?;
    *WINDOW.lock().unwrap() = window.window().unwrap_or_default();
    window.configure(prefs.microphone, prefs.camera, prefs.sound);
    Ok(window)
}

pub(super) fn launch(
    app: &mut Installation,
    peer: &Peer,
    wake: bool,
    tx: super::Sender,
    id: u64,
    owner: &Mutex<Owner>,
) -> Result<bool> {
    model::select(app, peer)?;
    ensure!(
        !wake || transport::wake::available(app),
        AccessError::MissingWake
    );
    let (socket, client) = UnixStream::pair()?;
    let mut command = Command::new(Paths::installed()?.bin);
    command
        .arg(if wake { "encender" } else { "abrir" })
        .arg(&peer.name)
        .env(EXPECTED, format!("{} {id}", peer.pin))
        .stdin(OwnedFd::from(client))
        .stdout(Stdio::piped());
    {
        // Registrar el socket antes de lanzar. El cierre siempre puede soltarlo,
        // incluso si la creación del proceso se demora.
        let mut owner = owner.lock().unwrap();
        if owner.closed {
            return Ok(false);
        }
        ensure!(owner.child.is_none(), AccessError::LocalBusy);
        owner.child = Some((socket, Instant::now()));
    }
    let child = command
        .spawn()
        .inspect_err(|_| owner.lock().unwrap().child = None)
        .context("No se pudo iniciar el visor instalado")?;
    tokio::spawn(async move {
        let result = child.wait_with_output().await;
        let error = match result {
            Ok(out) if out.status.success() => String::new(),
            Ok(out) if !out.stdout.is_empty() => String::from_utf8_lossy(&out.stdout).trim().into(),
            _ => "El visor se cerró de forma inesperada.".into(),
        };
        let _ = tx.send(super::Event::Exited(error));
    });
    Ok(true)
}

#[derive(Default)]
pub(super) struct Owner {
    pub closed: bool,
    pub child: Option<(UnixStream, Instant)>,
}

impl Owner {
    // Se llama al cerrar la ventana, aunque el controlador esté esperando a systemd.
    pub fn close(&mut self) {
        self.closed = true;
        self.child = None;
    }

    pub fn cancel(&self) -> Result<bool> {
        let Some((socket, since)) = &self.child else {
            return Ok(false);
        };
        if since.elapsed() >= Duration::from_millis(600) {
            (&mut &*socket).write_all(&[1])?;
        }
        Ok(true)
    }
}

pub fn failure(error: &anyhow::Error) -> &'static str {
    match AccessError::of(error) {
        Some(AccessError::Busy) => "busy",
        Some(AccessError::LocalBusy) => "local-busy",
        Some(AccessError::MissingWake) => "missing-wake",
        Some(AccessError::NoRoute) => "offline",
        Some(AccessError::Vpn) => "vpn",
        Some(AccessError::MissingRoute) => "address",
        Some(AccessError::Revoked) => "revoked",
        _ => "failed",
    }
}
