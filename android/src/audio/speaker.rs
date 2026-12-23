//! AAudio en un único hilo de escritura. Ningún callback cruza a JNI o Tokio.
use super::queue::{self, Queue};
use anyhow::{Result, ensure};
use std::ffi::{CString, c_char, c_void};
type Handle = *mut c_void;

#[link(name = "aaudio")]
unsafe extern "C" {
    fn AAudio_createStreamBuilder(builder: *mut Handle) -> i32;
    fn AAudioStreamBuilder_delete(builder: Handle) -> i32;
    fn AAudioStreamBuilder_setSampleRate(builder: Handle, rate: i32);
    fn AAudioStreamBuilder_setChannelCount(builder: Handle, channels: i32);
    fn AAudioStreamBuilder_setFormat(builder: Handle, format: i32);
    fn AAudioStreamBuilder_setPerformanceMode(builder: Handle, mode: i32);
    fn AAudioStreamBuilder_openStream(builder: Handle, stream: *mut Handle) -> i32;
    fn AAudioStream_close(stream: Handle) -> i32;
    fn AAudioStream_requestStart(stream: Handle) -> i32;
    fn AAudioStream_setBufferSizeInFrames(stream: Handle, frames: i32) -> i32;
    fn AAudioStream_getFramesPerBurst(stream: Handle) -> i32;
    fn AAudioStream_getFramesWritten(stream: Handle) -> i64;
    fn AAudioStream_getFramesRead(stream: Handle) -> i64;
    fn AAudioStream_getTimestamp(stream: Handle, clock: i32, frame: *mut i64, ns: *mut i64) -> i32;
    fn AAudioStream_getXRunCount(stream: Handle) -> i32;
    fn AAudioStream_write(stream: Handle, data: *const c_void, frames: i32, timeout_ns: i64)
    -> i32;
}
#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(level: i32, tag: *const c_char, text: *const c_char) -> i32;
}

pub fn log(text: String) {
    if let Ok(message) = CString::new(text) {
        // SAFETY: las cadenas terminadas en cero viven hasta el retorno.
        unsafe {
            __android_log_write(4, c"Vano".as_ptr(), message.as_ptr());
        }
    }
}

pub struct Speaker {
    handle: Handle,
    target: i64,
    burst: i32,
    queue: Queue,
}
impl Drop for Speaker {
    fn drop(&mut self) {
        // SAFETY: propietario único en el mismo hilo que terminó la última escritura.
        unsafe {
            AAudioStream_close(self.handle);
        }
    }
}

impl Speaker {
    pub fn open() -> Result<Self> {
        let mut builder = std::ptr::null_mut();
        let mut handle = std::ptr::null_mut();
        // SAFETY: los handles solo se usan al recibir éxito. El builder se
        // libera incluso si falla openStream y Speaker cubre los demás errores.
        unsafe {
            ensure!(
                AAudio_createStreamBuilder(&mut builder) == 0,
                "builder AAudio"
            );
            AAudioStreamBuilder_setSampleRate(builder, 48000);
            AAudioStreamBuilder_setChannelCount(builder, 2);
            AAudioStreamBuilder_setFormat(builder, 1); // PCM_I16
            AAudioStreamBuilder_setPerformanceMode(builder, 12); // LOW_LATENCY
            let result = AAudioStreamBuilder_openStream(builder, &mut handle);
            AAudioStreamBuilder_delete(builder);
            ensure!(result == 0, "abrir AAudio {result}");
            let burst = AAudioStream_getFramesPerBurst(handle);
            let mut stream = Self {
                handle,
                target: 0,
                burst,
                queue: Queue::Starting,
            };
            ensure!(burst > 0, "ciclo AAudio {burst}");
            stream.resize(queue::initial(burst))?;
            Ok(stream)
        }
    }

    pub fn start(self) -> Result<Self> {
        // SAFETY: flujo abierto y aún sin iniciar en el hilo de reproducción.
        unsafe {
            let prime = self.burst.clamp(480, 4800);
            let silence = vec![0i16; 2 * prime as usize];
            ensure!(
                AAudioStream_write(self.handle, silence.as_ptr().cast(), prime, 0) >= 0,
                "cebar AAudio"
            );
            ensure!(
                AAudioStream_requestStart(self.handle) == 0,
                "arrancar AAudio"
            );
            Ok(self)
        }
    }
    fn resize(&mut self, requested: i32) -> Result<()> {
        // SAFETY: flujo abierto y administrado por este hilo.
        let size = unsafe { AAudioStream_setBufferSizeInFrames(self.handle, requested) };
        ensure!(size > 0, "búfer AAudio {size}");
        self.target = i64::from((size.min(requested) - self.burst / 2).max(480));
        log(format!("AAudio burst={} buffer={size}", self.burst));
        Ok(())
    }

    pub fn period(&self, frames: usize) -> std::time::Duration {
        // SAFETY: ambos contadores pertenecen al mismo stream abierto.
        let depth = unsafe {
            AAudioStream_getFramesWritten(self.handle) - AAudioStream_getFramesRead(self.handle)
        };
        super::jitter::period(frames, depth, self.target)
    }

    pub fn underruns(&self) -> i32 {
        // SAFETY: el stream sigue abierto en este hilo.
        unsafe { AAudioStream_getXRunCount(self.handle) }
    }

    /// Plazo local estimado hasta la presentación de la primera muestra.
    pub fn write(&mut self, mut pcm: &[i16]) -> Result<Option<(i64, bool)>> {
        // SAFETY: escritura síncrona, dos muestras i16 por frame y handles
        // vivos. getTimestamp y clock_gettime usan CLOCK_MONOTONIC de Android.
        unsafe {
            let read = AAudioStream_getFramesRead(self.handle);
            if let Some(size) = self.queue.update(self.burst, read, self.underruns()) {
                // Si la ruta rechaza el nuevo tamaño conserva el anterior.
                let _ = self.resize(size);
            }
            let first = AAudioStream_getFramesWritten(self.handle);
            while !pcm.is_empty() {
                let frames = (pcm.len() / 2) as i32;
                let n = AAudioStream_write(self.handle, pcm.as_ptr().cast(), frames, 40_000_000);
                // AAUDIO_ERROR_DISCONNECTED al cambiar de dispositivo, o
                // ningún progreso dentro del plazo. Reabrir con audio fresco.
                if matches!(n, -899 | 0) {
                    return Ok(None);
                }
                ensure!(n > 0 && n <= frames, "escribir AAudio {n}");
                pcm = &pcm[(n * 2) as usize..];
            }
            let (mut frame, mut ns) = (0, 0);
            let mut now = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            if AAudioStream_getTimestamp(self.handle, libc::CLOCK_MONOTONIC, &mut frame, &mut ns)
                == 0
                && libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) == 0
            {
                let queue = (first - frame) * 1_000_000 / 48000;
                let delta = ns - now.tv_sec * 1_000_000_000 - now.tv_nsec;
                return Ok(Some((queue + delta / 1000, true)));
            }
            Ok(Some((
                (first - AAudioStream_getFramesRead(self.handle)) * 1_000_000 / 48000,
                false,
            )))
        }
    }
}
