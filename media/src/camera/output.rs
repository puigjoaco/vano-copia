use super::*;
use crate::decoder::Decoder;
use protocol::CameraFrame;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    sync::Mutex,
    thread,
};
use tokio::sync::{mpsc, watch};
const FRAME: usize = (W * H * 3 / 2) as usize;
const PERIOD: Duration = Duration::from_nanos(1_000_000_000 / 30);

fn limit_range(y: &mut [u8], uv: &mut [u8]) {
    for value in y {
        *value = (16 + (u16::from(*value) * 219 + 127) / 255) as u8;
    }
    for value in uv {
        // 128 + (c - 128) * 224 / 255, con numerador positivo para redondear.
        *value = ((128 * (255 - 224) + u16::from(*value) * 224 + 127) / 255) as u8;
    }
}

// Al arrancar o perder las referencias, los cuadros dependientes no sirven.
// La ventana 00 00 01 también reconoce el prefijo Annex B de cuatro bytes.
fn independent(bytes: &[u8]) -> bool {
    let mut sps = false;
    let mut pps = false;
    for nal in bytes.windows(4).filter(|w| w.starts_with(&[0, 0, 1])) {
        match nal[3] & 31 {
            7 => sps = true,
            8 if sps => pps = true,
            1..=4 => return false,
            5 => return pps,
            _ => {}
        }
    }
    false
}

pub(super) struct Picture {
    decoder: Option<Decoder>,
    pub(super) pixels: Vec<u8>,
    last: Option<Instant>,
}

impl Picture {
    fn clear(&mut self) {
        self.decoder = None;
        self.last = None;
        self.pixels[..(W * H) as usize].fill(16);
        self.pixels[(W * H) as usize..].fill(128);
    }

    pub(super) fn black() -> Self {
        let mut this = Self {
            decoder: None,
            pixels: vec![0; FRAME],
            last: None,
        };
        this.clear();
        this
    }

    pub(super) fn update(&mut self, bytes: &[u8]) -> Result<bool> {
        if self.decoder.is_none() {
            if !independent(bytes) {
                return Ok(false);
            }
            self.decoder = Some(Decoder::with_size(
                false,
                protocol::Codec::H264,
                W as u32,
                H as u32,
            )?);
        }
        let Some((frame, full_range)) = self.decoder.as_mut().unwrap().decode_camera(bytes)? else {
            return Ok(false);
        };
        // SAFETY: el decodificador de CPU validó el trazado I420 y el área
        // visible. El préstamo mantiene vivos los tres planos hasta copiar.
        unsafe {
            let n = av::av_image_copy_to_buffer(
                self.pixels.as_mut_ptr(),
                FRAME as i32,
                frame.data.as_ptr().cast(),
                frame.linesize.as_ptr(),
                AV_PIX_FMT_YUV420P,
                W,
                H,
                1,
            );
            ensure!(n == FRAME as i32, "cuadro de cámara incompleto");
        }
        if full_range {
            let (y, uv) = self.pixels.split_at_mut((W * H) as usize);
            limit_range(y, uv);
        }
        self.last = Some(Instant::now());
        Ok(true)
    }

    fn receive(
        &mut self,
        request: u32,
        frames: &mut mpsc::Receiver<CameraFrame>,
        scratch: &mut [u8],
    ) {
        for _ in 0..frames.len() {
            let Ok(frame) = frames.try_recv() else { break };
            if frame.request != request {
                continue;
            }
            if frame.data.is_empty() {
                self.clear();
                continue;
            }
            match self.update(&frame.data) {
                Ok(true) if frame.rotation != 0 => {
                    scratch.copy_from_slice(&self.pixels);
                    rotate(scratch, &mut self.pixels, frame.rotation);
                }
                Ok(_) => {}
                Err(error) => {
                    eprintln!("Cuadro de cámara descartado: {error:#}");
                    self.clear();
                }
            }
        }
        if self
            .last
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(250))
        {
            self.clear();
        }
    }
}

// Un teléfono vertical ocupa 360×480 centrados sin estirar la imagen.
fn rotate(src: &[u8], dst: &mut [u8], rotation: u8) {
    let mut start = 0;
    for (w, h, black) in [(640, 480, 16), (320, 240, 128), (320, 240, 128)] {
        let plane = &mut dst[start..start + w * h];
        let input = &src[start..start + w * h];
        start += w * h;
        if rotation == 2 {
            for (out, pixel) in plane.iter_mut().zip(input.iter().rev()) {
                *out = *pixel;
            }
            continue;
        }
        let width = h * 3 / 4;
        plane.fill(black);
        for y in 0..h {
            for x in 0..width {
                let (u, v) = if rotation == 1 {
                    (y * 4 / 3, h - 1 - x * 4 / 3)
                } else {
                    (w - 1 - y * 4 / 3, x * 4 / 3)
                };
                plane[y * w + (w - width) / 2 + x] = input[v * w + u];
            }
        }
    }
}

unsafe extern "C" {
    fn vano_camera_init(fd: i32) -> i32;
    fn vano_camera_event(fd: i32) -> i32;
}

fn open() -> Result<fs::File> {
    // Comprobar la identidad en cada intento, también tras una renumeración.
    ensure!(
        fs::read_to_string("/sys/devices/virtual/video4linux/video10/name")?.trim() == "Vano",
        "falta la cámara virtual Vano"
    );
    let device = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open("/dev/video10")?;
    let fd = device.as_raw_fd();
    // SAFETY: el descriptor prestado sigue abierto durante los ioctl.
    if unsafe { vano_camera_init(fd) } < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(device)
}

pub fn source(
    demand: watch::Sender<u32>,
    frames: mpsc::Receiver<CameraFrame>,
    notify: impl FnOnce(),
) {
    // Serializar el cierre al reconectar.
    static OUTPUT: Mutex<()> = Mutex::new(());
    let _guard = OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    serve(demand, frames, notify, open, |file| {
        // SAFETY: el File sigue abierto y no bloquea al vaciar eventos.
        unsafe { vano_camera_event(file.as_raw_fd()) }
    });
}

fn serve<D: Write>(
    demand: watch::Sender<u32>,
    mut frames: mpsc::Receiver<CameraFrame>,
    notify: impl FnOnce(),
    mut open: impl FnMut() -> Result<D>,
    mut event: impl FnMut(&D) -> i32,
) {
    let mut warning = Some(notify);
    let mut generation = 0;
    let mut delay = Duration::from_millis(250);
    while !demand.is_closed() && !frames.is_closed() {
        let result = open()
            .and_then(|device| publish(device, &mut event, &demand, &mut frames, &mut generation));
        let Err(error) = result else { return };
        demand.send_replace(0);
        if let Some(notify) = warning.take() {
            eprintln!("Cámara Vano no disponible: {error:#}");
            notify();
        }
        // El cierre interrumpe también la espera por un dispositivo ausente.
        let until = Instant::now() + delay;
        while Instant::now() < until && !demand.is_closed() && !frames.is_closed() {
            thread::sleep(PERIOD);
        }
        delay = (delay * 2).min(Duration::from_secs(2));
    }
}

fn publish<D: Write>(
    mut device: D,
    event: &mut impl FnMut(&D) -> i32,
    demand: &watch::Sender<u32>,
    frames: &mut mpsc::Receiver<CameraFrame>,
    generation: &mut u32,
) -> Result<()> {
    let mut image = Picture::black();
    let mut scratch = vec![0; FRAME];
    let write = |device: &mut D, pixels: &[u8]| -> Result<()> {
        ensure!(
            device.write(pixels)? == FRAME,
            "salida de cámara incompleta"
        );
        Ok(())
    };
    let mut request = 0;
    let mut next = Instant::now();
    // El controlador anuncia CAPTURE después de la primera escritura.
    write(&mut device, &image.pixels)?;
    while !demand.is_closed() && !frames.is_closed() {
        match event(&device) {
            0 => {}
            1 => {
                *generation = generation.wrapping_add(1).max(1);
                request = *generation;
                image.clear();
                demand.send_replace(request);
            }
            2 => {
                request = 0;
                demand.send_replace(0);
                image.clear();
                write(&mut device, &image.pixels)?;
            }
            _ => return Err(std::io::Error::last_os_error().into()),
        }
        if request != 0 {
            image.receive(request, frames, &mut scratch);
            write(&mut device, &image.pixels)?;
        }
        next = (next + PERIOD).max(Instant::now());
        thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    image.clear();
    write(&mut device, &image.pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_device_and_reopen_after_failure_renew_demand() {
        let (demand, current) = watch::channel(0);
        let (tx, frames) = mpsc::channel(1);
        let mut sender = Some(tx);
        let mut warnings = 0;
        let mut opens = 0;
        let mut events = [1, -1, 1, 2, 0].into_iter();
        let mut seen = Vec::new();
        serve(
            demand,
            frames,
            || warnings += 1,
            || {
                opens += 1;
                assert_eq!(*current.borrow(), 0);
                ensure!(opens > 1, "dispositivo ausente");
                Ok(Vec::new())
            },
            |file| {
                seen.push(*current.borrow());
                let event = events.next().unwrap();
                if event == 1 {
                    assert_eq!(file.len(), FRAME);
                    assert_eq!(file, &Picture::black().pixels);
                }
                if event == 0 {
                    sender.take();
                }
                event
            },
        );
        assert_eq!((opens, warnings), (3, 1));
        assert_eq!(seen, [0, 1, 0, 2, 0]);
    }

    #[test]
    fn rango_limitado_redondea_luma_y_croma() {
        let mut y = [0, 1, 127, 128, 254, 255];
        let mut uv = [0, 1, 127, 128, 129, 254, 255];
        limit_range(&mut y, &mut uv);
        assert_eq!(y, [16, 17, 125, 126, 234, 235]);
        assert_eq!(uv, [16, 16, 127, 128, 129, 239, 240]);
    }

    #[test]
    #[ignore = "requiere ffmpeg con libx264"]
    fn h264_a_yu12_segun_el_rango_del_cuadro() -> Result<()> {
        let mut image = Picture::black();
        for (range, expected) in [("pc", [126, 16, 240]), ("tv", [128, 0, 255])] {
            let src = format!("nullsrc=s=640x480,geq=lum=128:cb=0:cr=255,setparams=range={range}");
            let output = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-f", "lavfi", "-i", &src])
                .args([
                    "-frames:v",
                    "1",
                    "-c:v",
                    "libx264",
                    "-qp",
                    "0",
                    "-tune",
                    "zerolatency",
                ])
                .args([
                    "-colorspace",
                    "smpte170m",
                    "-color_range",
                    range,
                    "-f",
                    "h264",
                    "-",
                ])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(image.update(&output.stdout)?);
            let (y, uv) = image.pixels.split_at((W * H) as usize);
            let (u, v) = uv.split_at(uv.len() / 2);
            for (plane, value) in [y, u, v].into_iter().zip(expected) {
                assert!(
                    plane.iter().all(|&p| p == value),
                    "{range}: {} != {value}",
                    plane[0]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn arranque_tardio_espera_parametros_e_idr() {
        let mut image = Picture::black();
        let sps = [0, 0, 0, 1, 0x67, 42];
        let pps = [0, 0, 1, 0x68, 43];
        let idr = [0, 0, 1, 0x65, 44];
        let delta = [0, 0, 1, 0x41, 45];
        assert!(independent(&[&sps[..], &pps, &idr].concat()));
        for data in [
            delta.to_vec(),
            idr.to_vec(),
            [pps, idr].concat(),
            [&sps[..], &idr].concat(),
            [&sps[..], &pps, &delta].concat(),
            [&sps[..], &pps].concat(),
        ] {
            assert!(!image.update(&data).unwrap());
            assert_black(&image);
        }
    }

    #[test]
    #[ignore = "requiere ffmpeg con libx264"]
    fn conserva_referencias_si_el_sps_anuncia_reordenamiento() -> Result<()> {
        // Un solo IDR, sin cuadros B, pero con retardo anunciado en el SPS.
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=640x480",
                "-frames:v",
                "1",
                "-c:v",
                "libx264",
                "-bf",
                "2",
                "-f",
                "h264",
                "-",
            ])
            .output()?;
        ensure!(output.status.success());
        let mut image = Picture::black();
        for _ in 0..3 {
            if image.update(&output.stdout)? {
                return Ok(());
            }
            assert!(image.decoder.is_some());
        }
        anyhow::bail!("sin imagen tras el retardo del SPS")
    }

    #[test]
    fn rotations_preserve_the_center_and_pad_portrait() {
        let mut src = vec![127; FRAME];
        src[0] = 40;
        src[640 * 479] = 70;
        src[639] = 95;
        let mut dst = vec![0; FRAME];
        rotate(&src, &mut dst, 1);
        assert_eq!((dst[0], dst[140], dst[640 * 480]), (16, 70, 128));
        rotate(&src, &mut dst, 3);
        assert_eq!(dst[140], 95);
        rotate(&src, &mut dst, 2);
        assert_eq!(dst[640 * 480 - 1], 40);
    }
    fn assert_black(image: &Picture) {
        let (y, uv) = image.pixels.split_at((W * H) as usize);
        assert!(y.iter().all(|&v| v == 16) && uv.iter().all(|&v| v == 128));
        assert!(image.last.is_none() && image.decoder.is_none());
    }

    #[test]
    fn vacia_imagen_y_referencias_al_silenciar_caducar_o_fallar() -> Result<()> {
        for case in 0..3 {
            let (out, mut frames) = mpsc::channel(2);
            let mut image = Picture {
                decoder: Some(Decoder::with_size(
                    false,
                    protocol::Codec::H264,
                    W as u32,
                    H as u32,
                )?),
                pixels: vec![215; FRAME],
                last: Some(Instant::now()),
            };
            match case {
                0 => out.try_send(CameraFrame {
                    request: 1,
                    rotation: 0,
                    data: vec![],
                })?,
                1 => image.last = Some(Instant::now() - Duration::from_millis(251)),
                _ => out.try_send(CameraFrame {
                    request: 1,
                    rotation: 0,
                    data: vec![0],
                })?,
            }
            image.receive(1, &mut frames, &mut vec![0; FRAME]);
            assert_black(&image);
        }
        Ok(())
    }
}
