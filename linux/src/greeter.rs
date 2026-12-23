//! La red conserva la identidad del usuario. El proceso de sddm solo recibe
//! un perfil ya negociado y eventos tras la concesión del primer cuadro.
use crate::{check_profile, host};
use anyhow::{Context, Result, ensure};
use linux::{input::Controls, kwin::Output, seat::Greeter};
use media::encoder::Encoding;
use protocol::{Codec, INPUT_LEN, Input, Kind, MAX_FRAME, Panel, Video};
use session::{Installation, Peer, Role};
use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::{
        fd::FromRawFd,
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::{mpsc, watch},
    time::{interval, sleep, timeout},
};
use transport::{Link, Service};

const RESERVATION: &str = "/run/vano-inicio/reserva";
const PLASMA: &str = "-";
const GRACE: u64 = 15;
const SECOND: Duration = Duration::from_secs(1);

#[link(name = "systemd")]
unsafe extern "C" {
    fn sd_listen_fds(unset: i32) -> i32;
}

fn channel() -> Result<UnixStream> {
    // SAFETY: sd_listen_fds(0) conserva el entorno y marca CLOEXEC. Duplicar
    // el descriptor heredado evita asumir la propiedad de un fd de Tokio.
    let socket = unsafe {
        ensure!(
            libc::geteuid() != 0 && sd_listen_fds(0) == 1,
            "Se requiere la unidad de Vano"
        );
        let fd = libc::fcntl(3, libc::F_DUPFD_CLOEXEC, 4);
        ensure!(fd >= 0, "Falta el canal de inicio");
        std::os::unix::net::UnixStream::from_raw_fd(fd)
    };
    socket.set_nonblocking(true)?;
    let socket = UnixStream::from_std(socket)?;
    ensure!(
        socket.peer_cred()?.uid() == 0,
        "Se requiere el canal de systemd"
    );
    Ok(socket)
}

fn no_dumps() -> Result<()> {
    // SAFETY: PR_SET_DUMPABLE solo afecta a este proceso. LimitCORE no
    // alcanza cuando el kernel envía volcados a un programa externo.
    ensure!(
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0,
        "No se pudo impedir el volcado"
    );
    Ok(())
}

fn now() -> Result<u64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts es una estructura de salida válida. Incluye la suspensión.
    ensure!(
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) } == 0,
        "Sin reloj del sistema"
    );
    Ok(ts.tv_sec.try_into()?)
}

fn reserve(path: &Path, pin: &str, start: u64, origin: &str) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = fs::remove_file(&tmp);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    write!(file, "{start} {origin} {pin}")?;
    fs::rename(tmp, path)?;
    Ok(())
}

fn remaining(start: u64, current: u64) -> Option<Duration> {
    let age = current.checked_sub(start)?;
    (age < GRACE).then(|| Duration::from_secs(GRACE - age))
}

fn pending(
    app: &Installation,
    path: &Path,
    current: u64,
    greeter: Option<&str>,
) -> Option<(String, u64)> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    // SAFETY: geteuid no recibe argumentos.
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return None;
    }
    // Cada destino tiene su propia reserva. Cancelar la espera la consume.
    fs::remove_file(path).ok()?;
    let mut text = String::new();
    Read::by_ref(&mut file)
        .take(100)
        .read_to_string(&mut text)
        .ok()?;
    let (start, rest) = text.split_once(' ')?;
    let (origin, pin) = rest.split_once(' ')?;
    let start = start.parse().ok()?;
    remaining(start, current)?;
    if greeter.unwrap_or(PLASMA) != origin || !app.devices().ok()?.iter().any(|p| p.pin == pin) {
        return None;
    }
    Some((pin.to_owned(), start))
}

/// Solo la primera conexión tras abrir el puerto puede consumir el traspaso.
/// El reloj de Tokio se detiene durante la suspensión. Comprobar de nuevo
/// CLOCK_BOOTTIME tras el saludo y antes de abrir el escritorio.
pub async fn accept<'a>(
    app: &'a Installation,
    server: &mut Service<'a>,
    greeter: Option<&str>,
) -> Result<(Peer, Link<'a>)> {
    accept_at(app, server, greeter, Path::new(RESERVATION), now).await
}

async fn accept_at<'a>(
    app: &'a Installation,
    server: &mut Service<'a>,
    greeter: Option<&str>,
    path: &Path,
    clock: impl Fn() -> Result<u64>,
) -> Result<(Peer, Link<'a>)> {
    let current = clock()?;
    if let Some((pin, start)) = pending(app, path, current, greeter)
        && let Some(grace) = remaining(start, current)
        && let Ok(accepted) = timeout(grace, server.reserved(&pin)).await
    {
        let (peer, link) = accepted?;
        if remaining(start, clock()?).is_some() {
            return Ok((peer, link));
        }
        link.conn.close(6u32.into(), b"fin");
        server.release();
    }
    server.accept(false).await
}

async fn ended(seat: &Greeter) {
    while seat.current() {
        sleep(Duration::from_millis(80)).await;
    }
}

fn same_version(bin: &Path) -> Result<fs::Metadata> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(bin)?;
    let meta = file.metadata()?;
    let mut own = fs::File::open("/proc/self/exe")?;
    ensure!(
        meta.is_file() && meta.len() == own.metadata()?.len(),
        "versión distinta"
    );
    let mut left = [0; 16384];
    let mut right = [0; 16384];
    loop {
        let n = file.read(&mut left)?;
        if n == 0 {
            break;
        }
        own.read_exact(&mut right[..n])?;
        ensure!(left[..n] == right[..n], "versión distinta");
    }
    ensure!(own.read(&mut left)? == 0, "versión distinta");
    Ok(meta)
}

pub async fn network(uid: u32) -> Result<()> {
    let result = listen(uid).await;
    if result.is_err() {
        // Por ejemplo, el servicio del dueño aún escucha al cambiar de usuario.
        sleep(SECOND * 10).await;
    }
    result
}

async fn listen(uid: u32) -> Result<()> {
    let mut socket = channel()?;
    no_dumps()?;
    let seat = loop {
        if let Some(seat) = Greeter::active(uid) {
            break seat;
        }
        sleep(SECOND).await;
    };
    // OpenFile puede haber lanzado la instancia gráfica antes que SDDM.
    // Si no estaba lista, reabrir el canal con permisos de GPU actualizados.
    if !matches!(socket.read_u8().await, Ok(1)) || !seat.current() {
        return Ok(());
    }
    let bin = std::env::home_dir()
        .context("Sin carpeta personal")?
        .join(".local/bin/vano");
    let Ok(version) = same_version(&bin) else {
        eprintln!(
            "Vano inicio suspendido. Actualiza juntos los binarios del usuario y del sistema."
        );
        sleep(SECOND * 10).await;
        return Ok(());
    };
    let changed = async {
        loop {
            sleep(SECOND).await;
            if !bin.symlink_metadata().is_ok_and(|m| {
                (m.dev(), m.ino(), m.ctime(), m.ctime_nsec())
                    == (
                        version.dev(),
                        version.ino(),
                        version.ctime(),
                        version.ctime_nsec(),
                    )
            }) {
                eprintln!("Cambió Vano del usuario. Se suspende el acceso a SDDM.");
                return;
            }
        }
    };
    tokio::pin!(changed);
    let app = crate::shared()?;
    let mut server = Service::listen(&app, "0.0.0.0:48372".parse()?)?;
    eprintln!("Vano disponible en SDDM");
    let (peer, mut link) = tokio::select! {
        biased;
        _ = &mut changed => return Ok(()),
        _ = ended(&seat) => return Ok(()),
        result = accept(&app, &mut server, Some(seat.id()?)) => result?,
    };
    let conn = link.conn.clone();
    let mut granted = false;
    let lost = tokio::select! {
        biased;
        _ = &mut changed => return Ok(()),
        _ = conn.closed() => false,
        _ = ended(&seat) => true,
        result = forward(socket, &mut link, peer.role, &mut granted) => {
            // KWin puede desaparecer justo antes de que logind retire el greeter.
            if result.is_err() { eprintln!("Terminó el canal del greeter"); }
            granted && conn.close_reason().is_none() && timeout(SECOND * 2, ended(&seat)).await.is_ok()
        }
    };
    let reason = conn.close_reason();
    if matches!(&reason, Some(quinn::ConnectionError::ApplicationClosed(end)) if end.error_code == 5u32.into())
        || matches!(reason, Some(quinn::ConnectionError::TimedOut))
    {
        reserve(Path::new(RESERVATION), &peer.pin, now()?, seat.id()?)?;
    } else if lost && granted && reason.is_none() {
        reserve(Path::new(RESERVATION), &peer.pin, now()?, PLASMA)?;
        conn.close(5u32.into(), protocol::HANDOFF);
        eprintln!("Fin de SDDM. Reserva para el mismo visor.");
    } else {
        conn.close(3u32.into(), b"fin");
    }
    sleep(Duration::from_millis(100)).await;
    Ok(())
}

async fn forward(
    mut socket: UnixStream,
    link: &mut Link<'_>,
    role: Role,
    granted: &mut bool,
) -> Result<()> {
    let mobile = role == Role::MobileHost;
    let local = Video {
        codec: Codec::Hevc420,
        fps: 60,
        mbps: 15,
    };
    let mut video = check_profile(link, false, role, local).await?;
    let panel = host::panel(link, mobile).await?;
    video.fps = video.fps.min(panel.fps_limit());
    socket.write_u8(mobile.into()).await?;
    socket.write_all(&video.encode()).await?;
    socket.write_all(&panel.encode()).await?;
    let (mut read, mut write) = socket.split();
    let conn = &link.conn;
    let frame = async |read: &mut tokio::net::unix::ReadHalf<'_>| -> Result<()> {
        let len = read.read_u32().await? as usize;
        ensure!((1..=MAX_FRAME + 2).contains(&len), "Cuadro fuera de límite");
        let mut data = vec![0; len];
        read.read_exact(&mut data).await?;
        let mut stream = conn.open_uni().await?;
        stream.write_all(&data).await?;
        stream.finish()?;
        Ok(())
    };
    timeout(SECOND * 20, frame(&mut read)).await??;
    let grant = host::grant(&mut link.tx, &mut link.rx).await?;
    if mobile {
        link.tx.write_all(&[1]).await?;
    }
    *granted = true;
    let frames = async {
        loop {
            frame(&mut read).await?;
        }
    };
    let input = async {
        let mut current = mobile.then_some(0);
        let mut buf = [0u8; INPUT_LEN + 2];
        let length = if mobile { INPUT_LEN + 2 } else { INPUT_LEN };
        let mut offset = 0;
        let mut events = 0;
        let mut tick = interval(Duration::from_millis(10));
        loop {
            let event = tokio::select! {
                biased;
                _ = tick.tick() => { events = 0; continue; }
                n = link.rx.read(&mut buf[offset..length]), if events < 256 => {
                    offset += n?.context("Fin de entrada")?;
                    if offset < length { continue; }
                    offset = 0;
                    host::incoming(&buf[..length], false, current)?
                }
                bytes = conn.read_datagram(), if events < 256 => {
                    let bytes = bytes?;
                    let payload = bytes.strip_prefix(&grant[..]).context("Entrada sin permiso")?;
                    host::incoming(payload, true, current)?
                }
            };
            events += 1;
            if let Some(input) = event {
                ensure!(
                    mobile || !matches!(input.kind, Kind::Text(_)),
                    "Perfil de entrada inválido"
                );
                if let Kind::Surface(id) = input.kind {
                    current = mobile.then_some(id);
                }
                timeout(SECOND, write.write_all(&input.encode())).await??;
            }
        }
    };
    tokio::select! { result = frames => result, result = input => result }
}

fn check_nvidia() -> Result<()> {
    let render = media::gpu::render_node("0x10de")?;
    for path in [
        render.as_path(),
        Path::new("/dev/nvidia0"),
        Path::new("/dev/nvidiactl"),
        Path::new("/dev/nvidia-uvm"),
        Path::new("/dev/nvidia-modeset"),
    ] {
        let dev = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("Sin acceso a {}", path.display()))?;
        ensure!(
            dev.metadata()?.file_type().is_char_device(),
            "Dispositivo inválido"
        );
    }
    Ok(())
}

pub async fn graphics() -> Result<()> {
    let mut socket = channel()?;
    // SAFETY: el proceso gráfico solo puede usar el greeter de su propio UID.
    let Some(seat) = Greeter::active(unsafe { libc::geteuid() }) else {
        return Ok(());
    };
    // DeviceAllow se resuelve al arrancar la unidad, antes de que udev
    // necesariamente haya creado los nodos. No anunciar una captura imposible.
    if Path::new("/sys/module/nvidia").exists()
        && let Err(e) = check_nvidia()
    {
        eprintln!("Vano espera a NVIDIA. {e:#}");
        sleep(SECOND * 10).await;
        return Ok(());
    }
    socket.write_u8(1).await?;
    let Ok(flag) = socket.read_u8().await else {
        return Ok(());
    };
    ensure!(flag <= 1, "Perfil de visor inválido");
    let mobile = flag == 1;
    let mut profile = [0; 3];
    socket.read_exact(&mut profile).await?;
    let video = Video::decode(profile)?;
    let mut bytes = [0; Panel::LEN];
    socket.read_exact(&mut bytes).await?;
    let mode = Panel::decode(bytes)?;
    ensure!(seat.current(), "SDDM inactivo");
    // El greeter de Kubuntu no exporta XDG_MENU_PREFIX. Su índice de KDE
    // puede no incluir ninguna aplicación, ni siquiera las del sistema.
    let status = timeout(
        SECOND * 4,
        tokio::process::Command::new("/usr/bin/kbuildsycoca6")
            .arg("--noincremental")
            .env("XDG_MENU_PREFIX", "plasma-")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status(),
    )
    .await??;
    ensure!(
        status.success(),
        "No se actualizó el índice de KDE del greeter"
    );
    let (mut output, name, node) = timeout(SECOND * 9, Output::greeter(&seat, mode)).await??;
    // KWin ya comprobó el ejecutable en /proc. Aún no se ha habilitado la entrada.
    no_dumps()?;
    let (surface, generation) = watch::channel((1u16, u32::from(mode.width)));
    let (tx, mut frames) = mpsc::channel(1);
    let worker = tokio::task::spawn_blocking(move || {
        media::capture::capture_virtual(
            node,
            &name,
            mode.width.into(),
            mode.height.into(),
            tx,
            Encoding {
                video,
                target: None,
                refresh: Default::default(),
                hold_key: false,
                input: None,
            },
            mobile.then_some(generation),
        )
    });
    let (mut read, mut write) = socket.split();
    // Al cerrar el visor puede quedar vídeo pendiente en el canal Unix.
    let closed =
        |e: &std::io::Error| matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::BrokenPipe);
    let send = async {
        while let Some(frame) = frames.recv().await {
            let len = frame.data.len() + if mobile { 2 } else { 0 };
            write
                .write_u32(len.try_into().map_err(|_| ErrorKind::InvalidData)?)
                .await?;
            if let Some(id) = frame.surface {
                write.write_u16(id).await?;
            }
            write.write_all(&frame.data).await?;
        }
        std::io::Result::Ok(())
    };
    let receive = async {
        let mut controls = Controls::default();
        let mut panel = mode;
        let mut last = 1;
        let mut tick = interval(Duration::from_millis(20));
        let mut buf = [0; INPUT_LEN];
        let mut offset = 0;
        loop {
            tokio::select! {
                biased;
                _ = tick.tick() => {
                    output.check()?;
                    if mobile && controls.expire_mobile(Instant::now()) { output.release(); }
                    else { controls.tick(Instant::now())?; }
                    continue;
                }
                n = read.read(&mut buf[offset..]) => {
                    if n.as_ref().is_err_and(&closed) { return Ok(()); }
                    let n = n?;
                    if n == 0 { return Ok(()); }
                    offset += n;
                    if offset != INPUT_LEN {continue;}
                    offset = 0;
                }
            }
            let input = Input::decode(&buf, buf[12] == 0)?;
            if let Some((x, y, kind)) = controls.receive(input, Instant::now())? {
                if let Kind::Surface(id) = kind {
                    output.release();
                    if !mobile {
                        continue;
                    }
                    if id == 0 {
                        surface.send_replace((0, panel.width.into()));
                        continue;
                    }
                    let rotated = (x, y) == (mode.height, mode.width);
                    ensure!(
                        id > last && (rotated || (x, y) == (mode.width, mode.height)),
                        "Superficie inválida"
                    );
                    if x != panel.width {
                        surface.send_replace((0, panel.width.into()));
                        panel = Panel {
                            width: x,
                            height: y,
                            ..mode
                        };
                        output.rotate_output(panel, rotated).await?;
                    }
                    last = id;
                    surface.send_replace((id, x.into()));
                } else {
                    output.greeter_input(&seat, panel, x, y, kind)?;
                    if let Some((x, y)) = controls.after_transition() {
                        output.greeter_input(&seat, panel, x, y, Kind::Move)?;
                    }
                }
            }
        }
    };
    let result = tokio::select! {
        biased;
        _ = ended(&seat) => return Ok(()),
        result = receive => result,
        result = send => match result {
            Ok(()) => worker.await?,
            Err(e) if closed(&e) => return Ok(()),
            Err(e) => Err(e.into()),
        },
    };
    // SDDM retira el nodo de vídeo al salir, a veces antes que la sesión.
    if result.is_err()
        && timeout(Duration::from_millis(300), ended(&seat))
            .await
            .is_ok()
    {
        return Ok(());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn consume(app: &Installation, path: &Path, current: u64) -> Option<(String, Duration)> {
        let (pin, start) = pending(app, path, current, None)?;
        Some((pin, remaining(start, current)?))
    }

    #[test]
    fn handover_never_grants_access_or_survives_revocation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Installation::open(&dir.path().join("host"))?;
        let path = dir.path().join("reserva");
        let pin = "a".repeat(64);
        host.approve(Role::Viewer, &pin)?;
        reserve(&path, &pin, 1, PLASMA)?;
        assert!(consume(&host, &path, 1).is_none());
        host.approve(Role::MobileHost, &pin)?;
        for age in [0, GRACE + 1, GRACE + 2] {
            reserve(&path, &pin, 1, PLASMA)?;
            assert!(consume(&host, &path, age).is_none());
            assert!(!path.exists());
        }
        reserve(&path, &pin, 1, "s1")?;
        assert!(pending(&host, &path, GRACE, Some("s2")).is_none());
        reserve(&path, &pin, 1, "s1")?;
        assert!(consume(&host, &path, GRACE).is_none());
        reserve(&path, &pin, 1, "s1")?;
        assert_eq!(
            pending(&host, &path, GRACE, Some("s1")),
            Some((pin.clone(), 1))
        );
        assert!(!path.exists());
        reserve(&path, &pin, 1, PLASMA)?;
        assert!(remaining(1, 1 + GRACE).is_none());
        assert_eq!(consume(&host, &path, GRACE), Some((pin.clone(), SECOND)));
        assert!(consume(&host, &path, GRACE).is_none());
        reserve(&path, &pin, 1, PLASMA)?;
        host.revoke(Role::MobileHost)?;
        assert!(consume(&host, &path, 2).is_none());
        Ok(())
    }

    #[test]
    fn stale_or_insecure_files_cannot_authorize_a_resume() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Installation::open(&dir.path().join("host"))?;
        let path = dir.path().join("reserva");
        let pin = "b".repeat(64);
        host.approve(Role::Host, &pin)?;
        let target = path.with_extension("real");
        reserve(&target, &pin, 1, PLASMA)?;
        symlink(&target, &path)?;
        assert!(consume(&host, &path, 2).is_none());
        assert!(same_version(&path).is_err());
        assert!(same_version(&target).is_err());
        reserve(&path, &pin, 1, PLASMA)?;
        assert_eq!(fs::read_to_string(&target)?, format!("1 - {pin}"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(consume(&host, &path, 2).is_none());
        Ok(())
    }

    #[tokio::test]
    async fn only_the_original_authenticated_viewer_can_resume_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Installation::open(&dir.path().join("host"))?;
        let client = |name: &str, role: Role| -> Result<Installation> {
            let app = Installation::open(&dir.path().join(name))?;
            host.approve(role, &app.identity.fingerprint())?;
            app.approve(Role::Viewer, &host.identity.fingerprint())?;
            Ok(app)
        };
        let viewer = client("mobile", Role::MobileHost)?;
        let other = client("desktop", Role::Host)?;
        let path = dir.path().join("reserva");
        let pin = viewer.identity.fingerprint();
        reserve(&path, &pin, now()?, "s1")?;
        let mut server = Service::listen(&host, "127.0.0.1:0".parse()?)?;
        let address = server.local_addr()?;
        {
            let wait = server.reserved(&pin);
            tokio::pin!(wait);
            tokio::select! {
                biased;
                _ = &mut wait => panic!("reserva terminada antes de recibir al visor"),
                _ = std::future::ready(()) => (),
            }
            assert!(host.claim()?.is_none());
        }
        assert!(host.claim()?.is_some());
        let dial = |app| transport::connect(app, address, true, |_, _, _| Ok(()));
        let clients = async {
            assert_eq!(
                dial(&other).await.err().unwrap().to_string(),
                "equipo ocupado"
            );
            assert!(host.claim()?.is_none());
            let link = dial(&viewer).await?;
            link.finish(true).await;
            Ok::<_, anyhow::Error>(())
        };
        let serve = async {
            let (peer, link) = accept_at(&host, &mut server, Some("s1"), &path, now).await?;
            assert_eq!(peer.pin, pin);
            assert!(host.claim()?.is_none());
            link.conn.closed().await;
            Ok::<_, anyhow::Error>(())
        };
        timeout(SECOND * GRACE as u32, async {
            tokio::try_join!(clients, serve)
        })
        .await??;
        server.release();
        assert!(!path.exists());
        tokio::select! {
            result = dial(&viewer) => assert_eq!(result.err().unwrap().to_string(), "sesión terminada"),
            _ = server.accept(false) => anyhow::bail!("segundo reintento admitido"),
        }
        // Simular una suspensión entre el saludo y la concesión del traspaso.
        reserve(&path, &pin, 1, PLASMA)?;
        let calls = std::cell::Cell::new(0);
        let clock = || Ok(if calls.replace(1) == 0 { 1 } else { 1 + GRACE });
        let clients = async {
            if let Ok(link) = dial(&viewer).await {
                let reason = link.conn.closed().await;
                assert!(
                    matches!(reason, quinn::ConnectionError::ApplicationClosed(e) if e.error_code == 6u32.into())
                );
            }
            transport::connect(&other, address, false, |_, _, _| Ok(())).await
        };
        let serve = accept_at(&host, &mut server, None, &path, clock);
        let (_, (peer, _)) =
            timeout(SECOND * 10, async { tokio::try_join!(clients, serve) }).await??;
        assert_eq!(peer.pin, other.identity.fingerprint());
        assert!(!path.exists());
        Ok(())
    }
}
