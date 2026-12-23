//! Cámara predeterminada del visor por PipeWire y salida V4L2 en la torre.
mod output;
use crate::encoder::check;
use anyhow::{Context, Result, ensure};
use ffmpeg_sys_next::{self as av, AVPixelFormat::*};
pub use output::source;
use pipewire::{
    self as pw,
    properties::properties,
    spa::{
        buffer::meta::{MetaHeader, MetaHeaderFlags},
        param::{
            ParamType,
            format::{FormatProperties as Key, MediaSubtype, MediaType},
            video::{VideoFormat, VideoInfoRaw},
        },
        pod::{Object, Pod, Property, Value, serialize::PodSerializer},
        sys,
        utils::{Direction, Fraction, Id, Rectangle, SpaTypes},
    },
    stream::{StreamBox, StreamFlags, StreamState},
};
use std::{
    cell::Cell,
    ffi::CString,
    io::Cursor,
    path::Path,
    ptr::null_mut,
    rc::Rc,
    time::{Duration, Instant},
};

const W: i32 = 640;
const H: i32 = 480;

const PERIOD: Duration = Duration::from_nanos(1_000_000_000 / 30);

fn pod(ty: SpaTypes, id: ParamType, properties: Vec<Property>) -> Result<Vec<u8>> {
    let obj = Object {
        type_: ty.as_raw(),
        id: id.as_raw(),
        properties,
    };
    Ok(
        PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(obj))
            .map_err(|e| anyhow::anyhow!("SPA cámara: {e:?}"))?
            .0
            .into_inner(),
    )
}

fn format(color: VideoFormat, width: u32, height: u32) -> Result<Vec<u8>> {
    let id = |k: Key, v| Property::new(k.as_raw(), Value::Id(Id(v)));
    pod(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        vec![
            id(Key::MediaType, MediaType::Video.as_raw()),
            id(Key::MediaSubtype, MediaSubtype::Raw.as_raw()),
            id(Key::VideoFormat, color.as_raw()),
            Property::new(
                Key::VideoSize.as_raw(),
                Value::Rectangle(Rectangle { width, height }),
            ),
            Property::new(
                Key::VideoFramerate.as_raw(),
                Value::Fraction(Fraction { num: 30, denom: 1 }),
            ),
        ],
    )
}

/// El controlador del Galaxy Book crea este marcador antes de parar el relé.
/// Nunca lo borramos ni intentamos iniciar el servicio por nuestra cuenta.
pub fn blocked() -> bool {
    Path::new("/run/galaxybook-camera-blocked")
        .try_exists()
        .unwrap_or(true)
}

struct Vaapi {
    codec: *mut av::AVCodecContext,
    frame: *mut av::AVFrame,
    upload: *mut av::AVFrame,
    packet: *mut av::AVPacket,
    scale: *mut av::SwsContext,
    index: i64,
    width: usize,
    height: usize,
    input: Vec<u8>,
}

impl Drop for Vaapi {
    fn drop(&mut self) {
        // SAFETY: referencias exclusivas, NULL admitido en inicialización parcial.
        unsafe {
            av::sws_freeContext(self.scale);
            av::av_packet_free(&mut self.packet);
            av::av_frame_free(&mut self.frame);
            av::av_frame_free(&mut self.upload);
            av::avcodec_free_context(&mut self.codec);
        }
    }
}

impl Vaapi {
    fn new((width, height): (usize, usize)) -> Result<Self> {
        ensure!(
            matches!((width, height), (640, 480) | (1280, 720) | (1920, 1080)),
            "tamaño de cámara incorrecto"
        );
        let device = CString::new(
            crate::gpu::render_node("0x8086")?
                .as_os_str()
                .as_encoded_bytes(),
        )?;
        // SAFETY: validar las asignaciones antes de escribir. El contexto de
        // códec posee las referencias de la GPU y el grupo de superficies.
        unsafe {
            let encoder = av::avcodec_find_encoder_by_name(c"h264_vaapi".as_ptr());
            ensure!(!encoder.is_null(), "no se encontró h264_vaapi");
            let mut this = Self {
                codec: av::avcodec_alloc_context3(encoder),
                frame: av::av_frame_alloc(),
                upload: av::av_frame_alloc(),
                packet: av::av_packet_alloc(),
                scale: null_mut(),
                width,
                height,
                input: vec![0; height * height * 8 / 3 + 64],
                index: 0,
            };
            ensure!(
                !this.frame.is_null() && !this.upload.is_null() && !this.packet.is_null(),
                "sin memoria de cámara"
            );
            let ctx = this.codec.as_mut().context("sin contexto VA-API")?;
            check(av::av_hwdevice_ctx_create(
                &mut ctx.hw_device_ctx,
                av::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                device.as_ptr(),
                null_mut(),
                0,
            ))?;
            ctx.hw_frames_ctx = av::av_hwframe_ctx_alloc(ctx.hw_device_ctx);
            ensure!(!ctx.hw_frames_ctx.is_null(), "sin superficies VA-API");
            let pool = &mut *(*ctx.hw_frames_ctx).data.cast::<av::AVHWFramesContext>();
            ctx.width = W;
            ctx.height = H;
            ctx.pix_fmt = AV_PIX_FMT_VAAPI;
            pool.format = ctx.pix_fmt;
            pool.sw_format = AV_PIX_FMT_NV12;
            pool.width = W;
            pool.height = H;
            check(av::av_hwframe_ctx_init(ctx.hw_frames_ctx))?;
            ctx.time_base = av::AVRational { num: 1, den: 30 };
            ctx.framerate = av::AVRational { num: 30, den: 1 };
            ctx.gop_size = 30;
            ctx.max_b_frames = 0;
            check(av::av_opt_set_int(ctx.priv_data, c"qp".as_ptr(), 23, 0))?;
            check(av::av_opt_set_int(
                ctx.priv_data,
                c"async_depth".as_ptr(),
                1,
                0,
            ))?;
            check(av::avcodec_open2(this.codec, encoder, null_mut()))?;
            (*this.frame).format = AV_PIX_FMT_NV12 as i32;
            (*this.frame).width = W;
            (*this.frame).height = H;
            check(av::av_frame_get_buffer(this.frame, 32))?;
            this.scale = av::sws_getContext(
                (height * 4 / 3) as i32,
                height as i32,
                AV_PIX_FMT_YUYV422,
                W,
                H,
                AV_PIX_FMT_NV12,
                av::SwsFlags::SWS_BILINEAR as i32,
                null_mut(),
                null_mut(),
                null_mut(),
            );
            ensure!(!this.scale.is_null(), "conversión de cámara no disponible");
            Ok(this)
        }
    }

    fn encode(&mut self, pixels: &[u8], stride: usize) -> Result<Vec<u8>> {
        // Recorte central a 4:3. El escalador puede leer más allá de la última
        // fila, por eso su entrada tiene relleno propio.
        let row = self.height * 8 / 3;
        let left = self.width - row / 2;
        ensure!(
            (self.width * 2..=self.width * 4).contains(&stride)
                && pixels.len() >= stride * (self.height - 1) + self.width * 2,
            "plano de cámara corto"
        );
        for y in 0..self.height {
            let pos = y * stride + left;
            self.input[y * row..][..row].copy_from_slice(&pixels[pos..][..row]);
        }
        // SAFETY: la entrada YUY2 es contigua y la salida NV12 la reservó
        // FFmpeg. La superficie VA-API se devuelve al grupo tras cada envío.
        unsafe {
            let raw = &mut *self.frame;
            let mut src = [std::ptr::null(); 4];
            src[0] = self.input.as_ptr();
            let n = av::sws_scale(
                self.scale,
                src.as_ptr(),
                [row as i32, 0, 0, 0].as_ptr(),
                0,
                self.height as i32,
                raw.data.as_ptr(),
                raw.linesize.as_ptr(),
            );
            ensure!(n == H, "conversión de cámara incompleta");
            av::av_frame_unref(self.upload);
            check(av::av_hwframe_get_buffer(
                (*self.codec).hw_frames_ctx,
                self.upload,
                0,
            ))?;
            check(av::av_hwframe_transfer_data(self.upload, self.frame, 0))?;
            (*self.upload).pts = self.index;
            self.index += 1;
            check(av::avcodec_send_frame(self.codec, self.upload))?;
            check(av::avcodec_receive_packet(self.codec, self.packet))?;
            let packet = &*self.packet;
            ensure!(
                packet.size > 0 && !packet.data.is_null(),
                "cámara sin unidad de acceso"
            );
            Ok(std::slice::from_raw_parts(packet.data, packet.size as usize).to_vec())
        }
    }
}

/// Una apertura por petición. Al soltar el último consumidor se suelta
/// también la cámara predeterminada del portátil, aunque no entregue vídeo.
pub fn capture(
    active: impl Fn() -> bool,
    mut push: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    if !active() || blocked() {
        return Ok(());
    }
    pw::init();
    let main = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main, None)?;
    let core = context.connect_rc(None)?;
    let stream = StreamBox::new(
        &core,
        "Vano",
        properties! {
            "media.type" => "Video",
            "media.category" => "Capture",
            "media.role" => "Camera",
            "node.name" => "VanoCamVisor",
        },
    )?;
    let size = Rc::new(Cell::new(None));
    let negotiated = size.clone();
    let _listener = stream
        .add_local_listener::<()>()
        .param_changed(move |_, _, id, pod| {
            if id == ParamType::Format.as_raw() {
                let mut info = VideoInfoRaw::new();
                negotiated.set(
                    pod.and_then(|p| info.parse(p).ok())
                        .filter(|_| info.format() == VideoFormat::YUY2)
                        .map(|_| (info.size().width as usize, info.size().height as usize)),
                );
            }
        })
        .register()?;
    let formats = [(640, 480), (1280, 720), (1920, 1080)]
        .into_iter()
        .map(|(w, h)| format(VideoFormat::YUY2, w, h))
        .collect::<Result<Vec<_>>>()?;
    let mut params: Vec<_> = formats.iter().filter_map(|b| Pod::from_bytes(b)).collect();
    let meta = pod(
        SpaTypes::ObjectParamMeta,
        ParamType::Meta,
        vec![
            Property::new(
                sys::SPA_PARAM_META_type,
                Value::Id(Id(sys::SPA_META_Header)),
            ),
            Property::new(
                sys::SPA_PARAM_META_size,
                Value::Int(size_of::<MetaHeader>() as i32),
            ),
        ],
    )?;
    params.push(Pod::from_bytes(&meta).context("meta")?);

    if !active() || blocked() {
        return Ok(());
    }
    stream.connect(
        Direction::Input,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::DONT_RECONNECT,
        &mut params,
    )?;
    let mut camera: Option<Vaapi> = None;
    let mut previous: Option<Instant> = None;
    let mut last = Instant::now();
    while active() && !blocked() {
        let n = main
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(10)));
        ensure!(n >= 0 || n == -4, "PipeWire cámara {n}");
        ensure!(
            !matches!(
                stream.state(),
                StreamState::Error(_) | StreamState::Unconnected
            ) && last.elapsed() < Duration::from_secs(3),
            "cámara sin datos"
        );
        let Some(mut buf) = stream.dequeue_buffer() else {
            continue;
        };
        if !active() || blocked() {
            break;
        }
        // Un productor puede entregar su última imagen y una ráfaga
        // pendiente al enlazar. Esperar un cuadro de la nueva cadencia.
        let now = Instant::now();
        if camera.is_none() && now - previous.replace(now).unwrap_or(now) < PERIOD / 2 {
            continue;
        }
        if buf.find_meta::<MetaHeader>().is_some_and(|m| {
            m.flags()
                .intersects(MetaHeaderFlags::GAP | MetaHeaderFlags::CORRUPTED)
        }) {
            continue;
        }
        let data = buf.datas_mut().first_mut().context("cámara sin plano")?;
        let chunk = data.chunk();
        if chunk.as_raw().flags != 0 || chunk.size() == 0 {
            continue;
        }
        let stride = usize::try_from(chunk.stride())?;
        let (offset, len) = (chunk.offset() as usize, chunk.size() as usize);
        let pixels = data
            .data()
            .and_then(|b| b.get(offset..)?.get(..len))
            .context("datos de cámara fuera del plano")?;
        let dims = size.get().context("cámara sin formato YUY2")?;
        if camera.is_none() {
            camera = Some(Vaapi::new(dims)?);
        }
        let enc = camera.as_mut().unwrap();
        ensure!(
            (enc.width, enc.height) == dims,
            "cambio de resolución de cámara"
        );
        let packet = enc.encode(pixels, stride)?;
        drop(buf);
        last = Instant::now();
        if active() && !blocked() {
            push(packet)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sin_peticion_no_se_abre_pipewire() -> Result<()> {
        capture(|| false, |_| anyhow::bail!("envío sin demanda"))
    }

    #[test]
    fn formatos_de_camara() -> Result<()> {
        for (color, w, h) in [
            (VideoFormat::I420, 640, 480),
            (VideoFormat::YUY2, 640, 480),
            (VideoFormat::YUY2, 1280, 720),
            (VideoFormat::YUY2, 1920, 1080),
        ] {
            let bytes = format(color, w, h)?;
            let mut info = VideoInfoRaw::new();
            info.parse(Pod::from_bytes(&bytes).context("formato")?)?;
            assert_eq!(info.format(), color);
            assert_eq!((info.size().width, info.size().height), (w, h));
            assert_eq!(info.framerate(), Fraction { num: 30, denom: 1 });
        }
        for invalid in [(0, 0), (640, 481), (1024, 768), (usize::MAX, 1080)] {
            assert!(Vaapi::new(invalid).is_err());
        }
        Ok(())
    }

    #[test]
    #[ignore = "requiere Intel con VA-API H.264"]
    fn vaapi_yuy2_a_h264_y_decodificacion_i420() -> Result<()> {
        for (w, h) in [(640, 480), (1280, 720), (1920, 1080)] {
            let mut enc = Vaapi::new((w, h))?;
            let stride = w * 2 + 32;
            let mut pixels = vec![0; stride * h];
            for row in pixels.chunks_exact_mut(stride) {
                for pair in row[..w * 2].as_chunks_mut::<4>().0 {
                    *pair = [214, 128, 214, 128];
                }
            }
            assert!(enc.encode(&pixels, w * 2 - 1).is_err());
            assert!(enc.encode(&pixels[..stride * (h - 1)], stride).is_err());
            let mut image = output::Picture::black();
            for _ in 0..3 {
                let packet = enc.encode(&pixels, stride)?;
                assert!(packet.starts_with(&[0, 0, 0, 1]) || packet.starts_with(&[0, 0, 1]));
                image.update(&packet)?;
                let (y, uv) = image.pixels.split_at((W * H) as usize);
                assert!(y.iter().all(|v| v.abs_diff(214) < 5));
                assert!(uv.iter().all(|v| v.abs_diff(128) < 5));
            }
        }
        Ok(())
    }
}
