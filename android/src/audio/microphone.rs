//! AAudio en el hilo de captura. Cada petición abre una entrada nueva.
use super::speaker::log;
use anyhow::{Result, ensure};
use std::{ffi::c_void, ptr, thread::sleep, time::Duration};
use transport::voice::Capture;

type Handle = *mut c_void;

#[link(name = "aaudio")]
unsafe extern "C" {
    fn AAudio_createStreamBuilder(builder: *mut Handle) -> i32;
    fn AAudioStreamBuilder_delete(builder: Handle) -> i32;
    fn AAudioStreamBuilder_setDirection(builder: Handle, direction: i32);
    fn AAudioStreamBuilder_setInputPreset(builder: Handle, preset: i32);
    fn AAudioStreamBuilder_setSampleRate(builder: Handle, rate: i32);
    fn AAudioStreamBuilder_setChannelCount(builder: Handle, channels: i32);
    fn AAudioStreamBuilder_setFormat(builder: Handle, format: i32);
    fn AAudioStreamBuilder_openStream(builder: Handle, stream: *mut Handle) -> i32;
    fn AAudioStream_requestStart(stream: Handle) -> i32;
    fn AAudioStream_read(stream: Handle, data: *mut c_void, frames: i32, timeout_ns: i64) -> i32;
    fn AAudioStream_close(stream: Handle) -> i32;
}

struct Microphone(Handle);

impl Drop for Microphone {
    fn drop(&mut self) {
        // SAFETY: un solo propietario, sin callbacks ni lecturas pendientes.
        unsafe { AAudioStream_close(self.0) };
    }
}

impl Microphone {
    fn open() -> Result<Self> {
        let mut builder = ptr::null_mut();
        let mut stream = ptr::null_mut();
        // SAFETY: liberar el builder incluso si falla la apertura. El formato
        // y los canales explícitos son obligatorios para que tenga éxito.
        unsafe {
            ensure!(
                AAudio_createStreamBuilder(&mut builder) == 0,
                "builder AAudio"
            );
            AAudioStreamBuilder_setDirection(builder, 1); // INPUT
            AAudioStreamBuilder_setInputPreset(builder, 7); // VOICE_COMMUNICATION
            AAudioStreamBuilder_setSampleRate(builder, 48000);
            AAudioStreamBuilder_setChannelCount(builder, 1);
            AAudioStreamBuilder_setFormat(builder, 1); // PCM_I16
            let result = AAudioStreamBuilder_openStream(builder, &mut stream);
            AAudioStreamBuilder_delete(builder);
            ensure!(result == 0, "abrir AAudio {result}");
        }
        Ok(Self(stream))
    }

    fn forward(self, output: &mut Capture, request: u16) -> Result<()> {
        // El foco puede perderse y volver durante la apertura o una lectura,
        // sin que cambie la petición de la torre.
        if output.requested() != request {
            return Ok(());
        }
        output.restart()?;
        // SAFETY: entrada abierta en este hilo y sin callbacks.
        let result = unsafe { AAudioStream_requestStart(self.0) };
        ensure!(result == 0, "iniciar AAudio {result}");
        let mut pcm = [0i16; 480];
        let mut samples = 0u64;
        while output.requested() == request {
            // SAFETY: una muestra i16 por cuadro, lectura síncrona de hasta 10 ms.
            let n = unsafe {
                AAudioStream_read(
                    self.0,
                    pcm.as_mut_ptr().cast(),
                    pcm.len() as i32,
                    10_000_000,
                )
            };
            ensure!(n >= 0 && n as usize <= pcm.len(), "leer AAudio {n}");
            if n > 0 {
                output.push(request, &pcm[..n as usize])?;
                samples += n as u64;
            }
        }
        log(format!("AAudio mic samples={samples}"));
        Ok(())
    }
}

pub fn capture(mut output: Capture) -> Result<()> {
    while !output.closed() {
        let request = output.requested();
        if request == 0 {
            sleep(Duration::from_millis(10));
        } else if Microphone::open()
            .and_then(|mic| mic.forward(&mut output, request))
            .is_err()
        {
            log("AAudio mic open_or_read_errors=1".into());
            sleep(Duration::from_millis(250));
        }
    }
    Ok(())
}
