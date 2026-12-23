use anyhow::{Result, bail};
use std::time::{Duration, Instant};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    backend::{Backend, ObjectId},
    delegate_noop,
    protocol::{wl_keyboard, wl_registry, wl_seat::WlSeat, wl_surface::WlSurface},
};
use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1::{self, XdgActivationTokenV1 as Token},
    xdg_activation_v1::XdgActivationV1 as Activation,
};
use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};

pub struct Instance(
    pub super::Sender,
    pub std::sync::Arc<std::sync::atomic::AtomicBool>,
);

#[zbus::interface(name = "app.vano.App")]
impl Instance {
    fn abrir(&self, token: String) -> zbus::fdo::Result<()> {
        if self.1.load(std::sync::atomic::Ordering::Acquire) {
            return Err(zbus::fdo::Error::Failed("Vano se está cerrando".into()));
        }
        self.0
            .send(super::Event::Activate(token))
            .map_err(|_| zbus::fdo::Error::Failed("Vano se está cerrando".into()))
    }
}

#[derive(Default)]
struct Request {
    activation: Option<Activation>,
    seat: Option<WlSeat>,
    serial: Option<u32>,
    token: String,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Request {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == Activation::interface().name {
                state.activation = Some(registry.bind(name, 1, queue, ()));
            } else if interface == WlSeat::interface().name && version >= 5 && state.seat.is_none()
            {
                state.seat = Some(registry.bind(name, 5, queue, ()));
            }
        }
    }
}

delegate_noop!(Request: ignore Activation);
delegate_noop!(Request: ignore WlSeat);

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Request {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Enter { serial, .. } = event {
            state.serial = Some(serial);
        }
    }
}

impl Dispatch<Token, ()> for Request {
    fn event(
        state: &mut Self,
        _: &Token,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            state.token = token;
        }
    }
}

// Wayland deja la decisión a KWin. Reutilizar el token del lanzador de Plasma
// con la superficie ya existente, sin recrear la ventana ni reiniciar la cuenta.
// None solicita un token desde la ventana enfocada para cederlo al visor.
pub async fn activate(
    window: &(impl HasWindowHandle + HasDisplayHandle),
    token: Option<String>,
) -> Result<String> {
    let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) = (
        window.display_handle()?.as_raw(),
        window.window_handle()?.as_raw(),
    ) else {
        bail!("Se requiere Wayland");
    };
    // SAFETY: el handle mantiene vivos la ventana y el display durante esta petición.
    // La conexión invitada no se apropia del despacho ni de la superficie.
    let (backend, id) = unsafe {
        (
            Backend::from_foreign_display(display.display.as_ptr().cast()),
            ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast())?,
        )
    };
    let conn = Connection::from_backend(backend);
    let surface = WlSurface::from_id(&conn, id)?;
    let mut queue = conn.new_event_queue();
    let forward = token.is_none();
    let mut request = Request {
        token: token.unwrap_or_default(),
        ..Default::default()
    };
    conn.display().get_registry(&queue.handle(), ());
    // winit lee el socket. No bloquear la interfaz esperando al compositor.
    let until = Instant::now() + Duration::from_secs(2);
    conn.flush()?;
    while request.activation.is_none() {
        if Instant::now() >= until {
            bail!("Sin activación de Wayland");
        }
        tokio::time::sleep(Duration::from_millis(8)).await;
        queue.dispatch_pending(&mut request)?;
    }
    let manager = request.activation.take().unwrap();
    if request.token.is_empty() {
        let next = manager.get_activation_token(&queue.handle(), ());
        if forward && let Some(seat) = request.seat.clone() {
            // El compositor solo indica el foco al cliente que lo tiene.
            let keyboard = seat.get_keyboard(&queue.handle(), ());
            conn.flush()?;
            let focus_until = Instant::now() + Duration::from_millis(150);
            while request.serial.is_none() && Instant::now() < focus_until {
                tokio::time::sleep(Duration::from_millis(8)).await;
                queue.dispatch_pending(&mut request)?;
            }
            if let Some(serial) = request.serial {
                next.set_serial(serial, &seat);
            }
            keyboard.release();
        }
        next.set_surface(&surface);
        next.set_app_id("vano".into());
        next.commit();
        conn.flush()?;
        while request.token.is_empty() && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(8)).await;
            queue.dispatch_pending(&mut request)?;
        }
        next.destroy();
    }
    if !forward && !request.token.is_empty() {
        manager.activate(std::mem::take(&mut request.token), &surface);
    }
    if let Some(seat) = request.seat {
        seat.release();
    }
    manager.destroy();
    conn.flush()?;
    Ok(request.token)
}
