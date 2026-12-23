//! Prueba de medios en equipos sin una ruta UDP compartida. Solo genera un
//! patrón. La entrada nunca se entrega al portal ni al inyector.
use crate::display::Probe;
use anyhow::{Result, ensure};
use media::{
    decoder::{Backend, Decoder},
    encoder::{Encoder, HEIGHT, ROW, WIDTH},
};
use std::io::{self, Read, Write};

pub fn generate(video: protocol::Video) -> Result<()> {
    let mut enc = Encoder::new(video)?;
    let mut pixels = vec![0; ROW * HEIGHT];
    let mut output = io::stdout().lock();
    output.write_all(&video.encode())?;
    for i in 0..120 {
        pixels[..100 * ROW].fill(if i % 2 == 0 { 0 } else { 255 });
        let picture = enc.encode(&pixels, ROW)?;
        output.write_all(&(picture.data.len() as u32).to_be_bytes())?;
        output.write_all(&picture.data)?;
    }
    Ok(())
}

pub fn decoder(cpu: bool, codec: protocol::Codec) -> Result<(Decoder, Option<Probe>)> {
    if !cpu && media::gpu::prefers_nvidia() {
        let decoder = Decoder::open(Backend::Nvdec, codec, WIDTH as u32, HEIGHT as u32)?;
        return Ok((decoder, None));
    }
    Ok((
        Decoder::new(!cpu, codec)?,
        (!cpu).then(Probe::new).transpose()?,
    ))
}

pub fn check(cpu: bool) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut profile = [0; 3];
    input.read_exact(&mut profile)?;
    let (mut decoder, mut probe) = decoder(cpu, protocol::Video::decode(profile)?.codec)?;
    let mut previous = None;
    let mut decode = std::time::Duration::ZERO;
    for i in 0..120 {
        let mut size = [0; 4];
        input.read_exact(&mut size)?;
        let len = u32::from_be_bytes(size) as usize;
        ensure!(
            (1..=protocol::MAX_FRAME).contains(&len),
            "longitud fuera de límites"
        );
        let mut packet = vec![0; len];
        input.read_exact(&mut packet)?;
        let picture = decoder.decode(&packet)?;
        decode += picture.elapsed;
        if let Some(probe) = &mut probe {
            ensure!(
                probe.light(&picture)? == (i % 2 == 1),
                "franja incorrecta en Vulkan en cuadro {i}"
            );
        }
        let sample = picture.sample()?;
        ensure!(
            sample.light == (i % 2 == 1) && previous != Some(sample.digest),
            "muestra dañada en cuadro {i}"
        );
        previous = Some(sample.digest);
    }
    if probe.is_some() {
        eprintln!("Importación VA-API → Vulkan confirmada");
    }
    eprintln!(
        "120 cuadros verificados, 119 cambios, media de decodificación {} µs",
        decode.as_micros() / 120
    );
    Ok(())
}
