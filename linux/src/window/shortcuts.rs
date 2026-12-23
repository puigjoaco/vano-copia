//! El compositor solo puede ceder atajos en la misma conexión y superficie de winit.
use anyhow::{Result, bail};
use std::collections::BTreeMap;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{Backend, ObjectId},
    delegate_noop,
    protocol::{
        wl_pointer::WlPointer,
        wl_registry::{Event, WlRegistry},
        wl_seat::{Capability, Event as SeatEvent, WlSeat},
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 as Manager,
    zwp_keyboard_shortcuts_inhibitor_v1::{
        Event as InhibitEvent, ZwpKeyboardShortcutsInhibitorV1 as Inhibitor,
    },
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_swipe_v1::{Event as SwipeEvent, ZwpPointerGestureSwipeV1 as Swipe},
    zwp_pointer_gestures_v1::ZwpPointerGesturesV1 as Gestures,
};
use winit::{
    raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle},
    window::Window,
};

pub(super) struct Shortcuts {
    surface: WlSurface,
    queue: EventQueue<Devices>,
    devices: Devices,
}

#[derive(Default)]
struct Devices {
    manager: Option<(u32, Manager)>,
    gestures: Option<(u32, Gestures)>,
    viewer: u32,
    minimize: bool,
    seats: BTreeMap<u32, Seat>,
    release: bool,
}

struct Seat {
    proxy: WlSeat,
    pad: Option<Pad>,
    inhibitor: Option<Inhibitor>,
    capabilities: Capability,
}

impl Shortcuts {
    /// SAFETY: la ventana y su conexión deben sobrevivir a este objeto.
    pub(super) unsafe fn new(window: &Window) -> Result<Self> {
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) = (
            window.display_handle()?.as_raw(),
            window.window_handle()?.as_raw(),
        ) else {
            bail!("se requiere Wayland")
        };
        // SAFETY: ambos punteros son de la misma ventana viva. La cola invitada
        // no cierra la conexión ni se apropia del despacho de la superficie.
        let (backend, id) = unsafe {
            (
                Backend::from_foreign_display(display.display.as_ptr().cast()),
                ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast())?,
            )
        };
        let conn = Connection::from_backend(backend);
        let surface = WlSurface::from_id(&conn, id)?;
        let mut queue = conn.new_event_queue();
        let mut devices = Devices {
            viewer: surface.id().protocol_id(),
            ..Default::default()
        };
        conn.display().get_registry(&queue.handle(), ());
        queue.roundtrip(&mut devices)?;
        if devices.manager.is_none() {
            eprintln!(
                "Wayland conserva los atajos locales. Meta y Alt+Tab podrían no llegar a la torre."
            );
        }
        Ok(Self {
            surface,
            queue,
            devices,
        })
    }

    pub(super) fn update(&mut self, capture: bool) -> Result<(bool, bool)> {
        // winit lee el socket. Despachar solo lo pendiente, sin bloquear cada cuadro.
        self.queue.dispatch_pending(&mut self.devices)?;
        for (
            &id,
            Seat {
                proxy,
                inhibitor,
                pad,
                capabilities,
            },
        ) in &mut self.devices.seats
        {
            if let Some((_, g)) = &self.devices.gestures
                && capabilities.contains(Capability::Pointer)
                && capture
            {
                pad.get_or_insert_with(|| {
                    let q = self.queue.handle();
                    let pointer = proxy.get_pointer(&q, ());
                    let swipe = g.get_swipe_gesture(&pointer, &q, id);
                    Pad {
                        pointer,
                        swipe,
                        motion: None,
                    }
                });
            } else {
                *pad = None;
            }
            if let Some((_, manager)) = self.devices.manager.as_ref().filter(|_| capture) {
                inhibitor.get_or_insert_with(|| {
                    manager.inhibit_shortcuts(&self.surface, proxy, &self.queue.handle(), ())
                });
            } else if let Some(previous) = inhibitor.take() {
                previous.destroy();
            }
        }
        Ok((
            std::mem::take(&mut self.devices.release),
            std::mem::take(&mut self.devices.minimize),
        ))
    }
}

impl Drop for Shortcuts {
    fn drop(&mut self) {
        for seat in std::mem::take(&mut self.devices.seats).into_values() {
            release_seat(seat);
        }
        if let Some((_, manager)) = self.devices.manager.take() {
            manager.destroy();
        }
        if let Some((_, gestures)) = self.devices.gestures.take() {
            gestures.release();
        }
        let _ = self.queue.flush();
    }
}

fn release_seat(seat: Seat) {
    drop(seat.pad);
    if let Some(inhibitor) = seat.inhibitor {
        inhibitor.destroy();
    }
    if seat.proxy.version() >= 5 {
        seat.proxy.release();
    }
}

fn lost_device(previous: &mut Capability, next: Capability) -> bool {
    let lost = *previous - next;
    *previous = next;
    lost.intersects(Capability::Pointer | Capability::Keyboard)
}

impl Dispatch<WlSeat, u32> for Devices {
    fn event(
        state: &mut Self,
        _: &WlSeat,
        event: SeatEvent,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let SeatEvent::Capabilities { capabilities } = event
            && let Some(seat) = state.seats.get_mut(id)
        {
            // Al desenchufar el ratón no siempre llega CursorLeft.
            state.release |= lost_device(
                &mut seat.capabilities,
                Capability::from_bits_truncate(capabilities.into()),
            );
        }
    }
}

delegate_noop!(Devices: Manager);

impl Dispatch<WlRegistry, ()> for Devices {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        match event {
            Event::Global {
                name,
                interface,
                version,
            } if interface == WlSeat::interface().name => {
                state.seats.insert(
                    name,
                    Seat {
                        proxy: registry.bind(name, version.min(5), q, name),
                        pad: None,
                        inhibitor: None,
                        capabilities: Capability::empty(),
                    },
                );
            }
            Event::Global {
                name, interface, ..
            } if interface == Manager::interface().name => {
                state.manager = Some((name, registry.bind(name, 1, q, ())));
            }
            Event::Global {
                name,
                interface,
                version,
            } if interface == Gestures::interface().name && version >= 2 => {
                state.gestures = Some((name, registry.bind(name, 2, q, ())));
            }
            Event::GlobalRemove { name } => {
                if let Some(seat) = state.seats.remove(&name) {
                    release_seat(seat);
                    state.release = true;
                } else if let Some((_, manager)) = state.manager.take_if(|(id, _)| *id == name) {
                    manager.destroy();
                    state.release = true;
                } else if let Some((_, gestures)) = state.gestures.take_if(|(id, _)| *id == name) {
                    gestures.release();
                }
            }
            _ => (),
        }
    }
}

impl Dispatch<Inhibitor, ()> for Devices {
    fn event(
        state: &mut Self,
        _: &Inhibitor,
        event: InhibitEvent,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, InhibitEvent::Inactive) {
            eprintln!("Wayland ha recuperado los atajos locales.");
            state.release = true;
        }
    }
}

// La superficie de winit es ajena a esta cola. Comparar el id de protocolo
// en la misma conexión y descartar cualquier secuencia interrumpida.
struct Pad {
    pointer: WlPointer,
    swipe: Swipe,
    motion: Option<(f64, f64)>,
}

impl Drop for Pad {
    fn drop(&mut self) {
        self.swipe.destroy();
        if self.pointer.version() >= 3 {
            self.pointer.release();
        }
    }
}

fn downward((x, y): (f64, f64), cancelled: i32) -> bool {
    cancelled == 0 && y >= 200. && y > x.abs()
}

// Winit ya entrega el movimiento y los botones. Este puntero solo pide gestos.
delegate_noop!(Devices: ignore WlPointer);
delegate_noop!(Devices: Gestures);

impl Dispatch<Swipe, u32> for Devices {
    fn event(
        state: &mut Self,
        proxy: &Swipe,
        event: SwipeEvent,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(pad) = state.seats.get_mut(id).and_then(|s| s.pad.as_mut()) else {
            return;
        };
        if *proxy != pad.swipe {
            return;
        }
        match event {
            SwipeEvent::Begin {
                surface, fingers, ..
            } => {
                pad.motion = (fingers == 3 && surface.id().protocol_id() == state.viewer)
                    .then_some((0., 0.));
            }
            SwipeEvent::Update { dx, dy, .. } => {
                if let Some((x, y)) = &mut pad.motion {
                    *x += dx;
                    *y += dy;
                }
            }
            SwipeEvent::End { cancelled, .. } => {
                state.minimize |= pad.motion.take().is_some_and(|m| downward(m, cancelled));
            }
            _ => (),
        }
    }
}

#[test]
fn only_a_completed_vertical_swipe_minimizes() {
    assert!(downward((15., 210.), 0));
    assert!(!downward((0., -240.), 0));
    assert!(!downward((0., 150.), 0));
    assert!(!downward((250., 240.), 0));
    assert!(!downward((0., 240.), 1));
}

#[test]
fn unplugging_only_the_mouse_also_releases_input() {
    let mut caps = Capability::empty();
    let both = Capability::Pointer | Capability::Keyboard;
    assert!(!lost_device(&mut caps, both));
    assert!(lost_device(&mut caps, Capability::Keyboard));
    assert!(!lost_device(&mut caps, Capability::Keyboard));
    assert!(lost_device(&mut caps, Capability::empty()));
}
