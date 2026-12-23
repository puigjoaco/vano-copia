//! Una sesión de control de la torre. El FD y el nodo solo valen mientras viva el portal.
mod ei;

use std::{collections::HashMap, os::fd::OwnedFd, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use futures_util::{FutureExt, StreamExt};
use zbus::{
    Connection, Proxy,
    proxy::{MethodFlags, SignalStream},
    zvariant::{self, OwnedObjectPath, OwnedValue, Type, Value},
};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const DEVICES: u32 = 1 | 2; // teclado y puntero
const MONITOR: u32 = 1;
const EMBEDDED: u32 = 2;
const ORIGIN: (i32, i32) = (2560, 0);
const SIZE: (i32, i32) = (2560, 1440);
/// KDE 6.6 comparte el espacio de trabajo completo, sin position. En esta
/// torre HDMI-A-5 ocupa (0, 361) 2560×1080 y DP-3 (2560, 0) 2560×1440, así que
/// la imagen empieza en (0, 0). Otra disposición del mismo tamaño queda fuera
/// de este corte, que fija la geometría.
const WORKSPACE: (i32, i32) = (5120, 1441);
/// Conservar el permiso hasta que el usuario lo retire.
const PERSIST: u32 = 2;

pub use media::capture::Source;

type Properties = HashMap<String, OwnedValue>;
type Options = HashMap<&'static str, Value<'static>>;

pub struct Portal(Option<Session>);

struct Session {
    // El orden de destrucción libera primero las pulsaciones y por último el permiso.
    input: ei::Input,
    stream: Option<(OwnedFd, u32, Source)>,
    lifetime: Lifetime,
    runtime: tokio::runtime::Handle,
}

struct Lifetime {
    _session: CloseOnDrop,
    closed: SignalStream<'static>,
    owner: futures_util::stream::BoxStream<'static, ()>,
}

impl Lifetime {
    async fn ended(&mut self) -> anyhow::Error {
        tokio::select! {
            _ = self.closed.next() => anyhow::anyhow!("El portal cerró la sesión"),
            _ = self.owner.next() => anyhow::anyhow!("Se perdió el portal de escritorio"),
        }
    }
}

struct CloseOnDrop(Option<Proxy<'static>>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        // Intentar Close sin bloquear. Aunque no quepa en el socket, el portal
        // también cancela solicitudes y sesiones al perder nuestra conexión privada.
        if let Some(proxy) = &self.0 {
            let flags = MethodFlags::NoReplyExpected | MethodFlags::NoAutoStart;
            let _ = proxy
                .call_with_flags::<_, _, ()>("Close", flags, &())
                .now_or_never();
        }
    }
}

fn token() -> Result<String> {
    Ok(format!(
        "vano_{:016x}{:016x}",
        getrandom::u64()?,
        getrandom::u64()?
    ))
}

fn path(bus: &Connection, kind: &str, token: &str) -> Result<OwnedObjectPath> {
    let name = bus.unique_name().context("D-Bus no asignó un nombre")?;
    let sender = name.as_str().trim_start_matches(':').replace('.', "_");
    Ok(format!("{PATH}/{kind}/{sender}/{token}").try_into()?)
}

fn response(method: &str, (code, values): (u32, Properties)) -> Result<Properties> {
    match code {
        0 => Ok(values),
        1 => bail!("Se canceló {method} en el portal"),
        _ => bail!("El portal rechazó {method} (código {code})"),
    }
}

async fn request(
    proxy: &Proxy<'_>,
    method: &str,
    session: &OwnedObjectPath,
    mut options: Options,
) -> Result<Properties> {
    let bus = proxy.connection();
    let id = token()?;
    let expected = path(bus, "request", &id)?;
    options.insert("handle_token", Value::from(id));
    let req = Proxy::new(
        bus,
        DESKTOP,
        expected.clone(),
        "org.freedesktop.portal.Request",
    )
    .await?;
    // Una respuesta rápida puede llegar antes del retorno del método.
    let mut signals = req.receive_signal("Response").await?;
    let mut pending = CloseOnDrop(Some(req));
    let actual: OwnedObjectPath = match method {
        "CreateSession" => proxy.call(method, &(options,)).await?,
        "Start" => proxy.call(method, &(session, "", options)).await?,
        _ => proxy.call(method, &(session, options)).await?,
    };
    ensure!(
        actual == expected,
        "Ruta de solicitud inesperada en {method}"
    );
    let message = signals
        .next()
        .await
        .context("Se perdió la respuesta del portal")?;
    pending.0 = None;
    response(method, message.body().deserialize()?)
}

struct Monitor {
    node: u32,
    mapping: Option<String>,
    source: Source,
}

fn field<T>(values: &mut Properties, key: &str) -> Result<T>
where
    T: Type + TryFrom<OwnedValue, Error = zvariant::Error>,
{
    let value = values
        .remove(key)
        .with_context(|| format!("El portal omitió {key}"))?;
    // Comprobar la firma también evita extraer tuplas incompletas de una variante.
    ensure!(
        value.value_signature() == T::SIGNATURE,
        "Tipo inesperado para {key}"
    );
    Ok(T::try_from(value)?)
}

fn monitor(mut grant: Properties, save: &impl Fn(Option<&str>)) -> Result<Monitor> {
    let devices: u32 = field(&mut grant, "devices")?;
    if devices & DEVICES != DEVICES {
        // Una llave del primer corte puede restaurar solo el puntero. No
        // volver a guardar esa autorización parcial ni abrir EIS con ella.
        save(None);
        bail!(
            "El portal no concedió teclado y puntero. Vuelve a conectar para autorizar ambos en la torre."
        );
    }
    // Las llaves pueden ser de un solo uso. Renovar antes de abrir los FD.
    save(restore_token(&mut grant)?.as_deref());
    let mut streams: Vec<(u32, Properties)> = field(&mut grant, "streams")?;
    let [(node, info)] = streams.as_mut_slice() else {
        bail!("El portal debe entregar una sola imagen: DP-3 o el espacio de trabajo");
    };
    let node = *node;
    ensure!(node != 0 && node != u32::MAX, "Nodo de PipeWire no válido");
    if let Some(kind) = info.remove("source_type") {
        ensure!(
            u32::try_from(kind)? == MONITOR,
            "La fuente no es un monitor"
        );
    }
    let size: (i32, i32) = field(info, "size")?;
    // xdg-desktop-portal-kde 6.6 omite position y entrega el espacio de
    // trabajo de esta torre. La región EIS confirma DP-3 antes de capturar.
    let origin: Option<(i32, i32)> = info
        .contains_key("position")
        .then(|| field(info, "position"))
        .transpose()?;
    let source = match (origin, size) {
        (Some(ORIGIN), SIZE) => Source::MONITOR,
        (None, WORKSPACE) => Source {
            width: WORKSPACE.0 as u32,
            height: WORKSPACE.1 as u32,
            x: ORIGIN.0 as u32,
            y: ORIGIN.1 as u32,
        },
        _ => bail!(
            "El portal no entregó DP-3 (2560×1440 en (2560, 0)) ni el espacio de trabajo de 5120×1441"
        ),
    };
    let mapping = info
        .remove("mapping_id")
        .map(String::try_from)
        .transpose()?;
    Ok(Monitor {
        node,
        mapping,
        source,
    })
}

/// Pide conservar el permiso y presenta la llave guardada, si existe.
fn devices(restore: Option<String>) -> Options {
    let mut devices = Options::from([("types", DEVICES.into()), ("persist_mode", PERSIST.into())]);
    if let Some(token) = restore {
        devices.insert("restore_token", token.into());
    }
    devices
}

/// La llave siguiente que entrega Start, si el permiso se conserva.
fn restore_token(grant: &mut Properties) -> Result<Option<String>> {
    Ok(grant
        .remove("restore_token")
        .map(String::try_from)
        .transpose()?)
}

async fn authorize<F: Fn(Option<&str>)>(
    remote: &Proxy<'_>,
    screen: &Proxy<'_>,
    session: &OwnedObjectPath,
    id: String,
    restore: Option<String>,
    save: &F,
) -> Result<(ei::Input, (OwnedFd, u32, Source))> {
    let options = Options::from([("session_handle_token", id.into())]);
    let mut result = request(remote, "CreateSession", session, options).await?;
    // CreateSession devuelve históricamente la ruta como cadena.
    let handle = result
        .remove("session_handle")
        .context("Falta la sesión del portal")?;
    let matches = match &*handle {
        Value::Str(s) => s.as_str() == session.as_str(),
        Value::ObjectPath(p) => p.as_str() == session.as_str(),
        _ => false,
    };
    ensure!(matches, "Ruta de sesión inesperada");
    request(remote, "SelectDevices", session, devices(restore)).await?;
    let sources = Options::from([
        ("types", MONITOR.into()),
        ("multiple", false.into()),
        ("cursor_mode", EMBEDDED.into()),
    ]);
    request(screen, "SelectSources", session, sources).await?;
    let grant = request(remote, "Start", session, Options::new()).await?;
    let monitor = monitor(grant, save)?;
    let args = (session, Options::new());
    let video: zvariant::OwnedFd = screen.call("OpenPipeWireRemote", &args).await?;
    let eis: zvariant::OwnedFd = remote.call("ConnectToEIS", &args).await?;
    let input = ei::Input::connect(eis.into(), monitor.mapping).await?;
    Ok((input, (video.into(), monitor.node, monitor.source)))
}

/// Descartar este futuro cancela la solicitud, incluso durante el diálogo local.
/// Tanto el futuro como el portal viven en el hilo principal de la aplicación.
/// El runtime multihilo debe seguir activo durante la limpieza de D-Bus.
/// Con una llave guardada el portal puede omitir el diálogo. `save` recibe
/// la llave siguiente, o None si KDE no conservará el permiso.
pub async fn open<F: Fn(Option<&str>)>(restore: Option<String>, save: F) -> Result<Portal> {
    let bus = zbus::connection::Builder::session()?
        .method_timeout(Duration::from_secs(10))
        .build()
        .await?;
    let remote = Proxy::new(&bus, DESKTOP, PATH, "org.freedesktop.portal.RemoteDesktop").await?;
    let screen = Proxy::new(&bus, DESKTOP, PATH, "org.freedesktop.portal.ScreenCast").await?;
    ensure!(
        remote.get_property::<u32>("version").await? >= 2
            && remote.get_property::<u32>("AvailableDeviceTypes").await? & DEVICES == DEVICES,
        "El portal requiere RemoteDesktop v2 con teclado, puntero y EIS"
    );
    ensure!(
        screen.get_property::<u32>("version").await? >= 2
            && screen.get_property::<u32>("AvailableSourceTypes").await? & MONITOR != 0
            && screen.get_property::<u32>("AvailableCursorModes").await? & EMBEDDED != 0,
        "ScreenCast no ofrece monitor con cursor incrustado"
    );
    let id = token()?;
    let session = path(&bus, "session", &id)?;
    let proxy = Proxy::new(
        &bus,
        DESKTOP,
        session.clone(),
        "org.freedesktop.portal.Session",
    )
    .await?;
    let mut lifetime = Lifetime {
        owner: remote.receive_owner_changed().await?.map(|_| ()).boxed(),
        closed: proxy.receive_signal("Closed").await?,
        _session: CloseOnDrop(Some(proxy)),
    };
    let (input, stream) = tokio::select! {
        biased;
        error = lifetime.ended() => return Err(error),
        result = authorize(&remote, &screen, &session, id, restore, &save) => result?,
    };
    Ok(Portal(Some(Session {
        input,
        stream: Some(stream),
        lifetime,
        runtime: tokio::runtime::Handle::current(),
    })))
}

impl Drop for Portal {
    fn drop(&mut self) {
        self.close();
    }
}

impl Portal {
    fn close(&mut self) {
        if let Some(session) = self.0.take() {
            // Al liberar las suscripciones, zbus crea tareas de limpieza. El
            // llamador puede haber salido ya de Runtime::block_on.
            let runtime = session.runtime.clone();
            let _guard = runtime.enter();
            drop(session);
        }
    }

    fn active(&mut self) -> Result<&mut Session> {
        if let Some(session) = &mut self.0 {
            if let Some(error) = session.lifetime.ended().now_or_never() {
                self.close();
                return Err(error);
            }
            if let Err(error) = session.input.dispatch() {
                self.close();
                return Err(error);
            }
        }
        self.0.as_mut().context("Sesión de escritorio cerrada")
    }

    /// El llamador debe cerrar la captura al primer error de check o input.
    pub fn take_stream(&mut self) -> Result<(OwnedFd, u32, Source)> {
        self.active()?
            .stream
            .take()
            .context("El flujo ya se entregó")
    }

    /// Solo las acciones de puntero utilizan las coordenadas normalizadas.
    pub fn input(&mut self, x: u16, y: u16, kind: protocol::Kind) -> Result<()> {
        let result = self.active()?.input.send(x, y, kind);
        if result.is_err() {
            self.close();
        }
        result
    }

    /// Sin espera. Llamar también en reposo para detectar el fin del permiso.
    pub fn check(&mut self) -> Result<()> {
        self.active().map(|_| ())
    }
}

#[cfg(test)]
mod tests;
