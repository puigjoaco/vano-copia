use super::{Event, Sender, viewer};
use crate::{
    control::{NAME, PATH, Session},
    update,
};
use anyhow::{Context, Result, ensure};
use futures_util::StreamExt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::{interval, timeout};
use zbus::{Connection, Proxy, proxy::CacheProperties};

pub const SERVICE: &str = "vano.service";
pub const TIMER: &str = "vano-actualizar.timer";

#[derive(Default, Clone, PartialEq)]
pub struct Access {
    pub checked: bool,
    pub enabled: bool,
    pub active: String,
    pub listening: bool,
    pub session: Session,
    pub automatic: bool,
    pub since: String,
}

impl Access {
    pub fn occupied(&self) -> bool {
        self.session.0 != 0 && self.session.5 != "reapertura"
    }

    pub fn observe(&mut self, next: Option<Session>) {
        // Solo podemos fechar una entrada si acabamos de ver el escritorio libre.
        if let Some(session) = next {
            if self.session.0 != session.0 {
                self.since = if self.listening && self.session.0 == 0 && session.5 == "activa" {
                    local_time()
                } else {
                    String::new()
                };
            }
            self.session = session;
            self.listening = true;
        } else {
            self.session = Session::default();
            self.since.clear();
            self.listening = false;
        }
    }

    pub fn retryable(&self) -> bool {
        self.enabled && self.off()
    }

    pub fn off(&self) -> bool {
        self.checked && !self.listening && matches!(self.active.as_str(), "failed" | "inactive")
    }

    pub fn description(&self, outgoing: &str) -> String {
        match self.active.as_str() {
            _ if !outgoing.is_empty() && self.listening => {
                return format!("En pausa mientras usas {outgoing}");
            }
            "" if !self.checked => "Comprobando…",
            "" => "No se pudo comprobar el servicio",
            _ if self.listening && !self.enabled => "Activo solo hasta que reinicies",
            _ if self.listening => "",
            _ if self.retryable() => "No se pudo activar",
            "activating" => "Activando…",
            "deactivating" => "Desactivando…",
            "active" => "El servicio no responde",
            "inactive" => "Acceso apagado",
            _ => "No se pudo activar",
        }
        .into()
    }

    pub fn phase(&self) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let seconds = self.session.6.saturating_sub(now);
        match self.session.5.as_str() {
            "reserva" => format!(
                "Le guardamos el escritorio {}:{:02}",
                seconds / 60,
                seconds % 60
            ),
            "reapertura" => format!("Tiempo restante · {}:{:02}", seconds / 60, seconds % 60),
            _ if self.since.is_empty() => "Conectado".into(),
            _ => format!("Conectado desde las {}", self.since),
        }
    }
}

fn local_time() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as libc::time_t;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r inicializa nuestra propia copia si devuelve un puntero.
    unsafe {
        if libc::localtime_r(&now, tm.as_mut_ptr()).is_null() {
            return String::new();
        }
        let tm = tm.assume_init();
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
}

async fn incoming(api: &Proxy<'_>) -> Result<Session> {
    ensure!(
        api.get_property::<u32>("Version").await? == 1,
        "Servicio incompatible"
    );
    Ok(api.get_property("Sesion").await?)
}

pub async fn cut(bus: &Connection, id: u64, guest: &str) -> Result<()> {
    let result = timeout(Duration::from_secs(10), async {
        Proxy::new(bus, NAME, PATH, NAME)
            .await?
            .call::<_, _, ()>("Cortar", &id)
            .await
    })
    .await;
    if !matches!(result, Ok(Ok(()))) {
        eprintln!("Cortar: {result:?}");
        anyhow::bail!("No se pudo confirmar el corte de {guest}.");
    }
    Ok(())
}

async fn read_units(access: &mut Access) {
    let show = ["show", "-p", "UnitFileState", "-p", "ActiveState"];
    let (service, timer) = tokio::join!(update::unit(SERVICE, &show), update::unit(TIMER, &show));
    access.checked = true;
    let service = service.unwrap_or_default();
    let enabled = |s: &str| s.lines().any(|v| v == "UnitFileState=enabled");
    access.enabled = enabled(&service);
    access.active = service
        .lines()
        .find_map(|v| v.strip_prefix("ActiveState="))
        .unwrap_or_default()
        .into();
    access.automatic =
        timer.is_ok_and(|s| enabled(&s) && s.lines().any(|v| v == "ActiveState=active"));
}

pub async fn toggle(unit: &str, on: bool) -> Result<()> {
    update::unit(unit, &[if on { "enable" } else { "disable" }, "--now"]).await?;
    Ok(())
}

// La petición de contraseña no debe impedir Cortar, procesar los cambios de
// sesión ni seguir usando la ventana. Serializar las lecturas con los cambios.
pub async fn monitor_login(tx: Sender, mut requests: tokio::sync::mpsc::Receiver<&'static str>) {
    let mut monitor = crate::login::Monitor::default();
    let mut poll = interval(Duration::from_secs(12));
    let mut last = crate::login::Status::default();
    loop {
        let action = tokio::select! {
            _ = poll.tick() => None,
            action = requests.recv() => match action { Some(a) => Some(a), None => break },
        };
        let result = match action {
            Some(a) => Some(
                crate::login::request(a)
                    .await
                    .unwrap_or("No se pudo solicitar autorización."),
            ),
            None => None,
        };
        let Ok((next, status)) = tokio::task::spawn_blocking(move || {
            let status = monitor.status();
            (monitor, status)
        })
        .await
        else {
            break;
        };
        monitor = next;
        if (status != last || result.is_some())
            && tx.send(Event::Login(status.clone(), result)).is_err()
        {
            break;
        }
        last = status;
    }
}

// Type=notify confirma la escucha antes de habilitarla para próximas sesiones.
// Una unidad con Restart=on-failure exige stop incluso si start devolvió error.
pub async fn start(persist: bool) -> Result<()> {
    let result = async {
        update::unit(SERVICE, &["start"]).await?;
        if persist {
            update::unit(SERVICE, &["enable"]).await?;
        }
        update::unit(SERVICE, &["is-active"]).await?;
        Ok(())
    }
    .await;
    if result.is_err() {
        toggle(SERVICE, false)
            .await
            .context("No se pudo confirmar que el acceso esté apagado.")?;
    }
    result
}

// No mostrar la salida de systemctl ni el registro de una sesión.
pub async fn failure() -> &'static str {
    if ["/proc/net/udp", "/proc/net/udp6"].iter().any(|path| {
        std::fs::read_to_string(path).is_ok_and(|s| {
            s.lines().any(|line| {
                line.split_ascii_whitespace()
                    .nth(1)
                    .and_then(|v| v.rsplit_once(':'))
                    .is_some_and(|(_, port)| u16::from_str_radix(port, 16) == Ok(48372))
            })
        })
    }) {
        return "Otro proceso usa el puerto UDP 48372. Ciérralo y vuelve a intentarlo.";
    }
    match update::unit(SERVICE, &["show", "-p", "Result", "--value"])
        .await
        .as_deref()
    {
        Ok("timeout") => "El servicio tardó demasiado en iniciar.",
        Ok("start-limit-hit") => "Hubo varios intentos seguidos. Espera unos segundos.",
        Ok("exit-code") => "El servicio se cerró durante el inicio.",
        _ => "Linux no pudo confirmar el inicio del servicio de Vano.",
    }
}

pub async fn monitor(
    bus: Connection,
    tx: Sender,
    mut refresh: tokio::sync::mpsc::Receiver<()>,
) -> Result<()> {
    let props = Proxy::new(&bus, NAME, PATH, "org.freedesktop.DBus.Properties").await?;
    let mut signals = props.receive_signal("PropertiesChanged").await?;
    let api = zbus::proxy::Builder::<Proxy>::new(&bus)
        .destination(NAME)?
        .path(PATH)?
        .interface(NAME)?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let visor = viewer::proxy(&bus).await?;
    let mut poll = interval(Duration::from_secs(1));
    let mut units = interval(Duration::from_secs(12));
    let mut access = Access::default();
    let mut previous: Option<(Access, viewer::State)> = None;
    units.tick().await;
    read_units(&mut access).await;
    loop {
        tokio::select! {
            next = signals.next() => if next.is_none() { break; },
            _ = poll.tick() => (),
            _ = units.tick() => read_units(&mut access).await,
            next = refresh.recv() => if next.is_some() { read_units(&mut access).await } else { break; },
        }
        let (session, viewer) = tokio::join!(
            timeout(Duration::from_secs(2), incoming(&api)),
            timeout(
                Duration::from_secs(2),
                visor.call::<_, _, viewer::State>("Estado", &())
            )
        );
        match session {
            // El vencimiento no demuestra que el escritorio se haya liberado.
            // Conservar el id para poder reintentar Cortar sin apuntar a otro.
            Err(_) => {
                access.listening = false;
                access.since.clear();
            }
            Ok(reply) => access.observe(reply.ok()),
        }
        let viewer = match viewer {
            Err(_) => previous.as_ref().map(|p| p.1.clone()).unwrap_or_default(),
            Ok(reply) => reply.unwrap_or_default(),
        };
        let snapshot = (access.clone(), viewer);
        if previous.as_ref() != Some(&snapshot) || access.session.6 > 0 {
            if tx.send(Event::Access(snapshot.clone())).is_err() {
                break;
            }
            previous = Some(snapshot);
        }
    }
    Ok(())
}
