//! DMA-BUF lineal de KWin. El búfer vuelve al compositor solo después
//! de sincronizar y copiar todos los píxeles a memoria del codificador.
use crate::encoder::Encoder;
use anyhow::{Context, Result, ensure};
use pipewire::{
    spa::{
        self,
        param::ParamType,
        pod::{Object, Pod, Property, Value, serialize::PodSerializer},
        utils::SpaTypes,
    },
    stream::Stream,
};
use std::io::{Cursor, Error};

pub const DAMAGE_BYTES: usize = size_of::<[spa::sys::spa_meta_region; 16]>();

pub fn request(stream: &Stream, dma: bool) -> Result<()> {
    let damage = Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(
                spa::sys::SPA_PARAM_META_type,
                Value::Id(spa::utils::Id(spa::sys::SPA_META_VideoDamage)),
            ),
            Property::new(
                spa::sys::SPA_PARAM_META_size,
                Value::Int(DAMAGE_BYTES as i32),
            ),
        ],
    };
    let meta = PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(damage))
        .map_err(|e| anyhow::anyhow!("metadatos de daño: {e:?}"))?
        .0
        .into_inner();
    let damage = Pod::from_bytes(&meta).context("metadatos de daño")?;
    if !dma {
        stream.update_params(&mut [damage])?;
        return Ok(());
    }
    let obj = Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![Property::new(
            spa::sys::SPA_PARAM_BUFFERS_dataType,
            Value::Int(1 << spa::sys::SPA_DATA_DmaBuf),
        )],
    };
    let bytes = PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(obj))
        .map_err(|e| anyhow::anyhow!("búfer DMA: {e:?}"))?
        .0
        .into_inner();
    let buffers = Pod::from_bytes(&bytes).context("parámetros DMA")?;
    if stream.update_params(&mut [buffers, damage]).is_err() {
        // El tipo de memoria es obligatorio, los metadatos son opcionales.
        stream.update_params(&mut [buffers])?;
    }
    Ok(())
}

#[derive(Debug)]
pub struct Unavailable;
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DMA-BUF no disponible")
    }
}

pub fn copy(
    enc: &mut Encoder,
    data: &spa::buffer::Data,
    stride: usize,
    height: usize,
) -> Result<()> {
    let mut staged = Ok(());
    read(data, stride, height, |pixels| {
        staged = enc.stage(Some((pixels, stride)))
    })
    .context(Unavailable)?;
    staged
}

fn read(
    data: &spa::buffer::Data,
    stride: usize,
    height: usize,
    copy: impl FnOnce(&[u8]),
) -> Result<()> {
    let fd = data.fd();
    let len = stride.checked_mul(height).context("Tamaño DMA")?;
    ensure!(
        fd >= 0
            && data.as_raw().mapoffset == 0
            && data.chunk().offset() == 0
            && (1..=64 * 1024 * 1024).contains(&len),
        "Plano DMA inválido"
    );
    let sync = |flags: u64| -> Result<()> {
        // DMA_BUF_IOCTL_SYNC de linux/dma-buf.h, acceso de solo lectura.
        let cmd = libc::_IOW::<u64>(b'b' as u32, 0);
        // SAFETY: descriptor prestado por el búfer, argumento __u64 vivo.
        for _ in 0..4 {
            if unsafe { libc::ioctl(fd, cmd, &flags) } == 0 {
                return Ok(());
            }
            let e = Error::last_os_error();
            if !matches!(e.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) {
                return Err(e.into());
            }
        }
        anyhow::bail!("DMA ocupado")
    };
    // SAFETY: KWin conserva el almacenamiento hasta devolver el búfer.
    // Validamos longitud y modificador lineal antes de exponer la vista
    // inmutable. stage realiza una copia y no conserva ninguna referencia.
    unsafe {
        ensure!(
            libc::lseek(fd, 0, libc::SEEK_END) >= len as i64,
            "DMA incompleto"
        );
        libc::lseek(fd, 0, libc::SEEK_SET);
        let ptr = libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd,
            0,
        );
        if ptr == libc::MAP_FAILED {
            return Err(Error::last_os_error().into());
        }
        if ptr.is_null() {
            libc::munmap(ptr, len);
            anyhow::bail!("Dirección DMA nula");
        }
        let result = sync(1).and_then(|_| {
            copy(std::slice::from_raw_parts(ptr.cast::<u8>(), len));
            sync(1 | 4)
        });
        libc::munmap(ptr, len);
        result
    }
}
