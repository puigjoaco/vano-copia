use super::*;
use session::Role;
use std::{
    path::Path,
    sync::atomic::{AtomicU8, Ordering},
};
use transport::{Mode, Pending, Routes};

pub(super) fn address() -> Ipv4Addr {
    static NEXT: AtomicU8 = AtomicU8::new(1);
    let pid = std::process::id().to_be_bytes();
    Ipv4Addr::new(127, pid[2], pid[3], NEXT.fetch_add(1, Ordering::Relaxed))
}

// Otra prueba puede haber heredado el descriptor entre fork y exec.
pub(super) fn assert_free(app: &Installation) {
    for _ in 0..20 {
        if let Some(claim) = app.claim().unwrap() {
            claim.unlock().unwrap();
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("no se liberó el escritorio");
}

fn launch(path: &Path, ip: Ipv4Addr, name: &str, limit: Duration) -> Pairing {
    let path = path.to_owned();
    let refreshed = path.clone();
    let name = name.to_owned();
    spawn(
        move || {
            Window::open(
                Installation::open_shared(&path).map_err(local)?,
                name,
                |id| Ok(vec![Port::loopback(id, ip)?]),
            )
        },
        limit,
        move || async move {
            let app = Installation::open_shared(&refreshed).unwrap();
            assert_free(&app);
            std::net::UdpSocket::bind((ip, PORT)).unwrap();
            std::fs::write(
                refreshed.join("menu"),
                app.peers(Role::Viewer).unwrap().len().to_string(),
            )
            .unwrap();
        },
    )
}

async fn wait(pair: &mut Pairing, predicate: impl Fn(&State) -> bool) -> State {
    timeout(Duration::from_secs(6), async {
        pair.states
            .wait_for(|s| predicate(s) || matches!(s, State::Failed(_)))
            .await
            .unwrap()
            .clone()
    })
    .await
    .expect("Vano no cambió de estado")
}

async fn ready(pair: &mut Pairing) {
    assert!(matches!(
        wait(pair, |s| matches!(s, State::Discovering { .. })).await,
        State::Discovering {
            devices,
            addresses,
            automatic: false,
            saturated: false,
            notice: None,
        } if devices.is_empty() && addresses.len() == 1
    ));
}

async fn end(pair: &mut Pairing) -> State {
    wait(pair, |s| matches!(s, State::Done(_))).await
}

async fn notice(pair: &mut Pairing) -> Error {
    let state = wait(pair, |s| {
        matches!(
            s,
            State::Discovering {
                notice: Some(_),
                ..
            } | State::Code { .. }
        )
    })
    .await;
    let State::Discovering {
        notice: Some(error),
        ..
    } = state
    else {
        panic!("se esperaba una advertencia y continuar buscando: {state:?}")
    };
    error
}

async fn code(pair: &mut Pairing) -> String {
    let actual = wait(pair, |s| matches!(s, State::Code { .. })).await;
    let State::Code { code, .. } = actual else {
        panic!("{actual:?}")
    };
    assert_eq!(code.len(), 9);
    assert_eq!(code.as_bytes()[4], b' ');
    assert_eq!(code.bytes().filter(u8::is_ascii_digit).count(), 8);
    code
}

async fn begin(root: &Path, a: Ipv4Addr, b: Ipv4Addr) -> (Pairing, Pairing, String) {
    let mut left = launch(&root.join("a"), a, "Galaxy Book", Duration::from_secs(20));
    let mut right = launch(&root.join("b"), b, "Torre", Duration::from_secs(20));
    ready(&mut left).await;
    ready(&mut right).await;
    left.actions.send(Action::Manual(b)).await.unwrap();
    let first = code(&mut left).await;
    assert_eq!(first, code(&mut right).await);
    (left, right, first)
}

fn empty(root: &Path) {
    for dir in ["a", "b"] {
        let app = Installation::open_shared(&root.join(dir)).unwrap();
        assert!(app.devices().unwrap().is_empty());
        assert!(app.peers(Role::Viewer).unwrap().is_empty());
        assert_eq!(app.update_source().unwrap(), None);
    }
}

fn check(root: &Path, a: Ipv4Addr, b: Ipv4Addr) -> anyhow::Result<()> {
    for (local, remote, addr, name) in [("a", "b", b, "Torre"), ("b", "a", a, "Galaxy Book")] {
        let app = Installation::open_shared(&root.join(local))?;
        let pin = Installation::open_shared(&root.join(remote))?
            .identity
            .fingerprint();
        for role in [Role::Host, Role::Viewer] {
            assert_eq!(
                app.peers(role)?,
                [session::Peer {
                    role,
                    pin: pin.clone(),
                    name: name.into()
                }]
            );
        }
        assert_eq!(
            Routes::load(&app)?.unwrap().lan,
            SocketAddrV4::new(addr, 48372).into()
        );
        assert_eq!(app.update_source()?, None);
        assert_free(&app);
    }
    Ok(())
}

#[tokio::test]
async fn alias_needs_a_unique_valid_name_and_the_same_code() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let app = Installation::open_shared(&root.path().join("a"))?;
    app.approve_named(Role::Host, &session::fingerprint(b"otra"), "Torre")?;
    let (mut left, mut right, digits) = begin(root.path(), address(), address()).await;
    assert!(
        matches!(&*left.states.borrow(), State::Code { alias_error: Some(e), .. } if e.is_empty())
    );
    for alias in ["--cpu", "Torre", &"ó".repeat(25)] {
        left.actions
            .send(Action::Alias(alias.into()))
            .await
            .unwrap();
        timeout(Duration::from_secs(3), left.states.changed()).await??;
        assert!(
            matches!(&*left.states.borrow(), State::Code { alias_error: Some(e), .. } if !e.is_empty())
        );
    }
    left.actions
        .send(Action::Alias("Estudio".into()))
        .await
        .unwrap();
    timeout(Duration::from_secs(3), left.states.changed()).await??;
    assert!(
        matches!(&*left.states.borrow(), State::Code { alias_error: None, code, .. } if code == &digits)
    );
    assert!(app.peers(Role::Viewer)?.is_empty());
    left.actions
        .send(Action::Confirm(digits.clone()))
        .await
        .unwrap();
    right.actions.send(Action::Confirm(digits)).await.unwrap();
    assert!(matches!(end(&mut left).await, State::Done(_)));
    assert!(matches!(end(&mut right).await, State::Done(_)));
    assert_eq!(app.peers(Role::Viewer)?[0].name, "Estudio");
    assert_eq!(app.peers(Role::Host)?[1].name, "Estudio");
    Ok(())
}

#[tokio::test]
async fn both_directions_require_both_approvals_and_retry_is_idempotent() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    for attempt in 0..2 {
        let (a, b) = (address(), address());
        let (mut left, mut right, code) = begin(dir.path(), a, b).await;
        left.actions
            .send(Action::Confirm(code.clone()))
            .await
            .unwrap();
        assert_eq!(
            wait(&mut left, |s| s == &State::Waiting).await,
            State::Waiting
        );
        if attempt == 0 {
            empty(dir.path());
        }
        right.actions.send(Action::Confirm(code)).await.unwrap();
        for (pair, name) in [(&mut left, "Torre"), (&mut right, "Galaxy Book")] {
            assert_eq!(
                end(pair).await,
                State::Done(Names {
                    viewer: name.into(),
                    host: name.into()
                })
            );
        }
        check(dir.path(), a, b)?;
    }
    Ok(())
}

#[tokio::test]
async fn reject_or_stale_code_cancels_both_even_when_peer_already_approved() -> anyhow::Result<()> {
    for action in [Action::Reject, Action::Confirm("obsoleto".into())] {
        let dir = tempfile::tempdir()?;
        let (mut left, mut right, code) = begin(dir.path(), address(), address()).await;
        left.actions.send(Action::Confirm(code)).await.unwrap();
        assert_eq!(
            wait(&mut left, |s| s == &State::Waiting).await,
            State::Waiting
        );
        right.actions.send(action).await.unwrap();
        assert_eq!(end(&mut right).await, State::Failed(Error::Mismatch));
        assert_eq!(end(&mut left).await, State::Failed(Error::Mismatch));
        empty(dir.path());
    }
    Ok(())
}

#[tokio::test]
async fn dropping_or_cancelling_while_waiting_grants_nothing() -> anyhow::Result<()> {
    for close in [false, true] {
        let dir = tempfile::tempdir()?;
        let (mut left, mut right, code) = begin(dir.path(), address(), address()).await;
        left.actions.send(Action::Confirm(code)).await.unwrap();
        assert_eq!(
            wait(&mut left, |s| s == &State::Waiting).await,
            State::Waiting
        );
        if close {
            drop(left);
        } else {
            left.actions.send(Action::Cancel).await.unwrap();
            assert_eq!(end(&mut left).await, State::Failed(Error::Cancelled));
        }
        assert_eq!(end(&mut right).await, State::Failed(Error::Interrupted));
        empty(dir.path());
    }
    Ok(())
}

#[tokio::test]
async fn active_desktop_is_busy_and_timeout_releases_everything() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("app");
    let app = Installation::open_shared(&path)?;
    let claim = app.claim()?.unwrap();
    let ip = address();
    let launch = || launch(&path, ip, "Mesa", Duration::from_millis(120));
    assert_eq!(end(&mut launch()).await, State::Failed(Error::Busy));
    // Otra prueba puede haber heredado el descriptor entre fork y exec.
    claim.unlock()?;
    let mut pair = launch();
    ready(&mut pair).await;
    assert!(app.claim()?.is_none());
    assert_eq!(end(&mut pair).await, State::Failed(Error::Expired));
    assert_free(&app);
    assert!(app.devices()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn manual_address_must_be_direct_and_entry_must_be_current() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let ip = address();
    let device = Device {
        name: "Uno".into(),
        ip: address(),
        hint: "0123456789ab".into(),
        interface: 0,
    };
    let mut pair = launch(&dir.path().join("app"), ip, "Casa", Duration::from_secs(10));
    ready(&mut pair).await;
    pair.actions.send(Action::Choose(device)).await.unwrap();
    assert_eq!(notice(&mut pair).await, Error::Gone);
    for bad in [
        ip,
        "100.64.0.1".parse()?,
        "8.8.8.8".parse()?,
        "192.168.1.10".parse()?,
    ] {
        pair.states.borrow_and_update();
        pair.actions.send(Action::Manual(bad)).await.unwrap();
        timeout(Duration::from_secs(1), pair.states.changed()).await??;
        assert_eq!(notice(&mut pair).await, Error::InvalidAddress);
    }
    pair.actions.send(Action::Cancel).await.unwrap();
    assert_eq!(end(&mut pair).await, State::Failed(Error::Cancelled));
    Ok(())
}

#[tokio::test]
async fn old_listener_fails_before_approval_without_downgrade() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut old = Installation::open(&dir.path().join("b"))?;
    let ip = address();
    let listener = Pending::new(
        &mut old,
        Role::Host,
        Mode::Pair,
        SocketAddrV4::new(ip, PORT).into(),
    )?;
    let mut pair = launch(
        &dir.path().join("a"),
        address(),
        "Casa",
        Duration::from_secs(10),
    );
    ready(&mut pair).await;
    pair.actions.send(Action::Manual(ip)).await.unwrap();
    let (attempt, result) = timeout(Duration::from_secs(6), async {
        tokio::join!(
            listener.pair(|_| async { panic!("alta antigua") }),
            notice(&mut pair)
        )
    })
    .await?;
    assert!(attempt.is_err());
    assert_eq!(result, Error::Incompatible);
    pair.actions.send(Action::Cancel).await.unwrap();
    assert_eq!(end(&mut pair).await, State::Failed(Error::Cancelled));
    drop(old);
    empty(dir.path());
    Ok(())
}

#[tokio::test]
async fn old_client_cannot_make_the_listener_fall_back() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut old = Installation::open(&dir.path().join("b"))?;
    let ip = address();
    let mut pair = launch(&dir.path().join("a"), ip, "Casa", Duration::from_secs(10));
    ready(&mut pair).await;
    let client = Pending::new(
        &mut old,
        Role::Viewer,
        Mode::Pair,
        SocketAddrV4::new(ip, PORT).into(),
    )?;
    let (attempt, result) = timeout(Duration::from_secs(6), async {
        tokio::join!(
            client.pair(|_| async { panic!("alta antigua") }),
            notice(&mut pair)
        )
    })
    .await?;
    assert!(attempt.is_err());
    assert_eq!(result, Error::Incompatible);
    pair.actions.send(Action::Cancel).await.unwrap();
    assert_eq!(end(&mut pair).await, State::Failed(Error::Cancelled));
    drop(old);
    empty(dir.path());
    Ok(())
}

#[tokio::test]
async fn incomplete_commitment_or_invalid_name_can_retry_before_reveal() -> anyhow::Result<()> {
    for hello in [b"\x03MSI".as_slice(), b"\x03a\nb", b"\xff"] {
        let dir = tempfile::tempdir()?;
        let source = Installation::open_shared(&dir.path().join("a"))?;
        let port = Port::loopback(&source.identity, address())?;
        let ip = address();
        let mut pair = launch(&dir.path().join("b"), ip, "Casa", Duration::from_secs(10));
        ready(&mut pair).await;
        let conn = timeout(
            Duration::from_secs(4),
            port.connect(SocketAddrV4::new(ip, PORT))?,
        )
        .await??;
        let (mut tx, _rx) = conn.open_bi().await?;
        let mut bytes = hello.to_vec();
        bytes.extend([0; 31]);
        tx.write_all(&bytes).await?;
        tx.finish()?;
        assert_eq!(notice(&mut pair).await, Error::Interrupted);
        empty(dir.path());
        let mut other = launch(
            &dir.path().join("a"),
            address(),
            "Mesa",
            Duration::from_secs(10),
        );
        ready(&mut other).await;
        other.actions.send(Action::Manual(ip)).await.unwrap();
        assert_eq!(code(&mut pair).await, code(&mut other).await);
        other.actions.send(Action::Cancel).await.unwrap();
        assert_eq!(end(&mut pair).await, State::Failed(Error::Interrupted));
        assert_eq!(end(&mut other).await, State::Failed(Error::Cancelled));
        empty(dir.path());
    }
    Ok(())
}

#[tokio::test]
async fn forged_or_withheld_nonce_ends_the_window_after_reveal() -> anyhow::Result<()> {
    for withhold in [false, true] {
        let dir = tempfile::tempdir()?;
        let source = Installation::open_shared(&dir.path().join("a"))?;
        let port = Port::loopback(&source.identity, address())?;
        let ip = address();
        let mut pair = launch(&dir.path().join("b"), ip, "Casa", Duration::from_secs(20));
        ready(&mut pair).await;
        let conn = timeout(
            Duration::from_secs(4),
            port.connect(SocketAddrV4::new(ip, PORT))?,
        )
        .await??;
        let (mut tx, mut rx) = conn.open_bi().await?;
        tx.write_all(b"\x03MSI").await?;
        tx.write_all(&[0; 32]).await?;
        // Recibir nombre, compromiso y nonce locales antes de fallar.
        let mut response = [0; 5 + 32 + 32];
        timeout(Duration::from_secs(4), rx.read_exact(&mut response)).await??;
        if !withhold {
            tx.write_all(&[0; 32]).await?;
        }
        let state = timeout(
            Duration::from_secs(12),
            pair.states.wait_for(|s| *s != State::Connecting),
        )
        .await??;
        assert_eq!(*state, State::Failed(Error::Verification));
        empty(dir.path());
        std::net::UdpSocket::bind((ip, PORT))?;
    }
    Ok(())
}

#[tokio::test]
async fn found_keeps_the_failure_visible_until_a_valid_choice() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (ip, remote) = (address(), address());
    let _silent = std::net::UdpSocket::bind((remote, PORT))?;
    let app = Installation::open_shared(&dir.path().join("a"))?;
    let mut window = Window::open(app, "Casa".into(), |id| Ok(vec![Port::loopback(id, ip)?]))?;
    let found = window.found.clone();
    found.send_replace(Some(vec![]));
    let (states, mut app_state) = watch::channel(State::Starting);
    let mut observer = app_state.clone();
    let (tx, actions) = mpsc::channel(4);
    let mut ui = Ui {
        states,
        actions,
        notice: None,
    };
    let mut device = Device {
        name: String::new(),
        ip: remote,
        hint: "0123456789ab".into(),
        interface: 0,
    };
    let interact = async {
        app_state.changed().await.unwrap();
        for (addr, error, name) in [
            (remote, Error::Unavailable, "Torre"),
            (ip, Error::InvalidAddress, "MSI"),
        ] {
            tx.send(Action::Manual(addr)).await.unwrap();
            // Un observador sincroniza el Found con el fallo. La app solo
            // lee la lista cuando ya se ha resuelto la nueva ficha.
            let failed = observer.wait_for(|s| {
                matches!(s,
                    State::Discovering { notice: Some(e), .. } if *e == error
                )
            });
            failed.await.unwrap();
            device.name = name.into();
            found.send_replace(Some(vec![device.clone()]));
            let resolved = observer.wait_for(|s| {
                matches!(s,
                    State::Discovering { devices, .. } if devices.contains(&device)
                )
            });
            resolved.await.unwrap();
            assert_eq!(
                *app_state.borrow_and_update(),
                State::Discovering {
                    addresses: vec![ip],
                    devices: vec![device.clone()],
                    automatic: true,
                    saturated: false,
                    notice: Some(error)
                }
            );
        }
        tx.send(Action::Choose(device)).await.unwrap();
        app_state
            .wait_for(|s| *s == State::Connecting)
            .await
            .unwrap();
        tx.send(Action::Cancel).await.unwrap();
    };
    let (result, ()) = timeout(Duration::from_secs(12), async {
        tokio::join!(window.approve(&mut ui), interact)
    })
    .await?;
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(ui.notice, None);
    window.close_ports().await;
    empty(dir.path());
    Ok(())
}

#[tokio::test]
async fn double_clicks_select_and_confirm_just_once() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (a, b) = (address(), address());
    let mut right = launch(&dir.path().join("b"), b, "Torre", Duration::from_secs(15));
    ready(&mut right).await;
    let pin = Installation::open_shared(&dir.path().join("b"))?
        .identity
        .fingerprint();
    let device = Device {
        name: "Torre".into(),
        ip: b,
        hint: pin[..12].into(),
        interface: 0,
    };
    let app = Installation::open_shared(&dir.path().join("a"))?;
    let window = Window::open(app, "Galaxy Book".into(), |id| {
        Ok(vec![Port::loopback(id, a)?])
    })?;
    window.found.send_replace(Some(vec![device.clone()]));
    let mut left = spawn(move || Ok(window), Duration::from_secs(15), || async {});
    wait(&mut left, |s| matches!(s, State::Discovering { .. })).await;
    for _ in 0..2 {
        left.actions
            .try_send(Action::Choose(device.clone()))
            .unwrap();
    }
    let value = code(&mut left).await;
    assert_eq!(value, code(&mut right).await);
    for _ in 0..2 {
        left.actions
            .try_send(Action::Confirm(value.clone()))
            .unwrap();
    }
    assert_eq!(
        wait(&mut left, |s| *s == State::Waiting).await,
        State::Waiting
    );
    empty(dir.path());
    right.actions.send(Action::Confirm(value)).await.unwrap();
    assert!(matches!(end(&mut left).await, State::Done(_)));
    assert!(matches!(end(&mut right).await, State::Done(_)));
    check(dir.path(), a, b)
}

#[tokio::test]
async fn cancel_connecting_then_reopen_in_the_same_runtime() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (ip, remote) = (address(), address());
    let _silent = std::net::UdpSocket::bind((remote, PORT))?;
    let start = || launch(&dir.path().join("app"), ip, "Casa", Duration::from_secs(15));
    let mut first = start();
    ready(&mut first).await;
    first.actions.send(Action::Manual(remote)).await.unwrap();
    assert_eq!(
        wait(&mut first, |s| s == &State::Connecting).await,
        State::Connecting
    );
    first.actions.send(Action::Cancel).await.unwrap();
    assert_eq!(end(&mut first).await, State::Failed(Error::Cancelled));
    let mut second = start();
    ready(&mut second).await;
    second.actions.send(Action::Cancel).await.unwrap();
    assert_eq!(end(&mut second).await, State::Failed(Error::Cancelled));
    Ok(())
}

#[tokio::test]
async fn failed_reload_still_refreshes_the_published_destination() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut left, mut right, code) = begin(dir.path(), address(), address()).await;
    std::fs::create_dir(dir.path().join("a/servicio.lock"))?;
    for pair in [&left, &right] {
        pair.actions
            .send(Action::Confirm(code.clone()))
            .await
            .unwrap();
    }
    for pair in [&mut left, &mut right] {
        assert!(matches!(end(pair).await, State::Failed(Error::Partial(_))));
    }
    assert_eq!(std::fs::read_to_string(dir.path().join("a/menu"))?, "1");
    Ok(())
}

#[tokio::test]
async fn interrupted_write_on_one_side_can_be_repaired_by_repeating() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut left, mut right, code) = begin(dir.path(), address(), address()).await;
    let obstacle = dir.path().join("a/routes");
    std::fs::create_dir(&obstacle)?;
    for pair in [&left, &right] {
        pair.actions
            .send(Action::Confirm(code.clone()))
            .await
            .unwrap();
    }
    assert!(matches!(
        end(&mut left).await,
        State::Failed(Error::Partial(_))
    ));
    assert!(matches!(
        end(&mut right).await,
        State::Failed(Error::Partial(_))
    ));
    assert!(
        Installation::open(&dir.path().join("a"))?
            .devices()?
            .is_empty()
    );
    assert_eq!(
        Installation::open(&dir.path().join("b"))?.devices()?.len(),
        1
    );
    std::fs::remove_dir(obstacle)?;
    let (a, b) = (address(), address());
    let (mut left, mut right, code) = begin(dir.path(), a, b).await;
    for pair in [&left, &right] {
        pair.actions
            .send(Action::Confirm(code.clone()))
            .await
            .unwrap();
    }
    assert!(matches!(end(&mut left).await, State::Done(_)));
    assert!(matches!(end(&mut right).await, State::Done(_)));
    check(dir.path(), a, b)
}
