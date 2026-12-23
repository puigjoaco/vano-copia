use crate::{
    check_profile,
    control::{Control, Phase},
    host,
};
use anyhow::Result;
use futures_util::StreamExt;
use protocol::Video;
use session::{AccessError, Installation, Peer, Role};
use std::{collections::HashMap, net::SocketAddr, time::Duration};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::timeout,
};
use transport::{Link, Service};
use zbus::{Connection, Proxy, zvariant::Value};

const NOTIFICATIONS: &str = "org.freedesktop.Notifications";

async fn notify(
    proxy: &Proxy<'_>,
    name: &str,
    replace: u32,
    title: &str,
    actions: &[&str],
    lifetime: i32,
) -> Result<u32> {
    let hints = HashMap::<&str, Value<'_>>::new();
    Ok(timeout(
        Duration::from_secs(2),
        proxy.call(
            "Notify",
            &(
                "Vano", replace, "vano", title, name, actions, hints, lifetime,
            ),
        ),
    )
    .await??)
}

pub(crate) fn repair_hint(target: &str) -> String {
    format!(
        "Si KDE bloquea el acceso a {target}, abre allí «Este equipo». Desactiva y vuelve a activar «Permitir que otros entren». Si aparece el aviso, pulsa «Reparar»."
    )
}

// Al abrir desde el menú no hay una terminal para mostrar el error.
// En la notificación solo se muestran mensajes locales.
pub async fn unavailable(error: &anyhow::Error, name: Option<&str>) {
    let body = match AccessError::of(error) {
        Some(AccessError::Busy) => "El equipo de destino ya está en otra sesión de Vano.",
        Some(e @ (AccessError::LocalBusy | AccessError::MissingWake)) => e.message(),
        Some(AccessError::Ambiguous) => {
            "Haz clic derecho en Vano y elige un equipo, o busca su nombre en el menú de aplicaciones."
        }
        Some(AccessError::Unknown) => "Abre Vano y elige un destino de la lista de Equipos.",
        Some(AccessError::Unpaired) => "Abre Vincular equipo en ambos computadores.",
        Some(AccessError::Vpn) => "La VPN usa la ruta al equipo. Revisa el nodo de salida.",
        Some(AccessError::NoRoute) => "No se pudo llegar al equipo. Revisa la red y el servicio.",
        Some(AccessError::MissingRoute) => {
            "En Equipos, abre el menú del destino y cambia la dirección."
        }
        _ => {
            let target = name
                .filter(|v| session::valid_name(v))
                .unwrap_or("el otro equipo");
            return notice(
                &format!("No se pudo abrir el escritorio. {}", repair_hint(target)),
                -1,
            )
            .await;
        }
    };
    notice(body, -1).await;
}

pub async fn offer_wake() -> Result<bool> {
    let bus = Connection::session().await?;
    let proxy = Proxy::new(
        &bus,
        NOTIFICATIONS,
        "/org/freedesktop/Notifications",
        NOTIFICATIONS,
    )
    .await?;
    let mut actions = proxy.receive_signal("ActionInvoked").await?;
    let mut closed = proxy.receive_signal("NotificationClosed").await?;
    let id = notify(
        &proxy,
        "El equipo no responde.",
        0,
        "Vano",
        &["wake", "Encender"],
        15000,
    )
    .await?;
    let wait = async {
        loop {
            tokio::select! {
                biased;
                Some(event) = actions.next() => {
                    if let Ok((n, action)) = event.body().deserialize::<(u32, &str)>()
                        && n == id && action == "wake" { return true; }
                }
                Some(event) = closed.next() => {
                    if let Ok((n, _)) = event.body().deserialize::<(u32, u32)>()
                        && n == id { return false; }
                }
                else => return false,
            }
        }
    };
    Ok(timeout(Duration::from_secs(16), wait)
        .await
        .unwrap_or(false))
}

pub(crate) async fn notice(body: &str, lifetime: i32) {
    let _ = timeout(Duration::from_secs(2), async {
        let bus = Connection::session().await?;
        let proxy = Proxy::new(
            &bus,
            NOTIFICATIONS,
            "/org/freedesktop/Notifications",
            NOTIFICATIONS,
        )
        .await?;
        notify(&proxy, body, 0, "Vano", &[], lifetime).await
    })
    .await;
}

async fn run(app: &Installation, addr: SocketAddr) -> Result<()> {
    let first = addr == "0.0.0.0:48372".parse()?;
    let bus = Connection::session().await?;
    let proxy = Proxy::new(
        &bus,
        NOTIFICATIONS,
        "/org/freedesktop/Notifications",
        NOTIFICATIONS,
    )
    .await?;
    // En un arranque en frío Plasma puede tardar más que el plazo de Notify.
    // Esperar antes de que el visor inicie su negociación. El aviso con
    // «Cortar» sigue siendo obligatorio y la reserva conserva su vencimiento.
    if first && std::path::Path::new("/run/vano-inicio").is_dir() {
        let _ = timeout(
            Duration::from_secs(6),
            proxy.call_method("GetServerInformation", &()),
        )
        .await;
    }
    // El compositor puede arrancar mientras QUIC termina de enviar el
    // cierre del greeter. Dejarle soltar UDP sin reiniciar la unidad.
    let mut server = listen(app, addr, if first { 10 } else { 0 }).await?;
    eprintln!("Vano disponible en {}", server.local_addr()?);
    let mut control = Control::start(&bus, app, &server).await?;
    #[link(name = "systemd")]
    unsafe extern "C" {
        fn sd_notify(unset: i32, state: *const std::ffi::c_char) -> i32;
    }
    // SAFETY: cadena estática terminada en NUL. Sin NOTIFY_SOCKET devuelve 0.
    let ready = unsafe { sd_notify(0, c"READY=1".as_ptr()) };
    if ready < 0 {
        return Err(std::io::Error::from_raw_os_error(-ready).into());
    }
    let mut initial = first;
    while let Some(mut phone) = sessions(app, &mut server, initial, &mut control, &proxy).await? {
        initial = false;
        // La reserva ya excluye visores y actualizaciones. Soltar la escucha
        // pública antes de enlazar el mismo puerto solo a la interfaz física.
        drop(server);
        let result = tokio::select! {
            result = phone.run() => result,
            _ = control.interrupt(None) => return Ok(()),
        };
        server = listen(app, addr, 40).await?;
        control.resume(&server)?;
        phone.finish(result).await;
    }
    Ok(())
}

async fn listen(app: &Installation, addr: SocketAddr, retries: usize) -> Result<Service<'_>> {
    let mut attempts = 0;
    let mut server = loop {
        match Service::desktop(app, addr) {
            Err(error)
                if attempts < retries
                    && error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) =>
            {
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            result => break result?,
        }
    };
    crate::update::offer(&mut server);
    Ok(server)
}

async fn sessions<'a>(
    app: &'a Installation,
    server: &mut Service<'a>,
    mut first: bool,
    control: &mut Control<'a>,
    proxy: &Proxy<'_>,
) -> Result<Option<Box<crate::pairing::mobile::Window>>> {
    let mut incoming = None;
    loop {
        let (peer, mut link) = if let Some(next) = incoming.take() {
            next
        } else {
            let accept = async {
                if std::mem::take(&mut first) {
                    crate::greeter::accept(app, server, None).await
                } else {
                    server.accept(false).await
                }
            };
            tokio::select! {
                biased;
                phone = control.interrupt(None) => return Ok(phone),
                link = accept => link?,
            }
        };
        let mut actions = proxy.receive_signal("ActionInvoked").await?;
        let id = match notify(
            proxy,
            &peer.name,
            0,
            "Sesión iniciada",
            &["stop", "Cortar"],
            0,
        )
        .await
        {
            Ok(id) => id,
            Err(error) => {
                eprintln!("No se pudo anunciar la sesión: {error:#}");
                link.finish(false).await;
                server.release();
                continue;
            }
        };
        eprintln!("Sesión iniciada con {} ({:?})", peer.name, peer.role);
        let session_id = getrandom::u64()?.max(1);
        let cut = async {
            while let Some(event) = actions.next().await {
                if let Ok((n, action)) = event.body().deserialize::<(u32, String)>()
                    && n == id
                    && action == "stop"
                {
                    break;
                }
            }
        };
        tokio::pin!(cut);
        let mut screen = None;
        let mut expired_desktop = false;
        let mobile = peer.role == Role::MobileHost;
        let result = loop {
            control.phase(session_id, &peer, Phase::Active).await?;
            let conn = link.conn.clone();
            let run = async {
                // Conservar la respuesta de «Cortar» durante la prueba de VA-API.
                let role = peer.role;
                let local =
                    tokio::task::spawn_blocking(move || crate::host_video(role, Video::default()))
                        .await??;
                let video = check_profile(&mut link, false, peer.role, local).await?;
                host::desktop(&mut link, video, mobile, &mut screen).await
            };
            let mut next = None;
            let result = tokio::select! {
                biased;
                _ = control.interrupt(Some(&peer)) => {
                    conn.close(0u32.into(), b"corte");
                    break Ok(());
                }
                _ = &mut cut => {
                    conn.close(0u32.into(), b"corte");
                    eprintln!("Corte local");
                    break Ok(());
                }
                _ = conn.closed() => Ok(()),
                next_link = server.next(Some(&peer.pin)) => {
                    next = Some(next_link?.1);
                    Ok(())
                }
                result = run => result,
            };
            if let Some(session) = &mut screen {
                session.desktop.pause();
            }
            let reason = conn.close_reason();
            let lost = match &reason {
                Some(quinn::ConnectionError::ApplicationClosed(end)) => {
                    end.error_code == 5u32.into()
                }
                Some(quinn::ConnectionError::TimedOut) => true,
                None if result
                    .as_ref()
                    .is_err_and(|e| e.is::<tokio::time::error::Elapsed>()) =>
                {
                    conn.close(5u32.into(), b"cambio");
                    true
                }
                _ => false,
            };
            if reason.is_some() && !lost {
                drop(next.take());
            }
            link.finish(result.is_ok()).await;
            if let Some(replacement) = next {
                link = replacement;
            } else if lost {
                eprintln!("Se reserva la sesión durante 20 segundos");
                let deadline = control.phase(session_id, &peer, Phase::Reserved).await?;
                let mut tick = tokio::time::interval(Duration::from_millis(150));
                let expired = tokio::time::sleep_until(deadline);
                tokio::pin!(expired);
                let accepted = server.reserved(&peer.pin);
                tokio::pin!(accepted);
                let replacement = loop {
                    tokio::select! {
                        biased;
                        _ = control.interrupt(Some(&peer)) => break None,
                        _ = &mut cut => break None,
                        _ = &mut expired => {
                            expired_desktop = !mobile && screen.is_some();
                            break None;
                        },
                        _ = tick.tick() => if let Some(session) = &mut screen && session.desktop.check().is_err() { break None; },
                        incoming = &mut accepted => break Some(incoming?.1),
                    }
                };
                let Some(replacement) = replacement else {
                    break Ok(());
                };
                link = replacement;
            } else {
                break result;
            }
        };
        drop(screen);
        server.release();
        eprintln!("Sesión terminada con {}", peer.name);
        if let Err(e) = result {
            eprintln!("Fin de sesión: {e:#}");
        }
        // Sin reserva ni captura. Conservar «Cortar» en el mismo aviso
        // mientras se admita una reapertura automática del último visor.
        if expired_desktop
            && notify(
                proxy,
                &peer.name,
                id,
                "Sesión terminada. Puede reconectarse durante 10 minutos.",
                &["stop", "Cortar"],
                0,
            )
            .await
            .is_ok_and(|n| n == id)
        {
            incoming = reopen(server, control, &peer, session_id, &mut cut).await?;
        }
        control.ended().await?;
        if let Err(e) = notify(proxy, &peer.name, id, "Sesión terminada", &[], -1).await {
            eprintln!("No se pudo anunciar el cierre: {e:#}");
        }
    }
}

async fn reopen<'a>(
    server: &mut Service<'a>,
    control: &mut Control<'a>,
    peer: &Peer,
    id: u64,
    cut: impl Future<Output = ()>,
) -> Result<Option<(Peer, Link<'a>)>> {
    let deadline = control.phase(id, peer, Phase::Reopening).await?;
    tokio::select! {
        biased;
        _ = control.interrupt(Some(peer)) => Ok(None),
        _ = cut => Ok(None),
        _ = tokio::time::sleep_until(deadline) => Ok(None),
        next = server.after_timeout(&peer.pin) => Ok(Some(next?)),
    }
}

pub async fn serve(app: &Installation, addr: SocketAddr) -> Result<()> {
    let mut term = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = term.recv() => Ok(()),
        result = tokio::signal::ctrl_c() => Ok(result?),
        result = run(app, addr) => result,
    }
}

#[cfg(test)]
mod tests;
