//! Solo VM aislada. `greeter_probe init /tmp/v16-host /tmp/v16-clients`
//! y `greeter_probe desktop|mobile /tmp/v16-clients view|type|resume|switch|reconnect [nombre]`.
//! Salvo view y switch, pasar una clave de laboratorio por tubería. Resume exige vídeo
//! en el mismo enlace, reconnect exige pérdida y después vídeo con saludo R.
#![cfg(not(test))] // El teclado ya tiene su propia suite en Android.

#[allow(dead_code)]
#[path = "../../android/src/keyboard.rs"]
mod keyboard;

use anyhow::{Context, Result, ensure};
use media::decoder::{Decoder, Picture};
use protocol::{Codec, Geometry, Input, Kind, MAX_FRAME, MOBILE, Panel, Video};
use quinn::ConnectionError;
use session::{Installation, Role};
use std::{
    fs::{DirBuilder, OpenOptions},
    io::{BufRead, IsTerminal, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};
use tokio::time::{Instant, sleep, timeout};
use transport::{Link, Route};

const SECOND: Duration = Duration::from_secs(1);
const LAPTOP: [u8; 4] = [0x48 | 4, 2, 60, 45]; // Panel, sonido y solo H.264.

fn init(host: &str, clients: &str) -> Result<()> {
    for dir in [host, clients] {
        DirBuilder::new().mode(0o700).create(dir)?;
    }
    let host = Installation::open(Path::new(host))?;
    for (device, role) in [("desktop", Role::Host), ("mobile", Role::MobileHost)] {
        let client = Installation::open(&Path::new(clients).join(device))?;
        host.approve(role, &client.identity.fingerprint())?;
        client.approve(Role::Viewer, &host.identity.fingerprint())?;
    }
    Ok(())
}

async fn connect(app: &Installation, resume: bool) -> Result<Link<'_>> {
    let lan = "127.0.0.1:48372".parse()?;
    loop {
        let result = transport::connect(app, lan, resume, |_, addr, route| {
            ensure!(addr == lan && route == Route::Lan, "solo loopback");
            Ok(())
        })
        .await;
        match result {
            Err(e) if resume && e.to_string() == "sin ruta" => {
                sleep(Duration::from_millis(350)).await
            }
            result => return result,
        }
    }
}

async fn send(link: &mut Link<'_>, mobile: bool, input: Input) -> Result<()> {
    if mobile {
        let first = matches!(input.kind, Kind::Surface(_));
        link.tx.write_all(&[0, if first { 0 } else { 2 }]).await?;
    }
    link.tx.write_all(&input.encode()).await?;
    Ok(())
}

async fn prepare(link: &mut Link<'_>, mobile: bool) -> Result<Decoder> {
    link.tx
        .write_all(if mobile { &MOBILE } else { &LAPTOP })
        .await?;
    let mut host = [0; 4];
    link.rx.read_exact(&mut host).await?;
    let (codec, panel) = if mobile {
        ensure!(host == MOBILE, "perfil móvil incompatible");
        let geometry = Geometry {
            width: 1440,
            height: 900,
            dpi: 320,
            rotation: 0,
            scale: 200,
        };
        link.tx.write_all(&geometry.encode()).await?;
        (Codec::Hevc420, geometry.panel()?)
    } else {
        ensure!(host[0] == 0x48, "perfil de portátil incompatible");
        Video::decode([host[1], host[2], host[3]])?;
        let mut codec = [0];
        link.rx.read_exact(&mut codec).await?;
        ensure!(codec == [2], "se esperaba H.264");
        let panel = Panel::new(1280, 720, 100, 60_000)?;
        link.tx.write_all(&panel.encode()).await?;
        (Codec::H264, panel)
    };
    let mut grant = [0; 16];
    link.rx.read_exact(&mut grant).await?;
    link.tx.write_all(&grant).await?;
    if mobile {
        let mut unicode = [0];
        link.rx.read_exact(&mut unicode).await?;
        ensure!(unicode == [1], "sin entrada Unicode móvil");
    }
    let (x, y) = (panel.width, panel.height);
    let surface = Input {
        sequence: 1,
        after: 0,
        kind: Kind::Surface(2),
        x,
        y,
    };
    send(link, mobile, surface).await?;
    Decoder::with_size(false, codec, x.into(), y.into())
}

fn capture(image: &Picture<'_>, name: &str, suffix: &str) -> Result<()> {
    let path = format!("/tmp/{name}{suffix}.pgm");
    let mut file = OpenOptions::new()
        .write(true)
        .mode(0o600)
        .create_new(true)
        .open(path)?;
    let (w, h) = image.size();
    writeln!(file, "P5\n{w} {h}\n255")?;
    let surface = image.surface()?;
    // SAFETY: la superficie mantiene vivo el AVFrame de CPU YUV420P de 8 bits.
    let frame = unsafe { &*surface.as_ptr() };
    let stride = usize::try_from(frame.linesize[0])?;
    let width = w as usize;
    ensure!(!frame.data[0].is_null() && stride >= frame.crop_left + width);
    for y in 0..h as usize {
        let offset = (y + frame.crop_top) * stride + frame.crop_left;
        // SAFETY: Decoder comprobó las dimensiones visibles tras el recorte.
        file.write_all(unsafe { std::slice::from_raw_parts(frame.data[0].add(offset), width) })?;
    }
    Ok(())
}

async fn video(
    link: &Link<'_>,
    decoder: &mut Decoder,
    mobile: bool,
    name: Option<&String>,
    stage: &str,
) -> Result<()> {
    let mut pending = matches!(stage, "initial" | "switch" | "reconnect");
    // Al desbloquear, darle tiempo a Plasma para volver al escritorio.
    let after = Instant::now()
        + if stage == "resume" || stage == "initial" || name.is_some() {
            SECOND
        } else {
            Duration::ZERO
        };
    loop {
        // No dejar vídeo anterior a Intro en la cola ni bloquear el envío
        // del emisor mientras esperamos el traspaso. Cancelar solo accept_uni.
        let mut stream = link.conn.accept_uni().await?;
        if mobile {
            let mut id = [0; 2];
            stream.read_exact(&mut id).await?;
            if pending && id == [0, 1] {
                stream.read_to_end(MAX_FRAME).await?;
                continue;
            }
            ensure!(id == [0, 2], "generación de vídeo inesperada");
            pending = false;
        }
        let image = decoder.decode(&stream.read_to_end(MAX_FRAME).await?)?;
        if stage == "wait" || Instant::now() < after {
            continue;
        }
        let tag = if stage == "initial" { "" } else { "-R" };
        if let Some(name) = name {
            capture(&image, name, tag)?;
        }
        eprintln!("Cuadro{tag} decodificado {:?}", image.size());
        return Ok(());
    }
}

async fn run(args: &[String]) -> Result<()> {
    let [device, clients, action, rest @ ..] = args else {
        anyhow::bail!("faltan argumentos")
    };
    if device == "init" && rest.is_empty() {
        return init(clients, action);
    }
    let mobile = device == "mobile";
    ensure!(mobile || device == "desktop", "equipo inválido");
    ensure!(matches!(
        action.as_str(),
        "view" | "type" | "resume" | "switch" | "reconnect"
    ));
    let name = rest.first();
    ensure!(rest.len() <= 1 && name.is_none_or(|s| !s.is_empty() && !s.contains('/')));
    let mut keys = keyboard::Keyboard::default();
    keys.unicode = mobile;
    if !matches!(action.as_str(), "view" | "switch") {
        let mut text = String::new();
        ensure!(!std::io::stdin().is_terminal(), "usa una tubería");
        std::io::stdin().lock().take(1025).read_line(&mut text)?;
        if text.ends_with('\n') {
            text.pop();
        }
        ensure!(
            !text.is_empty() && text.len() <= 1023 && !text.contains(char::is_control),
            "entrada inválida"
        );
        text.push('\n');
        ensure!(keys.edit(1, text, 0, 0), "entrada fuera de perfil");
    }
    let dir = Path::new(clients).join(device);
    ensure!(dir.join("identity").is_file(), "falta init");
    let app = Installation::open(&dir)?;
    let mut link = connect(&app, false).await?;
    let mut decoder = prepare(&mut link, mobile).await?;
    video(&link, &mut decoder, mobile, name, "initial").await?;
    if !matches!(action.as_str(), "view" | "switch") {
        let mut sequence = 1;
        loop {
            let batch = keys.drain();
            if batch.is_empty() {
                break;
            }
            for kind in batch {
                sequence += 1;
                let input = Input {
                    sequence,
                    after: 0,
                    x: 0,
                    y: 0,
                    kind,
                };
                send(&mut link, mobile, input).await?;
            }
            sleep(Duration::from_millis(25)).await;
        }
        eprintln!("Entrada enviada");
    }
    if action == "type" {
        sleep(SECOND).await;
    }
    if action == "reconnect" {
        let result = video(&link, &mut decoder, mobile, None, "wait").await;
        let Some(reason) = link.conn.close_reason() else {
            return result;
        };
        ensure!(
            matches!(&reason, ConnectionError::ApplicationClosed(end) if end.error_code.into_inner() == 5)
                || matches!(reason, ConnectionError::TimedOut),
            "cierre inesperado al esperar el traspaso"
        );
    }
    if action == "switch" {
        link.conn.close(5u32.into(), b"cambio");
        sleep(Duration::from_millis(100)).await;
    }
    if matches!(action.as_str(), "switch" | "reconnect") {
        drop(link);
        eprintln!("Reanudando con R");
        link = connect(&app, true).await?;
        decoder = prepare(&mut link, mobile).await?;
    }
    if matches!(action.as_str(), "resume" | "switch" | "reconnect") {
        video(&link, &mut decoder, mobile, name, action).await?;
    }
    link.finish(true).await;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    timeout(Duration::from_secs(60), run(&args))
        .await
        .context("se agotó el plazo de la prueba")?
}
