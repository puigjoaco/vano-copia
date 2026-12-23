//! Importación de una superficie de KWin con modificador DRM en el contexto
//! CUDA de FFmpeg. El búfer de PipeWire no sale del hilo de captura.
use anyhow::{Context, Result, ensure};
use ffmpeg_sys_next as av;
use std::{ffi::c_void, fs::File, os::fd::AsRawFd, ptr::NonNull};

unsafe extern "C" {
    fn vano_dma_open(fd: i32, modifiers: *mut u64) -> *mut c_void;
    fn vano_dma_close(import: *mut c_void);
    fn vano_dma_copy(
        import: *mut c_void,
        fd: i32,
        pitch: i32,
        modifier: u64,
        output: *mut av::AVFrame,
    ) -> i32;
}

pub(crate) struct Import {
    raw: NonNull<c_void>,
    _device: File,
    modifiers: Box<[u64; 64]>,
}

impl Drop for Import {
    fn drop(&mut self) {
        // SAFETY: un único propietario y descriptor de render todavía abierto.
        unsafe { vano_dma_close(self.raw.as_ptr()) }
    }
}

impl Import {
    pub fn open() -> Result<Self> {
        let device = File::options()
            .read(true)
            .write(true)
            .open(crate::gpu::render_node("0x10de")?)?;
        let mut modifiers = Box::new([0; 64]);
        // SAFETY: la consulta escribe hasta 64 entradas y no retiene el vector.
        let raw =
            NonNull::new(unsafe { vano_dma_open(device.as_raw_fd(), modifiers.as_mut_ptr()) })
                .context("EGL y CUDA no ofrecieron modificadores NVIDIA")?;
        Ok(Self {
            raw,
            _device: device,
            modifiers,
        })
    }

    pub fn modifiers(&self) -> impl Iterator<Item = u64> + '_ {
        self.modifiers.iter().copied().take_while(|&m| m != 0)
    }

    // SAFETY: output es un AVFrame CUDA nuevo de FFmpeg, formato BGR0.
    pub unsafe fn copy(
        &self,
        fd: i32,
        pitch: i32,
        modifier: u64,
        output: *mut av::AVFrame,
    ) -> Result<()> {
        ensure!(
            fd >= 0 && self.modifiers().any(|m| m == modifier),
            "plano NVIDIA no negociado"
        );
        // Esperar la valla implícita del último escritor antes de leer.
        let mut fence = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: PipeWire retiene el único plano hasta terminar la copia
        // síncrona y el importador sigue vivo en este mismo hilo.
        unsafe {
            for _ in 0..3 {
                let n = libc::poll(&mut fence, 1, 50);
                if n == 1 && fence.revents == libc::POLLIN {
                    let error = vano_dma_copy(self.raw.as_ptr(), fd, pitch, modifier, output);
                    ensure!(error == 0, "importación EGL/CUDA: {error}");
                    return Ok(());
                }
                if n >= 0
                    || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                {
                    break;
                }
            }
        }
        anyhow::bail!("DMA aún en uso")
    }
}
