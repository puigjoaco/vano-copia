use super::*;
use crate::control;
use anyhow::{Context, ensure};
use std::{
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use zbus::proxy::PropertyStream;

// Solo el proceso hijo ve este bus, sin directorios de servicios ni activación.
#[test]
fn private_bus() -> Result<()> {
    if std::env::var_os("VANO_TEST_BUS").is_none() {
        let home = tempfile::tempdir()?;
        let config = home.path().join("bus.conf");
        std::fs::write(
            &config,
            r#"<busconfig>
          <type>session</type><listen>unix:tmpdir=/tmp</listen>
          <policy context="default">
            <allow send_destination="*" eavesdrop="true"/>
            <allow receive_sender="*" eavesdrop="true"/>
            <allow own="*"/>
          </policy>
        </busconfig>"#,
        )?;
        let status = Command::new("timeout")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("VANO_TEST_BUS", "1")
            .env("HOME", home.path())
            .env("XDG_RUNTIME_DIR", home.path())
            .env("XDG_STATE_HOME", home.path())
            .env("XDG_DATA_HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path())
            .env("XDG_CACHE_HOME", home.path())
            .args(["30", "dbus-run-session"])
            .arg(format!("--config-file={}", config.display()))
            .arg("--")
            .arg(std::env::current_exe()?)
            .args(["--exact", "service::tests::private_bus", "--nocapture"])
            .status()?;
        ensure!(status.success(), "falló el proceso de prueba: {status}");
        return Ok(());
    }
    let names = Command::new("busctl")
        .arg(format!(
            "--address={}",
            std::env::var("DBUS_SESSION_BUS_ADDRESS")?
        ))
        .args([
            "call",
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "ListActivatableNames",
        ])
        .output()?;
    ensure!(
        names.status.success()
            && matches!(
                std::str::from_utf8(&names.stdout)?.trim(),
                "as 0" | "as 1 \"org.freedesktop.DBus\""
            ),
        "bus sin aislar"
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async { timeout(Duration::from_secs(20), exercise()).await? })
}

struct Notifications;

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        _app: &str,
        replace: u32,
        _icon: &str,
        _title: &str,
        _name: &str,
        _actions: Vec<String>,
        _hints: HashMap<String, Value<'_>>,
        _lifetime: i32,
    ) -> u32 {
        replace.max(1)
    }
}

type State = (u64, String, String, String, String, String, u64);

async fn change(events: &mut PropertyStream<'_, State>, phase: &str) -> Result<State> {
    let state = timeout(Duration::from_secs(3), events.next())
        .await
        .with_context(|| format!("sin señal para {phase}"))?
        .context("bus cerrado")?
        .get()
        .await?;
    assert_eq!(state.5, phase);
    if phase.is_empty() {
        assert_eq!(state, State::default());
    }
    Ok(state)
}

#[tokio::test]
async fn revocation_warns_when_an_older_service_or_sddm_holds_the_desktop() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("vano");
    let editor = Installation::open_shared(&path)?;
    let other = Installation::open_shared(&path)?;
    let pin = session::fingerprint(b"equipo");
    let screen = other.claim()?.unwrap();
    for role in [Role::Host, Role::MobileHost] {
        editor.approve(role, &pin)?;
        let error = control::revoke(&editor, role, None).await.unwrap_err();
        assert!(error.to_string().contains("vano-inicio.service"));
        assert!(other.devices()?.is_empty());
    }
    control::set_source(&editor, None).await?;
    drop(screen);
    editor.approve(Role::Host, &pin)?;
    control::revoke(&editor, Role::Host, None).await
}

async fn exercise() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let phone = Installation::open(&tmp.path().join("phone"))?;
    let book = Installation::open(&tmp.path().join("book"))?;
    let host = crate::shared()?;
    let editor = crate::shared()?;
    let pin = phone.identity.fingerprint();
    for viewer in [&phone, &book] {
        viewer.approve(Role::Viewer, &host.identity.fingerprint())?;
    }
    editor.approve(Role::Viewer, &book.identity.fingerprint())?;
    editor.approve(Role::Host, &book.identity.fingerprint())?;
    crate::update::configure(&["permitir", "Torre"]).await?;
    assert_eq!(host.update_source()?, Some(book.identity.fingerprint()));
    assert!(!host.service_running()?);
    let bus = Connection::session().await?;
    let client = Connection::session().await?;
    client
        .object_server()
        .at("/org/freedesktop/Notifications", Notifications)
        .await?;
    client.request_name(NOTIFICATIONS).await?;
    let notices = Proxy::new(
        &bus,
        NOTIFICATIONS,
        "/org/freedesktop/Notifications",
        NOTIFICATIONS,
    )
    .await?;
    let mut server = Service::desktop(&host, "127.0.0.1:0".parse()?)?;
    let addr = server.local_addr()?;
    let mut control = Control::start(&bus, &host, &server).await?;
    assert!(editor.service_running()?);
    let proxy = Proxy::new(
        &client,
        "app.vano.Servicio",
        "/app/vano/Servicio",
        "app.vano.Servicio",
    )
    .await?;
    assert_eq!(proxy.get_property::<u32>("Version").await?, 1);
    // Un cliente cualquiera del bus no puede abrir una escucha de alta.
    bus.request_name(crate::app::NAME).await?;
    let rejected = proxy
        .call::<_, _, zbus::zvariant::OwnedFd>("VincularTelefono", &())
        .await;
    assert!(matches!(
        rejected.map_err(control::Error::from),
        Err(control::Error::NoDisponible(_))
    ));
    bus.release_name(crate::app::NAME).await?;
    client.request_name(crate::app::NAME).await?;
    let mut events = proxy.receive_property_changed::<State>("Sesion").await;
    change(&mut events, "").await?;

    let check = async {
        // Simular una nueva lista en disco. TLS la ignora hasta Recargar.
        editor.approve_named(Role::MobileHost, &pin, "Móvil")?;
        let dial = |resume| transport::connect(&phone, addr, resume, |_, _, _| Ok(()));
        assert!(dial(false).await.is_err());
        proxy.call::<_, _, ()>("Recargar", &()).await?;
        let link = dial(false).await?;
        let active = change(&mut events, "activa").await?;
        let mut request = crate::pairing::mobile::start(client.clone());
        request.states.changed().await?;
        assert_eq!(
            *request.states.borrow(),
            crate::pairing::State::Failed(crate::pairing::Error::Busy)
        );
        assert_ne!(active.0, 0);
        assert_eq!(active.1, pin);
        assert_eq!(active.2, "Móvil");
        assert_eq!(active.3, "movil");
        assert_eq!(active.4, "entrada");
        assert_eq!(active.6, 0);
        assert!(editor.claim()?.is_none());
        tokio::try_join!(
            crate::update::configure(&["revocar"]),
            control::revoke(&editor, Role::Host, None),
        )?;
        assert_eq!(host.update_source()?, None);
        assert!(link.conn.close_reason().is_none());
        assert_eq!(proxy.get_property::<State>("Sesion").await?, active);
        proxy.call::<_, _, ()>("Cortar", &(active.0,)).await?;
        assert!(editor.claim()?.is_some());
        link.conn.closed().await;
        change(&mut events, "").await?;

        let link = dial(false).await?;
        let id = change(&mut events, "activa").await?.0;
        assert_ne!(id, active.0);
        let stale = proxy
            .call::<_, _, ()>("Cortar", &(active.0,))
            .await
            .unwrap_err();
        assert!(matches!(
            control::Error::from(stale),
            control::Error::SesionCaducada(_)
        ));
        link.conn.close(5u32.into(), b"cambio");
        let reserve = change(&mut events, "reserva").await?;
        assert_eq!(reserve.0, id);
        assert_deadline(reserve.6, 20)?;
        assert!(editor.claim()?.is_none());
        proxy.call::<_, _, ()>("Cortar", &(id,)).await?;
        assert!(editor.claim()?.is_some());
        change(&mut events, "").await?;
        assert_eq!(
            AccessError::of(&dial(true).await.err().context("retomó tras el corte")?),
            Some(AccessError::Ended)
        );

        let link = dial(false).await?;
        change(&mut events, "activa").await?;
        control::revoke(&editor, Role::MobileHost, Some("Móvil")).await?;
        assert!(editor.claim()?.is_some());
        link.conn.closed().await;
        change(&mut events, "").await?;
        editor.approve_named(Role::MobileHost, &pin, "Móvil")?;
        assert!(
            dial(false).await.is_err(),
            "TLS aún admitía la huella revocada"
        );
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result = sessions(&host, &mut server, false, &mut control, &notices) => {
            result?;
            anyhow::bail!("salió el servicio");
        },
        result = check => result?,
    }

    // Sin captura real. Entrar en la misma espera que sigue al vencimiento
    // de una reserva Linux y comprobar que conserva la sesión libre.
    editor.approve(Role::Host, &book.identity.fingerprint())?;
    let peer = editor.peers(Role::Host)?.remove(0);
    let wait = async {
        let incoming = reopen(&mut server, &mut control, &peer, 27, std::future::pending()).await?;
        assert!(incoming.is_none());
        control.ended().await
    };
    let cut = async {
        let state = change(&mut events, "reapertura").await?;
        assert_eq!(state.0, 27);
        assert_eq!(state.3, "linux");
        assert_deadline(state.6, 600)?;
        assert!(editor.claim()?.is_some());
        proxy.call::<_, _, ()>("Recargar", &()).await?;
        proxy.call::<_, _, ()>("Cortar", &(27u64,)).await?;
        change(&mut events, "").await?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(wait, cut)?;
    tokio::select! {
        _ = server.accept(false) => anyhow::bail!("reapertura tras Cortar"),
        result = transport::connect(&book, addr, true, |_, _, _| Ok(())) =>
            assert_eq!(AccessError::of(&result.err().context("reapertura aceptada")?), Some(AccessError::Ended)),
    }
    let permissions = server.permissions();
    assert!(permissions.allows(&peer));
    let invalid = async {
        let path = crate::state_dir()?.join("host");
        let valid = std::fs::read(&path)?;
        std::fs::write(&path, "dañado")?;
        let error = proxy.call::<_, _, ()>("Recargar", &()).await.unwrap_err();
        assert!(matches!(
            control::Error::from(error),
            control::Error::Vinculos(_)
        ));
        assert!(!permissions.allows(&peer));
        std::fs::write(&path, valid)?;
        proxy.call::<_, _, ()>("Recargar", &()).await?;
        assert!(permissions.allows(&peer));
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        _ = control.interrupt(None) => anyhow::bail!("corte sin sesión"),
        result = invalid => result?,
    }
    drop(control);
    assert!(!host.service_running()?);
    control::revoke(&editor, Role::Viewer, Some("Torre")).await?;
    assert!(host.peers(Role::Viewer)?.is_empty());
    Ok(())
}

fn assert_deadline(deadline: u64, seconds: u64) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    assert!((now + seconds - 3..=now + seconds).contains(&deadline));
    Ok(())
}
