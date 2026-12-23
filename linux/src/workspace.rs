//! El estado vive en KWin. Al perder la salida o el cliente D-Bus, el propio
//! compositor restaura las ventanas y devuelve el panel, incluso tras SIGKILL.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::{sync::watch, time::timeout};
use zbus::{Connection, Proxy, fdo, message::Header, names::OwnedUniqueName};

type Area = (i32, i32, u32, u32);

struct Report {
    name: String,
    area: Option<Area>,
    focused: bool,
    at: Instant,
}

fn geometry(value: &str) -> Option<Area> {
    let mut fields = value.split_whitespace();
    let x = fields.next()?.parse::<i32>().ok()?;
    let y = fields.next()?.parse::<i32>().ok()?;
    let w = fields.next()?.parse::<u32>().ok()?;
    let h = fields.next()?.parse::<u32>().ok()?;
    x.checked_add_unsigned(w)?;
    y.checked_add_unsigned(h)?;
    (w > 0 && h > 0 && fields.next().is_none()).then_some((x, y, w, h))
}

struct Bridge {
    owner: OwnedUniqueName,
    target: watch::Receiver<String>,
    report: watch::Sender<Option<Report>>,
}

#[zbus::interface(name = "app.vano.Workspace")]
impl Bridge {
    // La geometría de la salida determina dónde se inyecta la entrada.
    // Ningún otro cliente del bus puede elegirla ni autorizar el teclado.
    fn update(
        &self,
        name: &str,
        area: &str,
        focused: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<String> {
        if header.sender().map(|s| s.as_str()) != Some(self.owner.as_str()) {
            return Err(fdo::Error::AccessDenied("Se requiere KWin".into()));
        }
        self.report.send_replace(Some(Report {
            name: name.into(),
            area: geometry(area),
            focused,
            at: Instant::now(),
        }));
        Ok(self.target.borrow().clone())
    }
}

pub struct Workspace {
    _bus: Connection,
    target: watch::Sender<String>,
    report: watch::Receiver<Option<Report>>,
}

const PLUGIN: &str = "vano-pantalla";
const POLL: Duration = Duration::from_millis(50);

// La conexión del proxy conserva el nombre exclusivo hasta que KWin conteste.
// KWin puede reutilizar incluso el número de Script en la próxima sesión.
struct PendingScript(Option<Proxy<'static>>);

impl Drop for PendingScript {
    fn drop(&mut self) {
        if let Some(scripting) = self.0.take() {
            tokio::spawn(async move {
                let unload = scripting.call::<_, _, bool>("unloadScript", &(PLUGIN,));
                let start = Instant::now();
                if !matches!(timeout(Duration::from_secs(2), unload).await, Ok(Ok(_))) {
                    eprintln!(
                        "KWin: falló unloadScript tras {} ms",
                        start.elapsed().as_millis()
                    );
                }
            });
        }
    }
}

struct Phase(&'static str, Instant);

impl Phase {
    fn start(&mut self, name: &'static str) {
        self.0 = name;
        self.1 = Instant::now();
    }
}

impl Drop for Phase {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            eprintln!(
                "KWin: apertura interrumpida en {} tras {} ms",
                self.0,
                self.1.elapsed().as_millis()
            );
        }
    }
}

// KWin carga el script por nombre. Nunca lo instalamos como extensión.
pub(crate) struct ScriptFile(PathBuf);

impl ScriptFile {
    pub(crate) fn new(ext: &str, source: &str) -> Result<Self> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").context("Falta XDG_RUNTIME_DIR")?;
        let path = PathBuf::from(runtime).join(format!("vano-{:016x}.{ext}", getrandom::u64()?));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let script = Self(path);
        file.write_all(source.as_bytes())?;
        Ok(script)
    }

    pub(crate) fn path(&self) -> Result<&str> {
        self.0.to_str().context("Ruta de sesión no UTF-8")
    }
}

impl Drop for ScriptFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Workspace {
    pub async fn open() -> Result<Self> {
        let mut phase = Phase("D-Bus", Instant::now());
        let (mut workspace, scripting, script) =
            timeout(Duration::from_secs(8), Self::prepare(&mut phase))
                .await
                .map_err(|_| anyhow::anyhow!("KWin no terminó la preparación del escritorio"))??;
        timeout(
            Duration::from_secs(8),
            workspace.attach(&mut phase, scripting, script.path()?),
        )
        .await
        .map_err(|_| anyhow::anyhow!("KWin no confirmó la instantánea de ventanas y paneles"))??;
        phase.0 = "";
        Ok(workspace)
    }

    async fn prepare(phase: &mut Phase) -> Result<(Self, Proxy<'static>, ScriptFile)> {
        let bus = Connection::session().await?;
        let dbus = fdo::DBusProxy::new(&bus).await?;
        phase.start("reserva de app.vano.Workspace");
        // El servicio puede cancelar la apertura y reconectar de inmediato.
        // No reemplazar al dueño anterior mientras termina su descarga.
        while dbus
            .request_name(
                "app.vano.Workspace".try_into()?,
                fdo::RequestNameFlags::DoNotQueue.into(),
            )
            .await?
            == fdo::RequestNameReply::Exists
        {
            tokio::time::sleep(POLL).await;
        }
        phase.start("AddInhibition");
        // PowerDevil retira la inhibición al perder esta conexión, incluso
        // tras SIGKILL. InterruptSession (1) y ChangeScreenSettings (4).
        let power = "org.kde.Solid.PowerManagement.PolicyAgent";
        Proxy::new(
            &bus,
            power,
            "/org/kde/Solid/PowerManagement/PolicyAgent",
            power,
        )
        .await?
        .call::<_, _, u32>(
            "AddInhibition",
            &(5u32, "Vano", "Sesión de escritorio remoto"),
        )
        .await
        .context("No se pudo inhibir el ahorro de energía")?;
        phase.start("KScreen DPMS");
        crate::kwin::wake().await?;
        phase.start("puente D-Bus");
        let owner = dbus.get_name_owner("org.kde.KWin".try_into()?).await?;
        let plasma = match dbus.get_name_owner("org.kde.plasmashell".try_into()?).await {
            Ok(service) => service.to_string(),
            Err(fdo::Error::NameHasNoOwner(_)) => String::new(),
            Err(e) => return Err(e.into()),
        };
        let peer = bus.unique_name().context("D-Bus sin nombre de cliente")?;
        let (target, request) = watch::channel(String::new());
        let (status, report) = watch::channel(None);
        let bridge = Bridge {
            owner: owner.clone(),
            target: request,
            report: status,
        };
        bus.object_server().at("/Vano", bridge).await?;

        let script = ScriptFile::new(
            "js",
            &format!(
                "const peer = '{peer}', shell = '{plasma}';\n{}",
                include_str!("workspace/desktop.js")
            ),
        )?;

        let scripting = Proxy::new(&bus, owner, "/Scripting", "org.kde.kwin.Scripting").await?;
        // La última corrección de un cierre anterior puede estar en curso.
        // Una nueva sesión no debe tomar su instantánea hasta que termine.
        phase.start("espera del script anterior");
        let start = Instant::now();
        let mut unloading = false;
        while scripting
            .call::<_, _, bool>("isScriptLoaded", &(PLUGIN,))
            .await?
        {
            // Si el proceso anterior murió entre loadScript y run no existe
            // temporizador. Dar primero margen al cierre normal del script.
            if !unloading && start.elapsed() > Duration::from_secs(4) {
                phase.start("unloadScript anterior");
                scripting
                    .call::<_, _, bool>("unloadScript", &(PLUGIN,))
                    .await?;
                unloading = true;
            }
            tokio::time::sleep(POLL).await;
        }
        Ok((
            Self {
                _bus: bus,
                target,
                report,
            },
            scripting,
            script,
        ))
    }

    async fn attach(
        &mut self,
        phase: &mut Phase,
        scripting: Proxy<'static>,
        path: &str,
    ) -> Result<()> {
        phase.start("loadScript");
        // Armar antes de enviar: KWin puede cargarlo aunque se cancele la
        // espera de la respuesta. La descarga va por la misma conexión.
        let mut pending = PendingScript(Some(scripting.clone()));
        let id: i32 = scripting.call("loadScript", &(path, PLUGIN)).await?;
        if id < 0 {
            pending.0 = None;
            anyhow::bail!("KWin rechazó el script de Vano");
        }
        phase.start("run");
        let script_proxy = Proxy::new(
            scripting.connection(),
            scripting.destination().clone(),
            format!("/Scripting/Script{id}"),
            "org.kde.kwin.Script",
        )
        .await?;
        script_proxy.call::<_, _, ()>("run", &()).await?;
        phase.start("primer Update");
        self.report.changed().await?;
        // Desde aquí desktop.js debe restaurar el escritorio antes de salir.
        pending.0 = None;
        Ok(())
    }

    pub async fn fit(&mut self, name: &str, mode: protocol::Panel) -> Result<()> {
        let logical = |n: u16| (f64::from(n) * 100. / f64::from(mode.scale)).round() as u32;
        let expected = (logical(mode.width), logical(mode.height));
        ensure!(!name.is_empty(), "Nombre vacío de pantalla virtual");
        self.target.send(name.to_owned())?;
        let ready = |r: &Option<Report>| {
            r.as_ref().is_some_and(|r| {
                r.name == name && r.area.is_some_and(|(_, _, w, h)| (w, h) == expected)
            })
        };
        timeout(Duration::from_secs(3), self.report.wait_for(ready))
            .await
            .map_err(|_| {
                anyhow::anyhow!("KWin no confirmó la geometría de la pantalla virtual")
            })??;
        Ok(())
    }

    pub fn area(&self, keyboard: bool) -> Result<Option<Area>> {
        let current = self.report.borrow();
        let report = current.as_ref().context("Sin respuesta de KWin")?;
        report.usable(&self.target.borrow(), keyboard)
    }
}

impl Report {
    fn usable(&self, target: &str, keyboard: bool) -> Result<Option<Area>> {
        let age = self.at.elapsed();
        ensure!(
            self.name == target && age < Duration::from_millis(1500),
            "Geometría caducada"
        );
        let area = self.area.context("Sin área exclusiva de entrada")?;
        Ok((age < Duration::from_millis(250) && (!keyboard || self.focused)).then_some(area))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn interrupted_load_and_failed_run_unload_the_plugin() -> Result<()> {
        use futures_util::TryStreamExt;
        use zbus::{MessageStream, connection::Builder};

        for cancel in [true, false] {
            let (a, b) = tokio::net::UnixStream::pair()?;
            let server = Builder::unix_stream(a)
                .server(zbus::Guid::generate())?
                .p2p();
            let (kwin, bus) =
                tokio::try_join!(server.build(), Builder::unix_stream(b).p2p().build())?;
            let mut calls = MessageStream::from(&kwin);
            let scripting =
                Proxy::new(&bus, ":1.1", "/Scripting", "org.kde.kwin.Scripting").await?;
            let mut workspace = Workspace {
                _bus: bus,
                target: watch::channel(String::new()).0,
                report: watch::channel(None).1,
            };
            let mut phase = Phase("inicio", Instant::now());
            let mut attach = Box::pin(workspace.attach(&mut phase, scripting, "/script.js"));
            timeout(Duration::from_secs(2), async {
                // KWin ya recibió la carga, pero aún no ha devuelto su id.
                let load = tokio::select! {
                    msg = calls.try_next() => msg?.unwrap(),
                    _ = &mut attach => panic!("Terminó sin respuesta de KWin"),
                };
                assert_eq!(load.header().member().unwrap(), "loadScript");
                if !cancel {
                    kwin.reply(&load.header(), &0i32).await?;
                    let run = tokio::select! {
                        msg = calls.try_next() => msg?.unwrap(),
                        _ = &mut attach => panic!("Terminó antes de run"),
                    };
                    assert_eq!(run.header().member().unwrap(), "run");
                    kwin.reply_error(&run.header(), "org.kde.KWin.Error", &())
                        .await?;
                    assert!(attach.as_mut().await.is_err());
                }
                drop(attach);
                let unload = calls.try_next().await?.unwrap();
                assert_eq!(unload.header().member().unwrap(), "unloadScript");
                assert_eq!(unload.body().deserialize::<&str>()?, PLUGIN);
                kwin.reply(&unload.header(), &true).await?;
                Ok::<_, anyhow::Error>(())
            })
            .await??;
        }
        Ok(())
    }

    #[test]
    fn missing_keyboard_focus_drops_only_the_key() -> Result<()> {
        let mut r = Report {
            name: "Vano".into(),
            area: Some((0, 0, 576, 1248)),
            focused: false,
            at: Instant::now(),
        };
        assert_eq!(r.usable("Vano", true)?, None);
        assert_eq!(r.usable("Vano", false)?, r.area);
        r.focused = true;
        assert_eq!(r.usable("Vano", true)?, r.area);
        assert!(r.usable("DP-3", false).is_err());
        r.at -= Duration::from_millis(300);
        assert_eq!(r.usable("Vano", false)?, None);
        r.at -= Duration::from_secs(2);
        assert!(r.usable("Vano", false).is_err());
        Ok(())
    }

    #[test]
    fn logical_bounds_are_signed_but_never_empty_or_wrapped() {
        assert_eq!(geometry("-720 10 720 1560"), Some((-720, 10, 720, 1560)));
        for bad in [
            "",
            "0 0",
            "0 0 0 1",
            "0 0 1 -2",
            "0 0 1 1 1",
            "2147483647 0 2 1",
        ] {
            assert_eq!(geometry(bad), None);
        }
    }

    #[test]
    fn only_the_compositor_can_report_focus_and_area() -> Result<()> {
        let (tx, target) = watch::channel("phone".to_string());
        let (report, rx) = watch::channel(None);
        let bridge = Bridge {
            owner: ":1.2".try_into()?,
            target,
            report,
        };
        let update = |sender: &str| -> Result<String> {
            let msg = zbus::Message::method_call("/Vano", "Update")?
                .sender(sender)?
                .build(&())?;
            Ok(bridge.update("phone", "0 0 720 1560", true, msg.header())?)
        };
        assert!(update(":1.3").is_err());
        assert!(rx.borrow().is_none());
        assert_eq!(update(":1.2")?, *tx.borrow());
        assert_eq!(rx.borrow().as_ref().unwrap().area, Some((0, 0, 720, 1560)));
        Ok(())
    }
}
