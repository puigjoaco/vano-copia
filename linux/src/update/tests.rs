use super::*;
use std::os::unix::fs::MetadataExt;

fn version(n: u64, id: char) -> String {
    format!("{n:020} {}", id.to_string().repeat(40))
}

#[test]
fn only_the_installed_versioned_tower_can_offer_updates() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut paths = Paths {
        state: dir.path().to_owned(),
        bin: env::current_exe()?,
    };
    let v = version(10, 'a');
    assert!(!paths.can_offer(&v));
    fs::write(paths.state.join("torre"), [])?;
    assert!(paths.can_offer(&v));
    assert!(!paths.can_offer("sin versión"));
    paths.bin = dir.path().join("otro");
    fs::write(&paths.bin, b"otro")?;
    assert!(!paths.can_offer(&v));
    Ok(())
}

#[test]
fn only_a_strictly_greater_build_may_replace_the_binary() -> Result<()> {
    let current = version(99, 'b');
    assert!(newer(&current, &version(100, 'a'))?);
    assert!(!newer(&current, &version(98, 'f'))?);
    assert!(!newer(&current, &current)?);
    assert!(newer(&current, &version(99, 'a')).is_err());
    for bad in [
        version(0, 'a'),
        version(100, 'g'),
        "100 a".into(),
        "sin versión".into(),
    ] {
        assert!(newer(&bad, &current).is_err());
        assert!(newer(&current, &bad).is_err());
    }
    Ok(())
}

#[test]
fn connecting_or_matching_a_name_never_grants_code_execution() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = Installation::open(&dir.path().join("app"))?;
    let pin = session::fingerprint(b"servidor");
    app.approve(Role::Viewer, &pin)?;
    assert!(select(&mut app)?.is_none());
    app.approve_named(Role::Host, &session::fingerprint(b"otra"), "Torre")?;
    assert!(select(&mut app)?.is_none());
    app.approve(Role::MobileHost, &pin)?;
    assert!(select(&mut app)?.is_none());
    app.revoke(Role::MobileHost)?;
    app.approve_named(Role::Host, &pin, "Distinto")?;
    assert!(select(&mut app)?.is_none());
    app.set_update_source(Some(&pin))?;
    assert_eq!(select(&mut app)?.as_deref(), Some("Torre"));
    app.set_update_source(None)?;
    assert!(select(&mut app)?.is_none());
    assert!(app.authorize_update().is_err());
    app.revoke_named(Role::Host, "Distinto")?;
    assert!(select(&mut app)?.is_none());
    Ok(())
}

#[test]
fn explicit_grant_is_private_revocable_and_bound_to_the_certificate() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("app");
    let app = Installation::open(&state)?;
    let pin = session::fingerprint(b"torre");
    assert!(app.set_update_source(Some(&pin)).is_err());
    app.approve_named(Role::Viewer, &pin, "Casa")?;
    app.set_update_source(Some(&pin))?;
    assert_eq!(
        fs::metadata(state.join("actualizaciones"))?.mode() & 0o777,
        0o600
    );
    drop(app);
    let mut app = Installation::open_shared(&state)?;
    assert_eq!(select(&mut app)?.as_deref(), Some("Casa"));
    assert!(app.devices()?.is_empty());
    app.set_update_source(None)?;
    assert!(select(&mut app)?.is_none());
    app.set_update_source(Some(&pin))?;
    app.revoke_named(Role::Viewer, "Casa")?;
    assert!(app.update_source()?.is_none());
    app.approve_named(Role::Viewer, &session::fingerprint(b"reemplazo"), "Casa")?;
    assert!(select(&mut app)?.is_none());
    Ok(())
}

#[test]
fn size_and_hash_must_both_match() -> Result<()> {
    let hash = session::fingerprint(b"vano");
    let inspect =
        |size, contents| check(4, size, digest::digest(&SHA256, contents), hash.as_bytes());
    assert!(inspect(3, b"vano").is_err());
    assert!(inspect(5, b"vano").is_err());
    assert!(inspect(4, b"Vano").is_err());
    assert_eq!(inspect(4, b"vano")?, hash);
    Ok(())
}

#[tokio::test]
async fn atomic_replacement_and_rollback_restore_file_and_inventory() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = Paths {
        state: dir.path().join("estado"),
        bin: dir.path().join("vano"),
    };
    fs::create_dir(&paths.state)?;
    fs::write(&paths.bin, b"anterior")?;
    fs::write(paths.state.join("vano.anterior"), b"ajeno")?;
    let old_hash = session::fingerprint(b"anterior");
    let new_hash = session::fingerprint(b"nuevo");
    let mut old = File::open(&paths.bin)?;
    let mut temp = paths.temporary("descarga")?;
    assert_eq!(temp.path(), paths.state.join("descarga"));
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    temp.write_all(b"nuevo")?;
    let ino = temp.as_file().metadata()?.ino();
    paths.save(&old_hash, &new_hash, false)?;
    paths.replace(temp.into_temp_path(), &new_hash)?;
    assert_eq!(paths.bin.metadata()?.ino(), ino);
    assert_eq!(paths.bin.metadata()?.mode() & 0o777, 0o700);
    let mut original = String::new();
    old.read_to_string(&mut original)?;
    assert_eq!(original, "anterior");
    assert_eq!(fs::read(&paths.bin)?, b"nuevo");
    let inventory = paths.state.join("vano.sha256");
    assert_eq!(fs::read_to_string(&inventory)?, paths.checksum(&new_hash));
    assert_eq!(fs::read(paths.state.join("previo"))?, b"anterior");
    paths.rollback().await?;
    assert_eq!(old.metadata()?.ino(), paths.bin.metadata()?.ino());
    assert_eq!(fs::read(&paths.bin)?, b"anterior");
    assert_eq!(fs::read_to_string(inventory)?, paths.checksum(&old_hash));
    assert!(!paths.state.join("pendiente").exists());
    assert_eq!(fs::read(paths.state.join("vano.anterior"))?, b"ajeno");
    Ok(())
}

#[tokio::test]
async fn authenticated_but_corrupt_download_is_never_executed_or_installed() -> Result<()> {
    check_download(false).await
}

#[tokio::test]
async fn revocation_after_selection_prevents_even_the_version_check() -> Result<()> {
    check_download(true).await
}

async fn check_download(revoke: bool) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Installation::open(&dir.path().join("host"))?;
    let mut viewer = Installation::open(&dir.path().join("viewer"))?;
    host.approve(Role::Host, &viewer.identity.fingerprint())?;
    viewer.approve(Role::Viewer, &host.identity.fingerprint())?;
    viewer.set_update_source(Some(&host.identity.fingerprint()))?;
    assert!(select(&mut viewer)?.is_some());
    let mut server = transport::Service::listen(&host, "127.0.0.1:0".parse()?)?;
    transport::Routes {
        lan: server.local_addr()?,
        public: None,
        discovery: None,
    }
    .save(&viewer)?;
    async fn offer(
        tx: &mut quinn::SendStream,
        rx: &mut quinn::RecvStream,
        data: &[u8],
    ) -> Result<()> {
        rx.read_to_end(61).await?;
        tx.write_all(version(u64::MAX, 'b').as_bytes()).await?;
        tx.write_all(&4u64.to_be_bytes()).await?;
        tx.write_all(session::fingerprint(b"vano").as_bytes())
            .await?;
        tx.write_all(data).await?;
        Ok(())
    }
    if revoke {
        viewer.set_update_source(None)?;
        server.offer_updates(|tx, rx| Box::pin(offer(tx, rx, b"vano")));
    } else {
        server.offer_updates(|tx, rx| Box::pin(offer(tx, rx, b"Vano")));
    }
    let bin_dir = dir.path().join("bin");
    fs::create_dir(&bin_dir)?;
    let bin = bin_dir.join("vano");
    fs::write(&bin, b"vigente")?;
    let paths = Paths {
        state: dir.path().join("estado"),
        bin,
    };
    fs::create_dir(&paths.state)?;
    let local = version(1, 'a');
    let result = tokio::select! {
        result = download(&viewer, &paths, &local) => result,
        _ = server.accept(false) => bail!("la consulta entró al escritorio"),
        _ = tokio::time::sleep(Duration::from_secs(3)) => bail!("sin respuesta"),
    };
    assert_eq!(
        result.unwrap_err().to_string(),
        if revoke {
            "origen de actualizaciones revocado"
        } else {
            "SHA-256 incorrecto"
        }
    );
    assert_eq!(fs::read(&paths.bin)?, b"vigente");
    assert_eq!(paths.state.read_dir()?.count(), 0);
    assert_eq!(bin_dir.read_dir()?.count(), 1);
    Ok(())
}

#[tokio::test]
async fn update_connections_respect_both_kinds_of_occupation() -> Result<()> {
    check_server(Role::Host, true).await
}

#[tokio::test]
async fn mobile_pin_cannot_request_a_linux_binary() -> Result<()> {
    check_server(Role::MobileHost, true).await
}

#[tokio::test]
async fn a_listener_without_an_offer_rejects_the_update_handshake() -> Result<()> {
    check_server(Role::Host, false).await
}

async fn check_server(role: Role, offer: bool) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Installation::open(&dir.path().join("host"))?;
    let viewer = Installation::open(&dir.path().join("viewer"))?;
    host.approve(role, &viewer.identity.fingerprint())?;
    viewer.approve(Role::Viewer, &host.identity.fingerprint())?;
    let mut server = transport::Service::listen(&host, "127.0.0.1:0".parse()?)?;
    transport::Routes {
        lan: server.local_addr()?,
        public: None,
        discovery: None,
    }
    .save(&viewer)?;
    if offer {
        server.offer_updates(|tx, _| {
            Box::pin(async move {
                tx.write_all(b"solo consulta").await?;
                Ok(())
            })
        });
    }
    for (incoming, outgoing) in [(true, false), (false, true), (false, false)] {
        let _claim = outgoing.then(|| host.claim().unwrap().unwrap());
        let client = async {
            let link = transport::connect_update(&viewer).await;
            if incoming || outgoing || !offer || role == Role::MobileHost {
                assert_eq!(link.err().unwrap().to_string(), "equipo ocupado");
            } else {
                let mut link = link?;
                assert_eq!(link.rx.read_to_end(32).await?, b"solo consulta");
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            result = client => result?,
            _ = server.accept(incoming) => bail!("una consulta abrió el escritorio"),
            _ = tokio::time::sleep(Duration::from_secs(3)) => bail!("consulta bloqueada"),
        }
    }
    Ok(())
}
