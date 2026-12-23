//! Los gestos de tres dedos de Plasma son globales. El complemento dura
//! lo mismo que la ventana, incluso si muere el visor.
use crate::workspace::ScriptFile;
use anyhow::{Context, Result, ensure};
use session::GestureHint;
use std::time::Duration;
use tokio::{sync::watch, time::timeout};
use zbus::{Connection, Proxy, fdo, message::Header, names::OwnedUniqueName};

struct Bridge {
    kwin: OwnedUniqueName,
    ready: watch::Sender<bool>,
}

#[zbus::interface(name = "app.vano.Gestures")]
impl Bridge {
    fn ready(&self, available: bool, #[zbus(header)] header: Header<'_>) {
        if header.sender() == Some(&self.kwin) {
            self.ready.send_replace(available);
        }
    }
}

pub(super) fn start(
    hint: Option<GestureHint>,
    fallback: impl FnOnce(&'static str) + Send + 'static,
) {
    tokio::spawn(async move {
        // En pantalla completa Plasma puede ocultar las notificaciones.
        const NOTICE: &str = "Quien esté junto al equipo remoto puede ver la sesión.";
        if !matches!(
            timeout(Duration::from_secs(1), show("video-display", NOTICE)).await,
            Ok(Ok(()))
        ) {
            fallback(NOTICE);
        }
        if let Err(e) = install(hint).await {
            eprintln!("Gestos o pista de Vano no disponibles: {e:#}");
        }
    });
}

async fn show(icon: &str, text: &str) -> Result<()> {
    let bus = Connection::session().await?;
    Proxy::new(
        &bus,
        "org.kde.plasmashell",
        "/org/kde/osdService",
        "org.kde.osdService",
    )
    .await?
    .call::<_, _, ()>("showText", &(icon, text))
    .await?;
    Ok(())
}

async fn install(hint: Option<GestureHint>) -> Result<()> {
    let bus = Connection::session().await?;
    let kwin = fdo::DBusProxy::new(&bus)
        .await?
        .get_name_owner("org.kde.KWin".try_into()?)
        .await?;
    let peer = bus.unique_name().context("D-Bus sin nombre de cliente")?;
    let scripting = Proxy::new(&bus, kwin.as_str(), "/Scripting", "org.kde.kwin.Scripting").await?;
    let (ready, mut enabled) = watch::channel(false);
    bus.object_server()
        .at(
            "/Vano",
            Bridge {
                kwin: kwin.clone(),
                ready,
            },
        )
        .await?;
    let plugin = format!("vano-gestos-{}", std::process::id());
    let program = include_str!("gestures.qml")
        .replace("VIEWER_PID", &std::process::id().to_string())
        .replace("VIEWER_PLUGIN", &plugin)
        .replace("VIEWER_BUS", peer.as_str());
    let file = ScriptFile::new("qml", &program)?;
    let id: i32 = scripting
        .call("loadDeclarativeScript", &(file.path()?, &plugin))
        .await?;
    ensure!(id >= 0, "KWin rechazó los gestos");
    let run = async {
        Proxy::new(
            &bus,
            kwin.as_str(),
            format!("/Scripting/Script{id}"),
            "org.kde.kwin.Script",
        )
        .await?
        .call::<_, _, ()>("run", &())
        .await?;
        enabled.changed().await?;
        ensure!(
            *enabled.borrow(),
            "Plasma usa los gestos verticales para cambiar de escritorio"
        );
        Ok::<_, anyhow::Error>(())
    };
    if let Err(e) = timeout(Duration::from_secs(2), run)
        .await
        .context("KWin no confirmó los gestos")
        .and_then(|r| r)
    {
        let _ = scripting
            .call::<_, _, bool>("unloadScript", &(&plugin,))
            .await;
        return Err(e);
    }
    drop(file);
    if let Some(hint) = hint {
        // No sustituir el aviso de visibilidad con la pista de gestos.
        tokio::time::sleep(Duration::from_secs(2)).await;
        show(
            "input-touchpad",
            "Tres dedos ↓ Escritorio local   ↑ Volver a Vano",
        )
        .await?;
        hint.shown()?;
    }
    Ok(())
}

#[test]
fn only_kwin_can_enable_the_hint() -> Result<()> {
    let (ready, rx) = watch::channel(false);
    let bridge = Bridge {
        kwin: ":1.2".try_into()?,
        ready,
    };
    for (sender, expected) in [(":1.7", false), (":1.2", true)] {
        let msg = zbus::Message::method_call("/Vano", "Ready")?
            .sender(sender)?
            .build(&true)?;
        bridge.ready(true, msg.header());
        assert_eq!(*rx.borrow(), expected);
    }
    Ok(())
}
