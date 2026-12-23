//! Cliente emisor de libei para teclado físico y puntero absoluto en DP-3.
use std::{
    ffi::{CStr, c_char, c_void},
    os::fd::{IntoRawFd, OwnedFd},
    ptr::{null, null_mut},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use protocol::{Kind, LEFT, MIDDLE, RIGHT, is_key};
use tokio::time::{sleep, timeout};

use super::{ORIGIN, SIZE};

enum Ei {}
enum Seat {}
enum Device {}
enum Event {}
enum Region {}

// ABI de libei.h (libei >= 1.4). Los eventos prestan sus dispositivos y regiones.
const ABSOLUTE: u32 = 1 << 1;
const KEYBOARD: u32 = 1 << 2;
const SCROLL: u32 = 1 << 4;
const BUTTON: u32 = 1 << 5;
const CAPS: [u32; 4] = [ABSOLUTE, BUTTON, KEYBOARD, SCROLL];
const DISCONNECT: u32 = 2;
const SEAT_ADDED: u32 = 3;
const SEAT_REMOVED: u32 = 4;
const DEVICE_REMOVED: u32 = 6;
const DEVICE_PAUSED: u32 = 7;
const DEVICE_RESUMED: u32 = 8;

#[link(name = "ei")]
unsafe extern "C" {
    fn ei_new_sender(data: *mut c_void) -> *mut Ei;
    fn ei_configure_name(ctx: *mut Ei, name: *const c_char);
    fn ei_setup_backend_fd(ctx: *mut Ei, fd: i32) -> i32;
    fn ei_unref(ctx: *mut Ei) -> *mut Ei;
    fn ei_dispatch(ctx: *mut Ei);
    fn ei_now(ctx: *mut Ei) -> u64;
    fn ei_get_event(ctx: *mut Ei) -> *mut Event;
    fn ei_event_get_type(event: *mut Event) -> u32;
    fn ei_event_get_seat(event: *mut Event) -> *mut Seat;
    fn ei_event_get_device(event: *mut Event) -> *mut Device;
    fn ei_event_unref(event: *mut Event) -> *mut Event;
    fn ei_seat_ref(seat: *mut Seat) -> *mut Seat;
    fn ei_seat_unref(seat: *mut Seat) -> *mut Seat;
    fn ei_seat_has_capability(seat: *mut Seat, cap: u32) -> bool;
    fn ei_seat_bind_capabilities(seat: *mut Seat, ...);
    fn ei_device_ref(device: *mut Device) -> *mut Device;
    fn ei_device_unref(device: *mut Device) -> *mut Device;
    fn ei_device_has_capability(device: *mut Device, cap: u32) -> bool;
    fn ei_device_get_region(device: *mut Device, index: usize) -> *mut Region;
    fn ei_region_get_x(region: *mut Region) -> u32;
    fn ei_region_get_y(region: *mut Region) -> u32;
    fn ei_region_get_width(region: *mut Region) -> u32;
    fn ei_region_get_height(region: *mut Region) -> u32;
    fn ei_region_get_mapping_id(region: *mut Region) -> *const c_char;
    fn ei_device_start_emulating(device: *mut Device, sequence: u32);
    fn ei_device_stop_emulating(device: *mut Device);
    fn ei_device_pointer_motion_absolute(device: *mut Device, x: f64, y: f64);
    fn ei_device_button_button(device: *mut Device, button: u32, press: bool);
    fn ei_device_keyboard_key(device: *mut Device, key: u32, press: bool);
    fn ei_device_scroll_discrete(device: *mut Device, x: i32, y: i32);
    fn ei_device_scroll_delta(device: *mut Device, x: f64, y: f64);
    fn ei_device_scroll_stop(device: *mut Device, x: bool, y: bool);
    fn ei_device_scroll_cancel(device: *mut Device, x: bool, y: bool);
    fn ei_device_frame(device: *mut Device, time: u64);
}

fn point(x: u16, y: u16) -> (f64, f64) {
    let pixel = |v, offset, size: i32| {
        f64::from(offset) + (f64::from(v) * f64::from(size - 1) / f64::from(u16::MAX)).round()
    };
    (pixel(x, ORIGIN.0, SIZE.0), pixel(y, ORIGIN.1, SIZE.1))
}

unsafe fn covers_monitor(device: *mut Device, mapping: Option<&str>) -> bool {
    // SAFETY: el evento retiene device y sus regiones durante este recorrido.
    unsafe {
        for i in 0.. {
            let region = ei_device_get_region(device, i);
            if region.is_null() {
                return false;
            }
            let origin = (
                ei_region_get_x(region) as i32,
                ei_region_get_y(region) as i32,
            );
            let size = (
                ei_region_get_width(region) as i32,
                ei_region_get_height(region) as i32,
            );
            if origin == ORIGIN && size == SIZE {
                let id = ei_region_get_mapping_id(region);
                if mapping
                    .is_none_or(|m| !id.is_null() && CStr::from_ptr(id).to_bytes() == m.as_bytes())
                {
                    return true;
                }
            }
        }
    }
    false
}

pub(super) struct Input {
    ctx: *mut Ei,
    // Una referencia por capacidad, en el orden de CAPS.
    devices: [*mut Device; 4],
    seat: *mut Seat,
    mapping: Option<String>,
    started: bool,
    held: Vec<u16>,
    scrolling: bool,
}

impl Input {
    pub(super) async fn connect(fd: OwnedFd, mapping: Option<String>) -> Result<Self> {
        // SAFETY: el contexto tiene propietario único y libei toma el FD incluso
        // si falla la conexión. Desde aquí Drop cubre también la cancelación.
        let mut input = unsafe {
            let ctx = ei_new_sender(null_mut());
            ensure!(!ctx.is_null(), "No se pudo crear el emisor EIS");
            let input = Self {
                ctx,
                devices: [null_mut(); 4],
                seat: null_mut(),
                mapping,
                started: false,
                held: Vec::new(),
                scrolling: false,
            };
            ei_configure_name(ctx, c"Vano".as_ptr());
            let result = ei_setup_backend_fd(ctx, fd.into_raw_fd());
            if result < 0 {
                return Err(std::io::Error::from_raw_os_error(-result)).context("Conectar a EIS");
            }
            input
        };
        timeout(Duration::from_secs(5), async {
            loop {
                input.dispatch()?;
                if input.ready() {
                    return Ok::<(), anyhow::Error>(());
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .context("EIS requiere movimiento absoluto en DP-3, botones, teclado y desplazamiento")??;
        for (i, device) in input.unique_devices().enumerate() {
            // SAFETY: cada dispositivo está reanudado y tiene referencia propia.
            unsafe { ei_device_start_emulating(device, i as u32 + 1) };
        }
        input.started = true;
        Ok(input)
    }

    fn ready(&self) -> bool {
        self.devices.iter().all(|dev| !dev.is_null())
    }

    fn unique_devices(&self) -> impl Iterator<Item = *mut Device> {
        self.devices.into_iter().enumerate().filter_map(|(i, dev)| {
            (!dev.is_null() && !self.devices[..i].contains(&dev)).then_some(dev)
        })
    }

    pub(super) fn dispatch(&mut self) -> Result<()> {
        let mut lost = false;
        // SAFETY: el contexto vive hasta Drop. Cada evento se suelta una vez
        // y cada campo de dispositivo conserva su propia referencia.
        unsafe {
            ei_dispatch(self.ctx);
            loop {
                let event = ei_get_event(self.ctx);
                if event.is_null() {
                    break;
                }
                match ei_event_get_type(event) {
                    SEAT_ADDED if self.seat.is_null() && !lost => {
                        let seat = ei_event_get_seat(event);
                        if CAPS.iter().all(|&cap| ei_seat_has_capability(seat, cap)) {
                            ei_seat_bind_capabilities(
                                seat,
                                ABSOLUTE,
                                BUTTON,
                                KEYBOARD,
                                SCROLL,
                                null::<c_void>(),
                            );
                            self.seat = ei_seat_ref(seat);
                        }
                    }
                    SEAT_REMOVED if ei_event_get_seat(event) != self.seat => {}
                    DISCONNECT | SEAT_REMOVED => {
                        lost = true;
                        self.forget(null_mut());
                    }
                    DEVICE_RESUMED if !self.started && !lost => {
                        let dev = ei_event_get_device(event);
                        let absolute = ei_device_has_capability(dev, ABSOLUTE);
                        if !absolute || covers_monitor(dev, self.mapping.as_deref()) {
                            for (slot, cap) in self.devices.iter_mut().zip(CAPS) {
                                if slot.is_null() && ei_device_has_capability(dev, cap) {
                                    *slot = ei_device_ref(dev);
                                }
                            }
                        }
                    }
                    DEVICE_PAUSED | DEVICE_REMOVED => {
                        let dev = ei_event_get_device(event);
                        if self.devices.contains(&dev) {
                            lost = true;
                            self.forget(dev);
                        }
                    }
                    _ => {}
                }
                ei_event_unref(event);
            }
        }
        ensure!(!lost, "EIS suspendió o retiró el control remoto");
        Ok(())
    }

    fn forget(&mut self, device: *mut Device) {
        for slot in &mut self.devices {
            if !slot.is_null() && (device.is_null() || *slot == device) {
                // SAFETY: una referencia por capacidad, aun si coinciden.
                *slot = unsafe { ei_device_unref(*slot) };
            }
        }
    }

    fn transition(&self, code: u16, press: bool) {
        let [_, buttons, keyboard, _] = self.devices;
        let device = if is_key(code) { keyboard } else { buttons };
        // Al cerrar puede haberse revocado solo uno de los dispositivos.
        if device.is_null() {
            return;
        }
        // SAFETY: solo se llama durante la emulación y con códigos evdev válidos.
        unsafe {
            if is_key(code) {
                ei_device_keyboard_key(device, code.into(), press);
            } else {
                ei_device_button_button(device, code.into(), press);
            }
            ei_device_frame(device, ei_now(self.ctx));
        }
    }

    pub(super) fn send(&mut self, x: u16, y: u16, kind: Kind) -> Result<()> {
        ensure!(self.ready(), "EIS sin dispositivos de entrada");
        if let Kind::Down(code) | Kind::Up(code) = kind {
            ensure!(
                is_key(code) || matches!(code, LEFT | RIGHT | MIDDLE),
                "Código evdev inválido"
            );
            let index = self.held.iter().position(|&c| c == code);
            match (kind, index) {
                (Kind::Down(_), None) => {
                    // Acotar la ráfaga de liberaciones que Drop debe enviar sin esperar.
                    ensure!(self.held.len() < 64, "Demasiadas pulsaciones simultáneas");
                    self.held.push(code);
                }
                (Kind::Up(_), Some(i)) => {
                    self.held.remove(i);
                }
                _ => return Ok(()),
            }
        }
        let [motion, _, _, scroll] = self.devices;
        // SAFETY: Portal comprueba la vigencia antes de cada envío. Cada
        // acción se dirige al dispositivo que concedió la capacidad.
        unsafe {
            if kind == Kind::Move || kind.anchors_pointer() {
                let (x, y) = point(x, y);
                ei_device_pointer_motion_absolute(motion, x, y);
                ei_device_frame(motion, ei_now(self.ctx));
            }
            match kind {
                Kind::Down(code) => self.transition(code, true),
                Kind::Up(code) => self.transition(code, false),
                Kind::Wheel(dx, dy) => {
                    ei_device_scroll_discrete(scroll, dx.into(), dy.into());
                    ei_device_frame(scroll, ei_now(self.ctx));
                }
                Kind::Scroll(dx, dy) => {
                    self.scrolling = true;
                    ei_device_scroll_delta(scroll, f64::from(dx) / 16., f64::from(dy) / 16.);
                    ei_device_frame(scroll, ei_now(self.ctx));
                }
                Kind::ScrollStop if self.scrolling => {
                    self.scrolling = false;
                    ei_device_scroll_stop(scroll, true, true);
                    ei_device_frame(scroll, ei_now(self.ctx));
                }
                Kind::Text(_) => anyhow::bail!("texto fuera del canal autorizado"),
                Kind::Move | Kind::Hold | Kind::ScrollStop | Kind::Surface(_) => {}
            }
        }
        Ok(())
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: descartar primero los dispositivos suspendidos o retirados.
        // En los restantes deshacer los acordes en orden inverso. Si se
        // retiró un dispositivo o se saturó el socket queda cerrar el contexto.
        unsafe {
            if self.started {
                let _ = self.dispatch();
                let [_, _, _, scroll] = self.devices;
                if self.scrolling && !scroll.is_null() {
                    ei_device_scroll_cancel(scroll, true, true);
                    ei_device_frame(scroll, ei_now(self.ctx));
                }
                for &code in self.held.iter().rev() {
                    self.transition(code, false);
                }
                for device in self.unique_devices() {
                    ei_device_stop_emulating(device);
                }
            }
            self.forget(null_mut());
            if !self.seat.is_null() {
                ei_seat_unref(self.seat);
            }
            ei_unref(self.ctx);
        }
    }
}

#[test]
fn corners_never_cross_the_monitor_boundary() {
    assert_eq!(point(0, 0), (2560., 0.));
    assert_eq!(point(0, u16::MAX), (2560., 1439.));
    assert_eq!(point(u16::MAX, 0), (5119., 0.));
    assert_eq!(point(u16::MAX, u16::MAX), (5119., 1439.));
    assert_eq!(point(32768, 32768), (3840., 720.));
}
