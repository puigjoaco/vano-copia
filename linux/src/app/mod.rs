mod access;
mod activation;
mod link;
mod model;
mod setup;
pub mod viewer;

#[cfg(test)]
mod tests;

use crate::{control, update};
use access::Access;
use anyhow::{Context, Result, bail, ensure};
use model::{Countdown, Preferences, Target};
use session::{AccessError, Peer, Role};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{sync::mpsc, time::interval};
use zbus::{Connection, Proxy};

slint::slint! {
    #[edition = "1.19"]
    export { Vano } from "../../ui/vano.slint";
    export { Computer, Store, Op, Login, Step, Pair, Choice, Candidate } from "../../ui/store.slint";
    export { Style } from "../../ui/controls.slint";
}

pub(crate) const NAME: &str = "app.vano.App";
const PATH: &str = "/app/vano/App";
type Sender = mpsc::UnboundedSender<Event>;

enum Event {
    Close,
    Activate(String),
    Act(Op, String, String, i32),
    Choice(Choice, String, i32),
    Access((Access, viewer::State)),
    Login(crate::login::Status, Option<&'static str>),
    Probe(u64, String, &'static str),
    Exited(String),
    Updates(String, String),
    Unresponsive(u64),
}

#[derive(Default, Clone)]
struct State {
    targets: Vec<Target>,
    devices: Vec<Peer>,
    settings: Preferences,
    setup: Option<setup::Draft>,
    repair: bool,
    repairs: i32,
    access_error: String,
    own: String,
    local: String,
    local_kind: &'static str,
    detail: String,
    dialog_error: String,
    retry_pin: String,
    level: i32,
    removal: Removal,
    cutting: bool,
    last_cut: u64,
    origin: String,
    distribution: Option<bool>,
    access: Access,
    login: crate::login::Status,
    login_progress: &'static str,
    login_error: &'static str,
    outgoing: viewer::State,
    notice: String,
    updates: String,
    generation: u64,
    loaded: bool,
    read_error: String,
    busy: bool,
    reply: i32,
}

fn computer(p: &Peer, prefs: &Preferences) -> Computer {
    Computer {
        pin: p.pin.clone().into(),
        grouped: model::grouped(&p.pin).into(),
        name: p.name.clone().into(),
        mobile: p.role == Role::MobileHost,
        kind: if p.role == Role::MobileHost {
            "phone"
        } else {
            prefs.hardware.get(&p.pin).map_or("book", String::as_str)
        }
        .into(),
        ..Default::default()
    }
}

fn rows<T: Clone + PartialEq + 'static>(model: ModelRc<T>, data: Vec<T>) -> ModelRc<T> {
    if model.row_count() != data.len() {
        return ModelRc::new(VecModel::from(data));
    }
    for (i, row) in data.into_iter().enumerate() {
        if model.row_data(i).as_ref() != Some(&row) {
            model.set_row_data(i, row);
        }
    }
    model
}

impl State {
    fn failed(&self) -> bool {
        !self.read_error.is_empty()
    }

    fn target(&self, pin: &str) -> Result<&Target> {
        self.targets
            .iter()
            .find(|t| t.peer.pin == pin)
            .context(AccessError::Revoked)
    }

    fn render(&self, ui: Vano, seconds: i32, undo: bool) {
        let store = ui.global::<Store>();
        let style = ui.global::<Style>();
        let prefs = &self.settings;
        if let Some(draft) = &self.setup {
            draft.render(&store);
        } else {
            store.set_setup(0);
        }
        style.set_glass(prefs.glass);
        style.set_theme(prefs.theme);
        store.set_mic(prefs.microphone);
        store.set_camera(prefs.camera);
        store.set_sound(prefs.sound);
        store.set_targets(rows(
            store.get_targets(),
            self.targets
                .iter()
                .map(|t| {
                    let address = t
                        .routes
                        .map(|r| {
                            if r.lan.port() == 48372 {
                                r.lan.ip().to_string()
                            } else {
                                r.lan.to_string()
                            }
                        })
                        .unwrap_or_default();
                    Computer {
                        allowed: self.devices.iter().any(|p| p.pin == t.peer.pin),
                        address: address.into(),
                        wake: t.wake,
                        status: t.status.into(),
                        ..computer(&t.peer, prefs)
                    }
                })
                .collect(),
        ));
        store.set_devices(rows(
            store.get_devices(),
            self.devices.iter().map(|p| computer(p, prefs)).collect(),
        ));
        store.set_local_name(self.local.as_str().into());
        store.set_local_kind(self.local_kind.into());
        store.set_other(
            self.targets
                .iter()
                .enumerate()
                .skip(1)
                .find(|(_, t)| t.status == model::READY)
                .map_or(-1, |(i, _)| i as i32),
        );
        store.set_fingerprint(model::grouped(&self.own).into());
        store.set_version(
            if update::VERSION == "sin versión" {
                "Versión de prueba"
            } else {
                update::VERSION
            }
            .into(),
        );
        store.set_release(
            update::VERSION
                .split_once(' ')
                .filter(|(n, _)| n.bytes().all(|b| b.is_ascii_digit()))
                .map_or("", |(n, _)| n.trim_start_matches('0'))
                .into(),
        );
        store.set_preferred(prefs.preferred.as_str().into());
        store.set_preference(match self.target(&prefs.preferred) {
            Ok(t) => format!("Conectar a {}", t.peer.name).into(),
            _ => "Mostrar la lista".into(),
        });
        store.set_source(self.origin.as_str().into());
        store.set_origin(match self.target(&self.origin) {
            Ok(t) => t.peer.name.as_str().into(),
            _ => "Ninguno".into(),
        });
        store.set_distribution(match self.distribution {
            Some(true) if self.access.listening => "Envío habilitado".into(),
            Some(false) if update::VERSION == "sin versión" => {
                "Esta versión de prueba no envía actualizaciones.".into()
            }
            Some(false) => "Vuelve a abrir Vano desde el menú para enviar versiones.".into(),
            Some(true) => "Envío en pausa. Activa el acceso en Este equipo.".into(),
            None => Default::default(),
        });
        store.set_updates(self.updates.as_str().into());
        store.set_automatic(self.access.automatic);
        store.set_loaded(self.loaded);
        store.set_failed(self.failed());
        store.set_read_error(self.read_error.as_str().into());
        store.set_enabled(self.access.enabled);
        store.set_login(self.login.state);
        store.set_login_installed(self.login.owned);
        store.set_login_manual(self.login.manual);
        store.set_login_mismatch(self.login.different_state);
        store.set_login_detail(self.login.detail.as_str().into());
        store.set_login_progress(self.login_progress.into());
        store.set_login_error(self.login_error.into());
        store.set_listening(self.access.listening);
        store.set_access(
            self.access
                .description(self.target(&self.outgoing.1).map_or("", |t| &t.peer.name))
                .into(),
        );
        store.set_known(!self.access.active.is_empty());
        store.set_retry_service(self.access.retryable());
        store.set_occupied(self.access.occupied());
        store.set_cutting(self.cutting);
        store.set_retry_cut(
            self.level == 2 && self.last_cut != 0 && self.last_cut == self.access.session.0,
        );
        store.set_waiting(matches!(
            self.access.session.5.as_str(),
            "reserva" | "reapertura"
        ));
        let session = &self.access.session;
        store.set_incoming(session.1.as_str().into());
        store.set_session(session.0.to_string().into());
        store.set_guest(session.2.as_str().into());
        store.set_guest_kind(
            prefs
                .hardware
                .get(&session.1)
                .map_or("book", String::as_str)
                .into(),
        );
        store.set_phone(session.3 == "movil");
        store.set_phase(self.access.phase().into());
        store.set_outgoing(self.outgoing.1.as_str().into());
        store.set_outgoing_id(self.outgoing.0.to_string().into());
        store.set_progress(
            match self.outgoing.2 {
                viewer::CONNECTED => "Conectado",
                viewer::RETRY => "Reconectando…",
                viewer::HANDOFF => "Abriendo tu escritorio…",
                1 => "Encendiendo…",
                _ => "Conectando…",
            }
            .into(),
        );
        store.set_seconds(seconds);
        store.set_undo(undo);
        store.set_notice(self.notice.as_str().into());
        store.set_needs_repair(self.repair);
        store.set_repairs(self.repairs);
        store.set_access_error(self.access_error.as_str().into());
        store.set_level(self.level);
        store.set_detail(self.detail.as_str().into());
        store.set_dialog_error(self.dialog_error.as_str().into());
        store.set_pending(self.removal.message().into());
        store.set_reload_pending(self.removal.reload.is_some());
        store.set_retry(self.retry_pin.as_str().into());
        store.set_can_wake(self.target(&self.retry_pin).is_ok_and(|t| t.wake));
        store.set_busy(self.busy);
        store.set_reply(self.reply);
    }

    fn clear(&mut self) {
        self.repair = false;
        self.access_error.clear();
        self.notice.clear();
        self.detail.clear();
        self.retry_pin.clear();
        self.last_cut = 0;
        self.level = 0;
    }

    // Cerrar durante el guardado no acusa recibo de su resultado.
    fn dismiss(&mut self, reply: &str, notice: &str) {
        if !self.dialog_error.is_empty() && reply != self.reply.to_string() {
            self.clear();
            self.notice = std::mem::take(&mut self.dialog_error);
            self.level = 2;
        } else {
            self.dialog_error.clear();
            if self.level != 2 || self.notice == notice {
                self.clear();
            }
        }
    }

    fn update_access(&mut self, access: Access) {
        // El mismo equipo puede volver a entrar tras un corte.
        let id = access.session.0;
        if self.last_cut != 0 && (id != 0 || self.level == 2) && id != self.last_cut {
            self.clear();
        }
        self.access = access;
    }

    fn connection_error(&mut self, pin: &str, reason: &str) {
        self.clear();
        let Ok(target) = self.target(pin) else {
            self.notice = "Ese equipo ya no está vinculado.".into();
            return;
        };
        let name = &target.peer.name;
        let repair;
        let (title, detail, level) = match reason {
            "local-busy" => (
                format!("Este equipo está ocupado. No se pudo entrar a {name}"),
                "Espera a que termine la otra operación de Vano.",
                1,
            ),
            "missing-wake" => (
                format!("Faltan datos para encender {name}"),
                "Conéctate una vez con el equipo encendido en tu red.",
                1,
            ),
            "busy" => (
                format!("{name} está en uso"),
                "Podrás entrar cuando termine la otra sesión.",
                1,
            ),
            "home" => (
                format!("{name} solo está disponible en casa"),
                "Conéctate a la red de casa.",
                1,
            ),
            "vpn" => (
                format!("La VPN impide llegar a {name}"),
                "Desactívala o permite la red local.",
                2,
            ),
            "offline" => (
                format!("{name} no responde"),
                "Revisa la red y comprueba que permita el acceso.",
                2,
            ),
            "address" => (
                format!("Falta la dirección de {name}"),
                "Cámbiala en el menú del equipo.",
                2,
            ),
            _ => {
                repair = crate::service::repair_hint(name);
                (format!("No se pudo abrir {name}"), repair.as_str(), 2)
            }
        };
        if !matches!(reason, "address" | "home" | "revoked" | "missing-wake") {
            self.retry_pin = pin.into();
        }
        self.notice = title;
        self.detail = detail.into();
        self.level = level;
    }

    fn save(&mut self, change: impl FnOnce(&mut Preferences)) -> Result<()> {
        self.write(&crate::state_dir()?, change)
    }

    fn write(
        &mut self,
        dir: &std::path::Path,
        change: impl FnOnce(&mut Preferences),
    ) -> Result<()> {
        ensure!(
            self.loaded && !self.failed(),
            "Vuelve a cargar los ajustes."
        );
        let mut next = Preferences::load(dir)?;
        next.hardware.clone_from(&self.settings.hardware);
        change(&mut next);
        next.save(dir)
            .context("No se pudieron guardar los ajustes")?;
        self.settings = next;
        Ok(())
    }

    fn reload(&mut self, tx: &Sender, probes: &mut tokio::task::JoinSet<()>) -> Result<()> {
        *probes = Default::default();
        self.generation += 1;
        let mut app = crate::shared()?;
        let mut targets = model::targets(&mut app)?;
        self.settings = Preferences::load(&crate::state_dir()?)?;
        self.devices = app.devices()?;
        self.own = app.identity.fingerprint();
        let migrated = self.settings.identify(&targets, &self.devices);
        let origin = app.update_source()?.unwrap_or_default();
        if origin != self.origin {
            self.updates.clear();
        }
        self.origin = origin;
        self.distribution = update::Paths::installed()
            .ok()
            .and_then(|p| p.distribution());
        (self.local, self.local_kind) = self.settings.local(
            self.distribution.is_some(),
            std::path::Path::new("/sys/class/dmi/id"),
        );
        if !self.loaded {
            self.setup = setup::Draft::load(&self.local)?;
        }
        if self.loaded {
            targets.sort_by_key(|t| {
                self.targets
                    .iter()
                    .position(|old| old.peer.pin == t.peer.pin)
                    .unwrap_or(usize::MAX)
            });
        } else {
            self.settings.order(&mut targets);
        }
        for t in &mut targets {
            if t.routes.is_none() {
                continue;
            }
            if let Ok(old) = self.target(&t.peer.pin)
                && old.routes == t.routes
                && old.peer == t.peer
            {
                t.status = old.status;
            }
            model::select(&mut app, &t.peer)?;
            let probe = transport::Probe::new(&app)?;
            let outside = t.outside();
            let (generation, pin, tx) = (self.generation, t.peer.pin.clone(), tx.clone());
            probes.spawn(async move {
                let status = model::availability(probe, outside).await;
                let _ = tx.send(Event::Probe(generation, pin, status));
            });
        }
        self.targets = targets;
        self.loaded = true;
        self.read_error.clear();
        if migrated {
            self.save(|_| {})?;
        }
        Ok(())
    }

    fn probed(&mut self, generation: u64, pin: &str, status: &'static str) {
        if generation == self.generation
            && let Some(t) = self.targets.iter_mut().find(|t| t.peer.pin == pin)
        {
            t.status = status;
        }
    }
}

#[derive(Default, Clone)]
struct Removal {
    reload: Option<Role>,
    cleanup: Vec<String>,
    menu: bool,
}

impl Removal {
    fn record(&mut self, peer: Peer) {
        self.reload = Some(peer.role);
        if peer.role == Role::Viewer {
            self.menu = true;
            self.cleanup.push(peer.pin);
        }
    }

    fn message(&self) -> &'static str {
        if self.reload.is_some() {
            "Se retiró el permiso, pero falta confirmarlo con el servicio."
        } else if !self.cleanup.is_empty() {
            "Falta guardar los ajustes de conexión."
        } else if self.menu {
            "Falta quitar el acceso del menú de aplicaciones."
        } else {
            ""
        }
    }
}

struct Controller {
    ui: slint::Weak<Vano>,
    tx: Sender,
    refresh: mpsc::Sender<()>,
    login: mpsc::Sender<&'static str>,
    bus: Connection,
    owner: Arc<Mutex<viewer::Owner>>,
    probes: tokio::task::JoinSet<()>,
    state: State,
    countdown: Countdown,
    link: link::Link,
}

impl Controller {
    fn publish(&self) {
        let state = self.state.clone();
        let view = self.link.view.clone();
        let seconds = self.countdown.seconds;
        let undo = !self.countdown.undo.is_empty();
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            view.render(&ui, &state);
            state.render(ui, seconds, undo);
        });
    }

    fn refresh(&mut self) {
        if let Err(error) = self.state.reload(&self.tx, &mut self.probes) {
            self.countdown.stop();
            self.state.clear();
            self.state.read_error = format!("{error:#}");
        }
    }

    fn launch(&mut self, pin: &str, wake: bool, auto: bool) -> Result<()> {
        let s = &mut self.state;
        ensure!(
            s.outgoing.1.is_empty() && !s.access.occupied(),
            AccessError::LocalBusy
        );
        let t = s.target(pin)?;
        if let Some(reason) = t.rejection(auto) {
            s.connection_error(pin, reason);
            return Ok(());
        }
        let id = getrandom::u64()?.max(1);
        if !viewer::launch(
            &mut crate::shared()?,
            &t.peer,
            wake,
            self.tx.clone(),
            id,
            &self.owner,
        )? {
            return Ok(());
        }
        s.notice = format!("Quien esté frente a {} verá lo que hagas.", t.peer.name);
        s.outgoing = (id, pin.into(), u8::from(wake));
        Ok(())
    }

    async fn finish_removal(&mut self, op: Op) -> Result<()> {
        let s = &mut self.state;
        // Quitar solo espera la recarga de permisos. Los ajustes y el menú
        // pendientes de Olvidar se pueden reintentar por separado.
        let revoke =
            op == Op::Revoke || matches!(s.removal.reload, Some(Role::Host | Role::MobileHost));
        if !revoke {
            let cleanup = std::mem::take(&mut s.removal.cleanup);
            if !cleanup.is_empty()
                && s.save(|p| cleanup.iter().for_each(|pin| p.forget(pin)))
                    .is_err()
            {
                s.removal.cleanup = cleanup;
            }
        }
        if let Some(role) = s.removal.reload
            && let Ok(app) = crate::shared()
            && control::reload(&app, Some(role)).await.is_ok()
        {
            s.removal.reload = None;
        }
        if !revoke && s.removal.menu && update::menu::refresh_installed().await.is_ok() {
            s.removal.menu = false;
        }
        let pending = s.removal.message();
        let done = pending.is_empty() || (revoke && s.removal.reload.is_none());
        self.refresh();
        ensure!(done, "{pending}");
        Ok(())
    }

    async fn act(&mut self, op: Op, pin: &str, value: &str) -> Result<()> {
        let s = &mut self.state;
        if op == Op::Refresh {
            self.refresh();
            return Ok(());
        }
        if op == Op::Dismiss {
            self.countdown.stop();
            self.countdown.undo.clear();
            s.dismiss(pin, value);
            return Ok(());
        }
        // Una lectura fallida del disco nunca debe impedir cerrar una sesión.
        ensure!(
            matches!(op, Op::Cut | Op::Cancel | Op::Resume | Op::RetryRemoval)
                || s.loaded && !s.failed(),
            "Vuelve a cargar los equipos."
        );
        if matches!(op, Op::Tick | Op::Now) {
            if self.countdown.tick(op == Op::Now) {
                let preferred = s.settings.preferred.clone();
                return self.launch(&preferred, false, true);
            }
            return Ok(());
        }
        self.countdown.stop();
        s.clear();
        s.dialog_error.clear();
        if !matches!(op, Op::Undo) {
            self.countdown.undo.clear();
        }
        match op {
            Op::Draft | Op::Next | Op::Previous | Op::Skip | Op::Repair => {
                return self.setup(op, pin, value).await;
            }
            Op::Blocked => {
                if !s.outgoing.1.is_empty() {
                    let name = s
                        .target(&s.outgoing.1)
                        .map_or("el otro equipo", |t| t.peer.name.as_str());
                    let task = if value == "link" {
                        "vincular un equipo"
                    } else {
                        "entrar a otro equipo"
                    };
                    s.notice = format!("Desconéctate de {name} para {task}.");
                    s.level = 1;
                }
            }
            Op::Connect | Op::Wake => return self.launch(pin, op == Op::Wake, false),
            Op::Cancel | Op::Resume => {
                let id = pin.parse()?;
                ensure!(id != 0 && id == s.outgoing.0, "La sesión ya terminó.");
                if op == Op::Resume {
                    let (bus, tx) = (self.bus.clone(), self.tx.clone());
                    self.ui.upgrade_in_event_loop(move |ui| {
                        let window = ui.window().window_handle();
                        let _ = slint::spawn_local(async move {
                            let token = activation::activate(&window, None)
                                .await
                                .unwrap_or_default();
                            viewer::request(bus, id, Some(token), tx);
                        });
                    })?;
                } else if !self.owner.lock().unwrap().cancel()? {
                    viewer::request(self.bus.clone(), id, None, self.tx.clone());
                }
            }
            Op::Cut => {
                let id = pin.parse()?;
                ensure!(id != 0 && id == s.access.session.0, "La sesión ya terminó.");
                s.last_cut = id;
                access::cut(&self.bus, id, &s.access.session.2).await?;
                s.notice = format!("Se cortó la sesión de {}", s.access.session.2);
            }
            Op::RetryRemoval => return self.finish_removal(op).await,
            Op::Revoke | Op::Forget => {
                ensure!(
                    s.removal.reload.is_none(),
                    "Termina primero el cambio pendiente."
                );
                let peer = if op == Op::Forget {
                    s.target(pin)?.peer.clone()
                } else {
                    let role = if value.starts_with("mobile") {
                        Role::MobileHost
                    } else {
                        Role::Host
                    };
                    s.devices
                        .iter()
                        .find(|d| d.pin == pin && d.role == role)
                        .context(AccessError::Revoked)?
                        .clone()
                };
                ensure!(
                    op != Op::Forget || s.outgoing.1 != pin,
                    "Primero desconéctate de {}.",
                    peer.name
                );
                let app = crate::shared()?;
                let result = app.revoke_checked(&peer, value.ends_with("keep"));
                if result.is_err() && app.peers(peer.role)?.contains(&peer) {
                    self.refresh();
                    return result;
                }
                s.removal.record(peer);
                return self.finish_removal(op).await;
            }
            Op::Address => {
                model::edit_address(&mut crate::shared()?, &s.target(pin)?.peer, value)?;
                self.refresh();
            }
            Op::Rename => {
                ensure!(value.len() <= 48, "Ese nombre es demasiado largo.");
                ensure!(
                    model::valid_name(value),
                    "Usa letras, números, espacios, puntos o guiones."
                );
                s.save(|p| p.name = value.into())?;
                s.local = value.into();
            }
            Op::Login => {
                if s.login.manual || !s.login_progress.is_empty() {
                    return Ok(());
                }
                let (action, progress) = match (s.login.state, value) {
                    (_, "desinstalar") if s.login.owned => ("desinstalar", "Desactivando…"),
                    _ if s.login.different_state => return Ok(()),
                    (Login::Stale, "sincronizar") => ("sincronizar", "Actualizando…"),
                    _ if s.devices.is_empty() => return Ok(()),
                    (Login::Off, "instalar") if s.access.enabled => ("instalar", "Activando…"),
                    (Login::Stopped | Login::Temporary | Login::OnBoot, "reparar") => {
                        ("reparar", "Reparando…")
                    }
                    _ => return Ok(()),
                };
                self.login
                    .try_send(action)
                    .context("No se pudo cambiar el acceso tras reiniciar.")?;
                s.login_error = "";
                s.login_progress = progress;
            }
            Op::Access | Op::Automatic => {
                let unit = if op == Op::Access {
                    access::SERVICE
                } else {
                    access::TIMER
                };
                if op == Op::Access {
                    ensure!(
                        !s.access.active.is_empty(),
                        "No se pudo comprobar el servicio."
                    );
                    if value == "on" {
                        let result = s.enable_access(true).await;
                        let _ = self.refresh.try_send(());
                        return result;
                    }
                }
                let result = access::toggle(unit, value == "on").await;
                let _ = self.refresh.try_send(());
                result.with_context(|| {
                    if op == Op::Automatic {
                        format!(
                            "No se pudieron cambiar las actualizaciones automáticas de {}.",
                            s.local
                        )
                    } else {
                        format!("No se pudo cambiar el acceso a {}.", s.local)
                    }
                })?;
            }
            Op::Source => {
                if !pin.is_empty() {
                    s.target(pin)?;
                }
                let result =
                    control::set_source(&crate::shared()?, (!pin.is_empty()).then_some(pin)).await;
                self.refresh();
                result?;
                self.state.updates.clear();
            }
            Op::Search => {
                ensure!(!s.origin.is_empty(), "Elige un origen de actualizaciones.");
                ensure!(
                    s.distribution.is_none() && update::VERSION != "sin versión",
                    "Esta versión no se actualiza automáticamente."
                );
                let tx = self.tx.clone();
                let origin = s.origin.clone();
                s.updates = "Buscando…".into();
                tokio::spawn(async move {
                    let result = update::check_now(&origin)
                        .await
                        .unwrap_or_else(|_| "No se pudo comprobar la versión".into());
                    let _ = tx.send(Event::Updates(origin, result));
                });
            }
            Op::Preferred | Op::Disable | Op::Undo => {
                let preferred = if op == Op::Undo {
                    self.countdown.undo.clone()
                } else {
                    pin.into()
                };
                if !preferred.is_empty() {
                    s.target(&preferred)?;
                }
                let old = s.settings.preferred.clone();
                s.save(|p| p.preferred = preferred)?;
                if op == Op::Disable {
                    self.countdown.undo = old;
                    s.notice = "Vano ya no se conectará solo".into();
                } else {
                    self.countdown.undo.clear();
                }
                s.settings.order(&mut s.targets);
            }
            Op::Theme => {
                let theme = value.parse::<i32>()?;
                ensure!((0..=2).contains(&theme), "Tema inválido");
                s.save(|p| p.theme = theme)?;
            }
            Op::Glass => s.save(|p| p.glass = !p.glass)?,
            Op::Mic => s.save(|p| p.microphone = !p.microphone)?,
            Op::Camera => s.save(|p| p.camera = !p.camera)?,
            Op::Sound => s.save(|p| p.sound = !p.sound)?,
            Op::Stop => (),
            _ => bail!("Acción desconocida"),
        }
        Ok(())
    }

    async fn handle(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Close => (),
            Event::Choice(op, value, serial) => self.choice(op, value, serial).await,
            Event::Activate(token) => {
                let _ = self.ui.upgrade_in_event_loop(move |ui| {
                    ui.window().set_minimized(false);
                    let handle = ui.window().window_handle();
                    let _ = slint::spawn_local(async move {
                        if let Err(e) = activation::activate(&handle, Some(token)).await {
                            eprintln!("Activar Vano: {e}");
                        }
                    });
                });
            }
            Event::Act(op, pin, value, request) => {
                self.state.cutting = op == Op::Cut;
                self.state.busy = matches!(
                    op,
                    Op::Cut
                        | Op::Revoke
                        | Op::Forget
                        | Op::RetryRemoval
                        | Op::Access
                        | Op::Next
                        | Op::Skip
                        | Op::Repair
                        | Op::Automatic
                        | Op::Source
                );
                if self.state.busy {
                    self.publish();
                }
                let result = self.act(op, &pin, &value).await;
                if op == Op::Repair {
                    self.state.repairs = self.state.repairs.wrapping_add(1);
                }
                self.state.busy = false;
                self.state.cutting = false;
                if request != 0 {
                    self.state.reply = request;
                }
                if let Err(e) = result {
                    eprintln!("Acción de Vano {op:?}: {e:#}");
                    if matches!(op, Op::Connect | Op::Wake)
                        && matches!(
                            AccessError::of(&e),
                            Some(AccessError::LocalBusy | AccessError::MissingWake)
                        )
                    {
                        self.state.connection_error(&pin, viewer::failure(&e));
                        return Ok(());
                    }
                    let message = match op {
                        Op::Mic
                        | Op::Camera
                        | Op::Sound
                        | Op::Theme
                        | Op::Glass
                        | Op::Preferred => format!(
                            "No se pudieron guardar los ajustes de {}.",
                            self.state.local
                        ),
                        Op::Source => format!(
                            "No se pudo confirmar el origen de las actualizaciones de {}.",
                            self.state.local
                        ),
                        _ => e.to_string(),
                    };
                    if request != 0 {
                        self.state.dialog_error = message;
                    } else if op != Op::RetryRemoval {
                        self.state.level = 2;
                        self.state.notice = message;
                    }
                }
            }
            Event::Probe(round, pin, status) => self.state.probed(round, &pin, status),
            Event::Exited(error) => {
                self.owner.lock().unwrap().child = None;
                let (_, pin, _) = std::mem::take(&mut self.state.outgoing);
                self.state.clear();
                self.refresh();
                if !error.is_empty() && !self.state.failed() {
                    self.state.connection_error(&pin, &error);
                }
            }
            Event::Updates(origin, message) => {
                if self.state.origin == origin {
                    self.state.updates = message;
                }
            }
            Event::Unresponsive(id) => {
                if self.state.outgoing.0 == id {
                    let s = &mut self.state;
                    s.notice = match s.target(&s.outgoing.1) {
                        Ok(t) => format!(
                            "El visor de {} no responde. Vuelve a intentarlo.",
                            t.peer.name
                        ),
                        Err(_) => "El visor no responde. Vuelve a intentarlo.".into(),
                    };
                    self.state.level = 2;
                }
            }
            Event::Login(status, result) => {
                if let Some(error) = result {
                    self.state.login_progress = "";
                    self.state.login_error = error;
                } else if self.state.login != status {
                    self.state.login_error = "";
                }
                self.state.login = status;
            }
            Event::Access((access, viewer)) => {
                let s = &mut self.state;
                s.update_access(access);
                if self.owner.lock().unwrap().child.is_none() || viewer.0 == s.outgoing.0 {
                    let connected =
                        viewer.2 == viewer::CONNECTED && s.outgoing.2 != viewer::CONNECTED;
                    s.outgoing = viewer;
                    if connected && s.loaded && !s.failed() {
                        s.clear();
                        let pin = s.outgoing.1.clone();
                        s.save(|p| p.last = pin)?;
                    }
                }
                let free = s.outgoing.1.is_empty() && !s.access.occupied();
                if !free {
                    self.countdown.stop();
                }
                self.countdown.start(
                    free && s.setup.is_none()
                        && !s.failed()
                        && s.target(&s.settings.preferred).is_ok(),
                );
            }
        }
        Ok(())
    }

    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Event>) {
        let mut reload = interval(Duration::from_secs(15));
        reload.tick().await;
        self.refresh();
        self.publish();
        loop {
            tokio::select! {
                _ = reload.tick() => self.refresh(),
                phase = self.link.next() => self.paired(phase),
                Some(event) = rx.recv() => {
                    if matches!(event, Event::Close) {
                        self.link.stop().await;
                        break;
                    }
                    if let Err(e) = self.handle(event).await { self.state.notice = e.to_string(); }
                }
            }
            self.publish();
        }
    }
}

pub async fn run() -> Result<()> {
    let (tx, rx) = mpsc::unbounded_channel();
    let bus = Connection::session().await?;
    let ending = Arc::new(AtomicBool::new(false));
    bus.object_server()
        .at(PATH, activation::Instance(tx.clone(), ending.clone()))
        .await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        match bus
            .request_name_with_flags(NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into())
            .await
        {
            Err(zbus::Error::NameTaken) => {
                let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
                let result = Proxy::new(&bus, NAME, PATH, NAME)
                    .await?
                    .call::<_, _, ()>("Abrir", &token)
                    .await;
                if result.is_ok() || tokio::time::Instant::now() >= deadline {
                    return Ok(result?);
                }
                // Si la ventana anterior se cierra, esperar a que termine sus escrituras.
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            result => {
                result?;
                break;
            }
        }
    }
    if let Err(error) = setup::recover().await {
        crate::service::notice(
            "No se pudo recuperar la configuración inicial. Vuelve a abrir Vano para reintentar.",
            -1,
        )
        .await;
        return Err(error);
    }
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .select()?;
    slint::set_xdg_app_id("vano")?;
    let ui = Vano::new()?;
    let sender = tx.clone();
    ui.global::<Pair>().on_act(move |op, value, serial| {
        let _ = sender.send(Event::Choice(op, value.to_string(), serial));
    });
    let quitting = ending.clone();
    ui.on_quit(move || {
        quitting.store(true, Ordering::Release);
        let _ = slint::quit_event_loop();
    });
    let sender = tx.clone();
    ui.global::<Store>().on_act(move |op, pin, value| {
        let _ = sender.send(Event::Act(op, pin.to_string(), value.to_string(), 0));
    });
    let sender = tx.clone();
    ui.global::<Store>().on_submit(move |op, pin, value, id| {
        let _ = sender.send(Event::Act(op, pin.to_string(), value.to_string(), id));
    });
    let (refresh, changes) = mpsc::channel(1);
    let monitor = tokio::spawn(access::monitor(bus.clone(), tx.clone(), changes));
    let (login, requests) = mpsc::channel(1);
    let login_monitor = tokio::spawn(access::monitor_login(tx.clone(), requests));
    let owner = Arc::new(Mutex::new(viewer::Owner::default()));
    let closing = owner.clone();
    let weak = ui.as_weak();
    let exiting = ending.clone();
    ui.window().on_close_requested(move || {
        if weak.upgrade().is_some_and(|ui| ui.invoke_confirm_close()) {
            return slint::CloseRequestResponse::KeepWindowShown;
        }
        exiting.store(true, Ordering::Release);
        closing.lock().unwrap().close();
        slint::CloseRequestResponse::HideWindow
    });
    let controller = Controller {
        ui: ui.as_weak(),
        bus: bus.clone(),
        tx: tx.clone(),
        refresh,
        login,
        owner: owner.clone(),
        probes: Default::default(),
        state: State::default(),
        countdown: Countdown::default(),
        link: link::Link::default(),
    };
    let worker = tokio::spawn(controller.run(rx));
    let result = ui.run();
    ending.store(true, Ordering::Release);
    owner.lock().unwrap().close();
    // No interrumpir Recargar entre la revocación en disco y la respuesta del servicio.
    let _ = tx.send(Event::Close);
    monitor.abort();
    login_monitor.abort();
    worker.await?;
    bus.release_name(NAME).await?;
    Ok(result?)
}
