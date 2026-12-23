use super::*;
use session::{Installation, fingerprint};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    time::Instant,
};
use transport::{Probe, Routes, Service};

fn peer(name: &str) -> Peer {
    Peer {
        role: Role::Viewer,
        name: name.into(),
        pin: fingerprint(name.as_bytes()),
    }
}

fn card(name: &str) -> Target {
    Target {
        peer: peer(name),
        routes: None,
        wake: false,
        fallback: false,
        status: "Comprobando…",
    }
}

#[test]
fn fresh_install_does_not_auto_connect_or_disable_media() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let settings = Preferences::load(dir.path())?;
    assert!(settings.preferred.is_empty());
    assert!(settings.last.is_empty());
    assert_eq!(settings.theme, 0);
    assert!(settings.glass && settings.microphone && settings.camera && settings.sound);
    assert!(!dir.path().join("ajustes.json").exists());
    Ok(())
}

#[test]
fn preferences_are_private_and_replaced_atomically() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("ajustes.json");
    let mut chosen = Preferences {
        preferred: peer("Portátil").pin,
        last: peer("Torre").pin,
        name: "Mi portátil".into(),
        theme: 1,
        glass: false,
        microphone: false,
        ..Preferences::default()
    };
    chosen.save(dir.path())?;
    assert_eq!(Preferences::load(dir.path())?, chosen);
    assert_eq!(chosen.local(false, dir.path()).0, "Mi portátil");
    assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o077, 0);
    let original = fs::File::open(&file)?;
    chosen.camera = false;
    chosen.theme = 2;
    chosen.sound = false;
    chosen.save(dir.path())?;
    assert_eq!(Preferences::load(dir.path())?, chosen);
    let previous: Preferences = serde_json::from_reader(original)?;
    assert!(previous.camera && previous.sound && !previous.microphone);
    assert_eq!(previous.theme, 1);
    Ok(())
}

#[test]
fn partial_settings_preserve_independent_consent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("ajustes.json");
    fs::write(&file, br#"{"microphone":false,"theme":2}"#)?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
    let settings = Preferences::load(dir.path())?;
    assert!(!settings.microphone);
    assert!(settings.camera && settings.sound);
    assert_eq!(settings.theme, 2);
    Ok(())
}

#[test]
fn bad_or_public_settings_never_silently_enable_the_camera() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("ajustes.json");
    let bad = [
        r#"{"camera":"false"}"#,
        r#"{"name":"abrir\nMSI"}"#,
        r#"{"theme":42}"#,
        r#"{"name":"--cpu"}"#,
        r#"{"camera":false,"camera":true}"#,
        "{",
        "",
    ];
    Preferences::default().save(dir.path())?;
    for input in bad {
        fs::write(&file, input)?;
        assert!(Preferences::load(dir.path()).is_err(), "{input}");
        assert_eq!(fs::read_to_string(&file)?, input);
    }
    fs::write(&file, vec![b' '; 4097])?;
    assert!(Preferences::load(dir.path()).is_err());
    fs::write(&file, "{}")?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
    assert!(Preferences::load(dir.path()).is_err());
    fs::remove_file(&file)?;
    symlink("otra", &file)?;
    fs::write(dir.path().join("otra"), "{}")?;
    assert!(Preferences::load(dir.path()).is_err());
    Ok(())
}

#[test]
fn local_name_follows_the_pairing_limit_in_bytes() {
    assert!(model::valid_name("Galaxy Book 4"));
    assert!(model::valid_name(&"á".repeat(24)));
    assert!(!model::valid_name(&"á".repeat(25)));
    assert!(model::valid_name("Este equipo"));
    for name in ["", "--cpu", "-Sala", "...", " MSI", "Torre ", "A/B", "a\nb"] {
        assert!(!model::valid_name(name), "{name:?}");
    }
}

#[test]
fn preference_is_a_fingerprint_and_never_just_the_name() {
    let mut targets = [card("Torre"), card("Primero"), card("Último")];
    let mut settings = Preferences {
        last: targets[2].peer.pin.clone(),
        preferred: targets[1].peer.pin.clone(),
        ..Default::default()
    };
    settings.order(&mut targets);
    assert_eq!(targets[0].peer.name, "Primero");
    assert_eq!(targets[1].peer.name, "Último");
    targets[0].peer.pin = peer("Otra identidad").pin;
    settings.order(&mut targets);
    assert_eq!(targets[0].peer.name, "Último");
    assert!(!targets.iter().any(|t| t.peer.pin == settings.preferred));
    settings.preferred.clear();
    settings.order(&mut targets);
    assert_eq!(targets[0].peer.name, "Último");
    assert!(settings.preferred.is_empty());
}

#[test]
fn four_ticks_authorize_one_attempt_only() {
    let mut count = Countdown::default();
    count.start(true);
    for expected in [4, 3, 2, 1] {
        assert_eq!(count.seconds, expected);
        assert_eq!(count.tick(false), expected == 1);
        count.start(true);
    }
    assert_eq!(count.seconds, 0);
    assert!(!count.tick(true));
    assert!(!count.tick(false));
}

#[test]
fn manual_action_before_the_first_bus_reply_disarms_autostart() {
    let mut count = Countdown::default();
    count.stop();
    count.start(true);
    assert_eq!(count.seconds, 0);
    assert!(!count.tick(true));
}

#[test]
fn failure_messages_preserve_the_reason_without_showing_shell_commands() {
    let mut s = State {
        targets: vec![card("MSI")],
        ..Default::default()
    };
    let pin = peer("MSI").pin;
    for (error, fragment, can_retry) in [
        (AccessError::Busy, "en uso", true),
        (AccessError::LocalBusy, "ocupado", true),
        (AccessError::MissingWake, "encender", false),
        (AccessError::NoRoute, "no responde", true),
        (AccessError::Vpn, "VPN", true),
        (AccessError::MissingRoute, "dirección", false),
    ] {
        let error = anyhow::Error::new(error).context("vano abrir Mi equipo");
        s.connection_error(&pin, viewer::failure(&error));
        assert!(s.notice.contains(fragment) && s.notice.contains("MSI"));
        assert!(!s.notice.contains("vano abrir") && !s.detail.is_empty());
        assert_eq!(s.retry_pin == pin, can_retry);
    }
    s.connection_error(&pin, "unknown");
    assert!(s.detail.contains("MSI") && s.detail.contains("Permitir que otros entren"));
    assert!(s.detail.ends_with("Si aparece el aviso, pulsa «Reparar»."));
}

#[test]
fn stop_escape_or_an_incoming_session_cancel_pending_ticks() {
    for ticks in 0..4 {
        let mut count = Countdown::default();
        count.start(true);
        for _ in 0..ticks {
            assert!(!count.tick(false));
        }
        count.stop();
        count.start(true);
        assert_eq!(count.seconds, 0);
        assert!(!count.tick(true));
        assert!(!count.tick(false));
    }
}

#[test]
fn opening_an_existing_window_does_not_restart_a_countdown() {
    let mut count = Countdown::default();
    count.start(false);
    count.start(true);
    assert_eq!(count.seconds, 0);
    assert!(!count.tick(true));
    let mut count = Countdown::default();
    count.start(true);
    assert!(count.tick(true));
    assert!(!count.tick(true));
    count.start(true);
    assert_eq!(count.seconds, 0);
}

#[test]
fn probe_generation_and_fingerprint_must_both_match() {
    let mut s = State {
        generation: 2,
        targets: vec![card("Torre"), card("MSI")],
        ..Default::default()
    };
    let pin = peer("MSI").pin;
    s.probed(1, &pin, model::OFFLINE);
    s.probed(2, &peer("Otra").pin, model::READY);
    assert!(s.targets.iter().all(|t| t.status == "Comprobando…"));
    s.targets.swap(0, 1);
    s.probed(2, &pin, model::BUSY);
    assert_eq!(s.targets[0].status, model::BUSY);
    assert_eq!(s.targets[1].status, "Comprobando…");
    s.targets.remove(0);
    s.probed(2, &pin, model::READY);
    assert_eq!(s.targets[0].status, "Comprobando…");
}

#[test]
fn changed_status_retains_the_same_model_and_row() {
    let targets = rows(
        ModelRc::default(),
        vec![computer(&peer("Torre"), &Preferences::default())],
    );
    let mut changed = targets.row_data(0).unwrap();
    changed.status = "En uso".into();
    let updated = rows(targets.clone(), vec![changed.clone()]);
    assert_eq!(updated.row_data(0), Some(changed.clone()));
    assert_eq!(targets.row_data(0), Some(changed));
    assert_eq!(rows(targets, vec![]).row_count(), 0);
}

#[test]
fn status_does_not_conflate_preference_listening_and_failure() {
    let mut access = Access::default();
    assert_eq!(access.description(""), "Comprobando…");
    assert!(!access.off());
    access.checked = true;
    access.active = "active".into();
    assert!(!access.off());
    access.active.clear();
    assert_eq!(access.description(""), "No se pudo comprobar el servicio");
    assert!(!access.retryable());
    access.active = "inactive".into();
    assert!(access.off());
    assert_eq!(access.description(""), "Acceso apagado");
    assert!(!access.retryable());
    access.enabled = true;
    assert!(access.retryable());
    access.active = "failed".into();
    assert_eq!(access.description(""), "No se pudo activar");
    access.listening = true;
    assert!(!access.retryable());
    assert_eq!(access.description(""), "");
    assert_eq!(access.description("Torre"), "En pausa mientras usas Torre");
    access.enabled = false;
    assert_eq!(access.description(""), "Activo solo hasta que reinicies");
    assert!(!access.retryable());
    access.since = "21:40".into();
    assert!(access.phase().contains("21:40"));
    access.session.5 = "reserva".into();
    assert!(access.phase().contains("escritorio 0:00"));
    access.session.5 = "reapertura".into();
    assert!(access.phase().contains("Tiempo restante"));
}

#[test]
fn directions_are_separate_and_mobile_devices_are_not_destinations() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = Installation::open_shared(&dir.path().join("vano"))?;
    let tower = peer("Torre");
    app.approve(Role::Viewer, &tower.pin)?;
    app.approve_named(Role::Host, &tower.pin, "Torre")?;
    app.approve(Role::MobileHost, &peer("S26 Ultra").pin)?;
    let cards = model::targets(&mut app)?;
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].peer, tower);
    assert_eq!(cards[0].status, "Sin dirección");
    assert!(!cards[0].wake);
    assert_eq!(app.devices()?.len(), 2);
    assert_eq!(app.update_source()?, None);
    Ok(())
}

#[test]
fn a_renamed_or_replaced_peer_cannot_be_edited_or_revoked_from_a_stale_dialog() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = Installation::open_shared(&dir.path().join("vano"))?;
    let old = peer("MSI");
    let replacement = peer("Nuevo");
    app.approve_named(Role::Viewer, &replacement.pin, &old.name)?;
    app.set_update_source(Some(&replacement.pin))?;
    assert!(model::edit_address(&mut app, &old, "192.168.10.5").is_err());
    assert!(app.revoke_checked(&old, false).is_err());
    assert_eq!(app.update_source()?, Some(replacement.pin.clone()));
    assert_eq!(app.peers(Role::Viewer)?[0].pin, replacement.pin);
    assert!(app.route_data()?.is_none());
    Ok(())
}

#[test]
fn keep_updates_is_explicit_and_never_grants_new_permission() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = Installation::open_shared(&dir.path().join("vano"))?;
    let tower = peer("Torre");
    app.approve(Role::Viewer, &tower.pin)?;
    let host = Peer {
        role: Role::Host,
        ..tower.clone()
    };
    for (authorized, keep) in [(false, true), (true, true), (true, false)] {
        app.approve_named(host.role, &host.pin, &host.name)?;
        app.set_update_source(authorized.then_some(&host.pin))?;
        app.revoke_checked(&host, keep)?;
        assert_eq!(app.update_source()?.is_some(), authorized && keep);
        assert!(app.devices()?.is_empty());
        assert_eq!(app.peers(Role::Viewer)?, vec![tower.clone()]);
    }
    app.set_update_source(Some(&tower.pin))?;
    app.approve_named(host.role, &host.pin, &host.name)?;
    app.revoke_checked(&tower, true)?;
    assert_eq!(app.update_source()?, None);
    assert!(app.peers(Role::Viewer)?.is_empty());
    assert_eq!(app.devices()?, vec![host]);
    Ok(())
}

#[test]
fn changing_the_lan_preserves_verified_public_and_discovery_routes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = Installation::open_shared(&dir.path().join("vano"))?;
    let tower = peer("Torre");
    app.approve(Role::Viewer, &tower.pin)?;
    let routes = Routes {
        lan: "192.168.4.5:48372".parse()?,
        public: Some("8.8.8.8".parse()?),
        discovery: Some("100.72.1.2".parse()?),
    };
    routes.save(&app)?;
    assert!(Routes::for_probe(&app)?.unwrap().1);
    let mut data = app.route_data()?.unwrap();
    data[14..].copy_from_slice(&[1, 1, 1, 1]);
    app.save_route_data(&data)?;
    model::edit_address(&mut app, &tower, "192.168.77.8")?;
    assert_eq!(
        Routes::load(&app)?,
        Some(Routes {
            lan: "192.168.77.8:48372".parse()?,
            ..routes
        })
    );
    assert_eq!(&app.route_data()?.unwrap()[6..], &data[6..]);
    Ok(())
}

#[test]
fn invalid_duplicate_or_concurrent_edits_do_not_replace_an_address() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = Installation::open_shared(&dir.path().join("vano"))?;
    let tower = peer("Torre");
    let other = peer("MSI");
    app.approve(Role::Viewer, &tower.pin)?;
    app.approve_named(Role::Viewer, &other.pin, &other.name)?;
    model::edit_address(&mut app, &other, "192.168.7.3")?;
    model::edit_address(&mut app, &tower, "127.0.0.1:51234")?;
    for text in [
        "",
        "192.168.7.3",
        "192.168.7.3:48372",
        "127.0.0.1:0",
        "8.8.8.8",
        "ejemplo.cl",
        "::1",
        "1.2.3.4:90000",
    ] {
        assert!(
            model::edit_address(&mut app, &tower, text).is_err(),
            "{text}"
        );
    }
    let _session = app.claim()?.unwrap();
    assert!(model::edit_address(&mut app, &tower, "127.0.0.4").is_err());
    model::select(&mut app, &tower)?;
    assert_eq!(Routes::load(&app)?.unwrap().lan, "127.0.0.1:51234".parse()?);
    Ok(())
}

#[test]
fn wake_requires_a_mac_for_the_same_lan_and_fingerprint() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = Installation::open_shared(&dir.path().join("vano"))?;
    let tower = peer("Torre");
    app.approve(Role::Viewer, &tower.pin)?;
    model::edit_address(&mut app, &tower, "192.168.7.5")?;
    assert!(!model::targets(&mut app)?[0].wake);
    app.save_wake_data(&[192, 168, 7, 5, 2, 0, 0, 0, 0, 1, 192, 168, 7, 255])?;
    assert!(model::targets(&mut app)?[0].wake);
    model::edit_address(&mut app, &tower, "192.168.7.6")?;
    assert!(!model::targets(&mut app)?[0].wake);
    Ok(())
}

#[tokio::test]
async fn probes_report_real_loopback_availability_without_opening_a_desktop() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let server = Installation::open(&temp.path().join("servidor"))?;
    let client = Installation::open(&temp.path().join("cliente"))?;
    server.approve(Role::Host, &client.identity.fingerprint())?;
    client.approve(Role::Viewer, &server.identity.fingerprint())?;
    let mut service = Service::desktop(&server, "127.0.0.1:0".parse()?)?;
    Routes::save_lan(&client, service.local_addr()?)?;
    for (busy, expected) in [(false, model::READY), (true, model::BUSY)] {
        let probe = Probe::new(&client)?;
        tokio::select! {
            _ = service.accept(busy) => bail!("La consulta abrió una sesión"),
            value = model::availability(probe,true) => assert_eq!(value,expected),
        }
        assert!(server.claim()?.is_some());
    }
    Ok(())
}

#[test]
fn a_failed_load_cannot_be_overwritten_by_a_setting_or_a_connected_viewer() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    let file = path.join("ajustes.json");
    let original = Preferences {
        microphone: false,
        camera: false,
        ..Default::default()
    };
    original.save(path)?;
    let mut state = State::default();
    assert!(state.write(path, |p| p.glass = false).is_err());
    state.loaded = true;
    state.read_error = "Ajustes ilegibles".into();
    assert!(state.write(path, |p| p.last = peer("Torre").pin).is_err());
    assert_eq!(Preferences::load(path)?, original);
    state.read_error.clear();
    state.write(path, |p| p.last = peer("MSI").pin)?;
    assert!(!state.settings.microphone && !state.settings.camera);
    fs::write(&file, "{")?;
    assert!(state.write(path, |p| p.theme = 1).is_err());
    assert_eq!(fs::read_to_string(file)?, "{");
    Ok(())
}

#[test]
fn double_click_is_ignored_and_closing_the_manager_drops_the_owner_socket() -> Result<()> {
    use std::{io::Read, os::unix::net::UnixStream};
    let (manager, mut client) = UnixStream::pair()?;
    client.set_nonblocking(true)?;
    let mut owner = viewer::Owner {
        closed: false,
        child: Some((manager, Instant::now())),
    };
    assert!(owner.cancel()?);
    let mut buf = [0];
    assert_eq!(
        client.read(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    owner.child.as_mut().unwrap().1 -= Duration::from_millis(600);
    assert!(owner.cancel()?);
    assert_eq!(client.read(&mut buf)?, 1);
    owner.close();
    assert!(owner.closed && !owner.cancel()?);
    assert_eq!(client.read(&mut buf)?, 0);
    Ok(())
}

#[test]
fn an_incomplete_probe_does_not_rule_out_discovery_or_a_verified_backup() -> Result<()> {
    let mut t = card("Torre");
    t.routes = Some(Routes {
        lan: "127.0.0.1:48372".parse()?,
        public: None,
        discovery: None,
    });
    t.status = model::OFFLINE;
    assert_eq!(t.rejection(true), Some("offline"));
    assert_eq!(t.rejection(false), None);
    t.fallback = true;
    assert_eq!(t.rejection(true), None);
    t.status = model::BUSY;
    assert_eq!(t.rejection(true), Some("busy"));
    Ok(())
}

#[test]
fn fingerprint_identifies_the_device_and_forgetting_clears_both_shortcuts() {
    let mut target = card("Torre");
    let pin = target.peer.pin.clone();
    let mut prefs = Preferences {
        preferred: pin.clone(),
        last: pin.clone(),
        ..Default::default()
    };
    assert!(prefs.identify(std::slice::from_ref(&target), &[]));
    target.peer.name = "Sala".into();
    assert!(!prefs.identify(std::slice::from_ref(&target), &[]));
    assert_eq!(computer(&target.peer, &prefs).kind, "tower");
    let groups = model::grouped(&pin);
    assert_eq!(
        groups.lines().map(str::len).collect::<Vec<_>>(),
        vec![39, 39]
    );
    assert_eq!(groups.split_whitespace().collect::<String>(), pin);
    prefs.forget(&pin);
    assert!(prefs.last.is_empty() && prefs.preferred.is_empty());
}

#[test]
fn only_an_unprobed_verified_address_marks_a_backup() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = Installation::open_shared(&dir.path().join("vano"))?;
    app.approve(Role::Viewer, &peer("Torre").pin)?;
    let routes = Routes {
        lan: "192.168.4.5:48372".parse()?,
        public: Some("8.8.8.8".parse()?),
        discovery: None,
    };
    routes.save(&app)?;
    let mut data = app.route_data()?.unwrap();
    for (addr, backup) in [([0; 4], false), ([8; 4], false), ([1; 4], true)] {
        data[14..].copy_from_slice(&addr);
        app.save_route_data(&data)?;
        assert_eq!(Routes::for_probe(&app)?, Some((routes, backup)));
    }
    Ok(())
}

#[test]
fn only_routes_decide_outside_access() -> Result<()> {
    let mut target = card("Torre");
    target.routes = Some(Routes {
        lan: "192.168.4.5:48372".parse()?,
        public: None,
        discovery: None,
    });
    assert!(!target.outside());
    target.peer.name = "Torre 2".into();
    target.routes.as_mut().unwrap().public = Some("8.8.8.8".parse()?);
    assert!(target.outside());
    target.routes.as_mut().unwrap().public = None;
    target.routes.as_mut().unwrap().discovery = Some("100.70.0.4".parse()?);
    assert!(target.outside());
    target.routes.as_mut().unwrap().discovery = None;
    target.fallback = true;
    assert!(target.outside());
    Ok(())
}

#[test]
fn first_read_and_recovery_do_not_invent_a_connection_time() {
    let active = (
        9,
        peer("MSI").pin,
        "MSI".into(),
        "linux".into(),
        "entrada".into(),
        "activa".into(),
        0,
    );
    let mut a = Access::default();
    a.observe(Some(active.clone()));
    assert_eq!(a.phase(), "Conectado");
    assert!(a.occupied());
    a.observe(Some(Default::default()));
    a.observe(Some(active.clone()));
    assert!(a.phase().starts_with("Conectado desde las "));
    a.observe(None);
    a.observe(Some(active));
    assert_eq!(a.phase(), "Conectado");
    a.session.5 = "reserva".into();
    assert!(a.occupied());
    a.session.5 = "reapertura".into();
    assert!(!a.occupied());
    assert_eq!(a.session.0, 9);
}

#[test]
fn cut_notice_expires_when_the_same_guest_returns() {
    let mut state = State {
        last_cut: 74,
        notice: "Se cortó la sesión de MSI".into(),
        ..Default::default()
    };
    let mut access = Access::default();
    access.session.0 = 74;
    access.session.2 = "MSI".into();
    state.update_access(access.clone());
    state.update_access(Access::default());
    assert!(!state.notice.is_empty());
    access.session.0 = 75;
    state.update_access(access);
    assert!(state.notice.is_empty());
    assert_eq!(state.last_cut, 0);
}

#[test]
fn closing_a_dialog_or_navigating_does_not_discard_an_unseen_error() {
    let mut state = State {
        reply: 7,
        dialog_error: "No se pudo guardar.".into(),
        ..Default::default()
    };
    state.dismiss("6", "");
    assert!(state.dialog_error.is_empty());
    assert_eq!(state.level, 2);
    state.dismiss("6", "");
    assert_eq!(state.notice, "No se pudo guardar.");
    state.dismiss("7", "No se pudo guardar.");
    assert!(state.notice.is_empty());
    state.dialog_error = "Error visible".into();
    state.dismiss("7", "");
    assert!(state.notice.is_empty() && state.dialog_error.is_empty());
}

#[test]
fn failed_cut_is_no_longer_actionable_when_the_guest_leaves() {
    let mut state = State {
        last_cut: 74,
        level: 2,
        notice: "No se pudo confirmar el corte.".into(),
        ..Default::default()
    };
    state.update_access(Access::default());
    assert!(state.notice.is_empty());
    assert_eq!(state.last_cut, 0);
}

#[test]
fn pending_shortcut_and_preferences_survive_an_independent_revocation() {
    let mut pending = Removal::default();
    pending.record(peer("Estudio"));
    pending.reload = None;
    let mut phone = peer("Móvil");
    phone.role = Role::MobileHost;
    pending.record(phone);
    assert_eq!(pending.reload, Some(Role::MobileHost));
    assert!(pending.message().contains("servicio"));
    pending.reload = None;
    assert_eq!(pending.cleanup, [peer("Estudio").pin]);
    assert!(pending.message().contains("ajustes"));
    pending.cleanup.clear();
    assert!(pending.message().contains("menú"));
}

#[test]
fn local_art_uses_hardware_even_after_renaming() -> Result<()> {
    let dmi = tempfile::tempdir()?;
    let mut prefs = Preferences::default();
    assert_eq!(prefs.local(false, dmi.path()).0, "Este equipo");
    std::fs::write(dmi.path().join("chassis_type"), "7\n")?;
    assert_eq!(prefs.local(false, dmi.path()), ("Torre".into(), "tower"));
    std::fs::write(dmi.path().join("chassis_type"), "10\n")?;
    let vendor = dmi.path().join("sys_vendor");
    fs::write(&vendor, "SAMSUNG ELECTRONICS CO., LTD.\n")?;
    assert_eq!(
        prefs.local(false, dmi.path()),
        ("Galaxy Book".into(), "book")
    );
    fs::write(&vendor, "Micro-Star International Co., Ltd.\n")?;
    assert_eq!(prefs.local(false, dmi.path()), ("MSI".into(), "msi"));
    assert_eq!(prefs.local(true, dmi.path()), ("Torre".into(), "tower"));
    prefs.name = "Sala".into();
    assert_eq!(prefs.local(false, dmi.path()), ("Sala".into(), "msi"));
    Ok(())
}
