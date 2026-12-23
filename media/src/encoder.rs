//! NVENC y VA-API de baja latencia. El productor puede devolver el búfer
//! a PipeWire al salir de stage, antes del envío al codificador.
use anyhow::{Context, Result, ensure};
use ffmpeg_sys_next as av;
use protocol::{Codec, Video};
use std::{
    ffi::{CStr, CString},
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

pub const WIDTH: usize = 2560;
pub const HEIGHT: usize = 1440;
pub const ROW: usize = WIDTH * 4;

unsafe extern "C" {
    fn vano_va_source(
        graph: *mut av::AVFilterGraph,
        src: *mut *mut av::AVFilterContext,
        frames: *mut *mut av::AVBufferRef,
        node: *const std::ffi::c_char,
        width: i32,
        height: i32,
        fps: i32,
    ) -> i32;
    fn vano_va_convert(
        frames: *mut av::AVBufferRef,
        src: *mut av::AVFilterContext,
        sink: *mut av::AVFilterContext,
        dst: *mut av::AVFrame,
        pixels: *const av::AVFrame,
        fd: i32,
        pitch: i32,
    ) -> i32;
}

pub struct Encoded {
    pub data: Vec<u8>,
    pub key: bool,
    // El cuadro conserva esta referencia hasta que termina el envío.
    pub(crate) in_flight: Option<Arc<()>>,
    pub surface: Option<u16>,
    pub copy: Duration,
    pub copies: u32,
    pub upload: Duration,
    pub encode: Duration,
    pub captured: Instant,
}

impl Encoded {
    pub fn release_capture(&mut self) {
        self.in_flight = None;
    }
}

pub(crate) fn check(code: i32) -> Result<()> {
    if code < 0 {
        let mut buf = [0; 128];
        // SAFETY: salida limitada y terminada en NUL por av_strerror.
        unsafe {
            av::av_strerror(code, buf.as_mut_ptr(), buf.len());
            anyhow::bail!(
                "FFmpeg {code}: {}",
                CStr::from_ptr(buf.as_ptr()).to_string_lossy()
            );
        }
    }
    Ok(())
}

// FFmpeg reconfigura NVENC al enviar el próximo cuadro, en el mismo
// contexto. La geometría y el códec no cambian.
fn bitrate(ctx: &mut av::AVCodecContext, mbps: u8) {
    ctx.bit_rate = i64::from(mbps) * 1_000_000;
    ctx.rc_max_rate = ctx.bit_rate;
    // 160 ms de VBV para conservar el detalle del primer cuadro.
    ctx.rc_buffer_size = (ctx.bit_rate * 16 / 100) as i32;
}

/// El perfil negociado permanece fijo. Solo la tasa de Internet puede
/// cambiar entre cuadros, sin bloquear la captura ni acumular órdenes.
#[derive(Clone)]
pub struct Encoding {
    pub video: Video,
    pub target: Option<Arc<AtomicU8>>,
    pub refresh: Arc<AtomicBool>,
    pub hold_key: bool,
    /// Instante de la última pulsación aceptada, solo con prioridad de entrada.
    pub input: Option<tokio::sync::watch::Receiver<Option<Instant>>>,
}

impl Encoding {
    pub fn apply(&self, encoder: &mut Encoder) {
        if let Some(target) = &self.target {
            encoder.set_mbps(target.load(Ordering::Relaxed));
        }
    }
}

pub struct Encoder {
    graph: *mut av::AVFilterGraph,
    va_frames: *mut av::AVBufferRef,
    source: *mut av::AVFilterContext,
    sink: *mut av::AVFilterContext,
    codec: *mut av::AVCodecContext,
    frame: *mut av::AVFrame,
    uploaded: *mut av::AVFrame,
    direct: bool,
    packet: *mut av::AVPacket,
    pending: Option<(Instant, Duration)>,
    copies: u32,
    index: i64,
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: cada recurso tiene un único dueño. Los filtros pertenecen
        // al grafo. Las funciones de liberación aceptan valores nulos.
        unsafe {
            av::av_packet_free(&mut self.packet);
            av::avcodec_free_context(&mut self.codec);
            av::av_frame_free(&mut self.uploaded);
            av::av_frame_free(&mut self.frame);
            av::avfilter_graph_free(&mut self.graph);
            av::av_buffer_unref(&mut self.va_frames);
        }
    }
}

impl Encoder {
    fn filter(&self, name: &CStr, args: &str) -> Result<*mut av::AVFilterContext> {
        let options = CString::new(args)?;
        let mut context = null_mut();
        // SAFETY: FFmpeg copia argumentos. El filtro vive tanto como self.graph.
        unsafe {
            let filter = av::avfilter_get_by_name(name.as_ptr());
            ensure!(!filter.is_null(), "falta filtro {name:?}");
            check(av::avfilter_graph_create_filter(
                &mut context,
                filter,
                name.as_ptr(),
                options.as_ptr(),
                null_mut(),
                self.graph,
            ))?;
        }
        Ok(context)
    }

    pub fn new(video: Video) -> Result<Self> {
        Self::with_size(video, WIDTH as u32, HEIGHT as u32)
    }

    pub(crate) fn with_size(video: Video, width: u32, height: u32) -> Result<Self> {
        Self::open(video, width, height, crate::gpu::prefers_nvidia())
    }

    /// Comprobar el perfil real con un cuadro sintético, sin abrir captura.
    pub fn probe_vaapi(codec: Codec) -> Result<()> {
        let video = Video {
            codec,
            fps: 60,
            mbps: 45,
        };
        let mut enc = Self::open(video, 1280, 720, false)?;
        enc.stage(None)?;
        let packet = enc.submit()?;
        crate::decoder::Decoder::with_size(false, codec, 1280, 720)?.decode(&packet.data)?;
        Ok(())
    }

    fn open(video: Video, width: u32, height: u32, nvidia: bool) -> Result<Self> {
        ensure!(
            protocol::valid_size(width, height),
            "tamaño de vídeo inválido"
        );
        Video::decode(video.encode())?;
        let fps = i32::from(video.fps);
        // SAFETY: inicialización secuencial bajo el Drop de Encoder. No se
        // desreferencia una asignación hasta validar su resultado.
        unsafe {
            let mut enc = Self {
                graph: av::avfilter_graph_alloc(),
                va_frames: null_mut(),
                source: null_mut(),
                sink: null_mut(),
                codec: null_mut(),
                frame: av::av_frame_alloc(),
                uploaded: av::av_frame_alloc(),
                direct: false,
                packet: av::av_packet_alloc(),
                index: 0,
                pending: None,
                copies: 0,
            };
            ensure!(
                !enc.graph.is_null()
                    && !enc.frame.is_null()
                    && !enc.uploaded.is_null()
                    && !enc.packet.is_null(),
                "memoria insuficiente"
            );
            let upload = if nvidia {
                let gpu = crate::gpu::cuda_device()?;
                enc.source = enc.filter(
                    c"buffer",
                    &format!("video_size={width}x{height}:pix_fmt=bgr0:time_base=1/{fps}:pixel_aspect=1/1"),
                )?;
                enc.filter(c"hwupload_cuda", &format!("device={gpu}"))?
            } else {
                let node = crate::gpu::render_node("0x8086")?;
                let path = CString::new(node.as_os_str().as_encoded_bytes())?;
                check(vano_va_source(
                    enc.graph,
                    &mut enc.source,
                    &mut enc.va_frames,
                    path.as_ptr(),
                    width as i32,
                    height as i32,
                    fps,
                ))
                .context("entrada VA-API")?;
                let format = if video.codec == Codec::Hevc444 {
                    "vuyx"
                } else {
                    "nv12"
                };
                eprintln!("VA-API Intel {} {format} {width}×{height}", node.display());
                enc.filter(
                    c"scale_vaapi",
                    &format!("format={format}:out_color_matrix=bt709:out_range=tv"),
                )?
            };
            enc.sink = enc.filter(c"buffersink", "")?;
            for (a, b) in [(enc.source, upload), (upload, enc.sink)] {
                check(av::avfilter_link(a, 0, b, 0))?;
            }
            check(av::avfilter_graph_config(enc.graph, null_mut()))?;
            let name = match (nvidia, video.codec) {
                (true, Codec::H264) => c"h264_nvenc",
                (true, _) => c"hevc_nvenc",
                (false, Codec::H264) => c"h264_vaapi",
                (false, _) => c"hevc_vaapi",
            };
            let codec = av::avcodec_find_encoder_by_name(name.as_ptr());
            ensure!(!codec.is_null(), "falta {name:?}");
            enc.codec = av::avcodec_alloc_context3(codec);
            ensure!(!enc.codec.is_null(), "sin contexto de codificación");
            let ctx = &mut *enc.codec;
            ctx.width = width as i32;
            ctx.height = height as i32;
            ctx.time_base = av::AVRational { num: 1, den: fps };
            ctx.framerate = av::AVRational { num: fps, den: 1 };
            ctx.pix_fmt = if nvidia {
                av::AVPixelFormat::AV_PIX_FMT_CUDA
            } else {
                av::AVPixelFormat::AV_PIX_FMT_VAAPI
            };
            // Cada sesión empieza con una clave y la recuperación fuerza otra.
            // Espaciar las demás al máximo evita pausas periódicas
            // y la pérdida de detalle que causan al renovar texto denso.
            ctx.gop_size = i32::MAX;
            ctx.max_b_frames = 0;
            bitrate(ctx, video.mbps);
            // NVENC decide la matriz al convertir BGR0. Conservar el VUI que emite.
            let frames = av::av_buffersink_get_hw_frames_ctx(enc.sink);
            ensure!(
                !frames.is_null(),
                "el filtro no produjo superficies de vídeo"
            );
            ctx.hw_frames_ctx = av::av_buffer_ref(frames);
            ensure!(
                !ctx.hw_frames_ctx.is_null(),
                "sin referencia a superficie de vídeo"
            );
            let set = |key: &CStr, value: &CStr| {
                check(av::av_opt_set(
                    ctx.priv_data,
                    key.as_ptr(),
                    value.as_ptr(),
                    0,
                ))
            };
            if nvidia {
                set(c"preset", c"p4")?;
                set(c"rc", c"vbr")?;
                set(c"tune", c"ull")?;
                set(c"zerolatency", c"1")?;
                set(c"delay", c"0")?;
                set(c"forced-idr", c"1")?;
                set(c"rc-lookahead", c"0")?;
                if video.codec == Codec::Hevc444 {
                    set(c"profile", c"rext")?;
                    set(c"rgb_mode", c"yuv444")?;
                }
            } else {
                set(c"async_depth", c"1")?;
                ctx.colorspace = av::AVColorSpace::AVCOL_SPC_BT709;
                ctx.color_range = av::AVColorRange::AVCOL_RANGE_MPEG;
            }
            check(av::avcodec_open2(enc.codec, codec, null_mut()))?;
            let input = &mut *enc.frame;
            input.format = if nvidia {
                av::AVPixelFormat::AV_PIX_FMT_BGR0
            } else {
                av::AVPixelFormat::AV_PIX_FMT_BGRA
            } as i32;
            input.width = width as i32;
            input.height = height as i32;
            check(av::av_frame_get_buffer(enc.frame, 32))?;
            Ok(enc)
        }
    }

    fn set_mbps(&mut self, mbps: u8) {
        // SAFETY: solo el hilo de captura usa el contexto, entre dos envíos.
        unsafe { bitrate(&mut *self.codec, mbps) }
    }

    pub fn encode(&mut self, pixels: &[u8], stride: usize) -> Result<Encoded> {
        self.stage(Some((pixels, stride)))?;
        self.submit()
    }

    /// Un plano marcado como vacío por SPA representa negro.
    pub(crate) fn stage(&mut self, plane: Option<(&[u8], usize)>) -> Result<()> {
        let captured = Instant::now();
        // SAFETY: AVFrame propio BGR0/BGRA de tamaño validado al abrir.
        // make_writable conserva el formato y garantiza escritura exclusiva.
        unsafe {
            let row = (*self.frame).width as usize * 4;
            let height = (*self.frame).height as usize;
            if let Some((pixels, stride)) = plane {
                ensure!(
                    (row..=row * 2).contains(&stride)
                        && pixels.len() >= stride * (height - 1) + row,
                    "plano PipeWire incompleto"
                );
            }
            check(av::av_frame_make_writable(self.frame))?;
            let input = &mut *self.frame;
            ensure!(input.linesize[0] >= row as i32, "stride BGR0 inválido");
            for y in 0..height {
                let dst = input.data[0].add(y * input.linesize[0] as usize);
                if let Some((pixels, stride)) = plane {
                    std::ptr::copy_nonoverlapping(pixels.as_ptr().add(y * stride), dst, row);
                } else {
                    std::ptr::write_bytes(dst, 0, row);
                }
            }
        }
        self.direct = false;
        self.copied(captured);
        Ok(())
    }

    pub(crate) fn stage_vaapi(&mut self, fd: i32, pitch: i32) -> Result<()> {
        ensure!(
            fd >= 0 && !self.va_frames.is_null(),
            "plano VA-API inválido"
        );
        let captured = Instant::now();
        // SAFETY: PipeWire retiene el FD lineal hasta que VPP termine de leer.
        // La conversión escribe en una superficie nueva del grafo de VA-API.
        unsafe {
            check(vano_va_convert(
                self.va_frames,
                self.source,
                self.sink,
                self.uploaded,
                null_mut(),
                fd,
                pitch,
            ))?;
        }
        if !self.direct {
            eprintln!("DMA-BUF → VA-API, sin copia por CPU");
        }
        self.direct = true;
        self.copied(captured);
        Ok(())
    }

    pub(crate) fn stage_dma(
        &mut self,
        import: &crate::nvidia::Import,
        fd: i32,
        pitch: i32,
        modifier: u64,
    ) -> Result<()> {
        let captured = Instant::now();
        // SAFETY: el contexto de superficies CUDA creado por hwupload_cuda
        // pertenece al códec. El puntero de destino es una reserva nueva.
        unsafe {
            av::av_frame_unref(self.uploaded);
            check(av::av_hwframe_get_buffer(
                (*self.codec).hw_frames_ctx,
                self.uploaded,
                0,
            ))?;
            import.copy(fd, pitch, modifier, self.uploaded)?;
        }
        self.direct = true;
        self.copied(captured);
        Ok(())
    }

    fn copied(&mut self, captured: Instant) {
        self.copies = self.copies.saturating_add(1);
        self.pending = Some((captured, captured.elapsed()));
    }

    pub(crate) fn has_image(&self) -> bool {
        self.pending() || self.index > 0
    }

    pub(crate) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn pending_since(&self) -> Option<Instant> {
        self.pending.map(|(captured, _)| captured)
    }

    pub(crate) fn submit(&mut self) -> Result<Encoded> {
        self.submit_for(None, false)
    }

    pub(crate) fn submit_for(&mut self, surface: Option<u16>, refresh: bool) -> Result<Encoded> {
        let upload = Instant::now();
        // Al refinar se mide la espera desde esta entrega. No hubo otra copia.
        ensure!(self.has_image(), "sin imagen que codificar");
        let (captured, copy) = self.pending.take().unwrap_or((upload, Duration::ZERO));
        // SAFETY: entrada propia inicializada en stage. Los contextos y la
        // referencia de salida siguen vivos hasta copiar el paquete. write_frame
        // conserva nuestra referencia (KEEP_REF). stage pide escritura exclusiva
        // antes de reemplazar los píxeles con los de otra captura.
        unsafe {
            if !self.direct && !self.va_frames.is_null() {
                check(vano_va_convert(
                    self.va_frames,
                    self.source,
                    self.sink,
                    self.uploaded,
                    self.frame,
                    -1,
                    0,
                ))?;
            } else if !self.direct {
                (*self.frame).pts = self.index;
                check(av::av_buffersrc_write_frame(self.source, self.frame))?;
                av::av_frame_unref(self.uploaded);
                check(av::av_buffersink_get_frame(self.sink, self.uploaded))?;
            }
            (*self.uploaded).pts = self.index;
            self.index += 1;
            (*self.uploaded).pict_type = if refresh {
                av::AVPictureType::AV_PICTURE_TYPE_I
            } else {
                av::AVPictureType::AV_PICTURE_TYPE_NONE
            };
            let start = Instant::now();
            check(av::avcodec_send_frame(self.codec, self.uploaded))?;
            av::av_packet_unref(self.packet);
            check(av::avcodec_receive_packet(self.codec, self.packet))?;
            let pkt = &*self.packet;
            ensure!(
                pkt.size > 0 && pkt.size as usize <= protocol::MAX_FRAME && !pkt.data.is_null(),
                "paquete de vídeo vacío o demasiado grande"
            );
            let data = std::slice::from_raw_parts(pkt.data, pkt.size as usize).to_vec();
            Ok(Encoded {
                data,
                key: pkt.flags & av::AV_PKT_FLAG_KEY != 0,
                in_flight: None,
                surface,
                // El último cuadro puede llevar minutos en reposo al volver.
                captured: if refresh { upload } else { captured },
                copy,
                copies: std::mem::take(&mut self.copies),
                upload: start - upload,
                encode: start.elapsed(),
            })
        }
    }
}

// La descarga concurrente del controlador al cerrar otra sesión NVENC
// puede interrumpir el hilo interno de libnvcuvid.
#[cfg(test)]
static NVENC: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
#[ignore = "requiere VA-API Intel con exportación BGRA lineal"]
fn vaapi_dma_and_cpu() -> Result<()> {
    use crate::decoder::Decoder;
    let pixels = vec![255; ROW * HEIGHT];
    for codec in [Codec::Hevc444, Codec::Hevc420, Codec::H264] {
        Encoder::probe_vaapi(codec)?;
        let mut enc = Encoder::open(
            Video {
                codec,
                ..Video::default()
            },
            WIDTH as u32,
            HEIGHT as u32,
            false,
        )?;
        let mut cpu = Decoder::new(false, codec)?;
        let mut va = Decoder::new(true, codec)?;
        enc.stage(Some((&pixels, ROW)))?;
        // SAFETY: generar en la Intel un DMA-BUF real con píxeles blancos.
        // La vista DRM y la superficie se liberan incluso si falla la prueba.
        unsafe {
            let mut src = av::av_frame_alloc();
            let mut drm = av::av_frame_alloc();
            let result = (|| -> Result<()> {
                ensure!(!src.is_null() && !drm.is_null());
                check(av::av_hwframe_get_buffer(enc.va_frames, src, 0))?;
                check(av::av_hwframe_transfer_data(src, enc.frame, 0))?;
                (*drm).format = av::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as i32;
                check(av::av_hwframe_map(
                    drm,
                    src,
                    av::AV_HWFRAME_MAP_READ as i32 | av::AV_HWFRAME_MAP_DIRECT as i32,
                ))?;
                let desc = (*drm).data[0]
                    .cast::<av::AVDRMFrameDescriptor>()
                    .as_ref()
                    .context("falta el plano")?;
                let plane = desc.layers[0].planes[0];
                ensure!(
                    desc.nb_objects == 1
                        && desc.nb_layers == 1
                        && desc.layers[0].nb_planes == 1
                        && desc.layers[0].format == u32::from_le_bytes(*b"AR24")
                        && desc.objects[0].format_modifier == 0
                        && plane.offset == 0
                        && plane.object_index == 0,
                    "se necesita exportación BGRA lineal"
                );
                enc.stage(None)?;
                let fd = desc.objects[0].fd;
                ensure!(enc.stage_vaapi(fd, 1).is_err());
                enc.stage_vaapi(fd, plane.pitch.try_into()?)?;
                // Simular que KWin reutiliza el búfer antes de codificar.
                check(av::av_hwframe_transfer_data(src, enc.frame, 0))
            })();
            av::av_frame_free(&mut drm);
            av::av_frame_free(&mut src);
            result?;
        }
        let first = enc.submit()?;
        assert_eq!(first.copies, 3);
        for packet in [first, enc.submit()?] {
            let hw = va.decode(&packet.data)?.sample()?;
            let sw = cpu.decode(&packet.data)?.sample()?;
            assert!(hw.light && sw.light);
            assert_eq!(hw.digest, sw.digest);
        }
        enc.stage(None)?;
        let reset = enc.submit_for(Some(2), true)?;
        assert!(reset.key);
        assert_eq!(reset.copies, 1);
        let mut fresh = Decoder::new(false, codec)?;
        assert!(!fresh.decode(&reset.data)?.sample()?.light);
    }
    Ok(())
}

#[test]
#[ignore = "requiere NVENC HEVC"]
fn nvenc_virtual_60() -> Result<()> {
    let _gpu = NVENC.lock().unwrap();
    // Abrir un decodificador por clave comprueba el arranque independiente
    // de cada superficie. Inspeccionamos además el último píxel visible.
    fn decode(enc: &Encoder, width: u32, height: u32, light: bool) -> Result<()> {
        // SAFETY: el paquete sigue vivo en enc. Liberamos las dos
        // asignaciones locales también si falla la decodificación.
        unsafe {
            let codec = av::avcodec_find_decoder(av::AVCodecID::AV_CODEC_ID_HEVC);
            ensure!(!codec.is_null());
            let mut ctx = av::avcodec_alloc_context3(codec);
            let mut frame = av::av_frame_alloc();
            let result = (|| {
                ensure!(!ctx.is_null() && !frame.is_null());
                (*ctx).thread_count = 1;
                check(av::avcodec_open2(ctx, codec, null_mut()))?;
                check(av::avcodec_send_packet(ctx, enc.packet))?;
                check(av::avcodec_receive_frame(ctx, frame))?;
                let image = &*frame;
                ensure!(image.decode_error_flags == 0);
                ensure!((image.width, image.height) == (width as i32, height as i32));
                ensure!(image.format == av::AVPixelFormat::AV_PIX_FMT_YUV420P as i32);
                ensure!(!image.data[0].is_null() && image.linesize[0] >= image.width);
                let end = (height - 1) as usize * image.linesize[0] as usize + width as usize - 1;
                ensure!((*image.data[0].add(end) > 128) == light);
                Ok(())
            })();
            av::av_frame_free(&mut frame);
            av::avcodec_free_context(&mut ctx);
            result
        }
    }
    let video = Video {
        codec: Codec::Hevc420,
        fps: 60,
        mbps: 45,
    };
    for (width, height) in [(1440, 3120), (3120, 1440)] {
        let mut enc = Encoder::open(video, width, height, true)?;
        let stride = width as usize * 4 + 64;
        let pixels = vec![255; stride * height as usize - 64];
        assert!(enc.encode(&pixels[1..], stride).is_err());
        enc.stage(Some((&pixels, stride)))?;
        let first = enc.submit_for(Some(1), false)?;
        assert_eq!((first.surface, first.copies), (Some(1), 1));
        decode(&enc, width, height, true)?;
        enc.set_mbps(3);
        enc.stage(None)?;
        enc.submit_for(Some(1), false)?;
        enc.set_mbps(18);
        let resume = enc.submit_for(Some(2), true)?;
        assert_eq!((resume.surface, resume.copies), (Some(2), 0));
        decode(&enc, width, height, false)?;
    }
    Ok(())
}

#[test]
#[ignore = "requiere GPU NVIDIA y VA-API Intel en la misma máquina"]
fn nvenc_vaapi_y_cpu() -> Result<()> {
    let _gpu = NVENC.lock().unwrap();
    use crate::decoder::Decoder;
    for codec in [Codec::Hevc444, Codec::H264, Codec::Hevc420] {
        let mut encoder = Encoder::open(
            Video {
                codec,
                ..Video::default()
            },
            WIDTH as u32,
            HEIGHT as u32,
            true,
        )?;
        let mut pixels = vec![0; ROW * HEIGHT];
        let mut va = Decoder::new(true, codec)?;
        let mut cpu = Decoder::new(false, codec)?;
        let mut last = None;
        assert!(encoder.submit().is_err());
        assert!(encoder.stage(Some((&pixels[..ROW], ROW))).is_err());
        for index in 0..120 {
            let light = index % 2 == 1;
            encoder.stage(Some((&pixels, ROW)))?;
            pixels[..ROW * 100].fill(if light { 255 } else { 0 });
            encoder.stage(Some((&pixels, ROW)))?;
            assert!(encoder.pending());
            let p = encoder.submit_for(None, index == 60)?;
            if index == 0 || index == 60 {
                assert!(p.key);
                // La referencia pedida incluye parámetros. Un decodificador
                // sin ninguna imagen anterior tiene que poder empezar aquí.
                let mut fresh = Decoder::new(false, codec)?;
                assert_eq!(fresh.decode(&p.data)?.sample()?.light, light);
            }
            assert!(!encoder.pending());
            assert_eq!(p.copies, 2);
            let hw = va.decode(&p.data)?.sample()?;
            let sw = cpu.decode(&p.data)?.sample()?;
            assert_eq!((hw.light, sw.light), (light, light));
            assert_eq!(hw.digest, sw.digest);
            assert_ne!(last, Some(hw.digest));
            last = Some(hw.digest);
            if index == 1 {
                pixels.fill(0);
                let repeat = encoder.submit()?;
                assert_eq!((repeat.copies, repeat.copy), (0, Duration::ZERO));
                assert!(repeat.captured > p.captured);
                assert!(va.decode(&repeat.data)?.sample()?.light);
                assert!(cpu.decode(&repeat.data)?.sample()?.light);
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requiere NVENC con cambio dinámico de tasa"]
fn nvenc_adapts_without_breaking_decode() -> Result<()> {
    let _gpu = NVENC.lock().unwrap();
    for codec in [Codec::Hevc420, Codec::Hevc444, Codec::H264] {
        let mut enc = Encoder::open(
            Video {
                codec,
                fps: 60,
                mbps: 18,
            },
            WIDTH as u32,
            HEIGHT as u32,
            true,
        )?;
        let mut decoder = crate::decoder::Decoder::new(false, codec)?;
        let mut pixels = vec![0; ROW * HEIGHT];
        let mut seed = 9u32;
        for byte in &mut pixels {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *byte = (seed as u8) & 63;
        }
        let mut sizes = [0; 3];
        for (index, target) in [18, 3, 18].into_iter().enumerate() {
            enc.set_mbps(target);
            for shift in 0..60 {
                pixels.rotate_left((shift * 37 % HEIGHT) * ROW);
                let frame = enc.encode(&pixels, ROW)?;
                decoder.decode(&frame.data)?;
                if shift >= 10 {
                    sizes[index] += frame.data.len();
                }
            }
        }
        eprintln!("{codec:?} 18→3→18 Mbps, bytes en 50 cuadros {sizes:?}");
        assert!(sizes[1] * 2 < sizes[0].min(sizes[2]));
    }
    Ok(())
}
