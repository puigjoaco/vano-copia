//! El proceso conserva una sola conexión. No guarda referencias a la Activity.
mod audio;
mod clipboard;
mod gesture;
mod jni_api;
mod keyboard;
mod profiles;

use anyhow::{Context, Result, ensure};
use gesture::Gesture;
use protocol::{Geometry, Input, Kind, MOBILE};
use quinn::ConnectionError;
use session::{Installation, Role};
use std::{
    collections::BTreeSet,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::{LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};
use transport::{Link, Mode, Pending, Route};

type Action = (Kind, u16, u16);
type Frame = transport::video::Ready;

#[derive(Default)]
struct App {
    status: String,
    established: bool,
    running: Option<Running>,
    pad: Gesture,
    keyboard: keyboard::Keyboard,
    clipboard: Option<clipboard::Clipboard>,
    surface: u16,
    audio: u16,
    microphone: bool,
    camera: Option<transport::camera::Capture>,
    camera_enabled: bool,
    camera_consent: transport::voice::Switch,
    consent: transport::voice::Switch,
    visible: bool,
    presented: bool,
    held: BTreeSet<u16>,
    heartbeat: Option<Instant>,
    rtt: u128,
    last_packet: Option<Instant>,
}
struct Running {
    actions: mpsc::Sender<Action>,
    frames: mpsc::Receiver<Frame>,
    confirm: Option<oneshot::Sender<()>>,
    stop: Option<oneshot::Sender<()>>,
}

static APP: LazyLock<Mutex<App>> = LazyLock::new(Mutex::default);

fn app() -> MutexGuard<'static, App> {
    APP.lock().unwrap_or_else(|e| e.into_inner())
}

impl App {
    fn retry_link(&self, automatic: bool) -> bool {
        automatic && self.established
    }

    fn send(&mut self, action: Action) {
        match action.0 {
            Kind::Down(key) => {
                self.held.insert(key);
            }
            Kind::Up(key) => {
                self.held.remove(&key);
            }
            _ => {}
        }
        if let Some(run) = &self.running
            && run.actions.try_send(action).is_err()
        {
            self.stop("error");
        }
    }

    fn stop(&mut self, reason: &str) {
        self.clipboard = None;
        self.camera = None;
        self.consent.set(false);
        self.camera_consent.set(false);
        self.visible = false;
        self.audio = 0;
        self.pad.event(3, 0, 0., 0., 0);
        if let Some(run) = &mut self.running
            && let Some(stop) = run.stop.take()
        {
            self.status = match reason {
                "error" => "failing",
                "network" => "switching",
                _ => "closing",
            }
            .into();
            let _ = stop.send(());
        } else if reason == "closing" {
            // Cancelar también gana entre el cierre del enlace y el siguiente
            // sondeo de la Activity (aún puede mostrar la pantalla anterior).
            match self.status.as_str() {
                "switching" => self.status = "closing".into(),
                "reconnect" | "handoff" | "offline" => self.status = "idle".into(),
                _ => (),
            }
        }
    }

    fn touch(&mut self, action: i32, id: i32, x: f32, y: f32, ms: u64) {
        if action == 3 || (self.visible && self.presented) {
            let (px, py) = self.pad.position();
            if action == 3 {
                self.heartbeat = None;
                self.keyboard.cancel();
                for code in self.held.clone() {
                    if protocol::is_key(code) {
                        self.send((Kind::Up(code), px, py));
                    }
                }
            } else if action == 0 {
                self.keyboard.pointer_contact();
            } else if action == 4
                && self
                    .running
                    .as_ref()
                    .is_none_or(|r| r.actions.capacity() >= 96.min(r.actions.max_capacity()))
            {
                // Reservar sitio para toques, Hold y el cambio de superficie
                // si el teclado espera que la torre confirme un pegado.
                for event in self.keyboard.drain() {
                    self.send((event, px, py));
                }
            }
            // Solo el hilo de UI con foco renueva la concesión.
            if action == 4
                && self
                    .heartbeat
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
            {
                self.heartbeat = Some(Instant::now());
                if !self.held.is_empty() {
                    self.send((Kind::Hold, 0, 0));
                }
            }
            for event in self.pad.event(action, id, x, y, ms) {
                self.send(event);
            }
        }
    }

    fn waiting(&self, now: Instant) -> bool {
        self.audio != 0
            && self.last_packet.is_some_and(|last| {
                now.saturating_duration_since(last) >= Duration::from_millis(550)
            })
    }

    fn set_microphone(&mut self, enabled: bool) {
        self.microphone = enabled;
        self.consent.set(enabled && self.visible);
    }

    fn invalidate_video(&mut self) {
        self.consent.set(false);
        self.camera_consent.set(false);
        self.visible = false;
        self.presented = false;
        self.touch(3, 0, 0., 0., 0);
        // Desbloquea también el envío que hubiera entrado con la cola llena.
        if let Some(run) = &mut self.running {
            while run.frames.try_recv().is_ok() {}
        }
    }

    fn screen(&mut self, width: u16, height: u16) -> u16 {
        let show = width != 0;
        self.invalidate_video();
        if self.status != "playing" {
            return 0;
        }
        self.visible = show;
        self.consent.set(show && self.microphone);
        self.camera_consent.set(show && self.camera_enabled);
        if show {
            let Some(next) = self.surface.checked_add(1) else {
                self.stop("error");
                return 0;
            };
            self.surface = next.max(2);
            if self.audio == 0 {
                self.audio = self.surface;
            }
        } else {
            self.audio = 0;
        }
        let id = if show { self.surface } else { 0 };
        self.send((Kind::Surface(id), width, height));
        id
    }
}

fn address(input: &str) -> Result<SocketAddr> {
    let addr = if input.contains(':') {
        input.parse()?
    } else {
        SocketAddr::from((input.parse::<Ipv4Addr>()?, 48372))
    };
    ensure!(
        addr.port() != 0 && matches!(addr.ip(), std::net::IpAddr::V4(v) if v.is_private()),
        "LAN"
    );
    Ok(addr)
}

#[cfg(target_os = "android")]
fn bind(udp: &std::net::UdpSocket, network: i64) -> Result<()> {
    use std::os::fd::AsRawFd;
    #[link(name = "android")]
    unsafe extern "C" {
        fn android_setsocknetwork(network: u64, fd: i32) -> i32;
    }
    // SAFETY: el socket vive durante la llamada y el identificador procede
    // de la red predeterminada validada por ConnectivityManager.
    ensure!(
        network != 0 && unsafe { android_setsocknetwork(network as u64, udp.as_raw_fd()) } == 0,
        "sin ruta"
    );
    Ok(())
}

#[cfg(not(target_os = "android"))]
fn bind(_: &std::net::UdpSocket, _: i64) -> Result<()> {
    Ok(())
}

struct Destination {
    peer: String, // Nombre para un alta, huella para una conexión.
    target: String,
    position: i64,
    geometry: Option<Geometry>,
}

fn start(
    path: String,
    destination: Destination,
    network: impl Fn(SocketAddr, Route) -> Result<i64> + Send + 'static,
    automatic: bool,
    wake: bool,
) -> bool {
    let mut state = app();
    if state.running.is_some() {
        return false;
    }
    let (actions, rx) = mpsc::channel(256);
    let (tx, frames) = mpsc::channel(3);
    let (confirm, approval) = oneshot::channel();
    let (stop, mut cancelled) = oneshot::channel();
    state.running = Some(Running {
        actions,
        frames,
        confirm: Some(confirm),
        stop: Some(stop),
    });
    // Un cambio antes del primer enlace vuelve a marcar. Solo se pide
    // reanudar si ya existió un enlace de esta misma serie de intentos.
    let resume = state.retry_link(automatic);
    state.status = if wake { "waking" } else { "connecting" }.into();
    state.pad = Gesture::restored(destination.position);
    state.keyboard = keyboard::Keyboard::default();
    state.held.clear();
    state.heartbeat = None;
    state.last_packet = None;
    state.surface = 0;
    state.audio = 0;
    state.set_microphone(false);
    state.camera_enabled = false;
    state.camera_consent.set(false);
    state.visible = false;
    std::thread::spawn(move || {
        let Destination {
            peer,
            target,
            geometry,
            ..
        } = destination;
        let pair = geometry.is_none();
        let mut established = resume;
        let mut reason = None;
        let connect = async {
            let mut installation = profiles::open(&path)?;
            let lan = address(&target)?;
            let tower =
                !pair && profiles::select(&mut installation, &peer)? == Role::Viewer.default_name();
            let route = |udp: &std::net::UdpSocket, destination, kind| {
                profiles::check_route(tower, kind)?;
                bind(udp, network(destination, kind)?)
            };
            if let Some(geometry) = geometry {
                let mut link = tokio::select! {
                    biased;
                    result = async {
                        if wake {
                            transport::wake::connect(&installation, route).await
                        } else {
                            transport::connect(&installation, lan, resume, route).await
                        }
                    } => result?,
                    _ = &mut cancelled => return Ok(()),
                };
                established = true;
                let result = tokio::select! {
                    biased;
                    _ = cancelled => {
                        if app().status == "switching" {
                            link.conn.close(5u32.into(), b"cambio");
                        }
                        Ok(())
                    },
                    result = play(&mut link, geometry, rx, tx) => result,
                };
                reason = link.conn.close_reason();
                link.finish(result.is_ok()).await;
                if matches!(&reason, Some(ConnectionError::ApplicationClosed(e)) if e.error_code.into_inner() <= 1)
                {
                    Ok(())
                } else {
                    result
                }
            } else {
                let pending = Pending::on_socket(
                    &mut installation,
                    Role::Viewer,
                    Mode::MobilePair,
                    lan,
                    |udp| route(udp, lan, Route::Lan),
                )?;
                tokio::select! {
                    _ = cancelled => Ok(()),
                    result = pending.pair_named(&peer, |code| async move {
                        app().status = code;
                        Ok(approval.await.is_ok())
                    }) => {
                        result?;
                        installation.select_viewer(Some(&peer))?;
                        profiles::save_lan(&installation, lan)
                    },
                }
            }
        };
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(anyhow::Error::from)
            .and_then(|rt| rt.block_on(connect));
        let mut state = app();
        state.running = None;
        state.clipboard = None;
        state.camera = None;
        state.established = established;
        state.visible = false;
        state.audio = 0;
        let error = result.err().map(|e| {
            eprintln!("Vano: {e:#}");
            e.to_string()
        });
        state.status = outcome(&state.status, pair, reason.as_ref(), error.as_deref()).into();
    });
    true
}

// Una nueva conexión crea sus propias colas, gestos y generaciones. Solo
// recuperamos pérdidas de red y cierres explícitamente reanudables.
fn outcome(
    status: &str,
    pair: bool,
    reason: Option<&ConnectionError>,
    error: Option<&str>,
) -> &'static str {
    match status {
        "closing" => return "idle",
        "failing" => return "error",
        _ => (),
    }
    match (error, reason) {
        (Some("sesión terminada"), _) => "idle",
        (Some("equipo ocupado"), _) => "busy",
        (Some("VPN"), _) => "vpn",
        (_, Some(ConnectionError::TimedOut)) if !pair => "reconnect",
        (_, Some(ConnectionError::ApplicationClosed(end)))
            if !pair && end.error_code == 5u32.into() =>
        {
            if end.reason.as_ref() == protocol::HANDOFF {
                "handoff"
            } else {
                "reconnect"
            }
        }
        (Some("sin ruta"), _) => "offline",
        (Some(_), _) => "error",
        (None, _) if pair => "paired",
        (None, Some(ConnectionError::ApplicationClosed(_))) => "idle",
        (None, _) if status == "switching" => "reconnect",
        (None, _) => "idle",
    }
}

async fn play(
    link: &mut Link<'_>,
    geometry: Geometry,
    actions: mpsc::Receiver<Action>,
    output: mpsc::Sender<Frame>,
) -> Result<()> {
    timeout(Duration::from_secs(5), async {
        link.tx.write_all(&MOBILE).await?;
        let mut profile = [0; 4];
        link.rx.read_exact(&mut profile).await?;
        ensure!(profile == MOBILE, "perfil incompatible");
        link.tx.write_all(&geometry.encode()).await?;
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let mut grant = [0; 16];
    let (mut frames, audio_packets) = transport::video::incoming(&link.conn).await?;
    link.rx.read_exact(&mut grant).await?;
    link.tx.write_all(&grant).await?;
    let mut text = [0];
    timeout(Duration::from_secs(2), link.rx.read_exact(&mut text)).await??;
    let (device, port, paste) = transport::clipboard::channel();
    let (capture, camera) = transport::camera::channel(app().camera_consent.subscribe());
    {
        let mut state = app();
        if state.running.as_ref().is_none_or(|run| run.stop.is_none()) {
            return Ok(());
        }
        state.keyboard.unicode = text == [1];
        state.clipboard = Some(clipboard::Clipboard::new(device));
        state.camera = Some(capture);
        state.status = "playing".into();
        state.screen(0, 0);
    }
    let conn = &link.conn;
    let consent = app().consent.subscribe();
    let video = async {
        loop {
            let frame = transport::video::next_queued(conn, &mut frames, true).await?;
            let visible = {
                let mut state = app();
                state.rtt = conn.rtt().as_micros();
                state.visible && state.surface == frame.picture.0
            };
            if visible {
                output.send(frame).await.context("salida cerrada")?;
            }
        }
    };
    // Un escritorio estático puede pasar minutos sin vídeo. QUIC sigue
    // recibiendo datos o acuses de recibo de los keepalives de 200 ms.
    let progress = async {
        let mut previous = 0;
        let mut tick = tokio::time::interval(Duration::from_millis(80));
        loop {
            tick.tick().await;
            let received = conn.stats().udp_rx.datagrams;
            if received != previous {
                previous = received;
                app().last_packet = Some(Instant::now());
            }
        }
    };
    tokio::select! {
        _=progress=>unreachable!(),
        result = video => result,
        result = audio::receive(conn,audio_packets) => result,
        result = transport::voice::send(conn, &mut link.rx, grant, consent, audio::capture) => result,
        _ = camera.send(conn,grant)=>unreachable!(),
        _ = transport::clipboard::client(conn, grant, port) => unreachable!(),
        result = input(conn, &mut link.tx, grant, actions, paste) => result,
        error = conn.closed() => Err(error.into()),
    }
}

async fn input(
    conn: &quinn::Connection,
    tx: &mut quinn::SendStream,
    grant: [u8; 16],
    mut actions: mpsc::Receiver<Action>,
    mut paste: transport::clipboard::Paste,
) -> Result<()> {
    let (mut sequence, mut edge, mut surface) = (0, 0, 0u16);
    loop {
        let (kind, x, y) = actions.recv().await.context("entrada cerrada")?;
        let allowed = paste.allow(kind);
        tokio::pin!(allowed);
        let ready = loop {
            tokio::select! {
                biased;
                result = &mut allowed => break result,
                _ = tokio::time::sleep(Duration::from_millis(80)) => {
                    if app().heartbeat.is_none_or(|last| last.elapsed() > Duration::from_millis(160)) {
                        break false;
                    }
                    sequence += 1;
                    let hold = Input { sequence, after: 0, kind: Kind::Hold, x, y }.encode();
                    let packet = [surface.to_be_bytes().as_slice(), &hold].concat();
                    timeout(Duration::from_millis(300), tx.write_all(&packet)).await??;
                }
            }
        };
        if !ready {
            continue;
        }
        sequence += 1;
        let after = if kind == Kind::Move { edge } else { 0 };
        let data = Input {
            sequence,
            after,
            kind,
            x,
            y,
        }
        .encode();
        let packet = [surface.to_be_bytes().as_slice(), &data].concat();
        if kind == Kind::Move {
            conn.send_datagram([grant.as_slice(), &packet].concat().into())?;
        } else {
            if kind.orders_motion() {
                edge = sequence;
            }
            timeout(Duration::from_secs(12), tx.write_all(&packet)).await??;
            if let Kind::Surface(id) = kind {
                surface = id;
            }
        }
    }
}

#[test]
fn mic_needs_permission_focus_and_a_visible_session_for_each_read() {
    let mut state = App {
        status: "playing".into(),
        ..Default::default()
    };
    let consent = state.consent.subscribe();
    state.screen(1440, 3120);
    assert_eq!(*consent.borrow(), 0);
    state.set_microphone(true);
    assert_ne!(*consent.borrow(), 0);
    let read = *consent.borrow();
    state.set_microphone(false);
    assert_eq!(*consent.borrow(), 0);
    state.set_microphone(true);
    assert_ne!(*consent.borrow(), read);
    let read = *consent.borrow();
    state.invalidate_video();
    assert_eq!(*consent.borrow(), 0);
    state.screen(3120, 1440);
    assert_ne!(*consent.borrow(), read);
    assert_ne!(*consent.borrow(), 0);
    state.set_microphone(false);
    state.screen(1440, 3120);
    assert_eq!(*consent.borrow(), 0);
    state.set_microphone(true);
    state.stop("network");
    assert_eq!(*consent.borrow(), 0);
}

#[test]
fn suspend_releases_modifier_and_discards_composition_and_pending_input() {
    let (tx, mut rx) = mpsc::channel(64);
    let mut state = App {
        visible: true,
        presented: true,
        status: "playing".into(),
        running: Some(Running {
            actions: tx,
            frames: mpsc::channel(1).1,
            confirm: None,
            stop: None,
        }),
        ..Default::default()
    };
    state.keyboard.unicode = true;
    state.keyboard.key(29);
    state.keyboard.hardware(100, true);
    state.keyboard.hardware(30, true);
    state.touch(4, 0, 0., 0., 40);
    state.keyboard.key(29);
    state.keyboard.hardware(100, false);
    state.keyboard.hardware(30, false);
    assert!(state.keyboard.edit(1, "ñ".into(), 0, 0));
    state.keyboard.hardware(31, true);
    state.keyboard.edit(0, "x".into(), 0, 0);
    state.screen(0, 0);
    state.screen(1440, 3120);
    state.presented = true;
    state.keyboard.edit(2, String::new(), 0, 0);
    state.touch(4, 0, 0., 0., 200);
    let mut keys = Vec::new();
    while let Ok((k, _, _)) = rx.try_recv() {
        if matches!(k, Kind::Down(_) | Kind::Up(_) | Kind::Text(_)) {
            keys.push(k)
        }
    }
    assert_eq!(
        keys,
        [
            Kind::Down(29),
            Kind::Down(100),
            Kind::Down(30),
            Kind::Up(29),
            Kind::Up(30),
            Kind::Up(100),
        ]
    );
    assert!(state.keyboard.edit(1, "ñ".into(), 0, 0));
}

#[test]
fn private_lan_address() {
    assert_eq!(address("192.168.4.27").unwrap().port(), 48372);
    assert_eq!(address("10.0.2.2:48378").unwrap().port(), 48378);
    for bad in [
        "1.2.3.4",
        "192.168.1.3:0",
        "example.com",
        "127.0.0.1",
        "::1",
    ] {
        assert!(address(bad).is_err());
    }
}

#[test]
fn turning_keeps_audio_but_requires_a_new_visible_frame() {
    let mut a = App {
        status: "playing".into(),
        ..Default::default()
    };
    let first = a.screen(1440, 3120);
    a.presented = true;
    a.invalidate_video();
    assert!(!a.visible);
    assert_eq!(a.audio, first);
    assert!(a.screen(3120, 1440) > first);
    assert!(a.visible);
    assert_eq!(a.audio, first);
    assert!(!a.presented);
    a.screen(0, 0);
    assert_eq!(a.audio, 0);
    assert!(a.screen(3120, 1440) > first);
    assert!(a.visible);
    assert_eq!(a.audio, a.surface);
    a.surface = u16::MAX;
    assert_eq!(a.screen(1440, 3120), 0);
}

#[test]
fn network_wait_survives_video_invalidation_and_not_background() {
    let t = Instant::now();
    let mut a = App {
        status: "playing".into(),
        last_packet: Some(t),
        ..Default::default()
    };
    a.screen(1440, 3120);
    assert!(!a.waiting(t + Duration::from_millis(400)));
    let late = t + Duration::from_secs(1);
    assert!(a.waiting(late));
    a.invalidate_video();
    assert!(a.waiting(late));
    a.last_packet = Some(late);
    assert!(!a.waiting(late));
    a.screen(0, 0);
    assert!(!a.waiting(late + Duration::from_secs(2)));
}

#[test]
fn resume_only_network_loss_and_recoverable_closes() {
    let mut state = App::default();
    assert!(!state.retry_link(true));
    state.established = true;
    assert!(state.retry_link(true));
    assert!(!state.retry_link(false));
    let close = |code: u32, reason: &'static [u8]| {
        ConnectionError::ApplicationClosed(quinn::ApplicationClose {
            error_code: code.into(),
            reason: reason.into(),
        })
    };
    let handoff = close(5, protocol::HANDOFF);
    let old = close(5, b"cambio");
    let remote = close(0, protocol::HANDOFF);
    let timeout = ConnectionError::TimedOut;
    for (status, reason, error, expected) in [
        ("playing", Some(&handoff), Some("fin"), "handoff"),
        ("playing", Some(&old), Some("fin"), "reconnect"),
        ("closing", Some(&handoff), None, "idle"),
        ("switching", None, None, "reconnect"),
        ("playing", Some(&timeout), Some("timeout"), "reconnect"),
        ("closing", Some(&timeout), None, "idle"),
        ("failing", Some(&timeout), None, "error"),
        ("switching", Some(&remote), None, "idle"),
        ("playing", Some(&remote), None, "idle"),
        ("connecting", None, Some("sin ruta"), "offline"),
        ("switching", None, Some("equipo ocupado"), "busy"),
        ("switching", None, Some("VPN"), "vpn"),
        ("switching", None, Some("sesión terminada"), "idle"),
        ("switching", None, Some("tls"), "error"),
    ] {
        assert_eq!(outcome(status, false, reason, error), expected);
    }
    assert_eq!(
        outcome("connecting", true, Some(&timeout), Some("timeout")),
        "error"
    );
}

#[test]
fn cancelling_overrides_a_network_change_before_and_after_worker_exit() {
    let mut state = App {
        status: "playing".into(),
        running: Some(Running {
            actions: mpsc::channel(1).0,
            frames: mpsc::channel(1).1,
            confirm: None,
            stop: Some(oneshot::channel().0),
        }),
        ..Default::default()
    };
    state.stop("network");
    assert_eq!(state.status, "switching");
    state.stop("closing");
    assert_eq!(state.status, "closing");
    state.running = None;
    for status in ["reconnect", "handoff"] {
        state.status = status.into();
        state.stop("closing");
        assert_eq!(state.status, "idle");
    }
}
