mod gestures;
mod microphone;
mod shortcuts;

use crate::{
    display::Display,
    input::{Viewport, changed},
};
use anyhow::{Context, Result, ensure};
use media::decoder::Picture;
use protocol::{Input, Kind, LEFT, MIDDLE, Panel, RIGHT, is_key};
use shortcuts::Shortcuts;
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    },
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    event::{ElementState, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
    platform::{
        pump_events::{EventLoopExtPumpEvents, PumpStatus},
        scancode::PhysicalKeyExtScancode,
        wayland::{EventLoopBuilderExtWayland, WindowAttributesExtWayland},
    },
    window::{Fullscreen, Window, WindowId},
};

const TITLE: &str = "Vano · Ctrl+Alt+Q para salir";

pub struct Viewer {
    // El orden de los campos destruye Vulkan y la ventana antes de que el
    // bucle de eventos pueda soltar la última conexión con Wayland.
    app: App,
    event_loop: EventLoop<()>,
    closed: bool,
}

#[derive(Default)]
struct App {
    // Los proxies prestados se sueltan antes que la superficie de winit.
    shortcuts: Option<Shortcuts>,
    display: Option<Display>,
    error: Option<anyhow::Error>,
    shown: Option<Viewport>,
    retry: Option<Instant>,
    cursor: Option<(f64, f64)>,
    focused: bool,
    occluded: bool,
    audio: Arc<AtomicU16>,
    sound_muted: bool,
    microphone_muted: bool,
    camera_muted: bool,
    camera: transport::voice::Switch,
    microphone: transport::voice::Switch,
    device_notice: Option<&'static str>,
    visibility_notified: bool,
    last_audio: u16,
    modifiers: ModifiersState,
    scrolling: Option<Instant>,
    held: BTreeSet<u16>,
    position: (u16, u16),
    hold: Option<Instant>,
    seq: u64,
    edge: u64,
    events: VecDeque<Input>,
}

impl App {
    fn first_frame(&mut self) -> bool {
        self.active() && !std::mem::replace(&mut self.visibility_notified, true)
    }

    fn reset_input(&mut self) {
        self.shown = None;
        self.audio.store(0, Ordering::Release);
        self.audio = Arc::default();
        self.microphone = transport::voice::Switch::default();
        self.camera = transport::voice::Switch::default();
        self.last_audio = 0;
        self.held.clear();
        self.events.clear();
        self.hold = None;
        self.edge = 0;
        self.seq = 0;
        self.scrolling = None;
    }

    fn active(&self) -> bool {
        self.focused && !self.occluded && self.shown.is_some()
    }

    fn update_audio(&mut self) -> Result<()> {
        let active = self.active();
        if active != (self.audio.load(Ordering::Relaxed) != 0) {
            // Silenciar aquí, sin esperar al envío de las liberaciones ni
            // al viaje de ida y vuelta. La nueva generación excluye UDP viejo.
            let id = if active {
                self.last_audio = self
                    .last_audio
                    .max(1)
                    .checked_add(1)
                    .context("demasiadas pausas")?;
                self.last_audio
            } else {
                0
            };
            self.audio.store(id, Ordering::Release);
            self.push(Kind::Surface(id));
            self.microphone.set(active && !self.microphone_muted);
            self.camera.set(active && !self.camera_muted);
        }
        Ok(())
    }

    fn update_shortcuts(&mut self) -> Result<()> {
        let capture = self.active();
        if let Some(shortcuts) = &mut self.shortcuts {
            let (release, minimize) = shortcuts.update(capture)?;
            if minimize && capture {
                // Bloquear la entrada antes de que el compositor confirme el cambio.
                self.focus(false);
                if let Some(display) = &self.display {
                    display.window.set_minimized(true);
                }
            } else if release {
                self.release_all();
            }
        }
        self.update_audio()
    }

    fn focus(&mut self, focused: bool) {
        self.focused = focused;
        if focused {
            self.retry = Some(Instant::now());
        } else {
            self.modifiers = ModifiersState::empty();
            self.release_all();
            self.shown = None;
        }
    }

    fn push(&mut self, kind: Kind) {
        if self.error.is_some() || !changed(&mut self.held, kind) {
            return;
        }
        if self.held.is_empty() {
            self.hold = None;
        } else if self.hold.is_none() || kind == Kind::Hold {
            self.hold = Some(Instant::now());
        }
        if kind == Kind::Move && self.events.back().is_some_and(|i| i.kind == Kind::Move) {
            self.events.pop_back();
        }
        // Durante la confirmación de Ctrl+V se siguen recibiendo eventos
        // de rueda y ratón. Admitir una ráfaga sin dejar crecer la cola.
        if self.events.len() >= 512 {
            self.error = Some(anyhow::anyhow!("entrada sin progreso"));
            return;
        }
        self.seq += 1;
        if kind.orders_motion() {
            self.edge = self.seq;
        }
        self.events.push_back(Input {
            after: if kind == Kind::Move { self.edge } else { 0 },
            sequence: self.seq,
            x: self.position.0,
            y: self.position.1,
            kind,
        });
    }

    fn exit_chord(&self, key: PhysicalKey, state: ElementState) -> bool {
        self.focused
            && state.is_pressed()
            && key == KeyCode::KeyQ
            && self.modifiers == (ModifiersState::CONTROL | ModifiersState::ALT)
    }

    fn key(&mut self, key: PhysicalKey, state: ElementState) {
        if let Some(body) = self.device_chord(key, state) {
            self.device_notice = Some(body);
            return;
        }
        if self.active()
            && let Some(code) = key
                .to_scancode()
                .and_then(|v| u16::try_from(v).ok())
                .filter(|&v| is_key(v))
        {
            self.push(if state.is_pressed() {
                Kind::Down(code)
            } else {
                Kind::Up(code)
            });
        }
    }

    fn wheel(&mut self, delta: MouseScrollDelta, phase: TouchPhase, scale: f64) {
        // Winit invierte ambos ejes de Wayland y convierte el panel a píxeles físicos.
        match delta {
            MouseScrollDelta::LineDelta(x, y) => {
                self.stop_scroll();
                let steps = |n: f32| (-120.0 * n).round() as i16;
                let pair = (steps(x), steps(y));
                if pair != (0, 0) {
                    self.push(Kind::Wheel(pair.0, pair.1));
                }
            }
            MouseScrollDelta::PixelDelta(p) => {
                let units = |n: f64| (-16.0 * n / scale).round() as i16;
                let pair = (units(p.x), units(p.y));
                if pair != (0, 0) {
                    self.scrolling = Some(Instant::now());
                    self.push(Kind::Scroll(pair.0, pair.1));
                }
            }
        }
        if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.stop_scroll();
        }
    }

    fn stop_scroll(&mut self) {
        if self.scrolling.take().is_some() {
            self.push(Kind::ScrollStop);
        }
    }

    fn tick(&mut self, now: Instant) {
        // Algunas ruedas continuas no producen un evento de fin de gesto.
        if self
            .scrolling
            .is_some_and(|last| now.duration_since(last) >= Duration::from_millis(200))
        {
            self.stop_scroll();
        }
        if self
            .hold
            .is_some_and(|last| now.duration_since(last) >= Duration::from_millis(100))
        {
            self.push(Kind::Hold);
        }
    }

    // Wayland no repite la posición al recuperar el foco. Recalcularla al
    // pulsar o girar la rueda, sin enviar movimiento al entrar en foco.
    fn pointer(&mut self, moving: bool) -> bool {
        let (Some(view), Some((mut x, mut y))) = (self.shown, self.cursor) else {
            return false;
        };
        if !self.active() {
            return false;
        }
        if let Some(d) = &self.display {
            let size = d.window.inner_size();
            if size.width == 0 || size.height == 0 {
                self.leave();
                return false;
            }
            x *= f64::from(view.size.0) / f64::from(size.width);
            y *= f64::from(view.size.1) / f64::from(size.height);
        }
        let point = view.normalize(x, y);
        if let Some(d) = &self.display {
            d.window.set_cursor_visible(point.is_none());
        }
        if point.is_none() {
            self.stop_scroll();
        }
        // Durante un arrastre, el borde retiene el puntero. La banda nunca
        // inicia gestos, pero sí recibe la liberación del botón ya pulsado.
        let target = point.or_else(|| {
            if ![LEFT, RIGHT, MIDDLE].iter().any(|b| self.held.contains(b)) {
                return None;
            }
            let [l, t, r, b] = view.bounds.map(f64::from);
            view.normalize(x.clamp(l, (r - 1.).max(l)), y.clamp(t, (b - 1.).max(t)))
        });
        if let Some(target) = target {
            self.position = target;
            if moving {
                self.push(Kind::Move);
            }
        }
        point.is_some()
    }

    fn button(&mut self, code: u16, state: ElementState) {
        let inside = self.pointer(false);
        if !state.is_pressed() {
            self.push(Kind::Up(code));
        } else if inside {
            self.push(Kind::Down(code));
        }
    }

    fn leave(&mut self) {
        self.stop_scroll();
        for button in [LEFT, RIGHT, MIDDLE] {
            self.push(Kind::Up(button));
        }
        if let Some(d) = &self.display {
            d.window.set_cursor_visible(true)
        }
    }

    fn release_all(&mut self) {
        self.leave();
        for code in self.held.clone() {
            self.push(Kind::Up(code));
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.display.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_name("vano", "vano")
            .with_title(TITLE)
            .with_fullscreen(Some(Fullscreen::Borderless(None)));
        match events
            .create_window(attrs)
            .map_err(anyhow::Error::from)
            .and_then(Display::new)
            .and_then(|display| {
                // SAFETY: App conserva la ventana y Viewer su conexión hasta
                // después de destruir Shortcuts, incluso ante un error.
                self.shortcuts = Some(unsafe { Shortcuts::new(&display.window)? });
                Ok(display)
            }) {
            Ok(display) => {
                self.display = Some(display);
                eprintln!("{TITLE}");
            }
            Err(e) => {
                self.error = Some(e);
                events.exit()
            }
        }
    }
    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => events.exit(),
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if !event.repeat => {
                if self.exit_chord(event.physical_key, event.state) {
                    events.exit();
                } else {
                    self.key(event.physical_key, event.state);
                }
            }
            WindowEvent::Focused(focused) => self.focus(focused),
            WindowEvent::Occluded(occluded) => {
                self.occluded = occluded;
                if occluded {
                    self.release_all();
                    self.shown = None;
                } else {
                    self.retry = Some(Instant::now());
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor = None;
                self.leave();
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.release_all();
                self.cursor = None;
                self.shown = None;
                self.retry = Some(Instant::now());
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = Some((position.x, position.y));
                self.pointer(true);
            }
            WindowEvent::MouseInput { button, state, .. } => {
                let code = match button {
                    MouseButton::Left => LEFT,
                    MouseButton::Right => RIGHT,
                    MouseButton::Middle => MIDDLE,
                    _ => return,
                };
                self.button(code, state);
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                if self.pointer(false)
                    && let Some(display) = &self.display
                {
                    self.wheel(delta, phase, display.window.scale_factor());
                }
            }
            _ => (),
        }
    }
}

impl Viewer {
    pub fn window(&self) -> Option<std::sync::Weak<Window>> {
        self.app.display.as_ref().map(|d| Arc::downgrade(&d.window))
    }

    pub fn configure(&mut self, microphone: bool, camera: bool, sound: bool) {
        self.app.microphone_muted = !microphone;
        self.app.camera_muted = !camera;
        self.app.sound_muted = !sound;
    }

    pub fn new() -> Result<Self> {
        let mut event_loop = EventLoop::builder().with_wayland().build()?;
        let mut app = App::default();
        let status = event_loop.pump_app_events(Some(Duration::ZERO), &mut app);
        if let Some(e) = app.error.take() {
            return Err(e);
        }
        ensure!(matches!(status, PumpStatus::Continue), "se cerró el visor");
        Ok(Self {
            app,
            event_loop,
            closed: false,
        })
    }

    pub fn connected(
        &mut self,
        hint: Option<session::GestureHint>,
        fallback: impl FnOnce(&'static str) + Send + 'static,
    ) {
        if self.app.first_frame() {
            gestures::start(hint, fallback);
        }
    }

    pub fn reset_input(&mut self) {
        self.app.reset_input();
    }

    pub fn audio(&self) -> Option<Arc<AtomicU16>> {
        // La generación de la superficie también gobierna los sensores. Silenciar
        // únicamente el reproductor sin cambiar la actividad del escritorio.
        (!self.app.sound_muted).then(|| self.app.audio.clone())
    }

    pub fn backend(&self) -> media::decoder::Backend {
        self.app
            .display
            .as_ref()
            .map_or(media::decoder::Backend::Cpu, |d| d.backend)
    }

    pub fn panel(&mut self) -> Result<Panel> {
        // Antes de wl_surface.enter no sabemos a qué salida asignó KWin la
        // ventana. Presentar un fondo sin activar la entrada ni los atajos.
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut wait = Duration::ZERO;
        let mut mapped = false;
        loop {
            ensure!(self.pump_for(wait)?.is_some(), "se cerró el visor");
            let display = self.app.display.as_mut().context("ventana no disponible")?;
            let window = &display.window;
            if let Some(monitor) = window.current_monitor()
                && (window.scale_factor() != 1. || monitor.scale_factor() == 1.)
            {
                let size = monitor.size();
                let refresh = monitor
                    .refresh_rate_millihertz()
                    .context("salida sin refresco")?;
                // wl_output.scale es entero. La superficie recibe la escala
                // fraccionaria en unidades de 1/120, incluso en Plasma.
                let scale = (window.scale_factor() * 100.).round() as u16;
                let panel = Panel::new(size.width, size.height, scale, refresh)?;
                eprintln!(
                    "Visor {}×{}, escala {scale} %, {refresh} mHz",
                    size.width, size.height
                );
                return Ok(panel);
            }
            ensure!(
                Instant::now() < deadline,
                "Wayland no asignó una salida al visor"
            );
            if !mapped {
                mapped = display.draw(None)?.is_some();
            }
            wait = Duration::from_millis(10);
        }
    }

    pub fn pump(&mut self) -> Result<Option<&mut VecDeque<Input>>> {
        self.pump_for(Duration::ZERO)
    }

    fn pump_for(&mut self, wait: Duration) -> Result<Option<&mut VecDeque<Input>>> {
        // Un cierre recibido al preparar el primer cuadro también es definitivo.
        if self.closed {
            return Ok(None);
        }
        let status = self.event_loop.pump_app_events(Some(wait), &mut self.app);
        self.closed = !matches!(status, PumpStatus::Continue);
        if !self.closed {
            self.app.update_shortcuts()?;
            self.app.tick(Instant::now());
        }
        if let Some(error) = self.app.error.take() {
            return Err(error);
        }
        Ok((!self.closed).then_some(&mut self.app.events))
    }

    pub fn needs_redraw(&self) -> bool {
        self.app.focused
            && !self.app.occluded
            && self.app.retry.is_some_and(|t| t <= Instant::now())
    }
    pub fn draw(&mut self, picture: &Picture<'_>) -> Result<bool> {
        // Vaciar entrada pendiente de la espera del permiso sin un cuadro visible.
        let visible = self.app.shown.is_some();
        if !visible && self.pump()?.is_none() {
            return Ok(false);
        }
        // Seguir decodificando en segundo plano. Una superficie minimizada
        // puede no recibir callbacks de presentación hasta volver al frente.
        if self.app.occluded || !self.app.focused {
            return Ok(false);
        }
        self.app.shown = self
            .app
            .display
            .as_mut()
            .context("ventana todavía no disponible")?
            .draw(Some(picture))?;
        if self.app.shown.is_some() != visible {
            self.app.update_shortcuts()?;
        }
        if self.app.shown.is_none() {
            self.app.release_all();
            self.app.retry = Some(Instant::now() + Duration::from_millis(100));
            return Ok(false);
        }
        self.app.retry = None;
        Ok(true)
    }
}

#[test]
fn visibility_notice_only_on_the_first_visible_frame() {
    let mut app = App::default();
    let view = Viewport::new((1920, 1080), (1920, 1080));
    app.focus(true);
    assert!(!app.first_frame());
    app.shown = Some(view);
    assert!(app.first_frame());
    assert!(!app.first_frame());
    app.reset_input();
    app.shown = Some(view);
    assert!(!app.first_frame());
}

#[test]
fn refocus_accepts_a_stationary_click_and_drag_stops_at_the_edge() {
    use ElementState::{Pressed, Released};
    let mut app = App {
        shown: Some(Viewport::new((2880, 1800), (2560, 1440))),
        cursor: Some((160., 180.)),
        ..App::default()
    };
    app.release_all();
    app.pointer(true);
    app.button(LEFT, Pressed);
    assert!(app.events.is_empty());
    app.focused = true;
    app.button(LEFT, Pressed);
    app.key(PhysicalKey::Code(KeyCode::ShiftLeft), Pressed);
    app.cursor = Some((2840., 1700.));
    app.pointer(true);
    app.button(RIGHT, Pressed);
    app.button(LEFT, Released);
    assert_eq!(
        app.events.iter().map(|e| e.kind).collect::<Vec<_>>(),
        [Kind::Down(LEFT), Kind::Down(42), Kind::Move, Kind::Up(LEFT)]
    );
    assert_eq!(app.events[2].after, 2);
    assert_eq!((app.events[3].x, app.events[3].y), (65535, 65535));
}

#[test]
fn moving_after_a_release_identifies_the_right_click() {
    let mut app = App::default();
    app.push(Kind::Move);
    app.push(Kind::Down(LEFT));
    app.push(Kind::Move);
    app.push(Kind::Hold);
    app.push(Kind::Move);
    app.push(Kind::Up(RIGHT)); // No inventar una liberación.
    app.leave();
    app.push(Kind::Move);
    app.push(Kind::Move);
    let events: Vec<_> = app.events.iter().map(|e| (e.sequence, e.after)).collect();
    assert_eq!(
        events,
        [(1, 0), (2, 0), (3, 2), (4, 0), (5, 2), (6, 0), (8, 6)]
    );
}

#[test]
fn focus_loss_releases_chord_and_buttons_once() {
    let mut app = App {
        focused: true,
        ..App::default()
    };
    let ctrl = PhysicalKey::Code(KeyCode::ControlLeft);
    app.key(ctrl, ElementState::Pressed); // aún sin vídeo
    assert!(app.events.is_empty());
    app.shown = Some(Viewport::new((2880, 1800), (2880, 1800)));
    app.key(ctrl, ElementState::Pressed);
    app.key(ctrl, ElementState::Pressed);
    app.key(PhysicalKey::Code(KeyCode::Escape), ElementState::Pressed);
    app.push(Kind::Down(RIGHT));
    app.push(Kind::Down(MIDDLE));
    app.leave();
    assert!(app.hold.is_some());
    app.release_all();
    app.release_all();
    assert!(app.hold.is_none());
    assert_eq!(
        app.events.iter().map(|e| e.kind).collect::<Vec<_>>(),
        [
            Kind::Down(29),
            Kind::Down(1),
            Kind::Down(RIGHT),
            Kind::Down(MIDDLE),
            Kind::Up(RIGHT),
            Kind::Up(MIDDLE),
            Kind::Up(1),
            Kind::Up(29)
        ]
    );
}

#[test]
fn sound_follows_presented_frames_and_releases_before_pause() -> Result<()> {
    let view = Viewport::new((1920, 1080), (1920, 1080));
    let mut app = App::default();
    let active = app.audio.clone();
    app.focus(true);
    app.update_shortcuts()?;
    assert!(app.events.is_empty());
    app.shown = Some(view);
    app.update_shortcuts()?;
    assert_eq!(active.load(Ordering::Acquire), 2);
    app.push(Kind::Down(LEFT));
    app.focus(false);
    app.update_shortcuts()?;
    assert_eq!(active.load(Ordering::Acquire), 0);
    app.update_shortcuts()?;
    app.focus(true);
    app.update_shortcuts()?;
    assert_eq!(active.load(Ordering::Acquire), 0);
    app.shown = Some(view);
    app.update_shortcuts()?;
    assert_eq!(active.load(Ordering::Acquire), 3);
    assert_eq!(
        app.events.iter().map(|e| e.kind).collect::<Vec<_>>(),
        [
            Kind::Surface(2),
            Kind::Down(LEFT),
            Kind::Up(LEFT),
            Kind::Surface(0),
            Kind::Surface(3)
        ]
    );
    app.occluded = true;
    app.update_shortcuts()?;
    assert_eq!(active.load(Ordering::Acquire), 0);
    Ok(())
}

#[test]
fn minimizing_stops_hold_and_waits_for_a_visible_frame_to_resume() {
    use ElementState::{Pressed, Released};
    let view = Viewport::new((2880, 1800), (2880, 1800));
    let mut app = App {
        focused: true,
        shown: Some(view),
        cursor: Some((800., 450.)),
        ..App::default()
    };
    let shift = PhysicalKey::Code(KeyCode::ShiftLeft);
    app.key(shift, Pressed);
    app.button(LEFT, Pressed);
    app.tick(Instant::now() + Duration::from_millis(120));
    app.focus(false);
    assert!(app.hold.is_none());
    assert!(app.held.is_empty());
    assert_eq!(
        app.events.drain(..).map(|i| i.kind).collect::<Vec<_>>(),
        [
            Kind::Down(42),
            Kind::Down(LEFT),
            Kind::Hold,
            Kind::Up(LEFT),
            Kind::Up(42)
        ]
    );

    app.focus(false);
    app.key(shift, Released);
    app.key(PhysicalKey::Code(KeyCode::KeyZ), Pressed);
    app.button(LEFT, Released);
    app.button(RIGHT, Pressed);
    assert!(!app.pointer(true));
    app.tick(Instant::now() + Duration::from_secs(1));
    app.focus(true);
    app.key(shift, Pressed);
    assert!(app.events.is_empty());
    app.shown = Some(view);
    app.key(shift, Pressed);
    assert_eq!(app.events.pop_front().unwrap().kind, Kind::Down(42));
}

#[test]
fn compositor_shortcuts_require_visible_focused_video() {
    use ElementState::Pressed;
    let mut app = App {
        shown: Some(Viewport::new((2880, 1800), (2880, 1800))),
        ..App::default()
    };
    let meta = PhysicalKey::Code(KeyCode::SuperLeft);
    app.key(meta, Pressed);
    app.focused = true;
    app.occluded = true;
    app.key(meta, Pressed);
    assert!(app.events.is_empty());
    app.occluded = false;
    app.key(meta, Pressed);
    app.key(PhysicalKey::Code(KeyCode::AltLeft), Pressed);
    app.key(PhysicalKey::Code(KeyCode::Tab), Pressed);
    assert_eq!(app.held, BTreeSet::from([125, 56, 15]));

    let q = PhysicalKey::Code(KeyCode::KeyQ);
    app.modifiers = ModifiersState::CONTROL;
    assert!(!app.exit_chord(q, Pressed));
    app.modifiers |= ModifiersState::SHIFT | ModifiersState::ALT;
    assert!(!app.exit_chord(q, Pressed));
    app.modifiers = ModifiersState::CONTROL | ModifiersState::ALT;
    assert!(app.exit_chord(q, Pressed));
    assert!(!app.exit_chord(q, ElementState::Released));
    assert!(!app.exit_chord(PhysicalKey::Code(KeyCode::Escape), Pressed));
    app.focused = false;
    assert!(!app.exit_chord(q, Pressed));
}

#[test]
fn scroll_stops_once_on_pause_focus_loss_or_source_change() {
    use winit::dpi::PhysicalPosition;
    let mut app = App::default();
    let pixel = MouseScrollDelta::PixelDelta(PhysicalPosition::new(0., 1.));
    app.wheel(pixel, TouchPhase::Moved, 1.);
    let last = app.scrolling.unwrap();
    app.tick(last + Duration::from_millis(199));
    assert!(app.scrolling.is_some());
    app.tick(last + Duration::from_millis(200));
    app.wheel(pixel, TouchPhase::Moved, 1.);
    app.release_all();
    app.release_all();
    app.wheel(pixel, TouchPhase::Moved, 1.);
    app.wheel(MouseScrollDelta::LineDelta(1., 0.), TouchPhase::Moved, 1.);
    let scroll = Kind::Scroll(0, -16);
    let stop = Kind::ScrollStop;
    let wheel = Kind::Wheel(-120, 0);
    let kinds: Vec<_> = app.events.iter().map(|event| event.kind).collect();
    assert_eq!(kinds, [scroll, stop, scroll, stop, scroll, stop, wheel]);
}

#[test]
fn scroll_direction_precision_and_scale() {
    use winit::dpi::PhysicalPosition;
    let mut app = App::default();
    app.wheel(
        MouseScrollDelta::LineDelta(0.25, -1.),
        TouchPhase::Moved,
        1.4,
    );
    app.wheel(
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(1.4, -0.7)),
        TouchPhase::Ended,
        1.4,
    );
    assert_eq!(
        app.events.iter().map(|e| e.kind).collect::<Vec<_>>(),
        [
            Kind::Wheel(-30, 120),
            Kind::Scroll(-16, 8),
            Kind::ScrollStop
        ]
    );
}
