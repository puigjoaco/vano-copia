//! DP-3 usa el FD privado del portal. La salida virtual usa exclusivamente
//! el nodo que KWin creó en el servidor PipeWire de la sesión.
use crate::encoder::{Encoded, Encoder, Encoding, HEIGHT, WIDTH};
use crate::{linear, nvidia::Import};
use anyhow::{Context, Result, ensure};
use pipewire as pw;
use pw::spa::{
    self,
    param::{
        ParamType,
        format::{FormatProperties as Key, MediaSubtype, MediaType},
        video::VideoFormat,
    },
    pod::{Object, Pod, Property, Value, serialize::PodSerializer},
    utils::{Direction, Fraction, Id, Rectangle, SpaTypes},
};
use pw::stream::{StreamBox, StreamFlags, StreamState};
use std::{
    cell::{Cell, RefCell},
    io::Cursor,
    os::fd::OwnedFd,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc::Sender, watch};

type Surface = watch::Receiver<(u16, u32)>;

// Retirar la IDR del canal libera la plaza antes de enviarla. Durante
// ese envío PipeWire sigue sustituyendo la imagen pendiente del encoder.
#[derive(Default)]
struct KeyInFlight(Arc<()>);

impl KeyInFlight {
    fn busy(&self) -> bool {
        Arc::strong_count(&self.0) > 1
    }

    fn hold(&self, frame: &mut Encoded) {
        if frame.key {
            frame.in_flight = Some(self.0.clone());
        }
    }
}

/// Imagen que entrega el portal y esquina de DP-3 dentro de ella, en píxeles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub width: u32,
    pub height: u32,
    pub x: u32,
    pub y: u32,
}

impl Source {
    /// El portal comparte solo el monitor.
    pub const MONITOR: Self = Self {
        width: WIDTH as u32,
        height: HEIGHT as u32,
        x: 0,
        y: 0,
    };

    fn swapped(self) -> Self {
        Self {
            width: self.height,
            height: self.width,
            ..self
        }
    }

    fn crop(self, stride: usize) -> usize {
        self.y as usize * stride + self.x as usize * 4
    }
}

fn format(
    format: VideoFormat,
    fps: u32,
    limit: u32,
    source: Source,
    modifier: Option<u64>,
) -> Result<Vec<u8>> {
    let id = |value| Value::Id(Id(value));
    let mut object = Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: vec![
            Property::new(Key::MediaType.as_raw(), id(MediaType::Video.as_raw())),
            Property::new(Key::MediaSubtype.as_raw(), id(MediaSubtype::Raw.as_raw())),
            Property::new(
                Key::VideoFramerate.as_raw(),
                Value::Fraction(Fraction { num: fps, denom: 1 }),
            ),
            Property::new(
                Key::VideoMaxFramerate.as_raw(),
                Value::Fraction(Fraction {
                    num: limit,
                    denom: 1,
                }),
            ),
            Property::new(Key::VideoFormat.as_raw(), id(format.as_raw())),
            Property::new(
                Key::VideoSize.as_raw(),
                Value::Rectangle(Rectangle {
                    width: source.width,
                    height: source.height,
                }),
            ),
        ],
    };
    if let Some(m) = modifier {
        let mut p = Property::new(Key::VideoModifier.as_raw(), Value::Long(m as i64));
        p.flags = spa::pod::PropertyFlags::MANDATORY;
        object.properties.push(p);
    }
    Ok(
        PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object))
            .map_err(|e| anyhow::anyhow!("formato SPA: {e:?}"))?
            .0
            .into_inner(),
    )
}

fn negotiated(
    pod: &Pod,
    source: Source,
    requested: u8,
    virtual_output: bool,
) -> Result<(u8, Source, Option<u64>)> {
    let mut info = spa::param::video::VideoInfoRaw::new();
    info.parse(pod)?;
    let actual = if virtual_output && info.size().width == source.height {
        source.swapped()
    } else {
        source
    };
    let dma = info
        .flags()
        .contains(spa::param::video::VideoFlags::MODIFIER);
    ensure!(
        (!dma || (virtual_output && (info.modifier() == 0 || info.modifier() >> 56 == 3)))
            && (info.size().width, info.size().height) == (actual.width, actual.height)
            && [VideoFormat::BGRx, VideoFormat::BGRA].contains(&info.format()),
        "el monitor cambió de formato"
    );
    let fps = if info.framerate().num == 0 {
        info.max_framerate()
    } else {
        info.framerate()
    };
    let modifier = dma.then_some(info.modifier());
    eprintln!(
        "PipeWire {}×{} {}/{} fps dma={modifier:x?}",
        actual.width, actual.height, fps.num, fps.denom
    );
    let min = 60 * u64::from(fps.denom);
    let rate = u64::from(fps.num);
    ensure!(
        fps.denom != 0
            && rate >= min
            && (!virtual_output || rate == min || (requested == 120 && rate == 2 * min)),
        "PipeWire no concedió 60 fps: {fps:?}"
    );
    // Crear el codificador con el ritmo concedido, también si 120 bajó a 60.
    let granted = if rate >= 2 * min { 120 } else { 60 };
    Ok((granted.min(requested), actual, modifier))
}

fn plane(
    encoder: &mut Encoder,
    data: &mut spa::buffer::Data,
    source: Source,
    modifier: Option<u64>,
    import: Option<&Import>,
    vaapi: bool,
) -> Result<()> {
    let chunk = data.chunk();
    if chunk.flags().contains(spa::buffer::ChunkFlags::CORRUPTED) {
        return Ok(());
    }
    // SPA_CHUNK_FLAG_EMPTY no se expone en ChunkFlags de libspa 0.10.
    if chunk.as_raw().flags & 2 != 0 {
        return encoder.stage(None);
    }
    if chunk.size() == 0 {
        return Ok(());
    }
    if let Some(modifier) = modifier
        && (modifier != 0 || vaapi)
    {
        ensure!(
            data.type_() == spa::buffer::DataType::DmaBuf
                && data.as_raw().mapoffset == 0
                && chunk.offset() == 0
                && (source.width as i32 * 4..=source.width as i32 * 8).contains(&chunk.stride()),
            linear::Unavailable
        );
        if vaapi {
            ensure!(modifier == 0, linear::Unavailable);
            return encoder
                .stage_vaapi(data.fd(), chunk.stride())
                .context(linear::Unavailable);
        }
        let gpu = import.context(linear::Unavailable)?;
        return encoder
            .stage_dma(gpu, data.fd(), chunk.stride(), modifier)
            .context(linear::Unavailable);
    }
    let stride = usize::try_from(chunk.stride())?;
    ensure!(
        stride >= source.width as usize * 4,
        "stride menor que la imagen"
    );
    if data.type_() == spa::buffer::DataType::DmaBuf {
        ensure!(modifier == Some(0), "DMA sin modificador lineal");
        return linear::copy(encoder, data, stride, source.height as usize);
    }
    let (offset, size) = (chunk.offset() as usize, chunk.size() as usize);
    let buf = data
        .data()
        .filter(|b| !b.is_empty())
        .context("el compositor no ofreció memoria compartida")?;
    let start = offset % buf.len();
    let pixels = buf[start..]
        .get(..size.min(buf.len()))
        .and_then(|frame| frame.get(source.crop(stride)..))
        .context("plano fuera del búfer")?;
    encoder.stage(Some((pixels, stride)))
}

// Si QUIC no puede abrir otro flujo, el canal de un cuadro se llena.
// Reducir la frecuencia antes de codificar, sin romper las referencias.
#[derive(Default)]
struct Pacing {
    full: Option<Instant>,
    limit: Option<u8>,
    slow: u8,
    stable: u8,
}

impl Pacing {
    fn available(&mut self, now: Instant, granted: u8, clock: &mut Cadence) -> u8 {
        let fps = self.limit.unwrap_or(granted).min(granted);
        let waited = self
            .full
            .take()
            .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_millis(10));
        let next = if waited {
            // Tras esperar al visor, contar el siguiente período desde ahora.
            // Recuperar el atraso volvería a llenar el canal al reducir los fps.
            clock.next = clock.next.max(now);
            self.stable = 0;
            self.slow += 1;
            if self.slow < 3 {
                return fps;
            }
            self.slow = 0;
            match fps {
                120 => 60,
                60 => 30,
                30 => 20,
                _ => 15,
            }
        } else {
            self.slow = self.slow.saturating_sub(1);
            if fps >= granted {
                return fps;
            }
            self.stable += 1;
            if self.stable < 90 {
                return fps;
            }
            self.stable = 0;
            (match fps {
                15 => 20,
                20 => 30,
                30 => 60,
                _ => 120,
            })
            .min(granted)
        };
        if next != fps {
            self.limit = Some(next);
            eprintln!("Ritmo de envío al visor: {next} fps");
        }
        next
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Caret {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl Caret {
    // Una sola barra vertical. Sin regiones fiables se afina como siempre.
    fn from_damage(
        meta: Option<&spa::buffer::meta::MetaVideoDamage>,
        size: Source,
    ) -> Option<Self> {
        let meta = meta?;
        let raw = meta.as_raw();
        if raw.data.is_null()
            || !raw.data.cast::<spa::sys::spa_meta_region>().is_aligned()
            || raw.size as usize > linear::DAMAGE_BYTES
            || !(raw.size as usize).is_multiple_of(size_of::<spa::sys::spa_meta_region>())
        {
            return None;
        }
        let mut regions = meta.iter();
        let region = regions.next()?;
        let pos = region.position();
        let Rectangle { width, height } = region.size();
        let (x, y) = (pos.x as u32, pos.y as u32);
        (regions.next().is_none()
            && (1..=8).contains(&width)
            && (8..=64).contains(&height)
            && width * 2 <= height
            && width <= size.width.saturating_sub(x)
            && height <= size.height.saturating_sub(y))
        .then_some(Self {
            x,
            y,
            width,
            height,
        })
    }
}

struct Cadence {
    next: Instant,
    repeat: Instant,
    until: Option<Instant>,
    image: Option<Instant>,
    caret: Option<Caret>,
    interval: Option<Duration>,
}

fn repeat_delay(period: Duration) -> Duration {
    period * 2 + period / 4
}

impl Cadence {
    fn new(now: Instant) -> Self {
        Self {
            next: now,
            repeat: now,
            until: None,
            image: None,
            caret: None,
            interval: None,
        }
    }

    fn deadline(&self, pending: bool, now: Instant, input: Option<Instant>) -> Option<Instant> {
        if pending {
            return Some(self.next);
        }
        let mut repeat = self.repeat;
        if let Some(at) = input
            && self.image.is_none_or(|t| t < at)
        {
            repeat = repeat.max(at + Duration::from_millis(250));
        }
        self.until
            .filter(|&end| now < end && repeat < end)
            .map(|_| repeat)
    }

    fn renew_surface(&mut self, captured: Option<Instant>) {
        self.caret = None;
        self.interval = None;
        // Al renovar, el plazo de afinado parte de la subida. Para saber
        // si llegó una respuesta a la entrada importa la captura original.
        if let Some(at) = captured {
            self.image = Some(at);
        }
    }

    fn sent(&mut self, now: Instant, period: Duration, fresh: Option<(Instant, Option<Caret>)>) {
        let advance = |at: Instant| {
            if at + period > now {
                at + period
            } else {
                now + period
            }
        };
        if let Some((captured, caret)) = fresh {
            self.next = advance(self.next);
            // Dar margen a fuentes que entregan cada dos turnos. Si se
            // retrasan un poco, aún pueden sustituir la imagen anterior.
            self.repeat = now + repeat_delay(period);
            // PipeWire describe el daño, no el contenido. Exigir tres cambios
            // en el mismo sitio con dos intervalos de parpadeo parecidos.
            let interval = self
                .image
                .filter(|_| caret.is_some() && caret == self.caret)
                .map(|last| captured.saturating_duration_since(last))
                .filter(|dt| {
                    (Duration::from_millis(250)..=Duration::from_millis(900)).contains(dt)
                });
            let blinking = interval
                .zip(self.interval)
                .is_some_and(|(a, b)| a.abs_diff(b) <= Duration::from_millis(80));
            self.image = Some(captured);
            self.caret = caret;
            self.interval = interval;
            if !blinking {
                self.until = Some(captured + Duration::from_secs(1));
            }
        } else {
            // Ni aplazar una captura nueva ni renovar el plazo al repetir.
            self.repeat = advance(self.repeat);
        }
    }
}

/// Ejecutar en un hilo de captura propio. El callback normal de PipeWire
/// nunca espera al transporte. Se descarta antes de crear referencias de vídeo.
pub fn capture(
    fd: OwnedFd,
    node: u32,
    source: Source,
    out: Sender<Encoded>,
    encoding: Encoding,
) -> Result<()> {
    ensure!(
        source.x as usize + WIDTH <= source.width as usize
            && source.y as usize + HEIGHT <= source.height as usize,
        "DP-3 queda fuera de la imagen del portal"
    );
    run(Remote::Portal(fd), node, source, out, encoding, None)
}

/// El dueño de la salida mantiene vivo el objeto de KWin durante la captura.
pub fn capture_virtual(
    node: u32,
    output: &str,
    width: u32,
    height: u32,
    out: Sender<Encoded>,
    encoding: Encoding,
    surface: Option<Surface>,
) -> Result<()> {
    ensure!(node != 0 && !output.is_empty(), "nodo virtual inválido");
    ensure!(
        protocol::valid_size(width, height),
        "tamaño virtual inválido"
    );
    ensure!(
        surface.is_none() || encoding.video.fps == 60,
        "el móvil exige 60 fps"
    );
    let source = Source {
        width,
        height,
        x: 0,
        y: 0,
    };
    let mut gpu = None;
    let direct = if crate::gpu::prefers_nvidia() {
        gpu = Import::open()
            .inspect_err(|e| eprintln!("Sin importación NVIDIA: {e:#}"))
            .ok();
        gpu.is_some().then_some(Memory::Nvidia)
    } else {
        Some(Memory::Vaapi)
    };
    let modes = [direct, Some(Memory::Linear)];
    for mode in modes.into_iter().flatten() {
        let result = run(
            Remote::KWin(output, mode, gpu.take()),
            node,
            source,
            out.clone(),
            encoding.clone(),
            surface.clone(),
        );
        match result {
            Err(e) if e.is::<linear::Unavailable>() && !out.is_closed() => {
                eprintln!("Se descarta {mode:?}: {e:#}")
            }
            result => return result,
        }
    }
    run(
        Remote::KWin(output, Memory::Shared, None),
        node,
        source,
        out,
        encoding,
        surface,
    )
}

#[derive(Debug, Clone, Copy)]
enum Memory {
    Nvidia,
    Vaapi,
    Linear,
    Shared,
}

enum Remote<'a> {
    Portal(OwnedFd),
    KWin(&'a str, Memory, Option<Import>),
}

fn kwin_serial(props: &spa::utils::dict::DictRef, expected: &str) -> Option<u64> {
    if props.get("node.name")? != "kwin_wayland"
        || props.get("media.class")? != "Stream/Output/Video"
        || props.get("media.name")? != expected
    {
        return None;
    }
    props.get("object.serial")?.parse().ok().filter(|&s| s > 0)
}

fn run(
    remote: Remote<'_>,
    node: u32,
    source: Source,
    out: Sender<Encoded>,
    encoding: Encoding,
    surface: Option<Surface>,
) -> Result<()> {
    ensure!(node != u32::MAX, "falta nodo de captura");
    let video = encoding.video;
    pw::init();
    let main = pw::main_loop::MainLoopBox::new(None)?;
    // Mantener el mismo hilo propietario también entre callbacks, mientras
    // el codificador lee la copia pendiente. Se destruye el listener al salir.
    struct Owner<'a>(&'a pw::loop_::Loop);
    impl Drop for Owner<'_> {
        fn drop(&mut self) {
            // SAFETY: se empareja con la única entrada, incluso ante error.
            unsafe { self.0.leave() }
        }
    }
    // SAFETY: el bucle se acaba de crear en este hilo y no se comparte.
    unsafe { main.loop_().enter() }
    let _owner = Owner(main.loop_());
    let context = pw::context::ContextBox::new(main.loop_(), None)?;
    let vaapi = matches!(remote, Remote::KWin(_, Memory::Vaapi, _));
    let (core, output, offer_dma, import) = match remote {
        Remote::Portal(fd) => (context.connect_fd(fd, None)?, None, false, None),
        Remote::KWin(name, mode, import) => (
            context.connect(None)?,
            Some(name),
            !matches!(mode, Memory::Shared),
            import,
        ),
    };
    let modifiers: Vec<_> = import.iter().flat_map(Import::modifiers).collect();
    let virtual_output = output.is_some();
    let can_rotate = surface.is_some();
    let error = Rc::new(RefCell::new(None));
    let iterate = |wait: Duration| -> Result<()> {
        // SAFETY: Owner mantiene enter hasta destruir todos los listeners.
        let n = unsafe {
            main.loop_().iterate_unguarded(pw::loop_::Timeout::Finite(
                wait.max(Duration::from_millis(1)),
            ))
        };
        ensure!(
            n >= 0
                || std::io::Error::from_raw_os_error(-n).kind() == std::io::ErrorKind::Interrupted,
            "falló el bucle PipeWire: {n}"
        );
        if let Some(e) = error.take() {
            return Err(e);
        }
        Ok(())
    };
    // KWin sigue produciendo a 60 Hz aunque el visor pida 30.
    let source_fps = video.fps.max(60);
    let rate = format!("1/{source_fps}");
    let mut properties = pw::properties::properties! {
        "media.type"=>"Video", "media.category"=>"Capture", "media.role"=>"Screen",
        "node.rate"=>rate.as_str(), "node.latency"=>rate.as_str()
    };
    // Los ID se reciclan. Resolver solo el concedido y fijar su número de
    // serie antes de crear el stream, incluso si aún no se ha enlazado.
    let registry;
    let _watch;
    let _core_listener;
    if let Some(output) = output {
        registry = core.get_registry()?;
        let global = Rc::new(Cell::new(None));
        let found = global.clone();
        let removed = error.clone();
        _watch = registry
            .add_listener_local()
            .global(move |global| {
                if global.id == node && global.type_ == pw::types::ObjectType::Node {
                    found.set(Some(global.to_owned()));
                }
            })
            .global_remove(move |id| {
                if id == node {
                    removed.replace(Some(anyhow::anyhow!("KWin retiró el nodo {id}")));
                }
            })
            .register();
        let pending = Rc::new(Cell::new(None));
        let done = pending.clone();
        let failed = error.clone();
        _core_listener = core
            .add_listener_local()
            .done(move |id, ack| {
                if id == pw::core::PW_ID_CORE && done.get() == Some(ack) {
                    done.set(None);
                }
            })
            .error(move |_, _, _, message| {
                failed.replace(Some(anyhow::anyhow!("PipeWire: {message}")));
            })
            .register();
        let start = Instant::now();
        let sync = || -> Result<bool> {
            pending.set(Some(core.sync(0)?));
            while pending.get().is_some() {
                if out.is_closed() {
                    return Ok(false);
                }
                ensure!(
                    start.elapsed() < Duration::from_secs(2),
                    "PipeWire no respondió"
                );
                iterate(Duration::from_millis(20))?;
            }
            Ok(true)
        };
        if !sync()? {
            return Ok(());
        }
        // media.name está en NodeInfo, no en las propiedades del registro.
        let source_node: pw::node::Node =
            registry.bind(&global.take().context("falta el nodo virtual de KWin")?)?;
        let serial = Rc::new(Cell::new(None));
        let found = serial.clone();
        let expected = format!("kwin-screencast-{output}");
        let _info = source_node
            .add_listener_local()
            .info(move |info| {
                if let Some(props) = info.props() {
                    found.set(kwin_serial(props, &expected));
                }
            })
            .register();
        if !sync()? {
            return Ok(());
        }
        let target = serial
            .get()
            .context("el nodo no es la salida solicitada de KWin")?;
        properties.insert("target.object", target.to_string());
        properties.insert("node.dont-fallback", "true");
        properties.insert("node.dont-move", "true");
    }
    let stream = StreamBox::new(&core, "Vano", properties)?;
    let encoder = Rc::new(RefCell::new(None::<Encoder>));
    let setup = encoder.clone();
    let rate = Rc::new(Cell::new(video.fps));
    let frequency = rate.clone();
    let staged = encoder.clone();
    let failure = error.clone();
    let state = error.clone();
    let formats = error.clone();
    let active = Rc::new(Cell::new((source, None::<u64>)));
    let layout = active.clone();
    let transport = active.clone();
    let pixels = active.clone();
    let mut streaming = false;
    let paused = Rc::new(Cell::new(None));
    let since = paused.clone();
    let mut configured = false;
    let caret = Rc::new(Cell::new(None));
    let staged_caret = caret.clone();
    let _listener = stream
        .add_local_listener::<()>()
        .state_changed(move |_, _, _, new| {
            if matches!(new, StreamState::Streaming) {
                streaming = true;
                since.set(None);
            } else if streaming && matches!(new, StreamState::Paused) {
                since.set(Some(Instant::now()));
            }
            if matches!(new, StreamState::Error(_) | StreamState::Unconnected)
                || (!virtual_output && streaming && matches!(new, StreamState::Paused))
            {
                let error = anyhow::anyhow!("captura interrumpida: {new:?}");
                state.replace(Some(
                    if (transport.get().1.is_some() || (offer_dma && !streaming))
                        && matches!(new, StreamState::Error(_))
                    {
                        error.context(linear::Unavailable)
                    } else {
                        error
                    },
                ));
            }
        })
        .param_changed(move |stream, _, id, pod| {
            if id != ParamType::Format.as_raw() {
                return;
            }
            let Some(pod) = pod else {
                if configured && !virtual_output {
                    formats.replace(Some(anyhow::anyhow!("PipeWire retiró el formato")));
                }
                return;
            };
            configured = true;
            let (fps, actual, modifier) = match negotiated(pod, source, video.fps, virtual_output) {
                Ok(rate) => rate,
                Err(e) => {
                    formats.replace(Some(e));
                    return;
                }
            };
            if !can_rotate && actual != source {
                formats.replace(Some(anyhow::anyhow!("PipeWire giró una salida fija")));
                return;
            }
            if modifier.is_none() && layout.get().1.is_some() {
                // El parámetro Buffers del flujo anterior exige DMA. Volver
                // a negociar en un flujo nuevo sin esa restricción.
                formats.replace(Some(
                    anyhow::anyhow!("KWin retiró DMA").context(linear::Unavailable),
                ));
                return;
            }
            if modifier.is_some() && !offer_dma {
                formats.replace(Some(anyhow::anyhow!("DMA inesperado")));
                return;
            }
            if virtual_output && let Err(e) = linear::request(stream, modifier.is_some()) {
                if modifier.is_some() {
                    formats.replace(Some(e.context(linear::Unavailable)));
                    return;
                }
                eprintln!("Sin metadatos de daño: {e:#}");
            }
            if layout.replace((actual, modifier)).0 != actual {
                setup.borrow_mut().take();
            }
            if setup.borrow().is_none() {
                frequency.set(fps);
                let video = protocol::Video { fps, ..video };
                let result = if virtual_output {
                    Encoder::with_size(video, actual.width, actual.height)
                } else {
                    Encoder::new(video)
                };
                match result {
                    Ok(enc) => *setup.borrow_mut() = Some(enc),
                    Err(e) => {
                        formats.replace(Some(e));
                    }
                }
            } else if frequency.get() != fps {
                formats.replace(Some(anyhow::anyhow!("PipeWire cambió la frecuencia")));
            }
        })
        .process(move |stream, _| {
            let Some(mut buf) = stream.dequeue_buffer() else {
                return;
            };
            if failure.borrow().is_some() {
                return;
            }
            let (actual, modifier) = pixels.get();
            // Dos capturas acumuladas pueden incluir texto además del cursor.
            staged_caret.set(if staged.borrow().as_ref().is_some_and(Encoder::pending) {
                None
            } else {
                Caret::from_damage(buf.find_meta(), actual)
            });
            let planes = buf.datas_mut();
            if modifier.is_some() && planes.len() != 1 {
                failure.replace(Some(
                    anyhow::anyhow!("DMA no es de un plano").context(linear::Unavailable),
                ));
                return;
            }
            let Some(data) = planes.first_mut() else {
                return;
            };
            if let Some(enc) = staged.borrow_mut().as_mut()
                && let Err(e) = plane(enc, data, actual, modifier, import.as_ref(), vaapi)
            {
                failure.replace(Some(e));
            }
        })
        .register()?;
    // KWin anuncia frecuencia variable. Ofrecer también tasas fijas
    // y el perfil de 60 si el productor no acepta el máximo del visor.
    let mut formats = Vec::new();
    for limit in [120, 60] {
        if limit > u32::from(source_fps) {
            continue;
        }
        for fps in [0, limit] {
            for layout in [VideoFormat::BGRx, VideoFormat::BGRA] {
                for size in
                    [source, source.swapped()]
                        .into_iter()
                        .take(if can_rotate { 2 } else { 1 })
                {
                    if offer_dma {
                        for &modifier in modifiers.iter().chain([0].iter()) {
                            formats.push(format(layout, fps, limit, size, Some(modifier))?);
                        }
                    }
                    formats.push(format(layout, fps, limit, size, None)?);
                }
            }
        }
    }
    let mut params = formats
        .iter()
        .map(|f| Pod::from_bytes(f).context("formato de vídeo"))
        .collect::<Result<Vec<_>>>()?;
    stream.connect(
        Direction::Input,
        (!virtual_output).then_some(node),
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::DONT_RECONNECT,
        &mut params,
    )?;
    let opened = Instant::now();
    let mut mismatch = None;
    let mut cadence = Cadence::new(opened);
    let mut pacing = Pacing::default();
    let mut last_surface = None;
    let key = KeyInFlight::default();
    while !out.is_closed() {
        let now = Instant::now();
        let mut wait = Duration::from_millis(20);
        let current = surface.as_ref().map(|rx| *rx.borrow());
        let expected = current.is_none_or(|(id, w)| id == 0 || w == active.get().0.width);
        let requested = current.map(|(id, _)| id);
        if cadence.until.is_some()
            && requested != Some(0)
            && paused
                .get()
                .is_some_and(|start| start.elapsed() > Duration::from_secs(4))
        {
            anyhow::bail!("PipeWire dejó de emitir");
        }
        if expected && (requested == Some(0) || last_surface.is_none() || last_surface == requested)
        {
            mismatch = None;
        } else {
            ensure!(
                mismatch.get_or_insert(now).elapsed() < Duration::from_secs(4),
                "PipeWire no confirmó el giro"
            );
        }
        let current = requested;
        let refresh = current != last_surface && cadence.until.is_some();
        if expected
            && current != Some(0)
            && let Some(enc) = encoder.borrow_mut().as_mut()
            && enc.has_image()
            && let Some(next) =
                if refresh || encoding.refresh.load(std::sync::atomic::Ordering::Relaxed) {
                    Some(now)
                } else {
                    let input = encoding.input.as_ref().and_then(|rx| *rx.borrow());
                    cadence.deadline(enc.pending(), now, input)
                }
        {
            if now < next {
                wait = wait.min(next - now)
            } else if key.busy() {
                wait = Duration::from_millis(2);
            } else if let Ok(slot) = out.try_reserve() {
                let captured = enc.pending_since();
                encoding.apply(enc);
                let repair = encoding
                    .refresh
                    .swap(false, std::sync::atomic::Ordering::Relaxed);
                let mut frame = enc.submit_for(current, refresh || repair)?;
                if encoding.hold_key {
                    key.hold(&mut frame);
                }
                ensure!(
                    !repair || frame.key,
                    "el codificador no produjo la referencia pedida"
                );
                last_surface = current;
                // En WAN el teléfono también espacia los envíos si el enlace
                // no alcanza para el mínimo de calidad. La fuente sigue a 60 Hz.
                let fps = if surface.is_some() && encoding.target.is_none() {
                    rate.get()
                } else {
                    pacing.available(now, rate.get(), &mut cadence)
                };
                let period = Duration::from_nanos(1_000_000_000 / u64::from(fps));
                let damage = if refresh { None } else { caret.take() };
                cadence.sent(now, period, captured.map(|_| (frame.captured, damage)));
                if refresh {
                    cadence.renew_surface(captured);
                }
                slot.send(frame);
                // PipeWire puede despertar antes si ya hay otra captura.
                wait = wait.min(cadence.repeat.saturating_duration_since(Instant::now()));
            } else {
                pacing.full.get_or_insert(now);
                wait = Duration::from_millis(2)
            }
        }
        ensure!(
            cadence.until.is_some() || opened.elapsed() < Duration::from_secs(10),
            "PipeWire no entregó imágenes"
        );
        iterate(wait)?;
    }
    Ok(())
}

#[test]
#[ignore = "requiere codificador de vídeo por hardware"]
fn two_slow_keys_leave_the_latest_capture_for_the_next_delta() -> Result<()> {
    let mut encoder = Encoder::with_size(protocol::Video::default(), 1280, 720)?;
    let mut pixels = vec![0; 1280 * 720 * 4];
    let key = KeyInFlight::default();
    encoder.stage(Some((&pixels, 1280 * 4)))?;
    for _ in 0..2 {
        let mut frame = encoder.submit_for(None, true)?;
        key.hold(&mut frame);
        // La captura continúa durante 25 periodos de unos 17 ms,
        // pero no puede codificar la primera P y dejarla caducar.
        for tick in 1..=25 {
            std::thread::sleep(Duration::from_millis(17));
            pixels[0] = tick;
            encoder.stage(Some((&pixels, 1280 * 4)))?;
            assert!(key.busy());
        }
        assert!(frame.captured.elapsed() > Duration::from_millis(400));
        drop(frame);
        assert!(!key.busy());
    }
    let latest = encoder.pending_since().unwrap();
    let delta = encoder.submit_for(None, false)?;
    assert!(!delta.key);
    assert_eq!(delta.captured, latest);
    assert_eq!(delta.copies, 25);
    Ok(())
}

#[test]
fn solo_una_barra_valida_puede_ser_cursor() {
    use spa::{buffer::meta::MetaVideoDamage, sys};
    let region = |x, y, width, height| sys::spa_meta_region {
        region: sys::spa_region {
            position: sys::spa_point { x, y },
            size: Rectangle { width, height },
        },
    };
    let parse = |regions: &mut [sys::spa_meta_region]| {
        let raw = sys::spa_meta {
            type_: sys::SPA_META_VideoDamage,
            size: size_of_val(regions) as u32,
            data: regions.as_mut_ptr().cast(),
        };
        // SAFETY: MetaVideoDamage es transparente sobre spa_meta. La cabecera
        // y el arreglo de regiones viven durante toda la consulta.
        let meta = unsafe { &*std::ptr::from_ref(&raw).cast::<MetaVideoDamage>() };
        Caret::from_damage(Some(meta), Source::MONITOR)
    };
    let bar = region(380, 150, 3, 24);
    let stop = region(0, 0, 0, 0);
    let line = region(0, 0, 320, 48);
    assert_eq!(
        parse(&mut [bar, stop, line]),
        Some(Caret {
            x: 380,
            y: 150,
            width: 3,
            height: 24
        })
    );
    assert_eq!(parse(&mut [bar, line]), None);
    assert_eq!(Caret::from_damage(None, Source::MONITOR), None);
    for other in [
        stop,
        line,
        region(0, 0, 320, 160),
        region(0, 0, 8, 8),
        region(-1, 0, 2, 24),
        region(2559, 1400, 3, 24),
        region(20, 1430, 2, 24),
    ] {
        assert_eq!(parse(&mut [other]), None);
    }
}

#[test]
fn solo_el_parpadeo_recurrente_deja_de_prolongar_el_refinamiento() {
    let start = Instant::now();
    let period = Duration::from_millis(16);
    let bar = Caret {
        x: 380,
        y: 150,
        width: 3,
        height: 24,
    };
    let mut clock = Cadence::new(start);
    for (ms, damage, end) in [
        (0, Some(bar), 1000),
        (500, Some(bar), 1500),
        (1010, Some(bar), 1500),
        (1500, Some(bar), 1500),
        (2000, Some(Caret { x: 381, ..bar }), 3000),
        (2500, Some(bar), 3500),
        (3000, Some(Caret { height: 20, ..bar }), 4000),
        (3500, Some(bar), 4500),
        (4000, Some(bar), 5000),
        (4300, Some(bar), 5300),
        (4400, Some(bar), 5400),
        (5400, Some(bar), 6400),
        (5900, Some(bar), 6900),
        (6400, None, 7400),
        (6900, Some(bar), 7900),
    ] {
        let now = start + Duration::from_millis(ms);
        assert!(clock.deadline(true, now, None).unwrap() <= now);
        clock.sent(now, period, Some((now, damage)));
        assert_eq!(clock.until, Some(start + Duration::from_millis(end)));
        assert_eq!(clock.deadline(false, now, None).is_some(), end > ms);
        if let Some(at) = clock.deadline(false, now, None) {
            clock.sent(at, period, None);
        }
    }
}

#[test]
fn la_entrada_solo_pospone_repeticiones_hasta_la_captura_o_el_limite() {
    let start = Instant::now();
    let period = Duration::from_millis(16);
    let mut clock = Cadence::new(start);
    clock.sent(start, period, Some((start, None)));
    let click = start + period;
    let limit = click + Duration::from_millis(250);
    assert_eq!(clock.deadline(false, click, Some(click)), Some(limit));
    assert_eq!(clock.deadline(false, limit, Some(click)), Some(limit));
    assert_eq!(clock.deadline(true, click, Some(click)), Some(click));
    // Una renovación sin captura tampoco responde a la pulsación.
    clock.sent(click, period, None);
    clock.renew_surface(None);
    assert_eq!(clock.until, Some(start + Duration::from_secs(1)));
    assert_eq!(clock.deadline(false, click, Some(click)), Some(limit));
    // Al renovar con una captura en cola, la subida es posterior al clic.
    let upload = click + Duration::from_millis(1);
    clock.sent(upload, period, Some((upload, None)));
    clock.renew_surface(Some(start));
    assert_eq!(clock.until, Some(upload + Duration::from_secs(1)));
    assert_eq!(clock.deadline(false, click, Some(click)), Some(limit));
    let response = click + period;
    clock.sent(response, period, Some((response, None)));
    assert_eq!(
        clock.deadline(false, response, Some(click)),
        Some(response + repeat_delay(period))
    );
    let late = start + Duration::from_millis(900);
    assert_eq!(clock.deadline(false, late, Some(late)), None);
    assert!(clock.deadline(true, late, Some(late)).is_some());
}

#[test]
fn refinamiento_acotado_con_prioridad_para_capturas() {
    let start = Instant::now();
    let second = Duration::from_secs(1);
    for fps in [60, 120] {
        let period = second / fps;
        let mut clock = Cadence::new(start);
        assert_eq!(clock.deadline(false, start, None), None);
        assert_eq!(clock.deadline(true, start, None), Some(start));
        clock.sent(start, period, Some((start, None)));
        let first = start + 2 * period + period / 4;
        let late = start + 2 * period + period / 8;
        assert!(clock.deadline(true, late, None).unwrap() <= late);
        assert!(clock.deadline(false, late, None).unwrap() > late);
        assert_eq!(clock.deadline(false, start, None), Some(first));
        clock.sent(first, period, None);
        assert_eq!(clock.deadline(false, first, None), Some(first + period));

        // Llega una captura entre dos repeticiones. Puede salir ahora.
        let change = first + period / 2;
        assert!(clock.deadline(true, change, None).unwrap() <= change);
        clock.sent(change, period, Some((change, None)));
        assert_eq!(
            clock.deadline(false, change, None),
            Some(change + repeat_delay(period))
        );
        // Si el canal siguió lleno, no recuperar atrasos pasado el plazo.
        assert_eq!(clock.deadline(false, change + second, None), None);
        let mut now = change;
        for tick in 2..fps {
            let due = change + period * tick + period / 4;
            assert_eq!(clock.deadline(false, now, None), Some(due));
            clock.sent(due, period, None);
            now = due;
        }
        assert_eq!(clock.deadline(false, now, None), None);
        assert!(clock.deadline(true, change + second, None).is_some());
    }
}

#[test]
fn captura_solo_la_salida_concedida() {
    let name = "kwin-screencast-Virtual-Vano";
    let mut props = pw::properties::properties! {
        "node.name"=>"kwin_wayland", "media.class"=>"Stream/Output/Video",
        "media.name"=>name, "object.serial"=>"37"
    };
    assert_eq!(kwin_serial(props.as_ref(), name), Some(37));
    assert_eq!(kwin_serial(props.as_ref(), "kwin-screencast-DP-3"), None);
    props.insert("object.serial", "-1");
    assert_eq!(kwin_serial(props.as_ref(), name), None);
    props.insert("object.serial", "37");
    props.insert("node.name", "otra-fuente");
    assert_eq!(kwin_serial(props.as_ref(), name), None);
}

#[test]
fn formato_virtual_exacto() -> Result<()> {
    for (width, height) in [(1440, 3120), (3120, 1440)] {
        let source = Source {
            width,
            height,
            x: 0,
            y: 0,
        };
        for (fps, max) in [(0, 60), (60, 60), (0, 120), (30, 60)] {
            let bytes = format(VideoFormat::BGRx, fps, max, source, None)?;
            let pod = Pod::from_bytes(&bytes).context("SPA")?;
            let rate = negotiated(pod, source, 60, true);
            if max == 60 && fps != 30 {
                assert_eq!(rate?, (60, source, None));
                assert_eq!(negotiated(pod, source.swapped(), 60, true)?.1, source);
            } else {
                assert!(rate.is_err());
            }
            assert!(negotiated(pod, Source::MONITOR, 60, true).is_err());
        }
    }
    Ok(())
}

#[test]
fn frecuencia_del_portatil_respeta_el_panel_y_la_salida_virtual() -> Result<()> {
    for (width, height) in [(2880, 1800), (1920, 1080)] {
        let source = Source {
            width,
            height,
            x: 0,
            y: 0,
        };
        for (limit, requested, expected) in [(60, 30, 30), (60, 120, 60), (120, 120, 120)] {
            let bytes = format(VideoFormat::BGRx, 0, limit, source, Some(0))?;
            let pod = Pod::from_bytes(&bytes).context("SPA")?;
            assert_eq!(
                negotiated(pod, source, requested, true)?,
                (expected, source, Some(0))
            );
        }
    }
    Ok(())
}

#[test]
fn formatos_de_monitor() -> Result<()> {
    let workspace = Source {
        width: 5120,
        height: 1441,
        x: 2560,
        y: 0,
    };
    assert_eq!(workspace.crop(5120 * 4), 2560 * 4);
    for fmt in [VideoFormat::BGRx, VideoFormat::BGRA] {
        for (fps, limit) in [(0, 120), (120, 120), (0, 60), (60, 60)] {
            let bytes = format(fmt, fps, limit, Source::MONITOR, None)?;
            let pod = Pod::from_bytes(&bytes).context("SPA")?;
            assert_eq!(negotiated(pod, Source::MONITOR, 120, false)?.0, limit as u8);
            assert_eq!(negotiated(pod, Source::MONITOR, 30, false)?.0, 30);
            let mut info = spa::param::video::VideoInfoRaw::new();
            info.parse(pod)?;
            assert_eq!(info.format(), fmt);
            assert_eq!(info.framerate().num, fps);
            assert_eq!(info.max_framerate().num, limit);
            assert_eq!((info.size().width, info.size().height), (2560, 1440));
        }
    }
    Ok(())
}

#[test]
fn drm_modifiers_are_reserved_for_the_virtual_output() -> Result<()> {
    let source = Source {
        width: 1440,
        height: 3120,
        x: 0,
        y: 0,
    };
    for modifier in [0, 0x0300_0000_00e0_8014] {
        let bytes = format(VideoFormat::BGRA, 0, 60, source, Some(modifier))?;
        let pod = Pod::from_bytes(&bytes).context("SPA")?;
        assert_eq!(
            negotiated(pod, source.swapped(), 60, true)?,
            (60, source, Some(modifier))
        );
        assert!(negotiated(pod, source, 60, false).is_err());
    }
    let bytes = format(VideoFormat::BGRx, 0, 60, source, Some(1))?;
    assert!(negotiated(Pod::from_bytes(&bytes).unwrap(), source, 60, true).is_err());
    Ok(())
}

#[test]
fn presentation_at_49_ms_settles_at_twenty_fps() {
    let mut pacing = Pacing::default();
    let mut now = Instant::now();
    let mut clock = Cadence::new(now);
    for _ in 0..60 {
        let ready = now + Duration::from_millis(49);
        if clock.next < ready {
            pacing.full = Some(clock.next);
        }
        now = ready.max(clock.next);
        let fps = pacing.available(now, 60, &mut clock);
        clock.sent(
            now,
            Duration::from_secs(1) / u32::from(fps),
            Some((now, None)),
        );
    }
    assert_eq!(pacing.limit, Some(20));
}

#[test]
fn slow_desktop_skips_before_encoding_then_recovers() {
    let mut pacing = Pacing::default();
    let now = Instant::now();
    let mut clock = Cadence::new(now);
    for expected in [60, 60, 30, 30, 30, 20, 20, 20, 15] {
        pacing.full = Some(now - Duration::from_millis(45));
        assert_eq!(pacing.available(now, 60, &mut clock), expected);
    }
    for expected in [20, 30, 60, 60] {
        for _ in 0..89 {
            pacing.available(now, 60, &mut clock);
        }
        assert_eq!(pacing.available(now, 60, &mut clock), expected);
    }
}
