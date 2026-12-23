//! Decodificación de unidades de acceso completas, sin reordenamiento.
use crate::encoder::{HEIGHT, WIDTH, check};
use anyhow::{Context, Result, ensure};
use ffmpeg_sys_next::{self as av, AVPixelFormat::*};
use protocol::Codec;
use std::{
    ffi::CString,
    ptr::null_mut,
    time::{Duration, Instant},
};

pub struct Decoder {
    codec: *mut av::AVCodecContext,
    frame: *mut av::AVFrame,
    packet: *mut av::AVPacket,
    backend: Backend,
    format: av::AVPixelFormat,
    size: (u32, u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    Cpu,
    Vaapi,
    Nvdec,
}

pub struct Picture<'a> {
    frame: &'a av::AVFrame,
    size: (u32, u32),
    pub elapsed: Duration,
    pub va: bool,
}

/// La vista DRM conserva la referencia VA durante la importación en Vulkan.
pub struct Surface<'a> {
    frame: &'a av::AVFrame,
    drm: *mut av::AVFrame,
}

impl Drop for Surface<'_> {
    fn drop(&mut self) {
        // SAFETY: el mapa pertenece a esta vista, o es NULL en la ruta normal.
        unsafe { av::av_frame_free(&mut self.drm) }
    }
}

impl Surface<'_> {
    pub fn as_ptr(&self) -> *const av::AVFrame {
        if self.vuyx() { self.drm } else { self.frame }
    }
    pub fn vuyx(&self) -> bool {
        !self.drm.is_null()
    }
}

impl Picture<'_> {
    /// Área visible, sin el relleno que libplacebo excluye con AVFrame.crop_*.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn surface(&self) -> Result<Surface<'_>> {
        let mut surface = Surface {
            frame: self.frame,
            drm: null_mut(),
        };
        if !self.va {
            return Ok(surface);
        }
        // SAFETY: un AVFrame VA posee una referencia al contexto de superficies.
        // Solo se modifica el descriptor del mapa privado, nunca la imagen VA.
        unsafe {
            let hw = self.frame.hw_frames_ctx;
            ensure!(!hw.is_null(), "sin contexto VA-API");
            if (*(*hw).data.cast::<av::AVHWFramesContext>()).sw_format != AV_PIX_FMT_VUYX {
                return Ok(surface);
            }
            surface.drm = av::av_frame_alloc();
            ensure!(!surface.drm.is_null(), "sin memoria para DRM");
            (*surface.drm).format = AV_PIX_FMT_DRM_PRIME as i32;
            check(av::av_hwframe_map(
                surface.drm,
                self.frame,
                av::AV_HWFRAME_MAP_READ as i32 | av::AV_HWFRAME_MAP_DIRECT as i32,
            ))?;
            check(av::av_frame_copy_props(surface.drm, self.frame))?;
            let mapped = &mut *surface.drm;
            mapped.width = self.frame.width;
            mapped.height = self.frame.height;
            if mapped.hw_frames_ctx.is_null() {
                mapped.hw_frames_ctx = av::av_buffer_ref(hw);
                ensure!(!mapped.hw_frames_ctx.is_null(), "sin referencia VA-API");
            }
            let desc = mapped.data[0]
                .cast::<av::AVDRMFrameDescriptor>()
                .as_mut()
                .context("sin descriptor DRM")?;
            ensure!(
                desc.nb_layers == 1
                    && desc.layers[0].nb_planes == 1
                    && desc.layers[0].format == u32::from_le_bytes(*b"XYUV"),
                "se esperaba un plano DRM XYUV"
            );
            // libplacebo admite AB24 (RGBA8), con el mismo paso de cuatro
            // bytes. El visor asigna V, U e Y al muestrear y omite X.
            desc.layers[0].format = u32::from_le_bytes(*b"AB24");
        }
        Ok(surface)
    }

    /// La comprobación sin ventana hace una lectura explícita del plano Y.
    pub fn sample(&self) -> Result<Sample> {
        if !self.va {
            return sample(self.frame);
        }
        // SAFETY: la superficie VA pertenece al decodificador prestado.
        // El marco de descarga queda liberado incluso si falla la copia.
        unsafe {
            let mut dst = av::av_frame_alloc();
            ensure!(!dst.is_null(), "sin memoria para la comprobación");
            let result =
                check(av::av_hwframe_transfer_data(dst, self.frame, 0)).and_then(|_| sample(&*dst));
            av::av_frame_free(&mut dst);
            result
        }
    }
}

pub struct Sample {
    pub digest: [u8; 32],
    pub light: bool,
}

fn sample(frame: &av::AVFrame) -> Result<Sample> {
    use ring::digest::{Context as Hash, SHA256};
    let packed = frame.format == AV_PIX_FMT_VUYX as i32;
    let width = if packed { WIDTH * 4 } else { WIDTH };
    ensure!(
        (frame.width, frame.height) == (WIDTH as i32, HEIGHT as i32)
            && (packed
                || [AV_PIX_FMT_NV12, AV_PIX_FMT_YUV420P, AV_PIX_FMT_YUV444P]
                    .iter()
                    .any(|&f| f as i32 == frame.format))
            && !frame.data[0].is_null()
            && frame.linesize[0] >= width as i32,
        "formato de diagnóstico inválido"
    );
    let mut hash = Hash::new(&SHA256);
    let mut luma = 0u32;
    let mut unpacked = [0; WIDTH];
    for y in 0..HEIGHT {
        // SAFETY: plano de ocho bits validado, positivo y vivo durante la lectura.
        let row = unsafe {
            std::slice::from_raw_parts(frame.data[0].add(y * frame.linesize[0] as usize), width)
        };
        let row = if packed {
            for (v, pixel) in unpacked.iter_mut().zip(row.as_chunks::<4>().0) {
                *v = pixel[2];
            }
            &unpacked
        } else {
            row
        };
        hash.update(row);
        if y == 16 {
            luma = row[16..80].iter().map(|&v| v as u32).sum();
        }
    }
    Ok(Sample {
        digest: hash.finish().as_ref().try_into()?,
        light: luma > 128 * 64,
    })
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: propiedad exclusiva, se admite NULL durante la creación.
        unsafe {
            av::av_packet_free(&mut self.packet);
            av::av_frame_free(&mut self.frame);
            av::avcodec_free_context(&mut self.codec);
        }
    }
}

unsafe extern "C" fn select_format<const CUDA: bool>(
    _: *mut av::AVCodecContext,
    mut choices: *const av::AVPixelFormat,
) -> av::AVPixelFormat {
    let format = if CUDA {
        AV_PIX_FMT_CUDA
    } else {
        AV_PIX_FMT_VAAPI
    };
    // SAFETY: FFmpeg proporciona una lista terminada en AV_PIX_FMT_NONE.
    unsafe {
        while *choices != AV_PIX_FMT_NONE {
            if *choices == format {
                return *choices;
            }
            choices = choices.add(1);
        }
    }
    AV_PIX_FMT_NONE
}

impl Decoder {
    pub fn new(va: bool, video: Codec) -> Result<Self> {
        Self::with_size(va, video, WIDTH as u32, HEIGHT as u32)
    }

    pub fn with_size(va: bool, video: Codec, width: u32, height: u32) -> Result<Self> {
        Self::open(
            if va { Backend::Vaapi } else { Backend::Cpu },
            video,
            width,
            height,
        )
    }

    pub fn open(backend: Backend, video: Codec, width: u32, height: u32) -> Result<Self> {
        ensure!(
            protocol::valid_size(width, height),
            "tamaño de vídeo inválido"
        );
        // SAFETY: se inicializa con referencias propias y se comprueba cada
        // asignación antes de usarla. El contexto es dueño de hw_device_ctx.
        unsafe {
            let (id, format) = match video {
                Codec::Hevc444 => (av::AVCodecID::AV_CODEC_ID_HEVC, AV_PIX_FMT_YUV444P),
                Codec::Hevc420 => (av::AVCodecID::AV_CODEC_ID_HEVC, AV_PIX_FMT_YUV420P),
                Codec::H264 => (av::AVCodecID::AV_CODEC_ID_H264, AV_PIX_FMT_YUV420P),
            };
            let codec = av::avcodec_find_decoder(id);
            ensure!(!codec.is_null(), "falta decodificador {video:?}");
            let this = Self {
                codec: av::avcodec_alloc_context3(codec),
                frame: av::av_frame_alloc(),
                packet: av::av_packet_alloc(),
                backend,
                format,
                size: (width, height),
            };
            ensure!(
                !this.frame.is_null() && !this.packet.is_null() && !this.codec.is_null(),
                "memoria insuficiente"
            );
            let ctx = &mut *this.codec;
            ctx.thread_count = 1;
            // FFmpeg puede reservar filas de 64 píxeles de alineación y
            // completar macrobloques. El área visible se comprueba al decodificar.
            ctx.max_pixels =
                i64::from(width.next_multiple_of(64)) * i64::from(height.next_multiple_of(16) + 32);
            ctx.flags |= av::AV_CODEC_FLAG_LOW_DELAY as i32;
            if backend != Backend::Cpu {
                let (kind, path) = if backend == Backend::Nvdec {
                    let gpu = crate::gpu::cuda_device()?;
                    eprintln!("NVDEC CUDA {gpu}");
                    (
                        av::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
                        CString::new(gpu.to_string())?,
                    )
                } else {
                    let node = crate::gpu::render_node("0x8086")?;
                    eprintln!("VA-API Intel {}", node.display());
                    (
                        av::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                        CString::new(node.as_os_str().as_encoded_bytes())?,
                    )
                };
                check(av::av_hwdevice_ctx_create(
                    &mut ctx.hw_device_ctx,
                    kind,
                    path.as_ptr(),
                    null_mut(),
                    0,
                ))
                .context("inicio del decodificador de vídeo")?;
                ctx.get_format = Some(if backend == Backend::Nvdec {
                    select_format::<true>
                } else {
                    select_format::<false>
                });
            } else {
                eprintln!("decodificación de compatibilidad por CPU");
            }
            check(av::avcodec_open2(this.codec, codec, null_mut()))?;
            Ok(this)
        }
    }

    // Un SPS puede anunciar reordenamiento incluso sin cuadros B. Si FFmpeg
    // aceptó el paquete pero necesita más, la cámara conserva sus referencias.
    fn receive(&mut self, data: &[u8]) -> Result<Option<Instant>> {
        ensure!(
            !data.is_empty() && data.len() <= protocol::MAX_FRAME,
            "unidad de acceso inválida"
        );
        let start = Instant::now();
        // SAFETY: av_new_packet reserva el relleno exigido por libavcodec.
        // No se conserva la referencia al cuadro después de la siguiente llamada.
        unsafe {
            av::av_packet_unref(self.packet);
            check(av::av_new_packet(self.packet, data.len() as i32))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), (*self.packet).data, data.len());
            check(av::avcodec_send_packet(self.codec, self.packet))?;
            let status = av::avcodec_receive_frame(self.codec, self.frame);
            if status == -libc::EAGAIN {
                return Ok(None);
            }
            check(status)?;
            let frame = &*self.frame;
            ensure!(
                frame.decode_error_flags == 0 && visible_size(frame) == Some(self.size),
                "cuadro dañado o geometría incorrecta"
            );
            Ok(Some(start))
        }
    }

    /// Planos I420 de la cámara y si hay que reducir su rango para YU12.
    pub(crate) fn decode_camera(&mut self, data: &[u8]) -> Result<Option<(&av::AVFrame, bool)>> {
        if self.receive(data)?.is_none() {
            return Ok(None);
        }
        ensure!(
            self.backend == Backend::Cpu && self.format == AV_PIX_FMT_YUV420P,
            "decodificador de cámara inesperado"
        );
        // SAFETY: receive obtuvo un cuadro y el préstamo impide reutilizarlo.
        unsafe {
            let frame = &*self.frame;
            let full =
                camera_full_range(frame.format, (*self.codec).sw_pix_fmt, frame.color_range)?;
            Ok(Some((frame, full)))
        }
    }

    pub fn decode(&mut self, data: &[u8]) -> Result<Picture<'_>> {
        let start = self.receive(data)?.context("vídeo sin cuadro inmediato")?;
        // SAFETY: el cuadro recibido y el contexto pertenecen al decodificador.
        unsafe {
            let frame = &*self.frame;
            let expected = match self.backend {
                Backend::Vaapi => AV_PIX_FMT_VAAPI,
                Backend::Nvdec => AV_PIX_FMT_CUDA,
                Backend::Cpu => self.format,
            };
            ensure!(
                frame.format == expected as i32 && (*self.codec).sw_pix_fmt == self.format,
                "formato del decodificador inesperado"
            );
            // libplacebo no importa AV_PIX_FMT_CUDA. Conservar propiedades
            // y recorte al descargar el cuadro que se subirá a Vulkan.
            if self.backend == Backend::Nvdec {
                let mut sw = av::av_frame_alloc();
                ensure!(!sw.is_null(), "sin memoria para NVDEC");
                let result = check(av::av_hwframe_transfer_data(sw, frame, 0))
                    .and_then(|_| check(av::av_frame_copy_props(sw, frame)));
                if result.is_ok() {
                    av::av_frame_unref(self.frame);
                    av::av_frame_move_ref(self.frame, sw);
                }
                av::av_frame_free(&mut sw);
                result?;
            }
            Ok(Picture {
                frame: &*self.frame,
                size: self.size,
                elapsed: start.elapsed(),
                va: self.backend == Backend::Vaapi,
            })
        }
    }
}

fn camera_full_range(format: i32, sw: av::AVPixelFormat, range: av::AVColorRange) -> Result<bool> {
    let i420 = [AV_PIX_FMT_YUV420P, AV_PIX_FMT_YUVJ420P];
    ensure!(
        i420.iter().any(|&f| f as i32 == format) && i420.contains(&sw),
        "formato del decodificador inesperado"
    );
    // Al cambiar el rango sin cambiar la geometría, FFmpeg puede conservar
    // el formato inicial. Si el cuadro declara un rango, tiene prioridad.
    Ok(match range {
        av::AVColorRange::AVCOL_RANGE_JPEG => true,
        av::AVColorRange::AVCOL_RANGE_MPEG => false,
        _ => format == AV_PIX_FMT_YUVJ420P as i32,
    })
}

#[test]
fn solo_i420_en_los_dos_rangos_de_camara() -> Result<()> {
    use av::AVColorRange::*;
    let limited = AV_PIX_FMT_YUV420P;
    let full = AV_PIX_FMT_YUVJ420P;
    let check = |f: av::AVPixelFormat, sw, range| camera_full_range(f as i32, sw, range);
    assert!(check(full, full, AVCOL_RANGE_UNSPECIFIED)?);
    assert!(check(full, limited, AVCOL_RANGE_JPEG)?);
    assert!(!check(full, full, AVCOL_RANGE_MPEG)?);
    assert!(check(limited, limited, AVCOL_RANGE_JPEG)?);
    assert!(!check(limited, limited, AVCOL_RANGE_MPEG)?);
    assert!(!check(limited, limited, AVCOL_RANGE_UNSPECIFIED)?);
    assert!(check(AV_PIX_FMT_NV12, limited, AVCOL_RANGE_JPEG).is_err());
    assert!(check(full, AV_PIX_FMT_YUV444P, AVCOL_RANGE_JPEG).is_err());
    Ok(())
}

// FFmpeg puede haber aplicado ya parte del recorte. Con VA-API no puede
// desplazar el comienzo del plano y libplacebo aún aplica los márgenes.
fn visible_size(frame: &av::AVFrame) -> Option<(u32, u32)> {
    let axis = |length: i32, before, after| {
        u32::try_from(
            usize::try_from(length)
                .ok()?
                .checked_sub(before)?
                .checked_sub(after)?,
        )
        .ok()
    };
    Some((
        axis(frame.width, frame.crop_left, frame.crop_right)?,
        axis(frame.height, frame.crop_top, frame.crop_bottom)?,
    ))
}

#[test]
#[ignore = "requiere una GPU NVIDIA con NVDEC y FFmpeg con x264 y x265"]
fn nvdec_matches_software_on_the_three_profiles() -> Result<()> {
    for (codec, format, pixel) in [
        (Codec::H264, "h264", "yuv420p"),
        (Codec::Hevc420, "hevc", "yuv420p"),
        (Codec::Hevc444, "hevc", "yuv444p"),
    ] {
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=s={WIDTH}x{HEIGHT},format={pixel}"),
                "-frames:v",
                "1",
                "-preset",
                "ultrafast",
                "-bf",
                "0",
                "-f",
                format,
                "-",
            ])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut cuda = Decoder::open(Backend::Nvdec, codec, WIDTH as u32, HEIGHT as u32)?;
        let mut cpu = Decoder::new(false, codec)?;
        let sw = cpu.decode(&output.stdout)?;
        let hw = cuda.decode(&output.stdout)?;
        assert!(!hw.va);
        assert_eq!(hw.sample()?.digest, sw.sample()?.digest);
        eprintln!(
            "{codec:?} NVDEC y CPU idénticos, {:?} y {:?}",
            hw.elapsed, sw.elapsed
        );
    }
    Ok(())
}

#[test]
fn limites_antes_de_decodificar() -> Result<()> {
    for (w, h) in [(0, 1080), (2881, 1800), (4096, 2160), (u32::MAX, 480)] {
        assert!(Decoder::with_size(false, Codec::H264, w, h).is_err());
    }
    let mut decoder = Decoder::new(false, Codec::Hevc444)?;
    assert!(decoder.decode(&[]).is_err());
    assert!(decoder.decode(&vec![0; protocol::MAX_FRAME + 1]).is_err());
    Ok(())
}

#[test]
fn visible_area_excludes_codec_padding_and_va_offsets() -> Result<()> {
    let decoder = Decoder::with_size(false, Codec::H264, 2880, 1800)?;
    // SAFETY: el decodificador acaba de reservar el AVFrame y aún no contiene datos.
    let frame = unsafe { &mut *decoder.frame };
    frame.width = 2880;
    frame.height = 1808;
    frame.crop_bottom = 8;
    assert_eq!(visible_size(frame), Some(decoder.size));
    frame.crop_top = 2;
    assert_ne!(visible_size(frame), Some(decoder.size));
    frame.crop_bottom = 6;
    frame.width = 2888;
    frame.crop_left = 8;
    assert_eq!(visible_size(frame), Some(decoder.size));
    frame.crop_right = usize::MAX;
    assert_eq!(visible_size(frame), None);
    Ok(())
}

#[test]
#[ignore = "requiere ffmpeg con libx264 y libx265"]
fn cpu_decodes_laptop_modes_and_rejects_a_different_visible_size() -> Result<()> {
    for (codec, format, pixel, width, height) in [
        (Codec::H264, "h264", "yuv420p", 1920, 1080),
        (Codec::Hevc420, "hevc", "yuv420p", 2880, 1800),
        (Codec::Hevc420, "hevc", "yuv420p", 1440, 3120),
        (Codec::Hevc444, "hevc", "yuv444p", 2880, 1800),
    ] {
        let source = format!("color=size={width}x{height},format={pixel}");
        let mut command = std::process::Command::new("ffmpeg");
        command.args(["-nostdin", "-v", "error", "-f", "lavfi", "-i", &source]);
        command.args(["-tune", "zerolatency", "-bf", "0"]);
        if codec == Codec::H264 {
            command.args(["-c:v", "libx264"]);
        } else {
            command.args(["-c:v", "libx265", "-x265-params", "pools=2:log-level=error"]);
        }
        let output = command
            .args(["-frames:v", "1", "-preset", "ultrafast", "-f", format, "-"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut decoder = Decoder::with_size(false, codec, width, height)?;
        assert_eq!(decoder.decode(&output.stdout)?.size(), (width, height));
        let mut wrong = Decoder::with_size(false, codec, width, height + 2)?;
        assert!(wrong.decode(&output.stdout).is_err());
    }
    Ok(())
}
