use super::*;
use protocol::{Kind, LEFT, MIDDLE, RIGHT};

fn source() -> Properties {
    Properties::from([
        ("source_type".into(), MONITOR.into()),
        (
            "position".into(),
            OwnedValue::try_from(Value::from(ORIGIN)).unwrap(),
        ),
        (
            "size".into(),
            OwnedValue::try_from(Value::from(SIZE)).unwrap(),
        ),
        ("mapping_id".into(), zvariant::Str::from("display-3").into()),
    ])
}

fn grant(devices: u32, sources: Vec<(u32, Properties)>) -> Properties {
    let streams = zvariant::Array::from(sources);
    Properties::from([
        ("devices".into(), devices.into()),
        ("streams".into(), streams.try_into().unwrap()),
    ])
}

#[test]
fn reads_a_real_dbus_signature() -> Result<()> {
    let values = grant(DEVICES, vec![(31, source())]);
    let message = zbus::Message::signal(PATH, "org.freedesktop.portal.Request", "Response")?
        .build(&(0u32, values))?;
    let selection = monitor(response("Start", message.body().deserialize()?)?, &|_| {})?;
    assert_eq!(selection.node, 31);
    assert_eq!(selection.mapping.as_deref(), Some("display-3"));
    assert_eq!(selection.source, Source::MONITOR);
    Ok(())
}

#[test]
fn persistence_options_and_next_token() -> Result<()> {
    let options = devices(Some("llave".into()));
    assert_eq!(options.get("types"), Some(&Value::from(3u32)));
    assert_eq!(options.get("persist_mode"), Some(&Value::from(PERSIST)));
    assert_eq!(options.get("restore_token"), Some(&Value::from("llave")));
    assert!(!devices(None).contains_key("restore_token"));
    let mut values = grant(DEVICES, vec![(31, source())]);
    assert_eq!(restore_token(&mut values)?, None);
    values.insert("restore_token".into(), zvariant::Str::from("abc").into());
    let renewed = std::cell::Cell::new(false);
    monitor(values, &|next| renewed.set(next == Some("abc")))?;
    assert!(renewed.get());
    let mut values = Properties::new();
    values.insert("restore_token".into(), 7u32.into());
    assert!(restore_token(&mut values).is_err());
    Ok(())
}

#[test]
fn cancellation_denial_and_missing_devices_are_terminal() {
    for code in [1, 2, u32::MAX] {
        let result = response("Start", (code, grant(DEVICES, vec![(31, source())])));
        assert!(result.is_err());
    }
    for devices in [0, 1, 2, 4, 5, 6] {
        assert!(monitor(grant(devices, vec![(31, source())]), &|_| {}).is_err());
    }
    let mut closed = Portal(None);
    assert!(closed.check().is_err());
    assert!(closed.input(0, 0, Kind::Down(LEFT)).is_err());
    assert!(closed.take_stream().is_err());
}

#[test]
fn pointer_only_restore_is_discarded_and_explains_reconnection() {
    let mut old = grant(2, vec![(31, source())]);
    old.insert(
        "restore_token".into(),
        zvariant::Str::from("antigua").into(),
    );
    let cleared = std::cell::Cell::new(false);
    let error = monitor(old, &|token| cleared.set(token.is_none()))
        .err()
        .unwrap();
    assert!(cleared.get());
    assert!(error.to_string().contains("Vuelve a conectar"));
}

#[test]
fn rejects_other_screens_and_malformed_geometry() {
    let rejected = |sources| assert!(monitor(grant(DEVICES, sources), &|_| {}).is_err());
    rejected(vec![]);
    rejected(vec![(31, source()), (32, source())]);
    rejected(vec![(u32::MAX, source())]);
    for (key, value) in [
        ("source_type", Value::from(2u32)),
        ("position", Value::from((0i32, 0i32))),
        ("size", Value::from((2560i32, 1080i32))),
        ("size", Value::from((2560i32,))),
    ] {
        let mut info = source();
        info.insert(key.into(), value.try_into().unwrap());
        rejected(vec![(31, info)]);
    }
    let mut missing = source();
    missing.remove("position");
    rejected(vec![(31, missing)]);
    let mut no_size = source();
    no_size.remove("size");
    rejected(vec![(31, no_size)]);
    // Respuesta real de KDE 6.6: espacio de trabajo sin position ni mapping_id.
    // Se recorta en DP-3. Con position se rechaza.
    let mut workspace = source();
    workspace.remove("position");
    workspace.remove("mapping_id");
    workspace.insert("size".into(), Value::from(WORKSPACE).try_into().unwrap());
    let selection = monitor(grant(DEVICES, vec![(31, workspace)]), &|_| {}).unwrap();
    assert_eq!(selection.mapping, None);
    assert_eq!(
        selection.source,
        Source {
            width: 5120,
            height: 1441,
            x: 2560,
            y: 0
        }
    );
    let mut placed = source();
    placed.insert("size".into(), Value::from(WORKSPACE).try_into().unwrap());
    rejected(vec![(31, placed)]);
}

#[tokio::test]
async fn an_eis_disconnect_fails_during_setup() -> Result<()> {
    let (fd, peer) = std::os::unix::net::UnixStream::pair()?;
    drop(peer);
    let result =
        tokio::time::timeout(Duration::from_secs(1), ei::Input::connect(fd.into(), None)).await?;
    assert!(result.is_err());
    Ok(())
}

#[allow(non_camel_case_types, non_upper_case_globals, dead_code, clippy::all)]
mod server {
    #[link(name = "eis")]
    unsafe extern "C" {}
    include!(concat!(env!("OUT_DIR"), "/server.rs"));
}

use server::*;
use std::{os::fd::FromRawFd, ptr::null_mut};

#[derive(Default)]
struct Fixture {
    ctx: *mut eis,
    seat: *mut eis_seat,
    devices: Vec<*mut eis_device>,
    split: bool,
    events: Vec<Kind>,
    cancelled: bool,
}

impl Fixture {
    fn step(&mut self) {
        let caps = [
            EIS_DEVICE_CAP_POINTER_ABSOLUTE,
            EIS_DEVICE_CAP_BUTTON,
            EIS_DEVICE_CAP_KEYBOARD,
            EIS_DEVICE_CAP_SCROLL,
        ];
        let transition = |code: u32, press| {
            if press {
                Kind::Down(code as u16)
            } else {
                Kind::Up(code as u16)
            }
        };
        // SAFETY: conexión de prueba local. Cada evento conserva sus objetos
        // prestados hasta unref. Los objetos creados tienen su propia referencia.
        unsafe {
            eis_dispatch(self.ctx);
            loop {
                let event = eis_get_event(self.ctx);
                if event.is_null() {
                    break;
                }
                match eis_event_get_type(event) {
                    EIS_EVENT_CLIENT_CONNECT => {
                        let client = eis_event_get_client(event);
                        eis_client_connect(client);
                        self.seat = eis_client_new_seat(client, c"mesa".as_ptr());
                        for cap in caps {
                            eis_seat_configure_capability(self.seat, cap);
                        }
                        eis_seat_add(self.seat);
                    }
                    EIS_EVENT_SEAT_BIND if self.devices.is_empty() => {
                        for group in caps.chunks(if self.split { 1 } else { caps.len() }) {
                            let dev = eis_seat_new_device(self.seat);
                            self.devices.push(dev);
                            eis_device_configure_name(dev, c"DP-3".as_ptr());
                            for &cap in group {
                                assert!(eis_event_seat_has_capability(event, cap));
                                eis_device_configure_capability(dev, cap);
                            }
                            if group.contains(&EIS_DEVICE_CAP_POINTER_ABSOLUTE) {
                                let r = eis_device_new_region(dev);
                                eis_region_set_size(r, 2560, 1440);
                                eis_region_set_offset(r, 2560, 0);
                                eis_region_set_physical_scale(r, 1.);
                                eis_region_set_mapping_id(r, c"oval".as_ptr());
                                eis_region_add(r);
                                eis_region_unref(r);
                            }
                            eis_device_add(dev);
                            eis_device_resume(dev);
                        }
                    }
                    EIS_EVENT_POINTER_MOTION_ABSOLUTE => self.events.push(Kind::Move),
                    EIS_EVENT_BUTTON_BUTTON => self.events.push(transition(
                        eis_event_button_get_button(event),
                        eis_event_button_get_is_press(event),
                    )),
                    EIS_EVENT_KEYBOARD_KEY => self.events.push(transition(
                        eis_event_keyboard_get_key(event),
                        eis_event_keyboard_get_key_is_press(event),
                    )),
                    EIS_EVENT_SCROLL_DISCRETE => self.events.push(Kind::Wheel(
                        eis_event_scroll_get_discrete_dx(event) as i16,
                        eis_event_scroll_get_discrete_dy(event) as i16,
                    )),
                    EIS_EVENT_SCROLL_DELTA => self.events.push(Kind::Scroll(
                        (eis_event_scroll_get_dx(event) * 16.) as i16,
                        (eis_event_scroll_get_dy(event) * 16.) as i16,
                    )),
                    EIS_EVENT_SCROLL_STOP => {
                        assert!(
                            eis_event_scroll_get_stop_x(event)
                                && eis_event_scroll_get_stop_y(event)
                        );
                        self.events.push(Kind::ScrollStop);
                    }
                    EIS_EVENT_SCROLL_CANCEL => self.cancelled = true,
                    _ => {}
                }
                eis_event_unref(event);
            }
        }
    }

    async fn connect(&mut self, split: bool) -> Result<ei::Input> {
        self.split = split;
        // SAFETY: el servidor entrega un fd nuevo al cliente de libei.
        let fd = unsafe {
            self.ctx = eis_new(null_mut());
            ensure!(!self.ctx.is_null() && eis_setup_backend_fd(self.ctx) == 0);
            let n = eis_backend_fd_add_client(self.ctx);
            ensure!(n >= 0);
            OwnedFd::from_raw_fd(n)
        };
        let mut tick = tokio::time::interval(Duration::from_millis(2));
        let init = ei::Input::connect(fd, Some("oval".into()));
        tokio::pin!(init);
        loop {
            tokio::select! {
                _ = tick.tick() => self.step(),
                input = &mut init => return input,
            }
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: el servidor mantiene vivas sus referencias hasta aquí.
        unsafe {
            for &device in &self.devices {
                eis_device_unref(device);
            }
            if !self.seat.is_null() {
                eis_seat_unref(self.seat);
            }
            if !self.ctx.is_null() {
                eis_unref(self.ctx);
            }
        }
    }
}

#[tokio::test]
async fn pause_or_removal_ends_control() -> Result<()> {
    for remove in [true, false] {
        let mut server = Fixture::default();
        let mut input = server.connect(true).await?;
        if remove {
            input.send(1, 1, Kind::Down(29))?;
            input.send(1, 1, Kind::Down(LEFT))?;
            server.step();
            server.events.clear();
        }
        // SAFETY: retirar el teclado activo o suspender el movimiento
        // antes de que el servidor acepte el inicio de la emulación.
        unsafe {
            if remove {
                eis_device_remove(server.devices[2])
            } else {
                eis_device_pause(server.devices[0])
            }
        }
        server.step();
        assert!(input.dispatch().is_err());
        assert!(input.send(1, 1, Kind::Down(LEFT)).is_err());
        drop(input);
        server.step();
        assert_eq!(server.events, remove.then_some(Kind::Up(LEFT)).as_slice());
    }
    Ok(())
}

#[tokio::test]
async fn closing_the_session_or_the_bus_releases_the_chord() -> Result<()> {
    use zbus::connection::Builder;
    for close_bus in [false, true] {
        let (a, b) = tokio::net::UnixStream::pair()?;
        let server = Builder::unix_stream(a)
            .server(zbus::Guid::generate())?
            .p2p();
        let (sender, conn) =
            tokio::try_join!(server.build(), Builder::unix_stream(b).p2p().build())?;
        let interface = "org.freedesktop.portal.Session";
        let proxy = Proxy::new(&conn, ":1.1", PATH, interface).await?;
        let lifetime = Lifetime {
            closed: proxy.receive_signal("Closed").await?,
            _session: CloseOnDrop(Some(proxy)),
            owner: futures_util::stream::pending().boxed(),
        };
        let mut server = Fixture::default();
        let mut portal = Portal(Some(Session {
            input: server.connect(false).await?,
            lifetime,
            stream: None,
            runtime: tokio::runtime::Handle::current(),
        }));
        server.step();
        assert!(server.events.is_empty());
        for code in [29, 42, 46, LEFT, RIGHT, MIDDLE] {
            portal.input(1, 1, Kind::Down(code))?;
        }
        portal.input(1, 1, Kind::Scroll(16, -32))?;
        server.step();
        server.events.clear();
        if close_bus {
            sender.close().await?;
        } else {
            let message = zbus::Message::signal(PATH, interface, "Closed")?
                .sender(":1.1")?
                .build(&())?;
            sender.send(&message).await?;
        }
        tokio::time::timeout(Duration::from_secs(1), async {
            while portal.check().is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        assert!(portal.0.is_none());
        server.step();
        assert_eq!(
            server.events,
            [MIDDLE, RIGHT, LEFT, 46, 42, 29].map(Kind::Up)
        );
        assert!(server.cancelled);
    }
    Ok(())
}

#[tokio::test]
async fn physical_chords_buttons_and_scroll_reach_eis_in_order() -> Result<()> {
    use Kind::*;
    for split in [false, true] {
        let mut server = Fixture::default();
        let mut input = server.connect(split).await?;
        let expected = [
            Down(29),
            Down(42),
            Down(46),
            Up(46),
            Up(42),
            Up(29),
            Move,
            Down(LEFT),
            Move,
            Down(MIDDLE),
            Move,
            Down(RIGHT),
            Move,
            Up(MIDDLE),
            Move,
            Up(RIGHT),
            Move,
            Up(LEFT),
            Move,
            Wheel(-30, 120),
            Move,
            Scroll(17, -8),
            ScrollStop,
        ];
        for (i, kind) in expected.iter().copied().enumerate() {
            if kind != Move {
                input.send(i as u16 * 100, 0, kind)?;
            }
        }
        drop(input);
        server.step();
        assert_eq!(server.events, expected);
        assert!(!server.cancelled);
    }
    Ok(())
}

#[tokio::test]
async fn expiry_or_overflow_releases_all_keys_and_buttons() -> Result<()> {
    for overflow in [false, true] {
        let mut server = Fixture::default();
        let now = std::time::Instant::now();
        let mut controls = crate::input::Controls::default();
        let codes = (1..=61).chain([LEFT, RIGHT, MIDDLE]);
        let mut input = server.connect(false).await?;
        for (i, code) in codes.clone().enumerate() {
            let event = protocol::Input {
                sequence: i as u64 + 1,
                after: 0,
                x: 0,
                y: 0,
                kind: Kind::Down(code),
            };
            let (x, y, kind) = controls.receive(event, now)?.unwrap();
            input.send(x, y, kind)?;
            server.step();
        }
        server.events.clear();
        if overflow {
            assert!(input.send(0, 0, Kind::Down(62)).is_err());
        } else {
            assert!(controls.tick(now + Duration::from_millis(500)).is_err());
        }
        drop(input);
        server.step();
        assert_eq!(server.events, codes.rev().map(Kind::Up).collect::<Vec<_>>());
    }
    Ok(())
}
