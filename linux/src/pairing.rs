//! Una apertura de Vincular permite mostrar un solo código. El receptor de estados
//! sirve tanto al hilo de la app como a la terminal.
mod cli;
mod discovery;
pub(crate) mod mobile;
#[cfg(test)]
mod tests;

pub use cli::run as cli;
use discovery::Discovery;
use futures_util::{StreamExt, stream::FuturesUnordered};
use quinn::{Connecting, Connection, ConnectionError};
use session::{ComputerPlan, Installation};
use std::{
    fs::File,
    net::{IpAddr, Ipv4Addr, SocketAddrV4},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::{sleep, timeout},
};
use transport::pairing::{Exchange, PORT, Port, REJECTED};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Device {
    pub name: String,
    pub ip: Ipv4Addr,
    pub hint: String,
    pub interface: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    pub viewer: String,
    pub host: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Starting,
    Discovering {
        addresses: Vec<Ipv4Addr>,
        devices: Vec<Device>,
        automatic: bool,
        saturated: bool,
        notice: Option<Error>,
    },
    Connecting,
    Phone(SocketAddrV4, String),
    Code {
        names: Names,
        ip: Ipv4Addr,
        code: String,
        incoming: bool,
        alias_error: Option<String>,
    },
    Waiting,
    Saving,
    Done(Names),
    Failed(Error),
}

pub enum Action {
    Choose(Device),
    Manual(Ipv4Addr),
    Clear,
    Alias(String),
    /// Devolver el código mostrado. Nunca pedir al usuario que lo escriba.
    Confirm(String),
    Reject,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Equipo ocupado. Termina la sesión antes de vincular.")]
    Busy,
    #[error("Conecta ambos computadores a la misma red local por cable o Wi-Fi.")]
    NoLan,
    #[error("Escribe la dirección del otro equipo, por ejemplo 192.168.4.27.")]
    InvalidAddress,
    #[error("Para vincularlo de nuevo, primero quita {0} en Este equipo.")]
    KnownPhone(String),
    #[error("Cambia el nombre de este equipo antes de vincularlo.")]
    InvalidName,
    #[error("Este equipo ya no aparece en tu red. Elige otro de la lista.")]
    Gone,
    #[error("El otro equipo no responde. Actualiza Vano y abre Vincular en ambos computadores.")]
    Unavailable,
    #[error("Los dos computadores tienen versiones distintas de Vano. Actualízalo en ambos.")]
    Incompatible,
    #[error("No se pudo verificar el código. Abre Vincular de nuevo en ambos computadores.")]
    Verification,
    #[error("Vinculación cancelada.")]
    Cancelled,
    #[error("El código no coincide o se rechazó el vínculo. No se guardaron permisos.")]
    Mismatch,
    #[error("La vinculación caducó. Abre Vincular de nuevo en ambos computadores.")]
    Expired,
    #[error("Se interrumpió la vinculación antes de guardar.")]
    Interrupted,
    #[error("No se pudo vincular este equipo. {0}")]
    Local(String),
    #[error("El vínculo puede haber quedado incompleto. Repite Vincular en ambos equipos. {0}")]
    Partial(String),
}

type Result<T> = std::result::Result<T, Error>;

pub struct Pairing {
    pub states: watch::Receiver<State>,
    pub actions: mpsc::Sender<Action>,
}

/// Llamar dentro de Tokio. Al cerrar la pantalla soltar ambos canales o
/// enviar Cancel. Una vez en Saving se completa aunque se cierre la ventana.
pub fn start() -> Pairing {
    named(computer_name())
}

pub fn named(name: String) -> Pairing {
    spawn(
        move || {
            let app = crate::shared().map_err(local)?;
            Window::open(app, name, Port::listen)
        },
        Duration::from_secs(120),
        crate::update::menu::after_pairing,
    )
}

fn local(error: anyhow::Error) -> Error {
    if matches!(
        error.downcast_ref::<std::fs::TryLockError>(),
        Some(std::fs::TryLockError::WouldBlock)
    ) {
        Error::Busy
    } else {
        Error::Local(error.to_string())
    }
}

fn computer_name() -> String {
    let pretty = std::fs::read_to_string("/etc/machine-info")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|line| line.strip_prefix("PRETTY_HOSTNAME="))
                .map(|value| value.trim_matches('"').to_owned())
        });
    pretty
        .filter(|s| session::valid_computer_name(s))
        .or_else(|| {
            std::fs::read_to_string("/proc/sys/kernel/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| session::valid_computer_name(s))
        })
        .unwrap_or_else(|| "Computador".into())
}

struct Window {
    app: Installation,
    _claim: File,
    name: String,
    ports: Vec<Port>,
    #[cfg(test)]
    found: watch::Sender<Option<Vec<Device>>>,
}

struct Approved {
    exchange: Exchange,
    plan: ComputerPlan,
    names: Names,
    ip: Ipv4Addr,
}

struct Ui {
    states: watch::Sender<State>,
    actions: mpsc::Receiver<Action>,
    notice: Option<Error>,
}

impl Ui {
    // Durante una espera solo cancelar explícitamente o al cerrar el canal.
    async fn cancelled(&mut self) {
        while matches!(
            self.actions.recv().await,
            Some(
                Action::Choose(_)
                    | Action::Manual(_)
                    | Action::Confirm(_)
                    | Action::Alias(_)
                    | Action::Clear
            )
        ) {}
    }

    async fn pick(&mut self, ports: &[Port]) -> Result<(Connecting, bool, Option<Device>)> {
        loop {
            let (ip, device) = match self.actions.recv().await {
                Some(Action::Choose(d)) => {
                    if !matches!(&*self.states.borrow(), State::Discovering { devices, .. } if devices.contains(&d))
                    {
                        return Err(Error::Gone);
                    }
                    (d.ip, Some(d))
                }
                Some(Action::Manual(ip)) => (ip, None),
                Some(Action::Clear) => {
                    self.notice = None;
                    self.states.send_modify(|s| {
                        if let State::Discovering { notice, .. } = s {
                            *notice = None;
                        }
                    });
                    continue;
                }
                Some(Action::Confirm(_) | Action::Alias(_)) => continue,
                _ => return Err(Error::Cancelled),
            };
            if let Some(port) = discovery::route(ports, ip, device.as_ref().map(|d| d.interface)) {
                return Ok((
                    port.connect(SocketAddrV4::new(ip, PORT)).map_err(local)?,
                    false,
                    device,
                ));
            }
            self.notice = Some(Error::InvalidAddress);
            self.states.send_modify(|s| {
                if let State::Discovering { notice, .. } = s {
                    *notice = self.notice.clone();
                }
            });
        }
    }
}

// Un portátil suspendido no debe volver a abrir el alta en otra red al
// despertar. CLOCK_BOOTTIME incluye el tiempo de suspensión.
fn boottime() -> Duration {
    rustix::time::clock_gettime(rustix::time::ClockId::Boottime)
        .try_into()
        .unwrap()
}

async fn expiry(deadline: Duration) -> anyhow::Result<()> {
    use rustix::time::{
        Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, timerfd_create,
        timerfd_settime,
    };
    let timer = timerfd_create(
        TimerfdClockId::Boottime,
        TimerfdFlags::NONBLOCK | TimerfdFlags::CLOEXEC,
    )?;
    timerfd_settime(
        &timer,
        TimerfdTimerFlags::ABSTIME,
        &Itimerspec {
            it_interval: Default::default(),
            it_value: deadline.try_into()?,
        },
    )?;
    // SAFETY: entregamos el OwnedFd abierto a AsyncFd sin compartirlo ni
    // cambiarlo hasta soltar el registro.
    let timer = unsafe { tokio::io::unix::AsyncFd::register(timer)? };
    let _ready = timer.readable().await?;
    Ok(())
}

fn spawn<F: Future<Output = ()> + Send>(
    open: impl FnOnce() -> Result<Window> + Send + 'static,
    limit: Duration,
    refresh: impl FnOnce() -> F + Send + 'static,
) -> Pairing {
    let (tx, states) = watch::channel(State::Starting);
    let (actions, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        let mut ui = Ui {
            states: tx,
            actions: rx,
            notice: None,
        };
        let result = async {
            let mut window = open()?;
            let states = ui.states.clone();
            let approved = tokio::select! {
                biased;
                _ = states.closed() => Err(Error::Cancelled),
                result = expiry(boottime() + limit) => Err(result.err().map(local).unwrap_or(Error::Expired)),
                result = window.approve(&mut ui) => result,
            };
            let result = match approved {
                Ok(approved) => {
                    ui.states.send_replace(State::Saving);
                    window.save(approved).await
                }
                Err(error) => Err(error),
            };
            window.close_ports().await;
            result
        }
        .await;
        // El destino puede estar en disco aun si falló el último permiso
        // o la recarga. El menú nunca retiene la reserva del escritorio.
        if matches!(result, Ok(_) | Err(Error::Partial(_))) {
            refresh().await;
        }
        ui.states.send_replace(match result {
            Ok(names) => State::Done(names),
            Err(error) => State::Failed(error),
        });
    });
    Pairing { states, actions }
}

impl Window {
    async fn close_ports(&mut self) {
        for port in &self.ports {
            port.stop();
        }
        for port in self.ports.drain(..) {
            port.drain().await;
        }
    }

    fn open(
        app: Installation,
        name: String,
        listen: impl FnOnce(&session::Identity) -> anyhow::Result<Vec<Port>>,
    ) -> Result<Self> {
        let claim = app.claim().map_err(local)?.ok_or(Error::Busy)?;
        let ports = listen(&app.identity).map_err(local)?;
        if ports.is_empty() {
            return Err(Error::NoLan);
        }
        Ok(Self {
            app,
            _claim: claim,
            name,
            ports,
            #[cfg(test)]
            found: watch::channel(None).0,
        })
    }

    async fn choose(&mut self, ui: &mut Ui) -> Result<(Connecting, bool, Option<Device>)> {
        loop {
            let changed = async {
                if self.ports[0].interface() == 0 {
                    return std::future::pending().await;
                }
                while Port::current(&self.ports).unwrap_or(false) {
                    sleep(Duration::from_secs(1)).await;
                }
            };
            tokio::select! {
                biased;
                _ = changed => (),
                result = self.choose_on_lan(ui) => return result,
            }
            ui.states.send_replace(State::Starting);
            self.close_ports().await;
            // Entre redes puede pasar un tiempo sin dirección o desaparecer
            // la interfaz durante el bind. Sigue corriendo el mismo plazo.
            loop {
                self.ports = Port::listen(&self.app.identity).unwrap_or_default();
                if !self.ports.is_empty() {
                    break;
                }
                tokio::select! {
                    _ = ui.cancelled() => return Err(Error::Cancelled),
                    _ = sleep(Duration::from_secs(1)) => (),
                }
            }
        }
    }

    async fn choose_on_lan(&self, ui: &mut Ui) -> Result<(Connecting, bool, Option<Device>)> {
        let own = self.app.identity.fingerprint();
        let discover = || async {
            if self.ports[0].interface() == 0 {
                return None;
            }
            timeout(
                Duration::from_secs(4),
                Discovery::open(&self.ports, &self.name, &own),
            )
            .await
            .ok()?
            .ok()
        };
        let mut incoming: FuturesUnordered<_> = self.ports.iter().map(Port::accept).collect();
        let mut discovery = tokio::select! {
            biased;
            _ = ui.cancelled() => return Err(Error::Cancelled),
            result = discover() => result,
        };
        #[cfg(test)]
        let mut found = self.found.subscribe();
        loop {
            let (devices, saturated) = discovery.as_ref().map(Discovery::list).unwrap_or_default();
            let automatic = discovery.is_some();
            #[cfg(test)]
            let (devices, automatic) = match &*found.borrow_and_update() {
                Some(list) => (list.clone(), true),
                None => (devices, automatic),
            };
            // watch puede omitir estados. Conservar el aviso aunque Avahi
            // actualice la lista antes de que se lea el primer resultado.
            let state = State::Discovering {
                addresses: self.ports.iter().map(Port::ip).collect(),
                devices,
                automatic,
                saturated,
                notice: ui.notice.clone(),
            };
            if *ui.states.borrow() != state {
                ui.states.send_replace(state);
            }
            tokio::select! {
                biased;
                result = ui.pick(&self.ports) => return result,
                Some(result) = incoming.next() => return Ok((result.map_err(|_| Error::Interrupted)?, true, None)),
                _ = async {
                    #[cfg(test)]
                    if self.ports[0].interface() == 0 {
                        let _ = found.changed().await;
                        return;
                    }
                    if let Some(browser) = &mut discovery {
                        if !matches!(browser.next(&self.ports, &own).await, Ok(true)) {
                            discovery = None;
                        }
                    } else {
                        // Durante el reintento siguen disponibles la IP manual y la escucha.
                        sleep(Duration::from_secs(2)).await;
                        discovery = discover().await;
                    }
                } => (),
            }
        }
    }

    async fn connect(&mut self, ui: &mut Ui) -> Result<(Connection, Exchange, bool)> {
        let (attempt, server, selected) = self.choose(ui).await?;
        ui.notice = None;
        ui.states.send_replace(State::Connecting);
        let mut revealed = false;
        let connect = async {
            let conn = attempt.await.map_err(handshake_error)?;
            let exchange =
                Exchange::begin(conn.clone(), server, &self.app.identity, &self.name, || {
                    revealed = true
                })
                .await
                .map_err(|_| Error::Interrupted)?;
            if selected
                .is_some_and(|d| !exchange.pin.starts_with(&d.hint) || exchange.name != d.name)
            {
                return Err(Error::Gone);
            }
            Ok((conn, exchange, server))
        };
        let result = tokio::select! {
            biased;
            _ = ui.cancelled() => return Err(Error::Cancelled),
            result = timeout(Duration::from_secs(8), connect) => result.unwrap_or(Err(Error::Unavailable)),
        };
        // Incluye la cancelación del futuro por timeout. Una vez revelado
        // el azar, el otro extremo ya puede conocer el código.
        if revealed && result.is_err() {
            return Err(Error::Verification);
        }
        result
    }

    async fn approve(&mut self, ui: &mut Ui) -> Result<Approved> {
        let (conn, mut exchange, incoming) = loop {
            match self.connect(ui).await {
                Ok(pair) => break pair,
                Err(
                    e @ (Error::Interrupted
                    | Error::Unavailable
                    | Error::Incompatible
                    | Error::Gone),
                ) => {
                    ui.notice = Some(e);
                    ui.states.send_replace(State::Starting);
                }
                Err(error) => return Err(error),
            }
        };
        for port in &self.ports {
            port.stop();
        }
        let IpAddr::V4(ip) = conn.remote_address().ip() else {
            return Err(Error::NoLan);
        };
        let mut plan = self
            .app
            .plan_computer(&exchange.pin, &exchange.name)
            .map_err(local)?;
        let (viewer, host) = plan.names();
        let mut names = Names {
            viewer: viewer.into(),
            host: host.into(),
        };
        ui.states.send_replace(State::Code {
            incoming,
            alias_error: plan.needs_alias().then(String::new),
            names: names.clone(),
            ip,
            code: exchange.code.clone(),
        });
        loop {
            tokio::select! {
                action = ui.actions.recv() => match action {
                    Some(Action::Alias(alias)) if plan.needs_alias() => {
                        let mut error = None;
                        if alias.len() > 48 {
                            error = Some("Ese nombre es demasiado largo.".into());
                        } else if !session::valid_computer_name(&alias) {
                            error = Some("Usa letras, números, espacios, puntos o guiones.".into());
                        } else {
                            // No sustituir un plan si cambiaron los permisos desde la negociación.
                            if self.app.plan_computer(&exchange.pin, &exchange.name).map_err(local)? != plan {
                                return Err(Error::Interrupted);
                            }
                            let new = self.app.plan_computer(&exchange.pin, &alias).map_err(local)?;
                            if new.names() != (alias.as_str(), alias.as_str()) {
                                error = Some("Elige un nombre que no esté en uso.".into());
                            } else {
                                plan = new;
                                names = Names { viewer: alias.clone(), host: alias };
                            }
                        }
                        ui.states.send_modify(|state| if let State::Code { names: current, alias_error, .. } = state {
                            *current = names.clone();
                            *alias_error = error;
                        });
                    }
                    Some(Action::Confirm(code)) if code == exchange.code => break,
                    Some(Action::Reject | Action::Confirm(_)) => {
                        conn.close(REJECTED.into(), b"rechazado");
                        return Err(Error::Mismatch);
                    }
                    Some(Action::Choose(_) | Action::Manual(_) | Action::Alias(_) | Action::Clear) => (),
                    _ => return Err(Error::Cancelled),
                },
                _ = conn.closed() => return Err(disconnected(&conn)),
            }
        }
        ui.states.send_replace(State::Waiting);
        tokio::select! {
            biased;
            _ = ui.cancelled() => return Err(Error::Cancelled),
            result = exchange.confirm() => result.map_err(|_| disconnected(&conn))?,
        }
        Ok(Approved {
            exchange,
            plan,
            names,
            ip,
        })
    }

    async fn save(&self, approved: Approved) -> Result<Names> {
        let Approved {
            mut exchange,
            plan,
            names,
            ip,
        } = approved;
        let interrupted = |_| Error::Partial("Se perdió la conexión.".into());
        timeout(Duration::from_secs(8), exchange.commit())
            .await
            .map_err(|_| Error::Partial("No se confirmó el inicio del guardado.".into()))?
            .map_err(interrupted)?;
        let written = self
            .app
            .approve_computer(&plan, SocketAddrV4::new(ip, 48372));
        // Incluso un fsync fallido puede haber publicado permisos nuevos.
        let applied = crate::control::reload(&self.app, None).await;
        written
            .and(applied)
            .map_err(|e| Error::Partial(e.to_string()))?;
        timeout(Duration::from_secs(15), exchange.saved())
            .await
            .map_err(|_| Error::Partial("No se confirmó el guardado.".into()))?
            .map_err(interrupted)?;
        Ok(names)
    }
}

fn handshake_error(error: ConnectionError) -> Error {
    // TLS no_application_protocol. Nunca negociar el alta previa por huellas.
    let no_alpn = quinn::TransportErrorCode::crypto(120);
    match error {
        ConnectionError::TransportError(e) if e.code == no_alpn => Error::Incompatible,
        ConnectionError::ConnectionClosed(e) if e.error_code == no_alpn => Error::Incompatible,
        _ => Error::Unavailable,
    }
}

fn disconnected(conn: &Connection) -> Error {
    match conn.close_reason() {
        Some(ConnectionError::ApplicationClosed(e)) if e.error_code == REJECTED.into() => {
            Error::Mismatch
        }
        _ => Error::Interrupted,
    }
}
