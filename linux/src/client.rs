mod microphone;

use crate::{Grant, stats::Stats, window::Viewer};
use anyhow::{Context, Result, ensure};
use media::decoder::{Backend, Decoder};
use protocol::{Input, Kind, jitter::Block};
use quinn::{Connection, SendStream};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::task::JoinSet;
use tokio::time::{MissedTickBehavior, interval, timeout};
use transport::Link;

// Mantener el receptor fuera del hilo que presenta vídeo. Una escritura
// lenta al altavoz no puede frenar QUIC ni acumular segundos de sonido.
async fn audio(
    conn: Connection,
    active: Option<Arc<AtomicU16>>,
    wan: bool,
    mut sound: transport::video::Audio,
) -> Result<()> {
    let Some(active) = active else {
        // Seguir vaciando el canal compartido sin abrir una salida de audio.
        loop {
            sound.next(&conn).await?;
        }
    };
    let (tx, rx) = tokio::sync::mpsc::channel(12);
    let surface = active.clone();
    let mut output = tokio::task::spawn_blocking(move || media::playback::play(rx, surface, wan));
    loop {
        let data = tokio::select! {
            result = &mut output => return result?,
            data = sound.next(&conn) => data?,
        };
        let packet = protocol::Audio::decode(&data)?;
        if packet.surface == active.load(Ordering::Acquire) {
            let block = Block {
                index: packet.index,
                age_us: packet.age_us,
                received: Instant::now(),
                payload: packet.payload.to_vec(),
            };
            let _ = tx.try_send((packet.surface, block));
        }
    }
}

async fn control(
    conn: &Connection,
    tx: &mut SendStream,
    grant: &Grant,
    input: Input,
) -> Result<()> {
    let data = input.encode();
    if input.kind == Kind::Move {
        conn.send_datagram([grant.as_slice(), data.as_slice()].concat().into())?;
    } else {
        timeout(Duration::from_millis(400), tx.write_all(&data)).await??;
    }
    Ok(())
}

pub async fn run(
    link: &mut Link<'_>,
    seconds: Option<u64>,
    cpu: bool,
    codec: protocol::Codec,
    viewer: Option<(&mut Viewer, protocol::Panel)>,
) -> Result<()> {
    let (mut decoder, mut viewer, mut probe) = if let Some((viewer, panel)) = viewer {
        let backend = if cpu { Backend::Cpu } else { viewer.backend() };
        let decoder = Decoder::open(backend, codec, panel.width.into(), panel.height.into());
        let decoder = if cpu {
            decoder?
        } else {
            decoder.context(linux::HardwareError)?
        };
        timeout(Duration::from_secs(1), link.tx.write_all(&panel.encode())).await??;
        (decoder, Some(viewer), None)
    } else {
        let (decoder, probe) = linux::sample::decoder(cpu, codec)?;
        (decoder, None, probe)
    };
    let mut action = None;
    let mut changed = None;
    let mut checked = 0u64;
    let mut hint = viewer
        .as_ref()
        .and_then(|_| link.installation().gesture_hint().ok().flatten());
    // También una dirección privada puede estar al otro lado de un enlace lento.
    let wan = link.is_wan() || link.conn.rtt() >= Duration::from_millis(30);
    let conn = &link.conn;
    let tx = &mut link.tx;
    let mut grant = Grant::default();
    let (mut stream, audio_packets);
    {
        let ready = async {
            let channels = transport::video::incoming(conn).await?;
            link.rx.read_exact(&mut grant).await?;
            Ok::<_, anyhow::Error>(channels)
        };
        tokio::pin!(ready);
        let mut pump = interval(Duration::from_millis(10));
        loop {
            tokio::select! {
                result = &mut ready => { (stream,audio_packets) = result?; break; }
                _ = pump.tick() => if let Some(ui) = &mut viewer {
                    let Some(events) = ui.pump()? else { return Ok(()) };
                    events.clear();
                }
            }
        }
    }
    timeout(Duration::from_secs(1), tx.write_all(&grant)).await??;
    let mut stats = Stats::new(&link.conn, "recepción,decode,presentación,lectura_prueba");
    if let Some(window) = &mut viewer {
        let (device, port, mut paste) = transport::clipboard::channel();
        let (capture, camera) = transport::camera::channel(window.camera());
        tokio::task::spawn_blocking(move || capture_camera(capture));
        let voice = transport::voice::send(
            conn,
            &mut link.rx,
            grant,
            window.microphone(),
            microphone::capture,
        );
        let frames = async {
            let mut sound = JoinSet::new();
            sound.spawn(audio(conn.clone(), window.audio(), wan, audio_packets));
            let mut pump = interval(Duration::from_millis(4));
            pump.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let mut current = wait_video(
                (conn, &mut stream),
                (tx, &mut paste),
                &grant,
                window,
                &mut pump,
                &mut sound,
                None,
            )
            .await?;
            while let Some((data, receive)) = current {
                let frame = decoder.decode(&data);
                let image = if cpu {
                    frame?
                } else {
                    frame.context(linux::HardwareError)?
                };
                let start = Instant::now();
                let presented = window.draw(&image)?;
                if presented {
                    crate::app::viewer::presented();
                    window.connected(hint.take(), |body| {
                        tokio::spawn(crate::service::notice(body, 3500));
                    });
                }
                // Una ventana tapada (por ejemplo, tras el bloqueo) sigue
                // decodificando sin acceder a la pantalla ni activar sonido.
                let present = if presented {
                    start.elapsed()
                } else {
                    Duration::ZERO
                };
                stats.frame(
                    data.len(),
                    [receive, image.elapsed, present, Duration::ZERO],
                    u32::from(!cpu && window.backend() == Backend::Nvdec)
                        + u32::from(presented && !image.va),
                    0,
                );
                current = wait_video(
                    (conn, &mut stream),
                    (tx, &mut paste),
                    &grant,
                    window,
                    &mut pump,
                    &mut sound,
                    Some(&image),
                )
                .await?;
            }

            Ok(())
        };
        return tokio::select! {
            result = frames => result,
            result = voice => result,
            _ = camera.send(conn, grant) => unreachable!(),
            _ = transport::clipboard::client(conn, grant, port) => unreachable!(),
            _ = crate::clipboard(device) => unreachable!(),
        };
    }
    let duration = Duration::from_secs(seconds.context("duración ausente")?);
    loop {
        let (_, data, receive) = transport::video::next(conn, &mut stream, false).await?;
        let image = decoder.decode(&data)?;
        let start = Instant::now();
        let light = match &mut probe {
            Some(probe) => probe.light(&image)?,
            None => image.sample()?.light,
        };
        stats.frame(
            data.len(),
            [receive, image.elapsed, Duration::ZERO, start.elapsed()],
            u32::from(!cpu && !image.va), // Descarga de NVDEC.
            0,
        );
        if action.is_none() {
            ensure!(!light, "el patrón debe empezar oscuro");
            let motion = Input {
                sequence: 1,
                after: 0,
                kind: Kind::Move,
                x: 32768,
                y: 32768,
            };
            control(conn, tx, &grant, motion).await?;
            let mut ack = [0];
            timeout(Duration::from_secs(1), link.rx.read_exact(&mut ack)).await??;
            ensure!(ack == *b"M", "no se confirmó el movimiento");
            action = Some(Instant::now());
            for (i, kind) in [Kind::Down(protocol::LEFT), Kind::Up(protocol::LEFT)]
                .into_iter()
                .enumerate()
            {
                control(
                    conn,
                    tx,
                    &grant,
                    Input {
                        sequence: i as u64 + 2,
                        after: 0,
                        x: 32768,
                        y: 32768,
                        kind,
                    },
                )
                .await?;
            }
        } else if let Some(since) = changed {
            ensure!(
                light == checked.is_multiple_of(2),
                "no se confirmó el cambio de imagen"
            );
            checked += 1;
            if Instant::now().duration_since(since) >= duration {
                eprintln!("Prueba sin ventana correcta. {checked} cuadros alternos verificados.");
                break;
            }
        } else if light {
            let elapsed = action.context("sin acción")?.elapsed();
            ensure!(elapsed < Duration::from_secs(3), "respuesta tardía al clic");
            eprintln!(
                "Clic sintético → cambio decodificado {} µs",
                elapsed.as_micros()
            );
            changed = Some(Instant::now());
            checked = 1;
        } else {
            ensure!(
                action.context("sin acción")?.elapsed() < Duration::from_secs(3),
                "no se recibió respuesta al clic"
            );
        }
    }

    Ok(())
}

// El visor numera antes de filtrar. Reservar huecos para las renovaciones
// cada 80 ms durante los 300 ms de espera. Paste corrige el after de Move.
fn renewals(event: &mut Input) -> impl Iterator<Item = Input> + use<> {
    event.sequence *= 4;
    let hold = Input {
        kind: Kind::Hold,
        after: 0,
        ..*event
    };
    (event.sequence - 3..event.sequence).map(move |sequence| Input { sequence, ..hold })
}

#[tokio::test]
async fn holding_ctrl_through_two_unconfirmed_pastes() -> Result<()> {
    let (_device, _port, mut paste) = transport::clipboard::channel();
    let mut controls = linux::input::Controls::default();
    let mut now = Instant::now();
    let keys = [
        Kind::Down(29),
        Kind::Down(47),
        Kind::Up(47),
        Kind::Down(47),
        Kind::Up(47),
        Kind::Move,
        Kind::Up(29),
    ];
    for (i, kind) in keys.into_iter().enumerate() {
        let mut event = Input {
            kind,
            sequence: 1 + i as u64,
            after: 0,
            x: 0,
            y: 0,
        };
        let holds = renewals(&mut event);
        if kind == Kind::Down(47) {
            for hold in holds {
                now += Duration::from_millis(80);
                assert!(controls.receive(hold, now)?.is_none());
            }
            now += Duration::from_millis(60);
        }
        if let Some(input) = paste.filter(event).await {
            assert_eq!(controls.receive(input, now)?, Some((0, 0, kind)));
        } else {
            assert!(matches!(kind, Kind::Up(47) | Kind::Down(47)));
        }
    }
    controls.tick(now + Duration::from_secs(1))
}

async fn wait_video(
    (conn, stream): (&Connection, &mut Option<transport::video::Video>),
    (tx, paste): (&mut SendStream, &mut transport::clipboard::Paste),
    grant: &Grant,
    viewer: &mut Viewer,
    pump: &mut tokio::time::Interval,
    sound: &mut JoinSet<Result<()>>,
    latest: Option<&media::decoder::Picture<'_>>,
) -> Result<Option<(Vec<u8>, Duration)>> {
    let next = transport::video::next(conn, stream, false);
    tokio::pin!(next);
    loop {
        tokio::select! {
            result = sound.join_next() => return result.context("sin reproductor")??.map(|_| None),
            _=pump.tick()=>{
                let Some(events)=viewer.pump()? else {return Ok(None)};
                'event: for mut event in std::mem::take(events) {
                    let mut holds = renewals(&mut event);
                    let check = paste.filter(event);
                    tokio::pin!(check);
                    let mut renewed = Instant::now();
                    let ready = loop {
                        tokio::select! {
                            biased;
                            result = &mut check => break result,
                            _ = pump.tick() => {
                                let Some(next) = viewer.pump()? else {return Ok(None)};
                                if next.iter().any(|e| matches!(e.kind, Kind::Surface(0))) {
                                    continue 'event;
                                }
                                if renewed.elapsed() >= Duration::from_millis(80) && let Some(hold) = holds.next() {
                                    control(conn, tx, grant, hold).await?;
                                    renewed = Instant::now();
                                }
                            }
                        }
                    };
                    if let Some(input) = ready {
                        control(conn, tx, grant, input).await?;
                    } else if event.kind == Kind::Down(47) {
                        tokio::spawn(crate::service::notice("No se pudo confirmar la copia. Comprueba el contenido y vuelve a copiar.", 2200));
                    }
                }
                if let Some(body) = viewer.take_device_notice() {
                    tokio::spawn(crate::service::notice(body, 2200));
                }
                if viewer.needs_redraw() && let Some(image)=latest {viewer.draw(image)?;}
            }
            frame=&mut next=>return frame.map(|(_,bytes,elapsed)|Some((bytes,elapsed))),
        }
    }
}

fn capture_camera(capture: transport::camera::Capture) {
    use media::camera::{blocked, capture as record};
    use std::thread::sleep;
    let mut warning = None;
    while !capture.closed() {
        let request = capture.requested();
        if request == 0 {
            warning = None;
            sleep(Duration::from_millis(30));
            continue;
        }
        let active = || capture.requested() == request;
        let mut sent = false;
        let result = record(active, |bytes| {
            capture.push(request, 0, bytes)?;
            sent = true;
            Ok(())
        });
        if sent {
            warning = None;
            let _ = capture.push(request, 0, Vec::new());
        }
        if !active() {
            continue;
        }
        let message = if blocked() {
            "Cámara bloqueada. Pulsa Fn+F11 para desbloquearla."
        } else if result.is_err() {
            "La cámara del portátil no está disponible."
        } else {
            continue;
        };
        if warning != Some(message) {
            tokio::spawn(crate::service::notice(message, 2200));
            warning = Some(message);
        }
        for _ in 0..25 {
            if !active() {
                break;
            }
            sleep(Duration::from_millis(30));
        }
    }
}
