//! Consultar el mismo nodo que usa el decodificador, sin depender de vainfo.
use anyhow::{Result, ensure};
use protocol::Codec;
use std::{fs::OpenOptions, os::fd::AsRawFd};

#[allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    dead_code
)]
mod va {
    include!(concat!(env!("OUT_DIR"), "/va.rs"));
}

pub const ALL: u8 = 7;
pub const CPU: u8 = 6; // HEVC 4:2:0 o H.264.
const ORDER: [(Codec, u8); 3] = [(Codec::Hevc444, 1), (Codec::Hevc420, 2), (Codec::H264, 4)];

pub fn select(mask: u8, host: Codec) -> Result<Codec> {
    ensure!(mask & !ALL == 0, "capacidades de vídeo inválidas");
    ORDER
        .iter()
        .skip_while(|(codec, _)| *codec != host)
        .find(|(_, bit)| mask & bit != 0)
        .map(|(codec, _)| *codec)
        .ok_or_else(|| anyhow::anyhow!("sin códec común, prueba --cpu"))
}

/// El anuncio de VA-API por sí solo no garantiza que FFmpeg pueda convertir
/// BGRA en VUYX y codificarlo como HEVC 4:4:4 de ocho bits.
pub fn host(requested: Codec) -> Result<Codec> {
    if media::gpu::prefers_nvidia() {
        return Ok(requested);
    }
    for (codec, _) in ORDER.into_iter().skip_while(|(c, _)| *c != requested) {
        match media::encoder::Encoder::probe_vaapi(codec) {
            Ok(()) => return Ok(codec),
            Err(error) => eprintln!("VA-API descartó {codec:?}: {error:#}"),
        }
    }
    anyhow::bail!("sin codificador VA-API compatible")
}

pub fn supported() -> Result<u8> {
    use va::*;
    let node = media::gpu::render_node("0x8086")?;
    let fd = OpenOptions::new().read(true).write(true).open(node)?;
    // SAFETY: el FD vive hasta después de vaTerminate. Consultamos el máximo
    // de entradas del mismo display y verificamos la longitud devuelta.
    unsafe {
        let display = vaGetDisplayDRM(fd.as_raw_fd());
        let (mut major, mut minor) = (0, 0);
        ensure!(!display.is_null(), "sin dispositivo VA-API");
        if vaInitialize(display, &mut major, &mut minor) != 0 {
            vaTerminate(display);
            anyhow::bail!("no se pudo iniciar VA-API")
        }
        let max = vaMaxNumEntrypoints(display);
        let mut mask = 0;
        if (1..=1024).contains(&max) {
            let mut entries = vec![0; max as usize];
            for (profile, bit) in [
                (VAProfileHEVCMain444, 1),
                (VAProfileHEVCMain, 2),
                (VAProfileH264High, 4),
            ] {
                let mut count = 0;
                if vaQueryConfigEntrypoints(display, profile, entries.as_mut_ptr(), &mut count) == 0
                    && (0..=max).contains(&count)
                    && entries[..count as usize].contains(&VAEntrypointVLD)
                {
                    mask |= bit;
                }
            }
        }
        vaTerminate(display);
        ensure!(mask != 0, "sin perfil VA-API de decodificación");
        Ok(mask)
    }
}

#[test]
#[ignore = "requiere VA-API Intel"]
fn va_profiles() -> Result<()> {
    let mask = supported()?;
    eprintln!(
        "VA-API VLD {mask:03b}, preferido {:?}",
        select(mask, Codec::Hevc444)?
    );
    Ok(())
}

#[test]
fn priority_and_forced_h264() -> Result<()> {
    use Codec::*;
    for (mask, codec) in [(7, Hevc444), (6, Hevc420), (4, H264), (2, Hevc420)] {
        assert_eq!(select(mask, Hevc444)?, codec);
    }
    assert_eq!(select(7, H264)?, H264);
    assert_eq!(select(7, Hevc420)?, Hevc420);
    assert_eq!(select(5, Hevc420)?, H264);
    assert!(select(1, Hevc420).is_err());
    assert!(select(1, H264).is_err());
    assert!(select(0, Hevc444).is_err());
    assert!(select(9, Hevc444).is_err());
    Ok(())
}
