mod app;
mod client;
mod codecs;
mod control;
mod greeter;
mod host;
mod login;
mod pairing;
mod reconnect;
mod service;
mod stats;
mod update;
use linux::{input, sample, window};

use anyhow::{Context, Result, bail, ensure};
use protocol::{Codec, Video};
use session::{AccessError, Installation, Role};
use std::{
    env,
    io::{self, BufRead, Read, Write},
    net::SocketAddr,
    path::PathBuf,
    time::Duration,
};
use tokio::{sync::oneshot, time::timeout};
use transport::{Link, Mode, Pending};

type Grant = [u8; 16];

// La falta de control de datos no debe terminar una sesión de escritorio.
async fn clipboard(device: transport::clipboard::Device) {
    if linux::clipboard::run(device).await.is_err() {
        eprintln!("Portapapeles de Vano no disponible.");
    }
    std::future::pending().await
}

const HELP: &str = "Vano · escritorio Linux
  vano --version
  vano app                              Equipos, acceso y ajustes
  vano instalar torre|visor             Instalar para este usuario de Plasma
  vano desinstalar                      Retirar la instalación manual
  vano reparar                          Restablecer y comprobar el registro de KDE
  vano actualizaciones permitir NOMBRE  Confiar en sus ejecutables
  vano actualizaciones revocar          Dejar sin origen de actualizaciones
  vano actualizar                        Comprobar ahora (solo visor instalado)
  vano servicio [IP:PUERTO]             Solo equipos vinculados, UDP 48372
  vano equipos
  vano menu                             Sincronizar los accesos de Plasma
  vano rutas LAN:PUERTO [IP_PÚBLICA [IP_TAILSCALE]] [--equipo NOMBRE]
  vano abrir [NOMBRE] [--cpu]           Conectar por la mejor ruta guardada
  vano encender [NOMBRE] [--cpu]        Encender y conectar (por defecto Torre)
  vano olvidar-portal
  vano identidad
  vano vincular                         Vincular dos computadores en la LAN
  vano emparejar permitir|permitir-movil|conectar IP:PUERTO [NOMBRE]
  vano permitir IP:PUERTO [vídeo]       Permitir acceso a este equipo
  vano permitir-movil IP:PUERTO         Teléfono vinculado, pantalla virtual de KWin
  vano conectar IP:PUERTO [NOMBRE] [--cpu]  Conectar por la LAN
  vano revocar permitir|permitir-movil|conectar [NOMBRE]
  vano patron IP:PUERTO [vídeo]         Emitir prueba sin escritorio
  vano comprobar IP:PUERTO SEGUNDOS [NOMBRE] [--cpu]
  vano muestra [vídeo] > patron.vano    Generar 120 cuadros sintéticos
  vano verificar [--cpu] < patron.vano  Comprobar vídeo sin red ni ventana
Vídeo en el emisor: --mbps 10..150, --fps 30|60|120, --h264. Por defecto
HEVC según el visor, resolución del panel, 100 Mbps y hasta 120 fps.
En las órdenes con IP:PUERTO usa la dirección privada del emisor.
Para terminar pulsa Ctrl+Alt+Q en el visor, o escribe cerrar o revocar en la terminal.";

fn role(value: &str) -> Result<Role> {
    match value {
        "permitir" => Ok(Role::Host),
        "permitir-movil" => Ok(Role::MobileHost),
        "conectar" => Ok(Role::Viewer),
        _ => bail!("{HELP}"),
    }
}

fn state_dir() -> Result<PathBuf> {
    let state = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))
        .context("falta la carpeta personal")?;
    ensure!(state.is_absolute(), "ruta de estado inválida");
    Ok(state.join("vano"))
}

fn installation() -> Result<Installation> {
    Installation::open(&state_dir()?)
}

fn shared() -> Result<Installation> {
    Installation::open_shared(&state_dir()?)
}

fn viewer(name: Option<&str>) -> Result<(Installation, std::fs::File)> {
    let mut app = shared()?;
    let claim = app.claim()?.context(AccessError::LocalBusy)?;
    app.select_viewer(name)?;
    Ok((app, claim))
}

async fn line() -> Result<String> {
    // El hilo puede terminar con el proceso si se cierra la red mientras
    // espera. El runtime de Tokio no queda bloqueado al salir.
    let (send, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let read = io::stdin().lock().take(128).read_line(&mut text);
        let _ = send.send(read.map(|n| if n == 0 { String::new() } else { text }));
    });
    Ok(rx.await??)
}

async fn prompt(role: Role, own: String, peer: String) -> Result<bool> {
    if role == Role::MobileHost {
        println!(
            "Código {peer}\nCompara los ocho dígitos con el teléfono. Solo si coinciden, escribe aprobar."
        );
        io::stdout().flush()?;
        return Ok(line().await?.trim() == "aprobar");
    }
    let (host, viewer) = if role != Role::Viewer {
        (own, peer)
    } else {
        (peer, own)
    };
    println!(
        "Emisor  {host}\nVisor   {viewer}\nCompara las DOS huellas completas en ambos equipos. Si coinciden, escribe aprobar."
    );
    io::stdout().flush()?;
    Ok(line().await?.trim() == "aprobar")
}

async fn stop() -> Result<bool> {
    tokio::select! {
        signal = tokio::signal::ctrl_c() => { signal?; Ok(false) }
        local = terminal() => local,
    }
}

async fn terminal() -> Result<bool> {
    loop {
        let cmd = line().await?;
        if cmd.is_empty() {
            return std::future::pending().await;
        }
        match cmd.trim() {
            "revocar" => return Ok(true),
            "cerrar" => return Ok(false),
            "" => continue,
            _ => continue,
        }
    }
}

fn video_options(mut args: &[&str]) -> Result<Video> {
    let mut video = Video::default();
    while !args.is_empty() {
        args = match args {
            ["--h264", rest @ ..] => {
                video.codec = Codec::H264;
                rest
            }
            ["--mbps", rate, rest @ ..] => {
                video.mbps = rate.parse().context("Mbps inválidos")?;
                rest
            }
            ["--fps", rate, rest @ ..] => {
                video.fps = rate.parse().context("fps inválidos")?;
                rest
            }
            _ => bail!("{HELP}"),
        };
    }
    Video::decode(video.encode())
}

async fn check_profile(
    link: &mut Link<'_>,
    synthetic: bool,
    role: Role,
    local: Video,
) -> Result<Video> {
    negotiate(link, synthetic, role, local, None).await
}

async fn negotiate(
    link: &mut Link<'_>,
    synthetic: bool,
    role: Role,
    local: Video,
    capabilities: Option<u8>,
) -> Result<Video> {
    // Esta barrera precede a la pantalla y a toda entrada. El patrón sintético
    // jamás puede enviar clics automáticos a una sesión de escritorio.
    let [codec, fps, mbps] = local.encode();
    // Panel y sonido. Rechazar al visor antiguo antes de desviar la salida.
    const PANEL: u8 = 0x48;
    let profile = if role == Role::MobileHost {
        protocol::MOBILE
    } else {
        let tag = if synthetic {
            1
        } else {
            PANEL | capabilities.unwrap_or(0)
        };
        [tag, codec, fps, mbps]
    };
    timeout(Duration::from_secs(5), async {
        link.tx.write_all(&profile).await?;
        let mut other = [0u8; 4];
        link.rx.read_exact(&mut other).await?;
        let offer = role == Role::Host && !synthetic;
        ensure!(
            if offer {
                other[0] & !codecs::ALL == PANEL
            } else if role == Role::Viewer && !synthetic {
                other[0] == PANEL
            } else {
                profile[0] == other[0]
            },
            "perfil incompatible, comprueba las versiones y el modo de prueba"
        );
        let remote = Video::decode([other[1], other[2], other[3]])?;
        if role == Role::MobileHost {
            ensure!(other == profile, "perfil móvil incompatible");
            return Ok(remote);
        }
        // El visor comprueba la selección de la torre antes de enviar el modo.
        let mut host = if role != Role::Viewer { local } else { remote };
        if offer {
            host.codec = codecs::select(other[0] & codecs::ALL, local.codec)?;
            link.tx.write_all(&host.encode()[..1]).await?;
        }
        if let Some(mask) = capabilities {
            let mut selected = [0];
            link.rx.read_exact(&mut selected).await?;
            host.codec = codecs::select(mask, remote.codec)?;
            ensure!(
                host.encode()[0] == selected[0],
                "selección de códec incompatible"
            );
        }
        Ok(Video {
            fps: local.fps.min(remote.fps),
            ..host
        })
    })
    .await?
}

fn host_video(role: Role, mut video: Video) -> Result<Video> {
    if role == Role::Host {
        video.codec = codecs::host(video.codec)?;
    }
    Ok(video)
}

fn capabilities(cpu: &mut bool, viewer: &window::Viewer) -> u8 {
    use media::decoder::Backend;
    if !*cpu && viewer.backend() == Backend::Nvdec {
        return codecs::ALL;
    }
    *cpu |= viewer.backend() == Backend::Cpu;
    if !*cpu {
        match codecs::supported() {
            Ok(mask) => return mask,
            Err(e) => {
                eprintln!("VA-API no disponible, se usará CPU: {e:#}");
                *cpu = true;
            }
        }
    }
    codecs::CPU
}

async fn session(
    link: &mut Link<'_>,
    role: Role,
    test: Option<u64>,
    mut cpu: bool,
    mut video: Video,
) -> Result<()> {
    let mut viewer = if role == Role::Viewer && test.is_none() {
        let mut window = app::viewer::window()?;
        let panel = window.panel()?;
        video.fps = panel.fps_limit();
        Some((window, panel))
    } else {
        None
    };
    let offer = viewer.as_ref().map(|(v, _)| capabilities(&mut cpu, v));
    if cpu {
        video.fps = if viewer.is_some() { 30 } else { 60 };
    }
    video = host_video(role, video)?;
    let video = negotiate(link, test.is_some(), role, video, offer).await?;
    eprintln!(
        "Vídeo {:?}, {} Mbps, hasta {} fps",
        video.codec, video.mbps, video.fps
    );
    match role {
        Role::Host | Role::MobileHost => {
            host::run(link, test.is_some(), video, role == Role::MobileHost).await
        }
        Role::Viewer => {
            let run = client::run(
                link,
                test,
                cpu,
                video.codec,
                viewer.as_mut().map(|(v, p)| (v, *p)),
            );
            match test {
                Some(n) => timeout(Duration::from_secs(n + 10), run).await?,
                None => run.await,
            }
        }
    }
}

async fn open_desktop(
    app: &Installation,
    mut cpu: bool,
    mut wake: bool,
    stop: impl Future<Output = Result<()>>,
) -> Result<()> {
    tokio::pin!(stop);
    let lan = transport::Routes::load(app)?
        .context(AccessError::MissingRoute)?
        .lan;
    let mut window = None::<window::Viewer>;
    // Si ambos marcan a la vez, los dos tienen ya la reserva local.
    // La menor huella reintenta una vez por si el otro visor ya la liberó.
    let mut tiebreak = app
        .peer(Role::Viewer)?
        .is_some_and(|pin| app.identity.fingerprint() < pin);
    loop {
        let mut pump = tokio::time::interval(Duration::from_millis(150));
        pump.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let retry = window.is_some();
        let dial = |wake: bool| async move {
            if retry {
                reconnect::connect(app, lan).await
            } else if wake {
                ensure!(transport::wake::available(app), AccessError::MissingWake);
                service::notice("Encendiendo el equipo…", 3000).await;
                transport::wake::connect(app, |_, _, _| Ok(())).await
            } else {
                transport::connect(app, lan, false, |_, _, _| Ok(())).await
            }
        };
        let connect = dial(wake);
        tokio::pin!(connect);
        let mut link = loop {
            tokio::select! {
                biased;
                result = &mut stop => return result,
                _ = pump.tick(), if retry => {
                    let Some(events) = window.as_mut().unwrap().pump()? else { return Ok(()) };
                    events.clear();
                }
                result = &mut connect => match result {
                    Ok(link) => break link,
                    Err(e) if AccessError::of(&e) == Some(AccessError::NoRoute) && !wake && !retry && !app::viewer::managed() && transport::wake::available(app) => {
                        tokio::select! {
                            result = &mut stop => return result,
                            offer = service::offer_wake() => if !offer? { return Ok(()); }
                        }
                        wake = true;
                        connect.set(dial(true));
                    }
                    Err(e) if AccessError::of(&e) == Some(AccessError::Busy) && !retry && tiebreak => {
                        tiebreak = false;
                        tokio::select! {
                            result = &mut stop => return result,
                            _ = tokio::time::sleep(Duration::from_millis(350)) => (),
                        }
                        connect.set(dial(false));
                    }
                    Err(e) if AccessError::of(&e) == Some(AccessError::Ended) => return Ok(()),
                    Err(e) => return Err(e),
                },
            }
        };
        wake = false;
        if window.is_none() {
            window = Some(app::viewer::window()?);
        }
        let viewer = window.as_mut().unwrap();
        viewer.reset_input();
        let panel = viewer.panel()?;
        let mask = capabilities(&mut cpu, viewer);
        let local = Video {
            fps: if cpu { 30 } else { panel.fps_limit() },
            ..Video::default()
        };
        let profile = tokio::select! {
            result = &mut stop => {
                link.finish(true).await;
                return result;
            }
            profile = negotiate(&mut link, false, Role::Viewer, local, Some(mask)) => profile?,
        };
        eprintln!("Vídeo {:?}", profile.codec);
        let conn = link.conn.clone();
        let mut resumed = false;
        let result = tokio::select! {
            biased;
            result = &mut stop => {
                link.finish(true).await;
                return result;
            }
            reason = conn.closed() => Err(reason.into()),
            result = client::run(&mut link,None,cpu,profile.codec,Some((viewer, panel))) => result,
            _ = reconnect::Change::Resume.wait() => {
                resumed = true;
                Ok(())
            }
        };
        let reason = conn.close_reason();
        let elapsed = reason.is_none()
            && (resumed
                || result
                    .as_ref()
                    .is_err_and(|e| e.is::<tokio::time::error::Elapsed>()));
        let mut fallback = false;
        if !cpu
            && reason.is_none()
            && let Err(error) = &result
            && error.is::<linux::HardwareError>()
        {
            eprintln!("Se reabre por CPU a 30 fps: {error:#}");
            cpu = true;
            fallback = true;
        }
        if elapsed || fallback {
            conn.close(5u32.into(), b"cambio");
        }
        link.finish(result.is_ok()).await;
        match reason {
            _ if elapsed
                || fallback
                || matches!(reason, Some(quinn::ConnectionError::TimedOut))
                || matches!(&reason,Some(quinn::ConnectionError::ApplicationClosed(e)) if e.error_code.into_inner()==5) =>
            {
                viewer.reset_input();
                let handoff = matches!(&reason, Some(quinn::ConnectionError::ApplicationClosed(e))
                    if e.error_code == 5u32.into() && e.reason.as_ref() == protocol::HANDOFF);
                app::viewer::reconnecting(handoff);
                eprintln!(
                    "{}",
                    if handoff {
                        "Abriendo tu escritorio…"
                    } else {
                        "Reconectando…"
                    }
                );
            }
            Some(quinn::ConnectionError::ApplicationClosed(e))
                if e.error_code.into_inner() <= 1 =>
            {
                return Ok(());
            }
            _ => return result,
        }
    }
}

async fn command() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    if env::current_exe()?.ends_with("vano-inicio") {
        return match args.as_slice() {
            ["red", uid] => greeter::network(uid.parse()?).await,
            ["pantalla"] => greeter::graphics().await,
            _ => bail!("Se requiere una unidad de inicio de Vano"),
        };
    }
    update::install::check_package()?;
    if matches!(args.as_slice(), [] | ["--help"] | ["-h"]) {
        println!("{HELP}");
        return Ok(());
    }
    let cpu = args.last() == Some(&"--cpu");
    if cpu {
        args.pop();
    }
    let (role, addr, test, video) = match args.as_slice() {
        ["instalar", mode @ ("torre" | "visor" | "paquete")]
        | [mode @ ("adoptar" | "reinstalar")]
            if !cpu =>
        {
            let result = update::install::run(mode);
            if *mode == "adoptar" && result.is_ok() {
                login::notify_suspended().await;
            }
            if matches!(*mode, "paquete" | "adoptar" | "reinstalar") && result.is_err() {
                service::notice("No se pudo preparar Vano. Espera a que terminen las actualizaciones y vuelve a abrirlo desde el menú de Plasma.", -1).await;
            }
            return result;
        }
        ["desinstalar"] if !cpu => return update::install::run(args[0]),
        ["reparar"] if !cpu => {
            update::install::repair()?;
            return linux::kwin::Output::check_interfaces().await;
        }
        ["app"] if !cpu => return app::run().await,
        ["--version"] if !cpu => {
            println!("{}", update::VERSION);
            return Ok(());
        }
        ["actualizaciones", rest @ ..] if !cpu => return update::configure(rest).await,
        ["actualizar"] if !cpu => return update::run().await,
        ["menu"] if !cpu => return update::menu::run(&shared()?),
        ["vincular"] if !cpu => return pairing::cli().await,
        ["muestra", rest @ ..] if !cpu => {
            return sample::generate(host_video(Role::Host, video_options(rest)?)?);
        }
        ["verificar"] => return sample::check(cpu),
        ["identidad"] if !cpu => {
            println!("{}", shared()?.identity.fingerprint());
            return Ok(());
        }
        ["rutas", lan, rest @ ..] if !cpu => {
            let mut app = installation()?;
            let ips = if let [ips @ .., "--equipo", name] = rest {
                app.select_viewer(Some(name))?;
                ips
            } else {
                rest
            };
            ensure!(ips.len() <= 2, "{HELP}");
            let routes = transport::Routes {
                lan: lan.parse()?,
                public: ips.first().map(|s| s.parse()).transpose()?,
                discovery: ips.get(1).map(|s| s.parse()).transpose()?,
            };
            return routes.save(&app);
        }
        [command @ ("abrir" | "encender"), name @ ..] if name.len() <= 1 => {
            let wake = *command == "encender";
            let name = name
                .first()
                .copied()
                .or_else(|| wake.then_some(Role::Viewer.default_name()));
            let result = tokio::select! {
                result = async {
                    let (app, _claim) = viewer(name)?;
                    app::viewer::run(&app, cpu, wake).await
                } => result,
                signal = tokio::signal::ctrl_c() => Ok(signal?),
            };
            if let Err(error) = &result {
                if app::viewer::managed() {
                    let _ = writeln!(io::stdout(), "{}", app::viewer::failure(error));
                } else {
                    service::unavailable(error, name).await;
                }
            }
            return result;
        }
        ["servicio", rest @ ..] if !cpu && rest.len() <= 1 => {
            let addr = rest.first().unwrap_or(&"0.0.0.0:48372").parse()?;
            return service::serve(&shared()?, addr).await;
        }
        ["equipos"] if !cpu => {
            let app = shared()?;
            let explicit = app.update_source()?;
            for peer in app.devices()?.into_iter().chain(app.peers(Role::Viewer)?) {
                let cmd = match peer.role {
                    Role::Host => "permitir",
                    Role::MobileHost => "permitir-movil",
                    Role::Viewer => "conectar",
                };
                println!("{cmd}  {}  {}", peer.name, peer.pin);
                if peer.role == Role::Viewer && explicit.as_ref() == Some(&peer.pin) {
                    println!("actualizaciones  {}  {}", peer.name, peer.pin);
                }
            }
            return Ok(());
        }
        ["olvidar-portal"] if !cpu => return installation()?.set_portal_token(None),
        ["revocar", which, name @ ..] if !cpu && name.len() <= 1 => {
            let role = role(which)?;
            control::revoke(&shared()?, role, name.first().copied()).await?;
            println!("Vínculo revocado.");
            return Ok(());
        }
        ["emparejar", which, addr, rest @ ..] if !cpu && rest.len() <= 1 => {
            let role = role(which)?;
            let name = rest.first().copied().unwrap_or(role.default_name());
            let addr = addr.parse()?;
            let mut app = installation()?;
            let own = app.identity.fingerprint();
            let mode = if role == Role::MobileHost {
                Mode::MobilePair
            } else {
                Mode::Pair
            };
            let pending = Pending::new(&mut app, role, mode, addr)?;
            eprintln!("Alta disponible durante dos minutos.");
            tokio::select! {
                signal = tokio::signal::ctrl_c() => { signal?; return Ok(()) }
                result = pending.pair_named(name, |peer| prompt(role, own, peer)) => result?,
            }
            if role == Role::Viewer {
                app.select_viewer(Some(name))?;
                transport::Routes {
                    lan: addr,
                    public: None,
                    discovery: None,
                }
                .save(&app)?;
                update::menu::changed(&app, role);
            }
            println!("Vínculo guardado.");
            return Ok(());
        }
        ["permitir", addr, rest @ ..] if !cpu => (Role::Host, *addr, None, video_options(rest)?),
        ["permitir-movil", addr] if !cpu => (Role::MobileHost, *addr, None, Video::default()),
        ["conectar", addr, name @ ..] if name.len() <= 1 => {
            (Role::Viewer, *addr, None, Video::default())
        }
        ["patron", addr, rest @ ..] if !cpu => (Role::Host, *addr, Some(0), video_options(rest)?),
        ["comprobar", addr, seconds, name @ ..] if name.len() <= 1 => {
            let n = seconds.parse()?;
            ensure!((1..=3600).contains(&n), "duración de 1 a 3600 segundos");
            (Role::Viewer, *addr, Some(n), Video::default())
        }
        _ => bail!("{HELP}"),
    };
    let diagnostic = role == Role::Viewer && test.is_some();
    let addr: SocketAddr = addr.parse()?;
    let (mut app, _claim) = if role == Role::Viewer && !diagnostic {
        // En «conectar» la orden interactiva «revocar» solo retira el destino
        // elegido. La reserva excluye a otros visores y el servicio solo lee
        // los permisos de entrada, guardados en archivos distintos.
        let (app, claim) = viewer(args.get(2).copied())?;
        (app, Some(claim))
    } else {
        (installation()?, None)
    };
    if diagnostic {
        app.select_viewer(args.get(3).copied())?;
    }
    let pending = Pending::new(&mut app, role, Mode::Desktop, addr)?;
    eprintln!("Esperando al equipo emparejado en la LAN… Escribe cerrar o revocar para terminar.");
    let stop = stop();
    tokio::pin!(stop);
    let mut link = {
        let request = tokio::select! {
            biased;
            cmd = &mut stop => Err(cmd?),
            result = pending.start() => Ok(result?),
        };
        match request {
            Err(revoke) => {
                if revoke {
                    drop(request);
                    app.revoke(role)
                        .context("Para quitar un equipo usa vano revocar ROL NOMBRE")?;
                    update::menu::changed(&app, role);
                    println!("Vínculo revocado.");
                }
                ensure!(!diagnostic, "comprobación interrumpida");
                return Ok(());
            }
            Ok(link) => link,
        }
    };
    eprintln!("Identidad confirmada.");
    let conn = link.conn.clone();
    let result = tokio::select! {
        biased;
        cmd = &mut stop => {
            if cmd? {
                link.revoke().await?;
                update::menu::changed(&app, role);
                println!("Vínculo revocado.");
                ensure!(!diagnostic, "comprobación interrumpida");
                return Ok(());
            }
            if diagnostic {
                Err(anyhow::anyhow!("comprobación interrumpida"))
            } else {
                Ok(())
            }
        }
        reason = conn.closed() => Err(reason.into()),
        result = session(&mut link, role, test, cpu,video) => result,
    };
    // El lector de vídeo puede ver el cierre antes de que despierte closed().
    // Un diagnóstico solo tiene éxito si terminó de medir todos los cuadros.
    let result = match (result, conn.close_reason()) {
        (Err(_), Some(quinn::ConnectionError::ApplicationClosed(end)))
            if !diagnostic && end.error_code.into_inner() <= 1 =>
        {
            // El hilo de métricas puede estar bloqueado en stderr. Liberar
            // el puerto y la instalación antes de avisar en la terminal.
            drop(conn);
            link.finish(true).await;
            drop(_claim);
            drop(app);
            let _ = writeln!(
                io::stdout(),
                "El otro equipo cerró la sesión ({})",
                end.error_code
            );
            return Ok(());
        }
        (result, _) => result,
    };
    link.finish(result.is_ok()).await;
    result
}

fn main() -> Result<()> {
    // No iniciar el escritorio, la red ni siquiera el runtime como administrador.
    if rustix::process::geteuid().is_root() {
        if matches!(
            env::args_os().nth(1).as_deref().and_then(|s| s.to_str()),
            Some("inicio-sesion" | "inicio-paquete")
        ) {
            return login::admin();
        }
        // Linux (linux/nsfs.h). En un laboratorio con unshare -Ur, el UID
        // local es 0 aunque la cuenta no sea root en el sistema anfitrión.
        use std::os::unix::fs::MetadataExt;
        const USER_NS_INIT_INO: u64 = 0xEFFF_FFFD;
        ensure!(
            std::fs::metadata("/proc/self/ns/user")?.ino() != USER_NS_INIT_INO,
            "No ejecutes Vano como administrador"
        );
    }
    run()
}

#[tokio::main(worker_threads = 3)]
async fn run() -> Result<()> {
    command().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::Ipv4Addr,
        sync::atomic::{AtomicBool, Ordering},
    };

    async fn links<'a>(
        host: &'a mut Installation,
        viewer: &'a mut Installation,
    ) -> Result<(Link<'a>, Link<'a>)> {
        host.approve(Role::Host, &viewer.identity.fingerprint())?;
        viewer.approve(Role::Viewer, &host.identity.fingerprint())?;
        let server = Pending::new(
            host,
            Role::Host,
            Mode::Desktop,
            (Ipv4Addr::LOCALHOST, 0).into(),
        )?;
        let client = Pending::new(viewer, Role::Viewer, Mode::Desktop, server.local_addr()?)?;
        tokio::try_join!(server.start(), client.start())
    }

    #[tokio::test]
    async fn viewer_limits_refresh_and_host_selects_video() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut host = Installation::open(&tmp.path().join("torre"))?;
        let mut viewer = Installation::open(&tmp.path().join("visor"))?;
        let (mut s, mut c) = links(&mut host, &mut viewer).await?;
        let selected = video_options(&["--h264", "--mbps", "80", "--fps", "120"])?;
        let (left, right) = tokio::try_join!(
            check_profile(&mut s, false, Role::Host, selected),
            negotiate(
                &mut c,
                false,
                Role::Viewer,
                video_options(&["--fps", "60"])?,
                Some(codecs::ALL),
            )
        )?;
        assert_eq!(left, right);
        assert_eq!(
            right,
            Video {
                codec: Codec::H264,
                fps: 60,
                mbps: 80
            }
        );
        assert!(video_options(&["--mbps", "0"]).is_err());
        assert!(video_options(&["--fps", "90"]).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn viewer_advertises_only_its_decoders() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut host = Installation::open(&tmp.path().join("torre"))?;
        let mut viewer = Installation::open(&tmp.path().join("visor"))?;
        let (mut s, mut c) = links(&mut host, &mut viewer).await?;
        for (mask, expected) in [(7, Codec::Hevc444), (6, Codec::Hevc420), (4, Codec::H264)] {
            let (host, client) = tokio::try_join!(
                check_profile(&mut s, false, Role::Host, Video::default()),
                negotiate(&mut c, false, Role::Viewer, Video::default(), Some(mask))
            )?;
            assert_eq!(host, client);
            assert_eq!(host.codec, expected);
        }
        for (preferred, expected) in [(Codec::Hevc444, Codec::Hevc420), (Codec::H264, Codec::H264)]
        {
            let (host, client) = tokio::try_join!(
                check_profile(
                    &mut s,
                    false,
                    Role::Host,
                    Video {
                        codec: preferred,
                        ..Video::default()
                    }
                ),
                negotiate(
                    &mut c,
                    false,
                    Role::Viewer,
                    Video {
                        fps: 30,
                        ..Video::default()
                    },
                    Some(codecs::CPU)
                )
            )?;
            assert_eq!(host, client);
            assert_eq!((host.codec, host.fps), (expected, 30));
        }
        Ok(())
    }

    #[tokio::test]
    async fn old_desktop_profiles_cannot_trigger_a_portal_or_viewer() -> Result<()> {
        for (role, tag) in [
            (Role::Host, 0x80 | codecs::ALL),
            (Role::Host, 0x40 | codecs::ALL),
            (Role::Viewer, 0),
            (Role::Viewer, 0x40),
        ] {
            let tmp = tempfile::tempdir()?;
            let mut host = Installation::open(&tmp.path().join("torre"))?;
            let mut viewer = Installation::open(&tmp.path().join("visor"))?;
            let (mut s, mut c) = links(&mut host, &mut viewer).await?;
            let video = Video::default();
            let result = if role == Role::Host {
                c.tx.write_all(&[tag, 1, 120, 100]).await?;
                check_profile(&mut s, false, role, video).await
            } else {
                s.tx.write_all(&[tag, 1, 120, 100]).await?;
                negotiate(&mut c, false, role, video, Some(codecs::ALL)).await
            };
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("perfil incompatible")
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn invalid_laptop_mode_preserves_the_portal_key_and_pairing() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut host = Installation::open(&tmp.path().join("torre"))?;
        let mut viewer = Installation::open(&tmp.path().join("visor"))?;
        let pin = viewer.identity.fingerprint();
        host.set_portal_token(Some("prueba"))?;
        let (mut s, mut c) = links(&mut host, &mut viewer).await?;
        c.tx.write_all(&[0; protocol::Panel::LEN]).await?;
        let err = host::run(&mut s, false, Video::default(), false)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "modo de pantalla no admitido");
        assert_eq!(s.installation().peer(Role::Host)?, Some(pin));
        assert_eq!(s.installation().portal_token()?.as_deref(), Some("prueba"));
        Ok(())
    }

    #[tokio::test]
    async fn a_test_cannot_start_a_desktop_or_send_it_a_click() -> Result<()> {
        for desktop_on_host in [false, true] {
            let tmp = tempfile::tempdir()?;
            let mut host = Installation::open(&tmp.path().join("torre"))?;
            let mut viewer = Installation::open(&tmp.path().join("visor"))?;
            let (mut s, mut c) = links(&mut host, &mut viewer).await?;
            let (left, right) = tokio::join!(
                check_profile(&mut s, !desktop_on_host, Role::Host, Video::default()),
                check_profile(&mut c, desktop_on_host, Role::Viewer, Video::default())
            );
            for result in [left, right] {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "perfil incompatible, comprueba las versiones y el modo de prueba"
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn input_sent_before_the_first_frame_is_rejected() -> Result<()> {
        for datagram in [false, true] {
            let tmp = tempfile::tempdir()?;
            let mut host = Installation::open(&tmp.path().join("torre"))?;
            let mut viewer = Installation::open(&tmp.path().join("visor"))?;
            let (mut s, mut c) = links(&mut host, &mut viewer).await?;
            let pressed = AtomicBool::new(false);
            let (ready, first) = oneshot::channel();
            if datagram {
                c.conn
                    .send_datagram(vec![0; 16 + protocol::INPUT_LEN].into())?;
            } else {
                c.tx.write_all(&[0; protocol::INPUT_LEN]).await?;
            }
            ready.send(()).unwrap();
            let respond = async {
                let mut grant = Grant::default();
                c.rx.read_exact(&mut grant).await?;
                c.tx.write_all(&grant).await?;
                Ok::<_, anyhow::Error>(())
            };
            let (host_result, reply) = timeout(Duration::from_secs(2), async {
                tokio::join!(
                    host::input(&s.conn, &mut s.tx, &mut s.rx, &pressed, first, None),
                    respond
                )
            })
            .await?;
            reply?;
            assert!(
                host_result
                    .unwrap_err()
                    .to_string()
                    .contains("anterior al permiso")
            );
            assert!(!pressed.load(Ordering::Relaxed));
        }
        Ok(())
    }
}
