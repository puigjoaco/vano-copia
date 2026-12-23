//! Entrada síncrona breve desde la UI. Solo el hilo de MediaCodec pide vídeo.
use super::*;
use jni::{
    JNIEnv,
    objects::{JByteArray, JObject, JString, JValue},
    sys::{jboolean, jbyteArray, jstring},
};

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_open(
    mut env: JNIEnv,
    _: JObject,
    path: JString,
    pending: JString,
    fallback: JString,
    forget: JString,
) -> jstring {
    let mut result = || -> Result<jstring> {
        let rows = profiles::list(
            &String::from(env.get_string(&path)?),
            &String::from(env.get_string(&pending)?),
            &String::from(env.get_string(&fallback)?),
            &String::from(env.get_string(&forget)?),
        )?;
        Ok(env.new_string(rows)?.into_raw())
    };
    result().unwrap_or_default()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_position(_: JNIEnv, _: JObject) -> i64 {
    app().pad.packed_position()
}

fn adapter(
    env: &JNIEnv,
    networks: JObject,
) -> Result<impl Fn(SocketAddr, Route) -> Result<i64> + Send + 'static> {
    let vm = env.get_java_vm()?;
    let routes = env.new_global_ref(networks)?;
    Ok(move |address: SocketAddr, route: Route| -> Result<i64> {
        let mut env = vm.attach_current_thread()?;
        let ip = env.new_string(address.ip().to_string())?;
        let kind = match route {
            Route::Lan => 0,
            Route::Public => 1,
            Route::Discover => 2,
        };
        let handle = env
            .call_method(
                &routes,
                "network",
                "(Ljava/lang/String;I)J",
                &[JValue::Object(&ip), JValue::Int(kind)],
            )?
            .j()?;
        ensure!(handle != -1, "VPN");
        ensure!(handle != 0, "sin ruta");
        Ok(handle)
    })
}

// Solo desde los hilos de consulta, con un adaptador de red independiente.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_probe(
    mut env: JNIEnv,
    _: JObject,
    path: JString,
    pin: JString,
    networks: JObject,
) -> i32 {
    let check = || -> Result<bool> {
        let (probe, tower) = profiles::probe(
            &String::from(env.get_string(&path)?),
            &String::from(env.get_string(&pin)?),
        )?;
        let network = adapter(&env, networks)?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(probe.available(|udp, addr, kind| {
                profiles::check_route(tower, kind)?;
                bind(udp, network(addr, kind)?)
            }))
    };
    match check() {
        Ok(true) => 1,
        Ok(false) => 2,
        Err(_) => 0,
    }
}

fn geometry(width: i32, height: i32, dpi: i32, rotation: i32, scale: i32) -> Result<Geometry> {
    let mode = Geometry {
        width: width.try_into()?,
        height: height.try_into()?,
        dpi: dpi.try_into()?,
        rotation: rotation.try_into()?,
        scale: scale.try_into()?,
    };
    mode.validate()?;
    Ok(mode)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_begin(
    mut env: JNIEnv,
    _: JObject,
    path: JString,
    target: JString,
    peer: JString,
    position: i64,
    pair: jboolean,
    resume: jboolean,
    wake: jboolean,
    networks: JObject,
    width: i32,
    height: i32,
    dpi: i32,
    rotation: i32,
    scale: i32,
) -> jboolean {
    let mode = if pair != 0 {
        None
    } else if let Ok(mode) = geometry(width, height, dpi, rotation, scale) {
        Some(mode)
    } else {
        return 0;
    };
    if let (Ok(path), Ok(target), Ok(peer), Ok(network)) = (
        env.get_string(&path),
        env.get_string(&target),
        env.get_string(&peer),
        adapter(&env, networks),
    ) {
        let started = start(
            path.into(),
            Destination {
                peer: peer.into(),
                target: target.into(),
                position,
                geometry: mode,
            },
            network,
            resume != 0,
            wake != 0,
        );
        if started && let Some(mode) = mode {
            app().pad.set_desktop_scale(mode.scale);
        }
        started.into()
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_status(env: JNIEnv, _: JObject) -> jstring {
    env.new_string(app().status.as_str())
        .map(|s| s.into_raw())
        .unwrap_or_default()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_approve(_: JNIEnv, _: JObject) {
    let mut state = app();
    if let Some(run) = &mut state.running
        && let Some(confirm) = run.confirm.take()
    {
        state.status = "waiting".into();
        let _ = confirm.send(());
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_stop(_: JNIEnv, _: JObject, failed: jboolean) {
    app().stop(if failed != 0 { "error" } else { "closing" });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_microphone(_: JNIEnv, _: JObject, enabled: jboolean) {
    app().set_microphone(enabled != 0);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_networkChanged(_: JNIEnv, _: JObject) {
    let mut state = app();
    if matches!(state.status.as_str(), "playing" | "connecting") {
        state.stop("network");
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_configure(
    _: JNIEnv,
    _: JObject,
    w: f32,
    h: f32,
    slop: f32,
    double_slop: f32,
    double_ms: i32,
) {
    let mut state = app();
    state.touch(3, 0, 0., 0., 0);
    state
        .pad
        .configure(w, h, slop, double_slop, double_ms as u64);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_touch(
    _: JNIEnv,
    _: JObject,
    action: i32,
    id: i32,
    x: f32,
    y: f32,
    ms: i64,
) -> i32 {
    let mut state = app();
    state.touch(action, id, x, y, ms as u64);
    i32::from(state.pad.position().1)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_surface(
    _: JNIEnv,
    _: JObject,
    width: i32,
    height: i32,
) -> i32 {
    if (width, height) != (0, 0) && !protocol::valid_size(width as u32, height as u32) {
        app().stop("error");
        return 0;
    }
    i32::from(app().screen(width as u16, height as u16))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_resizing(_: JNIEnv, _: JObject) {
    app().invalidate_video();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_frame(env: JNIEnv, _: JObject, id: i32) -> jbyteArray {
    let frame = {
        let mut state = app();
        if !state.visible || i32::from(state.surface) != id {
            return std::ptr::null_mut();
        }
        let Some(run) = &mut state.running else {
            return std::ptr::null_mut();
        };
        loop {
            match run.frames.try_recv() {
                Ok(frame) if i32::from(frame.picture.0) == id && frame.fresh() => {
                    break frame.picture.1;
                }
                Ok(_) => continue,
                Err(_) => return std::ptr::null_mut(),
            }
        }
    };
    env.byte_array_from_slice(&frame)
        .map(|x| x.into_raw())
        .unwrap_or_default()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_waiting(_: JNIEnv, _: JObject) -> jboolean {
    app().waiting(std::time::Instant::now()).into()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_rtt(_: JNIEnv, _: JObject) -> i64 {
    app().rtt as i64
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_presented(_: JNIEnv, _: JObject, id: i32) {
    let mut state = app();
    if state.visible && i32::from(state.surface) == id {
        state.presented = true;
        let (x, y) = state.pad.position();
        state.send((protocol::Kind::Move, x, y));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_edit(
    mut env: JNIEnv,
    _: JObject,
    op: i32,
    text: JString,
    before: i32,
    after: i32,
) -> jboolean {
    let Ok(text) = env.get_string(&text) else {
        return 0;
    };
    let mut state = app();
    if !state.visible
        || !state.presented
        || !(0..=1024).contains(&before)
        || !(0..=1024).contains(&after)
    {
        return 0;
    }
    state
        .keyboard
        .edit(op, text.into(), before as usize, after as usize)
        .into()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_hardware(
    _: JNIEnv,
    _: JObject,
    scan: i32,
    down: jboolean,
) -> jboolean {
    let mut state = app();
    (state.visible && state.presented && state.keyboard.hardware(scan, down != 0)).into()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_key(_: JNIEnv, _: JObject, code: i32) -> jboolean {
    let mut state = app();
    if state.visible
        && state.presented
        && matches!(
            code,
            1 | 15 | 29 | 42 | 56 | 58 | 103 | 105 | 106 | 108 | 125
        )
    {
        state.keyboard.key(code as u16);
    }
    state.keyboard.pressed(code as u16).into()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_pressed(_: JNIEnv, _: JObject, code: i32) -> jboolean {
    app().keyboard.pressed(code as u16).into()
}

#[test]
fn mobile_geometry_preserves_pixels_density_rotation_and_desktop_scale() {
    for rotation in 0..4 {
        let (w, h) = if rotation % 2 == 0 {
            (1440, 3120)
        } else {
            (3120, 1440)
        };
        for scale in [200, 250, 275] {
            let mode = geometry(w, h, 560, rotation, scale).unwrap();
            let decoded = Geometry::decode(mode.encode()).unwrap();
            assert_eq!(i32::from(decoded.width), w);
            assert_eq!(i32::from(decoded.height), h);
            assert_eq!(decoded.dpi, 560);
            assert_eq!(i32::from(decoded.rotation), rotation);
            assert_eq!(i32::from(decoded.scale), scale);
        }
    }
}

#[test]
fn mobile_geometry_rejects_wrapped_jni_values_and_invalid_windows() {
    for (w, h, dpi, rotation, scale) in [
        (1440 + 65536, 3120, 560, 0, 200),
        (1440, 3120 - 65536, 560, 0, 200),
        (1440, 3120, 560 + 65536, 0, 200),
        (1440, 3120, 560, 257, 200),
        (1440, 3120, 560, 0, 200 + 65536),
        (0, 3120, 560, 0, 200),
        (1440, 3121, 560, 0, 200),
        (1440, 3120, 560, 0, 175),
    ] {
        assert!(geometry(w, h, dpi, rotation, scale).is_err());
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_camera(_: JNIEnv, _: JObject, on: jboolean) {
    let mut state = app();
    state.camera_enabled = on != 0;
    let enabled = state.camera_enabled && state.visible;
    state.camera_consent.set(enabled);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_cameraRequest(_: JNIEnv, _: JObject) -> i64 {
    app().camera.as_ref().map_or(0, |c| c.requested() as i64)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_cameraPacket(
    env: JNIEnv,
    _: JObject,
    token: i64,
    rotation: i32,
    buffer: JByteArray,
) -> jboolean {
    if !(0..=3).contains(&rotation)
        || !env
            .get_array_length(&buffer)
            .is_ok_and(|n| n >= 0 && n as usize <= transport::camera::MAX_PACKET)
    {
        return 0;
    }
    let Ok(bytes) = env.convert_byte_array(buffer) else {
        return 0;
    };
    app()
        .camera
        .as_ref()
        .is_some_and(|c| c.push(token as u64, rotation as u8, bytes).is_ok())
        .into()
}
