//! La salida de KWin vive mientras su cliente Wayland mantenga el flujo.
//! La entrada se limita al área lógica exclusiva que confirma el compositor.
use crate::{seat::Greeter, workspace::Workspace};
use anyhow::{Context, Result, bail, ensure};
use protocol::{Kind, Panel, is_key};
use std::os::fd::{AsFd, OwnedFd};
use std::time::Duration;
use tokio::io::unix::AsyncFd;
use tokio::time::timeout;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::WaylandError,
    delegate_noop,
    protocol::{
        wl_callback::{self, WlCallback},
        wl_registry::{self, WlRegistry},
    },
};
use wayland_protocols_plasma::screencast::v1::client::{
    zkde_screencast_stream_unstable_v1::{Event, ZkdeScreencastStreamUnstableV1 as Stream},
    zkde_screencast_unstable_v1::ZkdeScreencastUnstableV1 as Cast,
};
mod bindings {
    use wayland_client;
    pub mod __interfaces {
        wayland_scanner::generate_interfaces!("src/input.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("src/input.xml");
}
use bindings::org_kde_kwin_fake_input::OrgKdeKwinFakeInput as Input;

#[derive(Default)]
struct State {
    input: Option<Input>,
    done: bool,
    cast: Option<Cast>,
    node: Option<u32>,
    failure: Option<String>,
    outputs: Vec<u32>,
    active: bool,
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::GlobalRemove { name } = event
            && state.outputs.contains(&name)
        {
            state.outputs.retain(|&id| id != name);
            if state.active {
                state.failure = Some("se retiró la salida".into());
            }
        }
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == Input::interface().name && version >= 6 {
                state.input = Some(registry.bind(name, 6, q, ()));
            } else if interface == Cast::interface().name && version >= 2 {
                state.cast = Some(registry.bind(name, 2, q, ()));
            } else if interface == "wl_output" {
                state.outputs.push(name);
                if state.active {
                    state.failure = Some("cambió la topología".into());
                }
            }
        }
    }
}
impl Dispatch<WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.done = true;
    }
}
delegate_noop!(State: ignore Input);

pub struct Output {
    state: State,
    connection: Connection,
    queue: EventQueue<State>,
    fd: AsyncFd<OwnedFd>,
    stream: Option<Stream>,
    held: Vec<u16>,
}

impl Output {
    /// Una conexión nueva comprueba los permisos del ejecutable, incluso tras
    /// reparar su registro. No crea salidas ni envía eventos de entrada.
    pub async fn check_interfaces() -> Result<()> {
        // KWin puede tardar en releer la caché después de kbuildsycoca6.
        let until = tokio::time::Instant::now() + Duration::from_millis(2400);
        loop {
            let result = Self::probe_interfaces().await;
            if result.is_ok() || tokio::time::Instant::now() >= until {
                return result;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn probe_interfaces() -> Result<()> {
        let output = timeout(Duration::from_secs(4), Self::connect(None)).await??;
        ensure!(
            output.state.cast.is_some(),
            "KWin no concedió screencast a Vano"
        );
        Ok(())
    }

    async fn connect(greeter: Option<&Greeter>) -> Result<Self> {
        let connection = Connection::connect_to_env()?;
        if let Some(seat) = greeter {
            ensure!(
                seat.owns(connection.as_fd()),
                "El compositor no pertenece al greeter"
            );
        }
        let queue = connection.new_event_queue();
        // SAFETY: AsyncFd recibe un OwnedFd exclusivo, estable hasta su Drop.
        let fd = unsafe { AsyncFd::register(connection.as_fd().try_clone_to_owned()?)? };
        connection.display().get_registry(&queue.handle(), ());
        let mut output = Self {
            state: State::default(),
            connection,
            queue,
            fd,
            stream: None,
            held: Vec::new(),
        };
        output.sync().await?;
        output
            .state
            .input
            .as_ref()
            .context("KWin no ofrece fake-input v6")?
            .authenticate(
                "Vano".into(),
                "Control de la pantalla virtual del equipo vinculado".into(),
            );
        output.sync().await?;
        Ok(output)
    }

    // Un roundtrip cancelable permite cortar la sesión si el compositor no responde.
    async fn sync(&mut self) -> Result<()> {
        self.state.done = false;
        self.connection.display().sync(&self.queue.handle(), ());
        self.queue.flush()?;
        loop {
            self.queue.dispatch_pending(&mut self.state)?;
            self.status()?;
            if self.state.done {
                return Ok(());
            }
            if let Some(read) = self.queue.prepare_read() {
                let mut ready = self.fd.readable().await?;
                ready.clear_ready();
                read.read()?;
            }
        }
    }

    pub async fn open(ws: &mut Workspace, mode: Panel) -> Result<(Self, String, u32)> {
        Self::virtual_screen(Some(ws), None, mode).await
    }

    pub async fn greeter(seat: &Greeter, mode: Panel) -> Result<(Self, String, u32)> {
        Self::virtual_screen(None, Some(seat), mode).await
    }

    async fn virtual_screen(
        ws: Option<&mut Workspace>,
        greeter: Option<&Greeter>,
        mode: Panel,
    ) -> Result<(Self, String, u32)> {
        Panel::new(
            mode.width.into(),
            mode.height.into(),
            mode.scale,
            mode.refresh_millihertz,
        )?;
        let mut output = Self::connect(greeter).await?;
        let cast = output
            .state
            .cast
            .as_ref()
            .context("KWin no concedió screencast a Vano")?;
        let before = screens().await?;
        ensure!(
            !before.iter().any(is_virtual),
            "La pantalla de Vano ya existe"
        );
        // Los backends virtual y DRM interpretan la escala al crear la salida
        // de forma distinta. Con factor uno ambos reciben píxeles físicos.
        output.stream = Some(cast.stream_virtual_output(
            "Vano".into(),
            mode.width.into(),
            mode.height.into(),
            1.,
            2,
            &output.queue.handle(),
            (),
        ));
        while output.state.node.is_none() {
            output.sync().await?;
            if output.state.node.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        let name = configure(mode, &before).await?;
        if let Some(ws) = ws {
            ws.fit(&name, mode).await?;
            let (_, _, w, h) = ws.area(false)?.context("Falta el área de entrada")?;
            eprintln!(
                "KWin {name} {}×{} a {} %, {w}×{h} lógicos, cliente {} mHz",
                mode.width, mode.height, mode.scale, mode.refresh_millihertz
            );
        }
        output.sync().await?;
        ensure!(output.state.outputs.len() == 1, "KWin no aisló la salida");
        output.state.active = true;
        let node = output.state.node.context("KWin retiró el flujo")?;
        Ok((output, name, node))
    }

    /// KWin conserva el nodo PipeWire al cambiar la transformación.
    pub async fn rotate(&mut self, ws: &mut Workspace, mode: Panel, rotated: bool) -> Result<()> {
        let name = self.rotate_output(mode, rotated).await?;
        ws.fit(&name, mode).await?;
        self.check()
    }

    pub async fn rotate_output(&mut self, mode: Panel, rotated: bool) -> Result<String> {
        self.check()?;
        let before = screens().await?;
        let (name, id, _) = settings(mode, &before)?;
        let rotation = if rotated { "left" } else { "normal" };
        kscreen(&[format!("output.{id}.rotation.{rotation}")]).await?;
        verify(mode, id, &before, &screens().await?)?;
        self.check()?;
        eprintln!("Giro de {name} a {}×{}", mode.width, mode.height);
        Ok(name)
    }

    pub fn check(&mut self) -> Result<()> {
        // Una revocación puede estar aún en el socket, fuera de la cola.
        loop {
            self.queue.dispatch_pending(&mut self.state)?;
            self.status()?;
            if let Some(read) = self.queue.prepare_read() {
                match read.read() {
                    Ok(0) => {
                        self.queue.dispatch_pending(&mut self.state)?;
                        return self.status();
                    }
                    Ok(_) => continue,
                    Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        return Ok(());
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }

    fn status(&self) -> Result<()> {
        if let Some(reason) = &self.state.failure {
            bail!("KWin cerró la captura: {reason}")
        }
        Ok(())
    }

    pub fn release(&mut self) {
        if let Some(input) = self.state.input.as_ref() {
            for code in self.held.drain(..).rev() {
                transition(input, code, false);
            }
            let _ = self.queue.flush();
        }
    }

    pub async fn input(&mut self, ws: &Workspace, x: u16, y: u16, kind: Kind) -> Result<()> {
        self.check()?;
        let keyboard = matches!(kind, Kind::Text(_)) || matches!(kind, Kind::Down(k) if is_key(k));
        let Some(area) = ws.area(keyboard)? else {
            if matches!(kind, Kind::Up(_)) {
                self.release();
            }
            return Ok(());
        };
        self.inject(area, x, y, kind)
    }

    pub fn greeter_input(
        &mut self,
        seat: &Greeter,
        mode: Panel,
        x: u16,
        y: u16,
        kind: Kind,
    ) -> Result<()> {
        self.check()?;
        ensure!(seat.current(), "El greeter dejó de estar activo");
        let logical = |n: u16| (f64::from(n) * 100. / f64::from(mode.scale)).round() as u32;
        self.inject(
            (0, 0, logical(mode.width), logical(mode.height)),
            x,
            y,
            kind,
        )
    }

    fn inject(
        &mut self,
        (left, top, w, h): (i32, i32, u32, u32),
        x: u16,
        y: u16,
        kind: Kind,
    ) -> Result<()> {
        let input = self.state.input.as_ref().context("Falta fake-input")?;
        if let Kind::Up(code) = kind {
            if let Some(i) = self.held.iter().position(|&c| c == code) {
                self.held.remove(i);
            } else {
                return Ok(());
            }
        }
        if kind == Kind::Move || kind.anchors_pointer() {
            input.pointer_motion_absolute(axis(left, w, x), axis(top, h, y));
        }
        match kind {
            Kind::Down(code) => {
                ensure!(self.held.len() < 64, "Demasiadas pulsaciones simultáneas");
                self.held.push(code);
                transition(input, code, true);
            }
            Kind::Up(code) => transition(input, code, false),
            Kind::Text(c) => {
                ensure!(
                    !self.held.iter().any(|&k| is_key(k)),
                    "Texto con teclas pulsadas"
                );
                #[link(name = "xkbcommon")]
                unsafe extern "C" {
                    fn xkb_utf32_to_keysym(value: u32) -> u32;
                }
                // SAFETY: Rust garantiza un valor escalar. xkbcommon devuelve un entero.
                let key = unsafe { xkb_utf32_to_keysym(c as u32) };
                ensure!(key != 0, "símbolo desconocido");
                input.keyboard_keysym(key, 1);
                input.keyboard_keysym(key, 0);
            }
            Kind::Wheel(dx, dy) | Kind::Scroll(dx, dy) => {
                let unit = if matches!(kind, Kind::Wheel(..)) {
                    12.
                } else {
                    16.
                };
                if dy != 0 {
                    input.axis(0, f64::from(dy) / unit)
                }
                if dx != 0 {
                    input.axis(1, f64::from(dx) / unit)
                }
            }
            Kind::Move | Kind::ScrollStop | Kind::Hold | Kind::Surface(_) => {}
        }
        self.queue.flush()?;
        Ok(())
    }
}

fn axis(origin: i32, size: u32, position: u16) -> f64 {
    f64::from(origin) + f64::from(size - 1) * f64::from(position) / f64::from(u16::MAX)
}

fn transition(input: &Input, code: u16, pressed: bool) {
    if is_key(code) {
        input.keyboard_key(code.into(), pressed.into())
    } else {
        input.button(code.into(), pressed.into())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.release();
        if let Some(stream) = self.stream.take() {
            stream.close();
            let _ = self.queue.flush();
        }
    }
}

delegate_noop!(State: ignore Cast);
impl Dispatch<Stream, ()> for State {
    fn event(
        state: &mut Self,
        _: &Stream,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            Event::Created { node } => state.node = Some(node),
            Event::Failed { error } => state.failure = Some(error),
            _ => state.failure = Some("flujo terminado".into()),
        }
    }
}

pub(crate) async fn wake() -> Result<()> {
    kscreen(&["--dpms".into(), "on".into()]).await?;
    Ok(())
}

async fn kscreen(args: &[String]) -> Result<Vec<u8>> {
    let result = timeout(
        Duration::from_secs(2),
        tokio::process::Command::new("/usr/bin/kscreen-doctor")
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("KScreen no respondió"))??;
    ensure!(
        result.status.success(),
        "KScreen: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(result.stdout)
}

async fn screens() -> Result<Vec<serde_json::Value>> {
    let mut json: serde_json::Value = serde_json::from_slice(&kscreen(&["-j".into()]).await?)?;
    serde_json::from_value(json["outputs"].take()).context("Salidas de KScreen")
}

fn is_virtual(o: &serde_json::Value) -> bool {
    matches!(o["name"].as_str(), Some("Virtual-Vano" | "Vano"))
}

fn settings(mode: Panel, outputs: &[serde_json::Value]) -> Result<(String, u64, Vec<String>)> {
    let mut candidates = outputs.iter().filter(|o| is_virtual(o));
    let target = candidates
        .next()
        .context("KScreen no encontró la salida de Vano")?;
    ensure!(candidates.next().is_none(), "Nombre de salida ambiguo");
    let name = target["name"].as_str().context("Salida sin nombre")?;
    let id = target["id"].as_u64().context("Salida sin identificador")?;
    let mut args = vec![
        format!("output.{id}.rotation.normal"),
        format!("output.{id}.scale.{}", f64::from(mode.scale) / 100.),
        format!("output.{id}.position.0,0"),
    ];
    // Una única transacción de KScreen. Los monitores mantienen sus modos.
    // Al quitar la virtual KWin vuelve al perfil de los conectores anteriores.
    for output in outputs
        .iter()
        .filter(|o| o["enabled"] == true && o["id"] != id)
    {
        let other = output["id"].as_u64().context("Identificador de monitor")?;
        args.extend([
            format!("output.{other}.position.0,0"),
            format!("output.{other}.mirror.{name}"),
        ]);
    }
    Ok((name.into(), id, args))
}

fn verify(
    mode: Panel,
    id: u64,
    before: &[serde_json::Value],
    actual: &[serde_json::Value],
) -> Result<()> {
    ensure!(
        actual.iter().any(|o| is_virtual(o)
            && o["id"] == id
            && o["enabled"] == true
            && o["size"]["width"] == mode.width
            && o["size"]["height"] == mode.height
            && o["scale"]
                .as_f64()
                .is_some_and(|scale| (scale * 100. - f64::from(mode.scale)).abs() < 0.01)),
        "KScreen no confirmó el modo virtual"
    );
    for original in before
        .iter()
        .filter(|o| o["enabled"] == true && !is_virtual(o))
    {
        ensure!(
            actual.iter().any(|o| o["name"] == original["name"]
                && o["enabled"] == true
                && o["replicationSource"] == id
                && o["size"] == original["size"]
                && o["scale"] == original["scale"]),
            "KScreen no confirmó la réplica"
        );
    }
    Ok(())
}

async fn configure(mode: Panel, before: &[serde_json::Value]) -> Result<String> {
    let (name, id, args) = settings(mode, &screens().await?)?;
    kscreen(&args).await?;
    verify(mode, id, before, &screens().await?)?;
    Ok(name)
}

#[test]
fn mirror_preserves_physical_modes_and_ignores_disabled_outputs() -> Result<()> {
    use serde_json::json;
    let mode = Panel {
        width: 1440,
        height: 3120,
        scale: 250,
        refresh_millihertz: 60_000,
    };
    let before = [
        json!({"name":"DP-3","id":2,"enabled":true,"size":{"width":2560,"height":1440},"scale":1.25,"replicationSource":1}),
        json!({"name":"DP-1","id":1,"enabled":false}),
    ];
    let mut outputs = before.to_vec();
    assert!(settings(mode, &outputs).is_err());
    outputs.push(json!({"name":"Virtual-Vano","id":3,"enabled":true,"size":{"width":1440,"height":3120},"scale":2.5}));
    let (_, id, args) = settings(mode, &outputs)?;
    assert!(args.contains(&"output.2.mirror.Virtual-Vano".into()));
    assert!(!args.iter().any(|a| a.starts_with("output.1.")));
    assert!(verify(mode, id, &before, &outputs).is_err());
    outputs[0]["replicationSource"] = json!(3);
    verify(mode, id, &before, &outputs)?;
    outputs[2]["scale"] = json!(2);
    assert!(verify(mode, id, &before, &outputs).is_err());
    Ok(())
}

#[test]
fn borders_stay_inside_the_logical_output() {
    for (origin, width) in [(-720, 720), (2560, 1560), (0, 720)] {
        assert_eq!(axis(origin, width, 0), f64::from(origin));
        assert_eq!(
            axis(origin, width, u16::MAX),
            f64::from(origin) + f64::from(width) - 1.
        );
    }
}
