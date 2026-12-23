//! Control del servicio de Plasma. El bucle que posee el escritorio es el
//! único que decide qué sesión termina y confirma la liberación al cliente.
use crate::pairing::mobile;
use anyhow::{Context, Result};
use session::{Installation, Peer, Role};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::Instant,
};
use zbus::{Connection, Proxy, object_server::InterfaceRef, proxy::MethodFlags};

pub const NAME: &str = "app.vano.Servicio";
pub const PATH: &str = "/app/vano/Servicio";

// v1: id (0 si está libre), huella, nombre, tipo, sentido, fase, vencimiento
// en segundos Unix (0 sin plazo). El id sobrevive a los cambios de red.
pub type Session = (u64, String, String, String, String, String, u64);

pub enum Phase {
    Active,
    Reserved,
    Reopening,
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "app.vano.Servicio.Error")]
pub enum Error {
    SesionCaducada(String),
    Vinculos(String),
    NoDisponible(String),
    Ocupado(String),
    SinRed(String),
    #[zbus(error)]
    Bus(zbus::Error),
}

type Response = Result<(), Error>;
type Reply = oneshot::Sender<Response>;

struct Api {
    session: watch::Receiver<Session>,
    commands: mpsc::Sender<Command>,
}

enum Command {
    Manage(Option<u64>, Reply),
    Phone(Box<mobile::Window>),
}

impl Api {
    async fn send(&self, cut: Option<u64>) -> Response {
        let (reply, result) = oneshot::channel();
        let unavailable = || Error::NoDisponible("Servicio detenido".into());
        self.commands
            .send(Command::Manage(cut, reply))
            .await
            .map_err(|_| unavailable())?;
        result.await.map_err(|_| unavailable())?
    }
}

#[zbus::interface(name = "app.vano.Servicio")]
impl Api {
    #[zbus(property(emits_changed_signal = "const"))]
    fn version(&self) -> u32 {
        1
    }

    #[zbus(property)]
    fn sesion(&self) -> Session {
        self.session.borrow().clone()
    }

    async fn cortar(&self, id: u64) -> Result<(), Error> {
        self.send(Some(id)).await
    }

    async fn recargar(&self) -> Result<(), Error> {
        self.send(None).await
    }

    async fn vincular_telefono(
        &self,
        #[zbus(connection)] bus: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> Result<zbus::zvariant::OwnedFd, Error> {
        let unavailable = || Error::NoDisponible("No se pudo iniciar la vinculación".into());
        let owner = zbus::fdo::DBusProxy::new(bus)
            .await?
            .get_name_owner(crate::app::NAME.try_into().unwrap())
            .await
            .map_err(|_| unavailable())?;
        if header.sender() != Some(&*owner) {
            return Err(unavailable());
        }
        use crate::pairing::Error as PairError;
        if self.session.borrow().0 != 0 {
            return Err(Error::Ocupado(PairError::Busy.to_string()));
        }
        let (window, client) = mobile::open().map_err(|e| match e.downcast_ref::<PairError>() {
            Some(PairError::Busy) => Error::Ocupado(e.to_string()),
            Some(PairError::NoLan) => Error::SinRed(e.to_string()),
            _ => unavailable(),
        })?;
        self.commands
            .try_send(Command::Phone(Box::new(window)))
            .map_err(|_| unavailable())?;
        Ok(std::os::fd::OwnedFd::from(client.into_std().map_err(|_| unavailable())?).into())
    }
}

pub struct Control<'a> {
    api: InterfaceRef<Api>,
    session: watch::Sender<Session>,
    commands: mpsc::Receiver<Command>,
    permissions: transport::Permissions<'a>,
    pending: Option<(Reply, Response)>,
    _lease: std::fs::File,
}

impl<'a> Control<'a> {
    pub async fn start(
        bus: &Connection,
        app: &'a Installation,
        server: &transport::Service<'a>,
    ) -> Result<Self> {
        let (session, state) = watch::channel(Session::default());
        let (tx, commands) = mpsc::channel(16);
        bus.object_server()
            .at(
                PATH,
                Api {
                    session: state,
                    commands: tx,
                },
            )
            .await?;
        let api = bus.object_server().interface(PATH).await?;
        bus.request_name(NAME).await?;
        let lease = app.claim_service()?.context("servicio en uso")?;
        // Una escritura anterior a tomar el bloqueo no necesitó avisarnos.
        let permissions = server.permissions();
        permissions.reload()?;
        Ok(Self {
            api,
            session,
            commands,
            permissions,
            pending: None,
            _lease: lease,
        })
    }

    async fn publish(&self, session: Session) -> Result<()> {
        self.session.send_replace(session);
        self.api
            .get()
            .await
            .sesion_changed(self.api.signal_emitter())
            .await?;
        Ok(())
    }

    pub async fn phase(&self, id: u64, peer: &Peer, phase: Phase) -> Result<Instant> {
        let (phase, seconds) = match phase {
            Phase::Active => ("activa", 0),
            Phase::Reserved => ("reserva", 20),
            Phase::Reopening => ("reapertura", 600),
        };
        let deadline = Instant::now() + Duration::from_secs(seconds);
        let expires = if seconds == 0 {
            0
        } else {
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + seconds
        };
        let kind = if peer.role == Role::MobileHost {
            "movil"
        } else {
            "linux"
        };
        let next = (
            id,
            peer.pin.clone(),
            peer.name.clone(),
            kind.into(),
            "entrada".into(),
            phase.into(),
            expires,
        );
        if *self.session.borrow() != next {
            self.publish(next).await?;
        }
        Ok(deadline)
    }

    // No cancelar la negociación, el vídeo ni el reloj por una recarga
    // ajena. Si la lista no se puede leer, TLS deniega todos los permisos.
    pub async fn interrupt(&mut self, peer: Option<&Peer>) -> Option<Box<mobile::Window>> {
        while let Some(command) = self.commands.recv().await {
            let (cut, reply) = match command {
                Command::Phone(window) if peer.is_none() => return Some(window),
                Command::Phone(_) => continue,
                Command::Manage(cut, reply) => (cut, reply),
            };
            let result = if let Some(id) = cut {
                if id == 0 || self.session.borrow().0 != id {
                    let _ = reply.send(Err(Error::SesionCaducada("La sesión ya terminó".into())));
                    continue;
                }
                Ok(())
            } else {
                let result = self
                    .permissions
                    .reload()
                    .map_err(|e| Error::Vinculos(e.to_string()));
                if peer.is_none_or(|p| self.permissions.allows(p)) {
                    let _ = reply.send(result);
                    continue;
                }
                result
            };
            self.pending = Some((reply, result));
            break;
        }
        None
    }

    pub fn resume(&mut self, server: &transport::Service<'a>) -> Result<()> {
        self.permissions = server.permissions();
        self.permissions.reload()
    }

    pub async fn ended(&mut self) -> Result<()> {
        self.publish(Session::default()).await?;
        if let Some((reply, result)) = self.pending.take() {
            let _ = reply.send(result);
        }
        Ok(())
    }
}

pub(crate) async fn reload(app: &Installation, revoked: Option<Role>) -> Result<()> {
    if !app.service_running()? {
        if matches!(revoked, Some(Role::Host | Role::MobileHost)) && app.claim()?.is_none() {
            anyhow::bail!(
                "Vínculo revocado. El escritorio sigue ocupado y no se pudo confirmar el corte. \
                 Si hay una sesión en SDDM, detén vano-inicio.service. \
                 Si usas una versión anterior de Vano, reinicia vano.service."
            );
        }
        return Ok(());
    }
    let call = async {
        let bus = Connection::session().await?;
        let proxy = Proxy::new(&bus, NAME, PATH, NAME).await?;
        proxy
            .call_with_flags::<_, _, ()>("Recargar", MethodFlags::NoAutoStart.into(), &())
            .await?;
        Ok::<_, zbus::Error>(())
    };
    let result = match tokio::time::timeout(Duration::from_secs(10), call).await {
        Ok(r) => r.map_err(Error::from),
        Err(_) => Err(Error::NoDisponible(
            "El servicio no respondió a tiempo".into(),
        )),
    };
    result.context(
        "Se guardó el cambio, pero el servicio no confirmó la recarga. Revisa vano.service",
    )
}

pub async fn revoke(app: &Installation, role: Role, name: Option<&str>) -> Result<()> {
    let result = match name {
        Some(name) => app.revoke_named(role, name),
        None => app.revoke(role),
    };
    // Un fallo de fsync puede llegar después del cambio visible.
    let applied = reload(app, Some(role)).await;
    crate::update::menu::changed(app, role);
    result.and(applied)
}

pub async fn set_source(app: &Installation, pin: Option<&str>) -> Result<()> {
    let result = app.set_update_source(pin);
    result.and(reload(app, None).await)
}
