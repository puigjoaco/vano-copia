use crate::{Grant, input::Controls, stats::Stats};
use anyhow::{Context, Result, ensure};
use linux::{kwin::Output, workspace::Workspace};
use media::encoder::{Encoded, Encoder, Encoding, HEIGHT, ROW, WIDTH};
use protocol::{Geometry, INPUT_LEN, Input, Kind, Panel, Video};
use quinn::{Connection, PathStats, RecvStream, SendStream};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{
        mpsc::{self, Receiver, Sender},
        oneshot, watch,
    },
    time::{interval, timeout},
};
use transport::Link;

pub async fn run(link: &mut Link<'_>, test: bool, video: Video, mobile: bool) -> Result<()> {
    if !test {
        return desktop(link, video, mobile, &mut None).await;
    }
    let clicked = Arc::new(AtomicBool::new(false));
    let scene = clicked.clone();
    let (tx, rx) = mpsc::channel(1);
    let (ready, first) = oneshot::channel();
    let (encoding, rate) = encoding(link, video, None, false);
    let worker = tokio::task::spawn_blocking(move || pattern(tx, &scene, encoding));
    tokio::select! {
        result=worker=>result?,
        result=send(&link.conn, rx, ready, rate, None)=>result,
        result=input(&link.conn, &mut link.tx, &mut link.rx, &clicked, first, None)=>result,
    }
}

// La reserva conserva ambos dispositivos. El altavoz tiene su propio
// futuro, para seguir sonando mientras KWin gira la pantalla.
pub(super) struct Session {
    pub desktop: Desktop,
    speaker: Speaker,
}

pub(super) struct Desktop {
    name: String,
    node: u32,
    output: Output,
    workspace: Workspace,
    initial: Panel,
    rotating: bool,
    sound: Sound,
    mobile: Option<Mobile>,
    last_input: Option<watch::Sender<Option<Instant>>>,
}

struct Mobile {
    surface: tokio::sync::watch::Sender<(u16, u32)>,
    last: u16,
}

impl Desktop {
    pub fn pause(&mut self) {
        self.output.release();
        self.sound.surface.send_replace(0);
        self.sound.consent.send_replace(0);
    }

    pub fn check(&mut self) -> Result<()> {
        self.output.check()?;
        // Un informe algo retrasado impide introducir eventos, pero solo
        // un error indica que KWin retiró el área o caducó su geometría.
        self.workspace.area(false)?;
        Ok(())
    }

    fn check_hold(&mut self, controls: &mut Controls, now: Instant) {
        if controls.expire_mobile(now) {
            self.output.release();
            eprintln!("Pulsaciones móviles liberadas al caducar Hold");
        }
    }

    async fn change(&mut self, id: u16, w: u16, h: u16) -> Result<()> {
        self.output.release();
        let Some(mobile) = &mut self.mobile else {
            ensure!(id != 1, "generación de audio reservada");
            self.sound.surface.send_replace(id);
            return Ok(());
        };
        let (_, width) = *mobile.surface.borrow();
        if id == 0 {
            self.sound.surface.send_replace(0);
            mobile.surface.send_replace((0, width));
            return Ok(());
        }
        ensure!(id > mobile.last, "Generación de pantalla repetida");
        let initial = self.initial;
        let rotated = (w, h) == (initial.height, initial.width);
        ensure!(
            rotated || (w, h) == (initial.width, initial.height),
            "Tamaño ajeno al panel"
        );
        if u32::from(w) != width {
            mobile.surface.send_replace((0, width));
            let mode = Panel {
                width: w,
                height: h,
                ..initial
            };
            self.rotating = true;
            self.output
                .rotate(&mut self.workspace, mode, rotated)
                .await?;
            self.rotating = false;
        }
        mobile.last = id;
        mobile.surface.send_replace((id, w.into()));
        if *self.sound.surface.borrow() == 0 {
            self.sound.surface.send_replace(id);
        }
        Ok(())
    }
}

pub(super) fn incoming(
    bytes: &[u8],
    datagram: bool,
    current: Option<u16>,
) -> Result<Option<Input>> {
    let Some(id) = current else {
        return Input::decode(bytes, datagram).map(Some);
    };
    let (prefix, payload) = bytes.split_first_chunk::<2>().context("Falta generación")?;
    if u16::from_be_bytes(*prefix) != id {
        return Ok(None);
    }
    let msg = Input::decode(payload, datagram)?;
    Ok((id >= 2 || matches!(msg.kind, Kind::Surface(_))).then_some(msg))
}

pub(super) async fn panel(link: &mut Link<'_>, mobile: bool) -> Result<Panel> {
    // Validar el modo antes de despertar los monitores o tocar las ventanas.
    if mobile {
        let mut bytes = [0; Geometry::LEN];
        timeout(Duration::from_secs(5), link.rx.read_exact(&mut bytes)).await??;
        let geometry = Geometry::decode(bytes)?;
        eprintln!("Móvil {} dpi, giro {}", geometry.dpi, geometry.rotation);
        geometry.panel()
    } else {
        let mut bytes = [0; Panel::LEN];
        timeout(Duration::from_secs(5), link.rx.read_exact(&mut bytes)).await??;
        Panel::decode(bytes)
    }
}

pub async fn desktop(
    link: &mut Link<'_>,
    mut video: Video,
    mobile: bool,
    screen: &mut Option<Session>,
) -> Result<()> {
    let mode = panel(link, mobile).await?;
    video.fps = video.fps.min(mode.fps_limit());
    // Al reabrir en otra salida del portátil, restaurar primero el perfil
    // físico. En un cambio de ruta sin cambio de panel se conserva la salida.
    if !mobile && screen.as_ref().is_some_and(|s| s.desktop.initial != mode) {
        *screen = None;
    }
    let Session { desktop, speaker } = if let Some(session) = screen {
        let p = &mut session.desktop;
        p.check()?;
        let before = p.initial;
        let rotated = (mode.width, mode.height) == (before.height, before.width);
        ensure!(
            p.mobile.is_some() == mobile
                && before.scale == mode.scale
                && (rotated || (before.width, before.height) == (mode.width, mode.height)),
            "geometría incompatible al reanudar"
        );
        if let Some(m) = &p.mobile
            && (p.rotating || m.surface.borrow().1 != u32::from(mode.width))
        {
            p.rotating = true;
            p.output.rotate(&mut p.workspace, mode, rotated).await?;
            p.rotating = false;
        }
        eprintln!("Se retoma la pantalla virtual");
        session
    } else {
        let mut workspace = Workspace::open().await?;
        // El servicio reserva la sesión tras un plazo de red agotado. Un
        // fallo local de KWin debe terminarla y restaurar el escritorio.
        let (output, name, node) =
            timeout(Duration::from_secs(9), Output::open(&mut workspace, mode))
                .await
                .map_err(|_| anyhow::anyhow!("KWin no abrió la pantalla virtual a tiempo"))??;
        let (sound, speaker) = Sound::open();
        screen.insert(Session {
            speaker,
            desktop: Desktop {
                output,
                workspace,
                name,
                node,
                sound,
                mobile: None,
                last_input: None,
                initial: mode,
                rotating: false,
            },
        })
    };
    let generation = mobile.then(|| {
        let (surface, generation) = tokio::sync::watch::channel((1, mode.width.into()));
        desktop.mobile = Some(Mobile { surface, last: 1 });
        generation
    });
    let (name, node) = (desktop.name.clone(), desktop.node);
    let (tx, rx) = mpsc::channel(1);
    let (ready, first) = oneshot::channel();
    let clicked = AtomicBool::new(false);
    let (mut encoding, rate) = encoding(link, video, Some(mode), mobile);
    let fec = transport::video::Sender::open(&link.conn, encoding.refresh.clone()).await?;
    let datagrams = fec.as_ref().map(|s| s.datagrams.clone());
    encoding.hold_key = fec.is_some();
    desktop.last_input =
        (std::env::var("VANO_REFINAMIENTO").as_deref() == Ok("entrada")).then(|| {
            let (tx, rx) = watch::channel(None);
            encoding.input = Some(rx);
            tx
        });
    let worker = tokio::task::spawn_blocking(move || {
        media::capture::capture_virtual(
            node,
            &name,
            mode.width.into(),
            mode.height.into(),
            tx,
            encoding,
            generation,
        )
    });
    tokio::select! {
        result=worker=>result?,
        result=send(&link.conn, rx, ready, rate, fec)=>result,
        result=speaker.forward(&link.conn,datagrams)=>result,
        result=input(&link.conn, &mut link.tx, &mut link.rx, &clicked, first, Some(desktop))=>result,
    }
}

struct Speaker {
    output: Receiver<Vec<u8>>,
    worker: tokio::task::JoinHandle<Result<()>>,
}

impl Speaker {
    async fn forward(
        &mut self,
        conn: &Connection,
        datagrams: Option<Arc<AtomicBool>>,
    ) -> Result<()> {
        while self.output.try_recv().is_ok() {}
        let mut acknowledgements = 0;
        let mut confirmed = Instant::now();
        let mut interval = None;
        let mut last = None;
        let (mut sent, mut no_ack, mut upstream) = (0u64, 0u64, 0u64);
        let (mut gap, mut ack_age) = (Duration::ZERO, Duration::ZERO);
        while let Some(packet) = self.output.recv().await {
            let now = Instant::now();
            let index = protocol::Audio::decode(&packet)?.index;
            let start = interval.get_or_insert(now);
            if let Some((prev, t)) = last.replace((index, now)) {
                upstream += u64::from(index.wrapping_sub(prev).saturating_sub(1));
                gap = gap.max(now - t);
            }
            let stats = conn.stats();
            let count = stats.frame_rx.acks;
            if count != acknowledgements {
                acknowledgements = count;
                confirmed = Instant::now();
            }
            let age = confirmed.elapsed();
            if age >= Duration::from_millis(180) {
                no_ack += 1;
            } else if datagrams
                .as_ref()
                .is_some_and(|active| active.load(Ordering::Relaxed))
            {
                let left = Duration::from_millis(180) - age;
                sent += u64::from(transport::video::send_audio(conn, packet, left).await?);
            } else {
                conn.send_datagram(packet.into())?;
                sent += 1;
            }
            ack_age = ack_age.max(age);
            if now - *start >= Duration::from_secs(5) {
                eprintln!(
                    "audio index={index} sent={sent} no_ack={no_ack} upstream={upstream} gap_us={} ack_us={} quic_tx={} lost={}",
                    gap.as_micros(),
                    ack_age.as_micros(),
                    stats.frame_tx.datagram,
                    stats.path.lost_packets,
                );
                *start = now;
                gap = Duration::ZERO;
                ack_age = Duration::ZERO;
            }
        }
        (&mut self.worker).await?
    }
}

struct Sound {
    surface: watch::Sender<u16>,
    voice: Sender<(u16, protocol::jitter::Block)>,
    consent: watch::Sender<u16>,
    requests: watch::Receiver<(u16, u16)>,
}

impl Sound {
    fn open() -> (Self, Speaker) {
        let (out, output) = mpsc::channel(2);
        let (surface, visible) = watch::channel(0);
        let (voice, packets) = mpsc::channel(12);
        let (demand, requests) = watch::channel((0, 0));
        let (consent, enabled) = watch::channel(0);
        let worker = tokio::task::spawn_blocking(move || {
            // Solo hay superficie visible después del permiso y su eco.
            while *visible.borrow() < 2 {
                if out.is_closed() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            media::audio::monitor(visible, out, packets, demand, enabled, || {
                tokio::spawn(crate::service::notice(
                    "Vano sigue intentando activar el audio. Puedes elegir Vano en el mezclador.",
                    3000,
                ));
            })
        });
        (
            Self {
                surface,
                voice,
                consent,
                requests,
            },
            Speaker { output, worker },
        )
    }
}

fn pattern(out: Sender<Encoded>, clicked: &AtomicBool, encoding: Encoding) -> Result<()> {
    let video = encoding.video;
    let mut pixels = vec![0; ROW * HEIGHT];
    let mut encoder = Encoder::new(video)?;
    let period = Duration::from_nanos(1_000_000_000 / u64::from(video.fps));
    let mut next = Instant::now();
    let mut light = false;
    while !out.is_closed() {
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        next = (next + period).max(Instant::now());
        if let Ok(slot) = out.try_reserve() {
            if clicked.load(Ordering::Acquire) {
                light = !light;
            }
            pixels[..ROW * 100].fill(if light { 255 } else { 0 });
            encoding.apply(&mut encoder);
            slot.send(encoder.encode(&pixels, ROW)?);
        }
    }
    Ok(())
}

fn encoding(
    link: &Link<'_>,
    mut video: Video,
    screen: Option<Panel>,
    mobile: bool,
) -> (Encoding, Option<Rate>) {
    let rate = link.is_wan().then(|| {
        let rate = Rate::new(video, screen, mobile, link.conn.stats().path);
        video.mbps = rate.mbps;
        rate
    });
    let target = rate.as_ref().map(|r| r.target.clone());
    (
        Encoding {
            video,
            target,
            refresh: Default::default(),
            hold_key: false,
            input: None,
        },
        rate,
    )
}

struct Rate {
    mbps: u8,
    initial: u8,
    floor: u8,
    limit: u8,
    target: Arc<AtomicU8>,
    path: PathStats,
    last: Instant,
    pressure: u8,
    lossy: bool,
    stable: u8,
    parity: bool,
}

impl Rate {
    fn new(video: Video, screen: Option<Panel>, mobile: bool, path: PathStats) -> Self {
        let limit = video.mbps;
        let mbps = limit.min(if mobile { 18 } else { 25 });
        let pixels = screen.map_or(WIDTH * HEIGHT, |s| {
            usize::from(s.width) * usize::from(s.height)
        });
        // Conservar más detalle de color en 4:4:4. A 1440p el mínimo
        // es de 8 Mb/s en 4:4:4 y 5 en 4:2:0. Respetar el tope negociado.
        let per_mbps = if video.codec == protocol::Codec::Hevc444 {
            500_000
        } else {
            750_000
        };
        let floor = pixels.div_ceil(per_mbps).clamp(2, usize::from(mbps)) as u8;
        Self {
            mbps,
            initial: mbps,
            floor,
            limit,
            target: Arc::new(AtomicU8::new(mbps)),
            path,
            last: Instant::now(),
            pressure: 0,
            lossy: false,
            stable: 0,
            parity: false,
        }
    }

    fn sample(&mut self, path: PathStats, queued: Duration, log: impl FnOnce(String)) {
        self.adjust(path, queued, log);
        // Cambiar la tasa en NVENC puede forzar otra IDR. Publicar una
        // única tasa y mantener la reserva durante toda la racha con pérdida.
        let divisor = if self.parity { 125 } else { 100 };
        let target = (u16::from(self.mbps) * 100).div_ceil(divisor);
        self.target.store(target.max(2) as u8, Ordering::Relaxed);
    }

    fn adjust(&mut self, path: PathStats, queued: Duration, log: impl FnOnce(String)) {
        // Al volver de una pausa no sumar a la recuperación los paquetes
        // de audio o control que se acumularon durante el reposo.
        let active = self.last.elapsed() <= Duration::from_secs(1);
        self.last = Instant::now();
        let old = std::mem::replace(&mut self.path, path);
        let sent = path.sent_packets.saturating_sub(old.sent_packets);
        let lost = path.lost_packets.saturating_sub(old.lost_packets);
        let events = path.congestion_events.saturating_sub(old.congestion_events);
        let delay = path.rtt.saturating_sub(path.min_rtt);
        // El visor devuelve el crédito de cada flujo al leerlo. Si tarda en
        // presentar, Pacing espacia las capturas. La cola sola no demuestra
        // congestión, ni siquiera cuando supera un RTT.
        let backed_up = queued > path.rtt + Duration::from_millis(25);
        let rising = path.rtt > old.rtt + Duration::from_millis(5);
        // Tras una pérdida en ráfaga, la ventana puede seguir sin dar para
        // un RTT de vídeo aunque no haya otra pérdida en la muestra siguiente.
        // Mb/s × microsegundos = bits. Usar el RTT mínimo, sin la espera.
        let lossy = lost > 0 || events > 0;
        let limited = (lossy || (active && self.lossy))
            && path.cwnd > 0
            && u128::from(path.cwnd) * 8 < u128::from(self.mbps) * path.min_rtt.as_micros();
        self.lossy = lossy;
        // Una oscilación aislada o un nuevo RTT estable en otra celda
        // tampoco justifican bajar la tasa, aunque el visor siga lento.
        let busy = (sent >= 8 || (sent > 0 && backed_up))
            && (delay > Duration::from_millis(25) && rising
                || limited && queued > Duration::from_millis(25)
                || events >= 2
                || (lost > 0 && lost * 100 >= sent));
        // Si el lector sigue lento tras una pérdida, recuperar hasta el
        // objetivo inicial solo cuando el próximo escalón cabe en la ventana.
        let waiting = queued >= Duration::from_millis(25);
        let ceiling = if waiting { self.initial } else { self.limit };
        let probe = (self.mbps + self.mbps.div_ceil(14)).min(ceiling);
        let clean = active
            && probe > self.mbps
            && sent >= 24
            && events == 0
            && lost == 0
            && path.rtt.abs_diff(old.rtt) < Duration::from_millis(15)
            && (!waiting
                || (delay < Duration::from_millis(15)
                    && u128::from(path.cwnd) * 8 >= u128::from(probe) * path.rtt.as_micros()));
        let next = if busy {
            self.stable = 0;
            self.pressure += 1;
            if self.pressure < 2 {
                return;
            }
            self.pressure = 0;
            (self.mbps - self.mbps.div_ceil(4)).max(self.floor)
        } else {
            self.pressure = 0;
            self.stable = if clean { self.stable + 1 } else { 0 };
            if self.stable < 16 {
                return;
            }
            self.stable = 0;
            probe
        };
        if next != self.mbps {
            self.mbps = next;
            log(format!(
                "WAN objetivo={next} Mbps rtt_ms={} cola_ms={} pérdidas={lost}/{sent} congestión={events} cwnd={}",
                path.rtt.as_millis(),
                queued.as_millis(),
                path.cwnd
            ));
        }
    }
}

async fn send(
    conn: &Connection,
    mut rx: Receiver<Encoded>,
    ready: oneshot::Sender<()>,
    mut rate: Option<Rate>,
    mut fec: Option<transport::video::Sender>,
) -> Result<()> {
    let mut first = Some(ready);
    let mut stats = Stats::new(conn, "copia,subida,codificación,espera+envío");
    if let Some(rate) = &rate {
        stats.log(format!(
            "WAN inicial {} Mbps, mínimo {} Mbps",
            rate.mbps, rate.floor
        ));
    }
    loop {
        let mut frame = tokio::select! {
            result = async { fec.as_mut().unwrap().requested().await }, if fec.is_some() => {
                result?;
                continue;
            }
            frame = rx.recv() => match frame { Some(frame) => frame, None => break },
        };
        let start = Instant::now();
        let mobile = frame.surface.is_some();
        if let Some(sender) = &mut fec
            && sender.active(conn.stats().path, frame.key)
        {
            sender
                .send(
                    conn,
                    frame.surface.unwrap_or(0),
                    frame.key,
                    frame.captured,
                    &frame.data,
                )
                .await?;
        } else {
            // En el perfil fiable se conserva la cadena entera o se cierra el enlace.
            frame.release_capture();
            let deadline = Duration::from_secs(if mobile { 12 } else { 4 });
            timeout(deadline, async {
                let mut stream = conn.open_uni().await?;
                if let Some(id) = frame.surface {
                    stream.write_all(&id.to_be_bytes()).await?;
                }
                stream.write_all(&frame.data).await?;
                stream.finish()?;
                Ok::<(), anyhow::Error>(())
            })
            .await
            .context("se agotó el plazo de vídeo")??;
        }
        if let Some(signal) = first.take() {
            let _ = signal.send(());
        }
        let latency = frame.captured.elapsed();
        if mobile && latency >= Duration::from_millis(500) {
            eprintln!("Vídeo reanudado tras {} ms de espera", latency.as_millis());
        }
        let queued = latency.saturating_sub(frame.copy + frame.upload + frame.encode);
        if let Some(rate) = &mut rate
            && rate.last.elapsed() >= Duration::from_millis(250)
        {
            let path = conn.stats().path;
            rate.parity = fec.as_ref().is_some_and(|sender| sender.percent() != 0);
            rate.sample(path, queued, |line| stats.log(line));
        }
        stats.frame(
            frame.data.len(),
            [
                frame.copy,
                frame.upload,
                frame.encode,
                queued.max(start.elapsed()),
            ],
            frame.copies,
            rx.len(),
        );
    }
    // El resultado del hilo conserva la causa original del cierre.
    std::future::pending().await
}

pub(super) async fn grant(tx: &mut SendStream, rx: &mut RecvStream) -> Result<Grant> {
    // Una entrada previa al primer cuadro no puede incluir la marca que
    // exigimos en ambos canales. Su eco se comprueba por el flujo fiable.
    let mut grant = Grant::default();
    getrandom::fill(&mut grant)?;
    timeout(Duration::from_secs(5), async {
        tx.write_all(&grant).await?;
        let mut response = Grant::default();
        rx.read_exact(&mut response).await?;
        ensure!(grant == response, "entrada anterior al permiso");
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    Ok(grant)
}

pub(super) async fn input(
    conn: &Connection,
    tx: &mut SendStream,
    rx: &mut RecvStream,
    clicked: &AtomicBool,
    first: oneshot::Receiver<()>,
    mut screen: Option<&mut Desktop>,
) -> Result<()> {
    let mut controls = Controls::default();
    first.await?;
    let grant = grant(tx, rx).await?;
    let mut tick = interval(Duration::from_millis(10));
    let mobile = screen.as_ref().is_some_and(|s| s.mobile.is_some());
    if mobile {
        timeout(Duration::from_secs(1), tx.write_all(&[1])).await??;
    }
    let mut moved = false;
    let mut buf = [0u8; INPUT_LEN + 2];
    let length = if mobile { INPUT_LEN + 2 } else { INPUT_LEN };
    let mut current = mobile.then_some(0u16);
    let mut offset = 0;
    let mut requests = None;
    let consent = if let Some(p) = &mut screen {
        p.sound.requests.mark_unchanged();
        requests = Some(p.sound.requests.clone());
        p.sound.consent.clone()
    } else {
        watch::channel(0).0
    };
    let permission = transport::voice::permission(conn, grant, consent);
    tokio::pin!(permission);
    let (device, port, _) = transport::clipboard::channel();
    let clipboard = transport::clipboard::host(conn, grant, port);
    let selection = crate::clipboard(device);
    let camera = async {
        let (request, demand) = watch::channel(0);
        let (frames, input) = mpsc::channel(4);
        tokio::task::spawn_blocking(move || {
            media::camera::source(request, input, || {
                tokio::spawn(crate::service::notice(
                    "Cámara Vano no disponible. Comprueba /dev/video10 y v4l2loopback.",
                    3500,
                ));
            })
        });
        let _ = transport::camera::host(conn, grant, demand, frames).await;
        std::future::pending::<()>().await
    };
    tokio::pin!(clipboard, selection, camera);
    let mut events = 0;
    loop {
        let event = tokio::select! {
            biased;
            _=tick.tick()=>{
                if mobile && let Some(p)=&mut screen {
                    p.check_hold(&mut controls,Instant::now());
                } else { controls.tick(Instant::now())?; }
                if let Some(p)=&mut screen{p.output.check()?; if p.workspace.area(false)?.is_none() { p.output.release(); }}
                events=0;
                continue
            },
            result = &mut permission, if screen.is_some() => return result,
            _ = &mut camera, if screen.is_some() => unreachable!(),
            _ = &mut clipboard, if screen.is_some() => unreachable!(),
            _ = &mut selection, if screen.is_some() => unreachable!(),
            changed = async { requests.as_mut().unwrap().changed().await }, if requests.is_some() => {
                // Si termina PipeWire, Speaker::forward recoge el error
                // del hilo. No lo ocultemos con «channel closed».
                if changed.is_err() {
                    requests = None;
                    continue;
                }
                let (surface, request) = *requests.as_mut().unwrap().borrow_and_update();
                let message = [surface.to_be_bytes(), request.to_be_bytes()].concat();
                timeout(Duration::from_secs(1), tx.write_all(&message)).await??;
                continue;
            }
            // read conserva el prefijo si gana otra rama de la selección.
            // Si QUIC entrega una ráfaga, conservar el límite sin perder la sesión.
            n=rx.read(&mut buf[offset..length]), if events < 256 =>{
                offset+=n?.context("fin del canal de entrada")?;
                if offset<length {continue}
                offset=0;
                incoming(&buf[..length],false,current)?
            },
            bytes = conn.read_datagram(), if events < 256 => {
                let packet = bytes?;
                let payload = packet.strip_prefix(grant.as_slice()).context("movimiento anterior al permiso")?;
                if let Some(p) = &screen && payload.len() > INPUT_LEN + 2 {
                    let request = p.sound.requests.borrow().1;
                    if let Some(packet) = transport::voice::decode(payload, request)? {
                        let _ = p.sound.voice.try_send((packet.surface, protocol::jitter::Block {
                            index: packet.index,
                            received: Instant::now(),
                            age_us: packet.age_us,
                            payload: packet.payload.to_vec(),
                        }));
                    }
                    None
                } else {
                    incoming(payload,true,current)?
                }
            }
        };
        events += 1;
        let Some(event) = event else {
            continue;
        };
        let now = Instant::now();
        ensure!(
            mobile
                || (!matches!(event.kind, Kind::Text(_))
                    && (screen.is_some() || !matches!(event.kind, Kind::Surface(_)))),
            "entrada ajena a la sesión"
        );
        if mobile && let Some(p) = &mut screen {
            p.check_hold(&mut controls, now);
        }
        if let Some((x, y, kind)) = controls.receive(event, now)? {
            if let Some(p) = &mut screen {
                if let Kind::Surface(id) = kind {
                    p.change(id, x, y).await?;
                    current = mobile.then_some(id);
                    continue;
                }
                if matches!(kind, Kind::Down(_) | Kind::Text(_))
                    && let Some(tx) = &p.last_input
                {
                    tx.send_replace(Some(now));
                }
                p.output.input(&p.workspace, x, y, kind).await?;
                if let Some((x, y)) = controls.after_transition() {
                    p.output.input(&p.workspace, x, y, Kind::Move).await?;
                }
            } else {
                ensure!(
                    (x, y) == (32768, 32768),
                    "coordenadas del patrón incorrectas"
                );
                match kind {
                    protocol::Kind::Move if !moved => {
                        moved = true;
                        timeout(Duration::from_secs(1), tx.write_all(b"M")).await??;
                    }
                    protocol::Kind::Up(protocol::LEFT) if moved => {
                        clicked.store(true, Ordering::Release)
                    }
                    _ => (),
                }
            }
        }
    }
}

#[tokio::test]
async fn invalid_phone_geometry_cannot_open_a_desktop() -> Result<()> {
    use session::{
        Installation,
        Role::{MobileHost, Viewer},
    };
    use transport::{Mode, Pending};
    let tmp = tempfile::tempdir()?;
    let mut tower = Installation::open(&tmp.path().join("tower"))?;
    let mut phone = Installation::open(&tmp.path().join("phone"))?;
    let pin = phone.identity.fingerprint();
    tower.approve(MobileHost, &pin)?;
    phone.approve(Viewer, &tower.identity.fingerprint())?;
    let host = Pending::new(
        &mut tower,
        MobileHost,
        Mode::Desktop,
        "127.0.0.1:0".parse()?,
    )?;
    let viewer = Pending::new(&mut phone, Viewer, Mode::Desktop, host.local_addr()?)?;
    let (mut s, mut v) = tokio::try_join!(host.start(), viewer.start())?;
    let video = Video::decode([3, 60, 45])?;
    let (lan, rate) = encoding(&s, video, None, true);
    assert!(rate.is_none() && lan.target.is_none());
    assert_eq!(lan.video, video);
    v.tx.write_all(&[0; Geometry::LEN]).await?;
    let err = run(&mut s, false, video, true).await.unwrap_err();
    assert_eq!(err.to_string(), "geometría móvil no admitida");
    assert_eq!(s.installation().peer(MobileHost)?, Some(pin));
    assert!(s.installation().portal_token()?.is_none());
    Ok(())
}

#[test]
fn stale_key_and_pointer_are_dropped_before_state_changes() -> Result<()> {
    for kind in [
        Kind::Down(29),
        Kind::Text('ñ'),
        Kind::Move,
        Kind::Hold,
        Kind::Surface(4),
    ] {
        let input = Input {
            sequence: 9,
            after: 0,
            x: 0,
            y: 0,
            kind,
        };
        let packet = [&3u16.to_be_bytes()[..], &input.encode()].concat();
        let d = kind == Kind::Move;
        assert_eq!(incoming(&packet, d, Some(3))?, Some(input));
        assert_eq!(incoming(&packet, d, Some(4))?, None);
        assert!(incoming(&packet, d, None).is_err());
    }
    Ok(())
}

#[test]
fn rate_keeps_detail_when_only_the_viewer_is_slow() {
    let mut path = PathStats::default();
    path.cwnd = 65_536;
    path.min_rtt = Duration::from_millis(3);
    path.rtt = path.min_rtt;
    let mut rate = Rate::new(Video::default(), None, false, path);
    for i in 0..40 {
        path.sent_packets += 150;
        path.rtt = Duration::from_millis(3 + i % 3);
        rate.sample(path, Duration::from_millis(100), |_| {});
    }
    assert_eq!(rate.target.load(Ordering::Relaxed), 25);
    path.min_rtt = Duration::from_millis(20);
    for rtt in [40, 60, 60, 40].into_iter().cycle().take(40) {
        path.sent_packets += 150;
        path.rtt = Duration::from_millis(rtt);
        rate.sample(path, Duration::from_millis(100), |_| {});
    }
    assert_eq!(rate.target.load(Ordering::Relaxed), 25);
    for _ in 0..20 {
        path.sent_packets += 150;
        path.lost_packets += 2;
        rate.sample(path, Duration::from_millis(100), |_| {});
    }
    assert_eq!(rate.target.load(Ordering::Relaxed), 8);
    path.rtt = Duration::from_millis(4);
    path.min_rtt = path.rtt;
    let mut recover = |n, window| {
        path.cwnd = window;
        for _ in 0..n {
            path.sent_packets += 100;
            rate.sample(path, Duration::from_millis(100), |_| {});
        }
        rate.target.load(Ordering::Relaxed)
    };
    assert_eq!(recover(32, 3_000), 8);
    assert_eq!(recover(15, 65_536), 8);
    assert_eq!(recover(1, 65_536), 9);
    assert_eq!(recover(320, 65_536), 25);
}

#[test]
fn rate_confirms_a_loss_burst_only_while_the_window_is_too_small() {
    let mut path = PathStats::default();
    path.rtt = Duration::from_millis(220);
    path.min_rtt = path.rtt;
    path.cwnd = 200_000;
    let mut rate = Rate::new(Video::default(), None, false, path);
    for (i, expected) in [25, 18, 18, 18, 18, 18].into_iter().enumerate() {
        path.sent_packets += 100;
        if i == 0 || i == 4 {
            path.lost_packets += 3;
            path.congestion_events += 1;
        }
        if i == 5 {
            path.cwnd = 800_000;
        }
        rate.sample(path, Duration::from_millis(100), |_| {});
        assert_eq!(rate.mbps, expected);
    }
}

#[test]
fn rate_floor_follows_screen_area_and_negotiated_limit() {
    let mut video = Video::decode([3, 60, 45]).unwrap();
    let laptop = Panel::new(2880, 1800, 140, 120_000).unwrap();
    let desktop = Rate::new(Video::default(), Some(laptop), false, PathStats::default());
    assert_eq!((desktop.mbps, desktop.floor), (25, 11));
    let mut screen = Panel::new(1440, 3120, 250, 60_000).unwrap();
    let rate = |video, screen| Rate::new(video, screen, true, PathStats::default());
    assert_eq!(rate(video, None).floor, 5);
    assert_eq!(rate(video, Some(screen)).floor, 6);
    std::mem::swap(&mut screen.width, &mut screen.height);
    assert_eq!(rate(video, Some(screen)).floor, 6);
    (screen.width, screen.height) = (960, 540);
    assert_eq!(rate(video, Some(screen)).floor, 2);
    (screen.width, screen.height) = (3840, 2160);
    video.mbps = 10;
    assert_eq!(rate(video, Some(screen)).floor, 10);
}

#[test]
fn rate_needs_sustained_pressure_and_active_recovery() {
    let mut path = PathStats::default();
    path.rtt = Duration::from_millis(80);
    path.min_rtt = path.rtt;
    let mut rate = Rate::new(Video::decode([3, 60, 18]).unwrap(), None, false, path);
    let target = rate.target.clone();
    let mut sample = |n, sent, lost, events, rtt, queued| {
        for _ in 0..n {
            path.sent_packets += sent;
            path.lost_packets += lost;
            path.congestion_events += events;
            path.rtt = Duration::from_millis(rtt);
            rate.sample(path, Duration::from_millis(queued), |_| {});
        }
        target.load(Ordering::Relaxed)
    };
    assert_eq!(sample(1, 100, 1, 1, 120, 0), 18);
    assert_eq!(sample(2, 100, 0, 0, 80, 0), 18);
    assert_eq!(sample(8, 100, 0, 0, 120, 0), 18);
    assert_eq!(sample(8, 100, 0, 0, 120, 100), 18);
    assert_eq!(sample(1, 100, 0, 0, 140, 32), 18);
    assert_eq!(sample(1, 100, 0, 0, 160, 32), 13);
    assert_eq!(sample(2, 100, 2, 0, 80, 0), 9);
    assert_eq!(sample(2, 100, 0, 2, 80, 0), 6);
    assert_eq!(sample(12, 5, 0, 0, 80, 150), 6);
    assert_eq!(sample(12, 5, 1, 0, 80, 150), 5);
    assert_eq!(sample(30, 2, 0, 0, 80, 0), 5);
    assert_eq!(sample(15, 100, 0, 0, 80, 0), 5);
    assert_eq!(sample(1, 100, 0, 0, 80, 0), 6);
    assert_eq!(sample(500, 100, 0, 0, 80, 0), 18);
}
