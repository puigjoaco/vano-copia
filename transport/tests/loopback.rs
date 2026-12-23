use anyhow::Result;
use protocol::{INPUT_LEN, Input, Kind};
use session::{
    Installation,
    Role::{Host, Viewer},
};
use std::{net::SocketAddr, time::Duration};
use tempfile::{TempDir, tempdir};
use tokio::time::timeout;
use transport::{
    Mode::{self, Desktop, Pair},
    Pending,
};

fn device() -> Result<(TempDir, Installation)> {
    let home = tempdir()?;
    let installation = Installation::open(&home.path().join("vano"))?;
    Ok((home, installation))
}

fn endpoints<'a>(
    a: &'a mut Installation,
    b: &'a mut Installation,
    mode: Mode,
) -> Result<(Pending<'a>, Pending<'a>)> {
    let server = Pending::new(a, Host, mode, SocketAddr::from(([127, 0, 0, 1], 0)))?;
    let client = Pending::new(b, Viewer, mode, server.local_addr()?)?;
    Ok((server, client))
}

#[tokio::test]
async fn pair_then_control_and_revoke() -> Result<()> {
    let (_a, mut a) = device()?;
    let (_b, mut b) = device()?;
    assert!(endpoints(&mut a, &mut b, Desktop).is_err());
    let (a_id, b_id) = (a.identity.fingerprint(), b.identity.fingerprint());
    let (s, c) = endpoints(&mut a, &mut b, Pair)?;
    timeout(Duration::from_secs(4), async {
        tokio::try_join!(
            s.pair(|fp| std::future::ready(Ok(fp == b_id))),
            c.pair(|fp| std::future::ready(Ok(fp == a_id)))
        )
    })
    .await??;
    let (_, duplicate) = endpoints(&mut a, &mut b, Pair)?;
    let error = timeout(
        Duration::from_secs(2),
        duplicate.pair(|_| async { panic!("alta duplicada") }),
    )
    .await?
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "el equipo o su nombre ya está registrado"
    );
    assert!(endpoints(&mut b, &mut a, Desktop).is_err());
    let (s, c) = endpoints(&mut a, &mut b, Desktop)?;
    let (mut host, mut viewer) = tokio::try_join!(s.start(), c.start())?;
    let movement = Input {
        sequence: 1,
        after: 0,
        x: 65535,
        y: 0,
        kind: Kind::Move,
    };
    viewer
        .conn
        .send_datagram(movement.encode().to_vec().into())?;
    let data = timeout(Duration::from_secs(2), host.conn.read_datagram()).await??;
    assert_eq!(Input::decode(&data, true)?, movement);
    let click = Input {
        sequence: 2,
        kind: Kind::Down(protocol::LEFT),
        ..movement
    };
    viewer.tx.write_all(&click.encode()).await?;
    let mut buf = [0; INPUT_LEN];
    host.rx.read_exact(&mut buf).await?;
    assert_eq!(Input::decode(&buf, false)?, click);
    // Incluso con ambos flujos llenos debe progresar el canal de control.
    timeout(Duration::from_secs(5), async {
        for tag in [1, 2] {
            let mut video = host.conn.open_uni().await?;
            video.write_all(&vec![tag; protocol::MAX_FRAME]).await?;
            video.finish()?;
        }
        host.tx.write_all(b"control").await?;
        let mut ctl = [0; 7];
        viewer.rx.read_exact(&mut ctl).await?;
        assert_eq!(&ctl, b"control");
        for tag in [1, 2] {
            let mut video = viewer.conn.accept_uni().await?;
            let received = video.read_to_end(protocol::MAX_FRAME).await?;
            assert_eq!(received.len(), protocol::MAX_FRAME);
            assert!(received.iter().all(|&byte| byte == tag));
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    host.revoke().await?;
    timeout(Duration::from_secs(2), viewer.conn.closed()).await?;
    drop(viewer);
    assert!(endpoints(&mut a, &mut b, Desktop).is_err());
    Ok(())
}

#[tokio::test]
async fn named_desktops_pin_one_destination_even_for_manual_connections() -> Result<()> {
    let (_a, mut a) = device()?;
    let (_b, mut b) = device()?;
    let (_c, mut c) = device()?;
    timeout(Duration::from_secs(5), async {
        for (host, name) in [(&mut a, "Book"), (&mut c, "MSI")] {
            let (s, v) = endpoints(host, &mut b, Pair)?;
            tokio::try_join!(
                s.pair(|_| async { Ok(true) }),
                v.pair_named(name, |_| async { Ok(true) })
            )?;
        }
        assert!(endpoints(&mut a, &mut b, Desktop).is_err());
        b.select_viewer(Some("MSI"))?;
        let (s, v) = endpoints(&mut a, &mut b, Desktop)?;
        let (x, y) = tokio::join!(s.start(), v.start());
        assert!(x.is_err() && y.is_err());
        drop((x, y));
        let (s, v) = endpoints(&mut c, &mut b, Desktop)?;
        let (host, viewer) = tokio::try_join!(s.start(), v.start())?;
        viewer.revoke().await?;
        drop(host);
        b.select_viewer(None)?;
        assert_eq!(b.peer(Viewer)?, Some(a.identity.fingerprint()));
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn unpaired_listener_denies_access_and_leaves_local_control_free() -> Result<()> {
    let (_a, a) = device()?;
    let (_b, mut b) = device()?;
    let mut service = transport::Service::listen(&a, "127.0.0.1:0".parse()?)?;
    b.approve(Viewer, &a.identity.fingerprint())?;
    let viewer = Pending::new(&mut b, Viewer, Desktop, service.local_addr()?)?;
    tokio::select! {
        result = timeout(Duration::from_secs(3), viewer.start()) => assert!(result?.is_err()),
        _ = service.accept(false) => panic!("se admitió un visor sin vínculos"),
    }
    assert!(a.claim()?.is_some());
    Ok(())
}

#[tokio::test]
async fn two_listeners_can_reverse_roles_but_cannot_loop() -> Result<()> {
    use transport::{Service, connect};
    let (home_a, a) = device()?;
    let (home_b, b) = device()?;
    let (_home_c, c) = device()?;
    for (host, viewer) in [(&a, &b), (&b, &a)] {
        host.approve(Host, &viewer.identity.fingerprint())?;
        viewer.approve(Viewer, &host.identity.fingerprint())?;
    }
    a.approve_named(Host, &c.identity.fingerprint(), "MSI")?;
    c.approve(Viewer, &a.identity.fingerprint())?;
    drop((a, b));
    let a = Installation::open_shared(&home_a.path().join("vano"))?;
    let b = Installation::open_shared(&home_b.path().join("vano"))?;
    let addr = "127.0.0.1:0".parse()?;
    let mut sa = Service::listen(&a, addr)?;
    let mut sb = Service::listen(&b, addr)?;
    let (lan_a, lan_b) = (sa.local_addr()?, sb.local_addr()?);
    timeout(Duration::from_secs(5), async {
        let viewer = a.claim()?.unwrap();
        let ((_, host), client) = tokio::try_join!(
            sb.accept(false),
            connect(&a, lan_b, false, |_, _, _| Ok(()))
        )?;
        assert!(b.claim()?.is_none());
        tokio::select! {
            r = connect(&c, lan_a, false, |_, _, _| Ok(())) =>
                assert_eq!(r.err().unwrap().to_string(), "equipo ocupado"),
            _ = sa.accept(false) => panic!("se aceptó control mientras actuaba de visor"),
        }
        host.finish(true).await;
        drop((client, viewer));
        assert!(b.claim()?.is_none()); // Aún no se ha retirado la pantalla.
        sb.release();
        let _viewer = b.claim()?.unwrap();
        let _links = tokio::try_join!(
            sa.accept(false),
            connect(&b, lan_a, false, |_, _, _| Ok(()))
        )?;
        assert!(a.claim()?.is_none());
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn reject_either_unknown_identity() -> Result<()> {
    let (_a, mut a) = device()?;
    let (_b, mut b) = device()?;
    let (_c, c) = device()?;
    for bad_server in [false, true] {
        a.approve(
            Host,
            &if bad_server { &b } else { &c }.identity.fingerprint(),
        )?;
        b.approve(
            Viewer,
            &if bad_server { &c } else { &a }.identity.fingerprint(),
        )?;
        let (s, v) = endpoints(&mut a, &mut b, Desktop)?;
        let (left, right) = timeout(Duration::from_secs(5), async {
            tokio::join!(s.start(), v.start())
        })
        .await?;
        assert!(left.is_err() && right.is_err());
        drop((left, right));
        a.revoke(Host)?;
        b.revoke(Viewer)?;
    }
    Ok(())
}

#[tokio::test]
async fn no_access_during_pairing_or_on_refusal() -> Result<()> {
    let (_a, mut a) = device()?;
    let (_b, mut b) = device()?;
    let (s, c) = endpoints(&mut a, &mut b, Pair)?;
    assert!(s.start().await.is_err() && c.start().await.is_err());
    let (s, c) = endpoints(&mut a, &mut b, Pair)?;
    let result = timeout(Duration::from_secs(5), async {
        tokio::join!(
            s.pair(|_| async { Ok(true) }),
            c.pair(|_| async { Ok(false) })
        )
    })
    .await?;
    assert!(result.0.is_err() && result.1.is_err());
    assert_eq!(a.peer(Host)?, None);
    assert_eq!(b.peer(Viewer)?, None);
    assert!(Pending::new(&mut a, Host, Pair, "0.0.0.0:0".parse()?).is_err());
    Ok(())
}

#[tokio::test]
async fn removal_while_listening_blocks_access() -> Result<()> {
    let (home, mut a) = device()?;
    let (_b, mut b) = device()?;
    a.approve(Host, &b.identity.fingerprint())?;
    b.approve(Viewer, &a.identity.fingerprint())?;
    let (s, c) = endpoints(&mut a, &mut b, Desktop)?;
    std::fs::remove_file(home.path().join("vano/host"))?;
    let (host, _) = timeout(Duration::from_secs(5), async {
        tokio::join!(s.start(), c.start())
    })
    .await?;
    assert_eq!(
        host.err().expect("acceso indebido").to_string(),
        "acceso revocado"
    );
    Ok(())
}

#[tokio::test]
async fn phone_compares_one_code_and_preserves_laptop() -> Result<()> {
    use session::Role::MobileHost;
    let (_a, mut a) = device()?;
    let (_b, mut b) = device()?;
    let (_c, c) = device()?;
    let laptop = c.identity.fingerprint();
    a.approve(Host, &laptop)?;
    a.set_portal_token(Some("permiso"))?;
    for accept in [false, true] {
        let s = Pending::new(&mut a, MobileHost, Mode::MobilePair, "127.0.0.1:0".parse()?)?;
        let v = Pending::new(&mut b, Viewer, Mode::MobilePair, s.local_addr()?)?;
        let (mut left, mut right) = (String::new(), String::new());
        let (x, y) = timeout(Duration::from_secs(5), async {
            tokio::join!(
                s.pair(|code| async {
                    left = code;
                    Ok(true)
                }),
                v.pair(|code| async {
                    right = code;
                    Ok(accept)
                })
            )
        })
        .await?;
        assert_eq!(left, right);
        assert_eq!(left.len(), 9);
        assert!(left.chars().filter(char::is_ascii_digit).count() == 8);
        assert_eq!((x.is_ok(), y.is_ok()), (accept, accept));
        assert_eq!(a.peer(MobileHost)?.is_some(), accept);
        assert_eq!(b.peer(Viewer)?.is_some(), accept);
    }
    assert_eq!(a.peer(MobileHost)?, Some(b.identity.fingerprint()));
    a.revoke(MobileHost)?;
    assert_eq!(a.peer(Host)?, Some(laptop));
    assert_eq!(a.portal_token()?.as_deref(), Some("permiso"));
    Ok(())
}

#[tokio::test]
async fn mobile_pairs_three_hosts_and_probes_without_opening_a_desktop() -> Result<()> {
    use session::Role::MobileHost;
    use transport::{Probe, Routes, Service};
    let (_phone, mut phone) = device()?;
    let addr = "127.0.0.1:0".parse()?;
    for name in ["Torre", "Galaxy Book", "MSI"] {
        let (_dir, mut host) = device()?;
        let server = Pending::new(&mut host, MobileHost, Mode::MobilePair, addr)?;
        let client = Pending::new(&mut phone, Viewer, Mode::MobilePair, server.local_addr()?)?;
        timeout(Duration::from_secs(5), async {
            tokio::try_join!(
                server.pair(|_| async { Ok(true) }),
                client.pair_named(name, |_| async { Ok(true) }),
            )
        })
        .await??;
        phone.select_viewer(Some(name))?;
        assert_eq!(phone.peer(Viewer)?, Some(host.identity.fingerprint()));
        let mut service = Service::listen(&host, addr)?;
        Routes {
            lan: service.local_addr()?,
            public: None,
            discovery: None,
        }
        .save(&phone)?;
        for busy in [false, true] {
            let probe = Probe::new(&phone)?;
            tokio::select! {
                result = probe.available(|_, _, _| Ok(())) => assert_eq!(result?, !busy),
                _ = service.accept(busy) => panic!("consulta abrió el escritorio"),
            }
            assert!(host.claim()?.is_some());
        }
    }
    assert_eq!(phone.peers(Viewer)?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn probe_does_not_consume_a_manual_mobile_listener() -> Result<()> {
    use session::Role::MobileHost;
    use transport::{Probe, Routes};
    let (_a, mut host) = device()?;
    let (_b, mut phone) = device()?;
    host.approve(MobileHost, &phone.identity.fingerprint())?;
    phone.approve(Viewer, &host.identity.fingerprint())?;
    let server = Pending::new(&mut host, MobileHost, Desktop, "127.0.0.1:0".parse()?)?;
    let lan = server.local_addr()?;
    Routes {
        lan,
        public: None,
        discovery: None,
    }
    .save(&phone)?;
    let client = async {
        assert!(Probe::new(&phone)?.available(|_, _, _| Ok(())).await?);
        Pending::new(&mut phone, Viewer, Desktop, lan)?
            .start()
            .await
    };
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(server.start(), client)
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn phone_and_laptop_authorizations_are_distinct() -> Result<()> {
    use session::Role::MobileHost;
    let (_a, mut tower) = device()?;
    let (_b, mut phone) = device()?;
    let (_c, mut laptop) = device()?;
    let addr = "127.0.0.1:0".parse()?;
    for (role, mode) in [(MobileHost, Pair), (Host, Mode::MobilePair)] {
        let err = Pending::new(&mut tower, role, mode, addr).err().unwrap();
        assert_eq!(err.to_string(), "alta incompatible");
    }
    tower.approve(MobileHost, &phone.identity.fingerprint())?;
    tower.approve(Host, &laptop.identity.fingerprint())?;
    for client in [&phone, &laptop] {
        client.approve(Viewer, &tower.identity.fingerprint())?;
    }
    for (role, client) in [(MobileHost, &mut laptop), (Host, &mut phone)] {
        let host = Pending::new(&mut tower, role, Desktop, addr)?;
        let viewer = Pending::new(client, Viewer, Desktop, host.local_addr()?)?;
        let (s, v) = timeout(Duration::from_secs(5), async {
            tokio::join!(host.start(), viewer.start())
        })
        .await?;
        assert!(s.is_err() && v.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn service_requires_pins_and_reserves_the_desktop() -> Result<()> {
    use session::Role::MobileHost;
    let (_a, a) = device()?;
    let (_b, mut b) = device()?;
    let (_c, mut c) = device()?;
    let (_d, mut d) = device()?;
    let (_e, mut e) = device()?;
    a.approve(Host, &b.identity.fingerprint())?;
    a.approve_named(Host, &c.identity.fingerprint(), "MSI")?;
    a.approve(MobileHost, &d.identity.fingerprint())?;
    for v in [&b, &c, &d, &e] {
        v.approve(Viewer, &a.identity.fingerprint())?;
    }
    let mut service = transport::Service::listen(&a, "127.0.0.1:0".parse()?)?;
    let addr = service.local_addr()?;
    timeout(Duration::from_secs(8), async {
        let (_other, mut other) = device()?;
        let pair = Pending::new(&mut other, Viewer, Pair, addr)?;
        tokio::select! {
            r = pair.pair(|_| async { panic!("alta en el servicio") }) => assert!(r.is_err()),
            _ = service.accept(false) => panic!("alta admitida"),
        }
        let unknown = Pending::new(&mut e, Viewer, Desktop, addr)?;
        tokio::select! {
            r = unknown.start() => assert!(r.is_err()),
            _ = service.accept(false) => panic!("intruso admitido"),
        }
        for (v, name) in [(&mut b, "Galaxy Book"), (&mut c, "MSI")] {
            let pending = Pending::new(v, Viewer, Desktop, addr)?;
            let ((peer, host), viewer) = tokio::try_join!(service.accept(false), pending.start())?;
            assert_eq!(peer.name, name);
            assert_eq!(peer.role, Host);
            let busy = Pending::new(&mut d, Viewer, Desktop, addr)?;
            tokio::select! {
                r = busy.start() => assert_eq!(r.err().unwrap().to_string(), "equipo ocupado"),
                _ = service.accept(true) => panic!("segunda sesión admitida"),
            }
            assert!(host.conn.close_reason().is_none());
            host.finish(true).await;
            drop(viewer);
        }
        let pending = Pending::new(&mut d, Viewer, Desktop, addr)?;
        let ((peer, _host), _viewer) = tokio::try_join!(service.accept(false), pending.start())?;
        assert_eq!(peer.role, MobileHost);
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn expired_linux_reservation_only_recovers_its_peer_until_the_next_session() -> Result<()> {
    use transport::{Probe, Routes, Service, connect};
    let (_a, a) = device()?;
    let (_b, b) = device()?;
    let (_c, c) = device()?;
    let book = b.identity.fingerprint();
    a.approve(Host, &book)?;
    a.approve_named(Host, &c.identity.fingerprint(), "MSI")?;
    for viewer in [&b, &c] {
        viewer.approve(Viewer, &a.identity.fingerprint())?;
    }
    let mut server = Service::listen(&a, "127.0.0.1:0".parse()?)?;
    let lan = server.local_addr()?;
    Routes {
        lan,
        public: None,
        discovery: None,
    }
    .save(&c)?;
    let available = || async { Probe::new(&c)?.available(|_, _, _| Ok(())).await };
    let dial = |app, resume| connect(app, lan, resume, |_, _, _| Ok(()));
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(server.accept(false), dial(&b, false))?;
        tokio::select! {
            r = available() => assert!(!r?),
            _ = server.reserved(&book) => panic!("P consumió la reserva"),
        }
        server.release();
        assert!(a.claim()?.is_some());
        tokio::select! {
            r = dial(&c, true) => assert_eq!(r.err().unwrap().to_string(), "sesión terminada"),
            _ = server.after_timeout(&book) => panic!("reanudó otra huella"),
        }
        let ((peer, _), _) = tokio::try_join!(server.after_timeout(&book), async {
            assert!(available().await?);
            dial(&b, true).await
        })?;
        assert_eq!(peer.pin, book);
        server.release();
        let ((peer, _), _) = tokio::try_join!(server.after_timeout(&book), dial(&c, false))?;
        assert_eq!(peer.pin, c.identity.fingerprint());
        server.release();
        tokio::select! {
            r = dial(&b, true) => assert_eq!(r.err().unwrap().to_string(), "sesión terminada"),
            _ = server.accept(false) => panic!("reabrió tras un cierre"),
        }
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn routes_belong_to_the_pinned_tower_and_only_its_peer_can_resume() -> Result<()> {
    use transport::{Route, Routes, Service, connect};
    let (_a, a) = device()?;
    let (_b, b) = device()?;
    let (_c, c) = device()?;
    let pin = a.identity.fingerprint();
    let book = b.identity.fingerprint();
    a.approve(Host, &book)?;
    a.approve_named(Host, &c.identity.fingerprint(), "MSI")?;
    b.approve(Viewer, &pin)?;
    c.approve(Viewer, &pin)?;
    let mut service = Service::listen(&a, "127.0.0.1:0".parse()?)?;
    let lan = service.local_addr()?;
    let mut saved = Routes {
        lan,
        public: Some("94.26.61.21".parse()?),
        discovery: Some("100.100.1.1".parse()?),
    };
    saved.save(&b)?;
    let direct = |_: &std::net::UdpSocket, address, route| {
        assert_eq!((address, route), (lan, Route::Lan));
        Ok(())
    };
    timeout(Duration::from_secs(5), async {
        let ((peer, _host), _client) =
            tokio::try_join!(service.next(None), connect(&b, lan, false, direct))?;
        assert_eq!(peer.pin, book);
        tokio::select! {
            r=connect(&c,lan,true,direct)=>assert_eq!(r.err().unwrap().to_string(),"equipo ocupado"),
            _=service.next(Some(&book))=>panic!("otro equipo retomó el escritorio"),
        }
        tokio::select! {
            r=connect(&b,lan,true,direct)=>assert_eq!(r.err().unwrap().to_string(),"sesión terminada"),
            _=service.next(None)=>panic!("reintento automático tras Cortar"),
        }
        tokio::select! {
            r=connect(&b,lan,false,direct)=>assert_eq!(r.err().unwrap().to_string(),"equipo ocupado"),
            _=service.next(Some(&book))=>panic!("alta manual sobre la sesión en curso"),
        }
        let ((peer, _host), _client) =
            tokio::try_join!(service.next(Some(&book)), connect(&b, lan, true, direct))?;
        assert_eq!(peer.pin, book);
        tokio::select! {
            r=connect(&c,lan,false,direct)=>assert_eq!(r.err().unwrap().to_string(),"equipo ocupado"),
            _=service.reserved(&book)=>panic!("otro equipo tomó una reserva"),
        }
        let ((peer, _host), _client) =
            tokio::try_join!(service.reserved(&book), connect(&b, lan, false, direct))?;
        assert_eq!(peer.pin, book);
        assert!(a.claim()?.is_none());
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    assert_eq!(Routes::load(&b)?, Some(saved));
    saved.public = saved.discovery;
    assert!(saved.save(&b).is_err());
    assert_ne!(Routes::load(&b)?, Some(saved));
    b.revoke(Viewer)?;
    b.approve(Viewer, &c.identity.fingerprint())?;
    assert_eq!(Routes::load(&b)?, None);
    Ok(())
}

#[tokio::test]
async fn voice_requires_current_demand_local_consent_and_matching_surface() -> Result<()> {
    use tokio::sync::{oneshot, watch};
    use transport::voice;
    let (_a, mut a) = device()?;
    let (_b, mut b) = device()?;
    a.approve(Host, &b.identity.fingerprint())?;
    b.approve(Viewer, &a.identity.fingerprint())?;
    let (server, client) = endpoints(&mut a, &mut b, Desktop)?;
    let (mut host, mut viewer) = tokio::try_join!(server.start(), client.start())?;
    let mut invalid = viewer.conn.open_uni().await?;
    invalid.write_all(&[41; 16]).await?;
    let (bad, state) = watch::channel(0);
    let rejected = timeout(
        Duration::from_secs(2),
        voice::permission(&host.conn, [42; 16], bad),
    )
    .await?
    .unwrap_err();
    assert_eq!(rejected.to_string(), "micrófono anterior al permiso");
    assert_eq!(*state.borrow(), 0);
    let mut surface = voice::Switch::default();
    surface.set(true);
    let (permission, mut state) = watch::channel(0);
    let grant = [42; 16];
    let (tx, rx) = oneshot::channel();
    let send = voice::send(
        &viewer.conn,
        &mut viewer.rx,
        grant,
        surface.subscribe(),
        move |capture| {
            let _ = tx.send(capture);
            Ok(())
        },
    );
    let allowed = voice::permission(&host.conn, grant, permission);
    let check = async {
        let mut mic = rx.await?;
        state.wait_for(|v| *v == 2).await?;
        assert_eq!(mic.requested(), 0);
        host.tx.write_all(&[0, 2, 0]).await?;
        mic.push(9, &[7; 480])?;
        host.tx.write_all(&[9]).await?;
        while mic.requested() != 9 {
            tokio::task::yield_now().await;
        }
        mic.push(9, &[500; 270])?;
        surface.set(false);
        assert_eq!(mic.requested(), 0);
        mic.push(9, &[500; 480])?;
        state.wait_for(|v| *v == 0).await?;
        surface.set(true);
        assert_eq!(mic.requested(), 0);
        host.tx.write_all(&[0, 3, 0, 10]).await?;
        while mic.requested() != 10 {
            tokio::task::yield_now().await;
        }
        mic.restart()?;
        mic.push(9, &[500; 480])?;
        mic.push(10, &[0; 479])?;
        assert!(
            timeout(Duration::from_millis(50), host.conn.read_datagram())
                .await
                .is_err()
        );
        mic.push(10, &[0])?;
        let packet = host.conn.read_datagram().await?;
        let data = packet.strip_prefix(grant.as_slice()).unwrap();
        assert!(data.len() > INPUT_LEN + 2);
        assert!(voice::decode(data, 11)?.is_none());
        let audio = voice::decode(data, 10)?.unwrap();
        assert_eq!((audio.surface, audio.index), (10, 0));
        let mut decoder = opus::Decoder::new(48000, opus::Channels::Mono)?;
        let mut pcm = [0; 480];
        assert_eq!(decoder.decode(audio.payload, &mut pcm, false)?, 480);
        assert!(pcm.iter().all(|x| x.abs() < 12));
        host.tx.write_all(&[0; 4]).await?;
        while mic.requested() != 0 {
            tokio::task::yield_now().await;
        }
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(3), async {
        tokio::select! {
            r = send => panic!("terminó el envío {r:?}"),
            r = allowed => panic!("terminó el permiso {r:?}"),
            r = check => r,
        }
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn clipboard_waits_for_ownership_and_never_echoes_or_overwrites_newer_copies() -> Result<()> {
    use tokio::time::sleep;
    use transport::clipboard::{self, Clip, Command, MAX_PNG, MAX_TEXT};

    let (_a, mut a) = device()?;
    let (_b, mut b) = device()?;
    a.approve(Host, &b.identity.fingerprint())?;
    b.approve(Viewer, &a.identity.fingerprint())?;
    let (s, v) = endpoints(&mut a, &mut b, Desktop)?;
    let (host, viewer) = tokio::try_join!(s.start(), v.start())?;
    let (mut tower, tx, _) = clipboard::channel();
    let (mut phone, rx, mut paste) = clipboard::channel();
    let ctrl = Kind::Down(29);
    let v = Kind::Down(47);
    let text = Clip::Text("áé 漢字 🚀".as_bytes().to_owned());
    assert!(text.valid());
    assert!(!Clip::Text(vec![255]).valid());
    assert!(!Clip::Text(vec![0; MAX_TEXT + 1]).valid());
    assert!(!Clip::Png(vec![0; MAX_PNG + 1]).valid());
    let mut png = Vec::new();
    {
        let encoder = png::Encoder::new(&mut png, 2, 2);
        encoder.write_header()?.write_image_data(&[1, 2, 3, 4])?;
    }
    let image = Clip::Png(png);
    assert!(image.valid());
    let exercise = async {
        // No se importa ni se solicita la selección que precede a la sesión.
        sleep(Duration::from_millis(30)).await;
        assert!(tower.commands.is_empty() && phone.commands.is_empty());
        assert!(paste.allow(ctrl).await);
        let empty = async {
            let Some(Command::Read(read)) = phone.commands.recv().await else {
                panic!()
            };
            assert!(read.send(None).is_ok());
        };
        assert!(tokio::join!(paste.allow(v), empty).0);
        assert!(paste.allow(Kind::Up(47)).await);
        assert!(paste.allow(Kind::Up(29)).await);
        assert!(tower.commands.is_empty());
        tower.changed(Some(image.clone()));
        let Some(Command::Set(clip, ack, guard)) = phone.commands.recv().await else {
            panic!()
        };
        assert!(clip == image && !guard.has_changed()?);
        ack.send(true).unwrap();
        // Si el gestor republica una copia idéntica, no vuelve a la torre.
        phone.changed(Some(image.clone()));
        sleep(Duration::from_millis(20)).await;
        assert!(tower.commands.is_empty());

        assert!(paste.allow(v).await);
        assert!(paste.allow(ctrl).await);
        {
            let pending = paste.allow(v);
            tokio::pin!(pending);
            tokio::select! {
                _ = &mut pending => panic!("V anticipada"),
                command = phone.commands.recv() => {
                    let Some(Command::Read(read)) = command else {panic!()};
                    // La lectura del PNG o texto pendiente termina mientras se pega.
                    phone.changed(Some(text.clone()));
                    assert!(read.send(Some(text.clone())).is_ok());
                }
            }
            let Some(Command::Set(clip, ack, _)) = tower.commands.recv().await else {
                panic!()
            };
            assert!(clip == text);
            assert!(
                timeout(Duration::from_millis(20), &mut pending)
                    .await
                    .is_err()
            );
            ack.send(true).unwrap();
            assert!(pending.await);
        }
        // El hash conocido no basta cuando el destino acaba de cambiar a secreto.
        let answer = async {
            let Some(Command::Read(read)) = phone.commands.recv().await else {
                panic!()
            };
            assert!(read.send(Some(text.clone())).is_ok());
            let Some(Command::Read(read)) = tower.commands.recv().await else {
                panic!()
            };
            assert!(read.send(None).is_ok());
        };
        assert!(tokio::join!(paste.allow(v), answer).0);
        assert!(paste.allow(Kind::Up(47)).await);
        tower.changed(None);
        sleep(Duration::from_millis(30)).await;
        let private = async {
            let Some(Command::Read(read)) = phone.commands.recv().await else {
                panic!()
            };
            assert!(read.send(Some(text.clone())).is_ok());
        };
        assert!(tokio::join!(paste.allow(v), private).0);
        assert!(paste.allow(Kind::Up(47)).await);
        assert!(tower.commands.is_empty());
        tower.changed(Some(image.clone()));
        let Some(Command::Set(clip, ack, guard)) = phone.commands.recv().await else {
            panic!()
        };
        assert!(clip == image);
        // La oferta anterior termina de llegar después de cambiar el origen.
        phone.changed(Some(text.clone()));
        assert!(guard.has_changed()?);
        ack.send(false).unwrap();
        let Some(Command::Set(clip, ack, _)) = tower.commands.recv().await else {
            panic!()
        };
        assert!(clip == text);
        ack.send(true).unwrap();
        // El PNG comenzó a leerse antes de la última copia de la torre.
        // Aunque termine después de rechazarla, nunca debe reemplazarla.
        sleep(Duration::from_millis(30)).await;
        let base = phone.revision();
        tower.changed(Some(image.clone()));
        let Some(Command::Set(_, ack, _)) = phone.commands.recv().await else {
            panic!()
        };
        phone.changes.send_replace((base, Some(text.clone())));
        ack.send(false).unwrap();
        sleep(Duration::from_millis(50)).await;
        assert!(tower.commands.is_empty());
        // En el otro orden, la torre rechaza primero la copia del visor
        // y luego termina de leer su PNG. Tampoco se debe pegar ese PNG.
        let base = tower.revision();
        phone.changed(Some(text.clone()));
        let Some(Command::Set(_, ack, _)) = tower.commands.recv().await else {
            panic!()
        };
        tower.changes.send_replace((base, Some(image)));
        ack.send(false).unwrap();
        sleep(Duration::from_millis(50)).await;
        let read = async {
            let Some(Command::Read(read)) = phone.commands.recv().await else {
                panic!()
            };
            assert!(read.send(Some(text)).is_ok());
        };
        assert!(!tokio::join!(paste.allow(v), read).0);
        assert!(!paste.allow(Kind::Up(47)).await);
        assert!(paste.allow(Kind::Up(29)).await);
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        _=clipboard::host(&host.conn,[3;16],tx) => unreachable!(),
        _=clipboard::client(&viewer.conn,[3;16],rx) => unreachable!(),
        result=timeout(Duration::from_secs(3),exercise)=>result?,
    }
}

#[tokio::test]
async fn clipboard_drops_stale_paste_without_delaying_other_chords() -> Result<()> {
    use transport::clipboard;
    let (device, _port, mut paste) = clipboard::channel();
    let key = |sequence, kind| Input {
        sequence,
        after: 0,
        x: 0,
        y: 0,
        kind,
    };
    assert!(paste.filter(key(1, Kind::Down(97))).await.is_some());
    for modifier in [56, 100, 125, 126] {
        assert!(paste.allow(Kind::Down(modifier)).await);
        assert!(paste.allow(Kind::Down(47)).await);
        assert!(paste.allow(Kind::Up(47)).await);
        assert!(paste.allow(Kind::Up(modifier)).await);
    }
    assert!(paste.filter(key(2, Kind::Down(47))).await.is_none());
    assert!(paste.filter(key(3, Kind::Up(47))).await.is_none());
    assert_eq!(paste.filter(key(4, Kind::Move)).await.unwrap().after, 1);
    assert!(paste.allow(Kind::Up(97)).await);
    assert!(paste.allow(Kind::Down(47)).await);
    drop(device);
    drop(_port);
    assert!(paste.allow(Kind::Down(29)).await);
    assert!(paste.allow(Kind::Down(47)).await);
    assert!(paste.allow(Kind::Up(47)).await);
    Ok(())
}

#[tokio::test]
async fn peer_without_clipboard_support_keeps_normal_paste() -> Result<()> {
    let (_a, mut a) = device()?;
    let (_b, mut b) = device()?;
    a.approve(Host, &b.identity.fingerprint())?;
    b.approve(Viewer, &a.identity.fingerprint())?;
    let (s, v) = endpoints(&mut a, &mut b, Desktop)?;
    let (_host, viewer) = tokio::try_join!(s.start(), v.start())?;
    let (mut phone, rx, mut paste) = transport::clipboard::channel();
    tokio::select! {
        _=transport::clipboard::client(&viewer.conn,[3;16],rx)=>unreachable!(),
        command=timeout(Duration::from_secs(3),phone.commands.recv())=>assert!(command?.is_none()),
    };
    assert!(paste.allow(Kind::Down(29)).await);
    assert!(paste.allow(Kind::Down(47)).await);
    Ok(())
}

#[tokio::test]
async fn camera_needs_both_request_and_consent_and_drops_late_packets() -> Result<()> {
    use tokio::{
        sync::{mpsc, watch},
        time::sleep,
    };
    use transport::{
        camera::{self, MAX_PACKET},
        voice::Switch,
    };
    let (_a, mut a) = device()?;
    let (_b, mut b) = device()?;
    a.approve(Host, &b.identity.fingerprint())?;
    b.approve(Viewer, &a.identity.fingerprint())?;
    let (s, v) = endpoints(&mut a, &mut b, Desktop)?;
    let (host, viewer) = tokio::try_join!(s.start(), v.start())?;
    let mut consent = Switch::default();
    let (capture, client) = camera::channel(consent.subscribe());
    let (request, demand) = watch::channel(0);
    let (sender, mut frames) = mpsc::channel::<protocol::CameraFrame>(4);
    let wait = async |on| {
        loop {
            let value = capture.requested();
            if (value != 0) == on {
                return value;
            }
            sleep(Duration::from_millis(2)).await;
        }
    };
    let exercise = async {
        assert_eq!(capture.requested(), 0);
        request.send_replace(1);
        sleep(Duration::from_millis(35)).await;
        assert_eq!(capture.requested(), 0);
        consent.set(true);
        let first = wait(true).await;
        assert!(capture.push(first, 4, vec![1]).is_err());
        assert!(capture.push(first, 0, vec![1; MAX_PACKET + 1]).is_err());
        capture.push(first, 3, vec![7; 7000])?;
        let image = loop {
            let f = frames.recv().await.unwrap();
            if !f.data.is_empty() {
                break f;
            }
        };
        assert_eq!(
            (image.request, image.rotation, image.data),
            (1, 3, vec![7; 7000])
        );
        consent.set(false);
        assert_eq!(capture.requested(), 0);
        assert!(capture.push(first, 0, vec![8]).is_err());
        assert!(frames.recv().await.unwrap().data.is_empty());
        consent.set(true);
        let second = wait(true).await;
        assert_ne!(first, second);
        request.send_replace(0);
        wait(false).await;
        request.send_replace(2);
        let third = wait(true).await;
        assert_ne!(second, third);
        assert!(capture.push(second, 0, vec![9]).is_err());
        capture.push(third, 0, vec![10])?;
        loop {
            let f = frames.recv().await.unwrap();
            if !f.data.is_empty() {
                assert_eq!((f.request, f.data), (2, vec![10]));
                break;
            }
        }
        drop(consent);
        assert!(capture.closed());
        assert_eq!(capture.requested(), 0);
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result=camera::host(&host.conn,[2;16],demand,sender)=>result,
        _=client.send(&viewer.conn,[2;16])=>unreachable!(),
        result=timeout(Duration::from_secs(3),exercise)=>result?,
    }
}

#[tokio::test]
async fn camera_rejects_pre_grant_stream() -> Result<()> {
    let (_a, mut a) = device()?;
    let (_b, mut b) = device()?;
    a.approve(Host, &b.identity.fingerprint())?;
    b.approve(Viewer, &a.identity.fingerprint())?;
    let (s, v) = endpoints(&mut a, &mut b, Desktop)?;
    let (host, viewer) = tokio::try_join!(s.start(), v.start())?;
    let (mut tx, _rx) = viewer.conn.open_bi().await?;
    tx.write_all(&[0; 16]).await?;
    let (_request, demand) = tokio::sync::watch::channel(1);
    let (sender, _frames) = tokio::sync::mpsc::channel(4);
    let result = timeout(
        Duration::from_secs(2),
        transport::camera::host(&host.conn, [2; 16], demand, sender),
    )
    .await?;
    assert_eq!(
        result.unwrap_err().to_string(),
        "cámara anterior al permiso"
    );
    Ok(())
}
