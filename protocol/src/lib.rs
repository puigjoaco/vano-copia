//! Vano 2. El perfil que sigue al saludo negocia la pantalla de cada cliente.
mod geometry;
pub use geometry::{Geometry, Panel, valid_size};
mod audio;
pub use audio::Audio;
pub mod jitter;

use anyhow::{Result, ensure};

/// Una unidad H.264 de cámara, o datos vacíos para borrar la imagen.
#[derive(Debug)]
pub struct CameraFrame {
    pub request: u32,
    pub rotation: u8,
    pub data: Vec<u8>,
}

pub const PAIR: &[u8] = b"vano-pair/2";
pub const DESKTOP: &[u8] = b"vano-desktop/2";
// Saludo de transporte compartido con el APK instalado. El tamaño histórico
// ya solo se aplica al patrón sintético.
pub const HELLO: &[u8] = b"2 2560x1440 cursor pointer keyboard";
/// Motivo del cierre QUIC 5 al salir de SDDM. Los visores anteriores
/// reanudan por el código aunque desconozcan el motivo.
pub const HANDOFF: &[u8] = b"traspaso";
pub const MAX_FRAME: usize = 4 * 1024 * 1024;
pub const INPUT_LEN: usize = 25;
/// Perfil separado del escritorio Linux y del patrón de laboratorio.
pub const MOBILE: [u8; 4] = [6, 3, 60, 45];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Hevc444,
    Hevc420,
    H264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Video {
    pub codec: Codec,
    pub fps: u8,
    pub mbps: u8,
}

impl Default for Video {
    fn default() -> Self {
        Self {
            codec: Codec::Hevc444,
            fps: 120,
            mbps: 100,
        }
    }
}

impl Video {
    pub fn encode(self) -> [u8; 3] {
        [
            match self.codec {
                Codec::Hevc444 => 1,
                Codec::H264 => 2,
                Codec::Hevc420 => 3,
            },
            self.fps,
            self.mbps,
        ]
    }

    pub fn decode([format, fps, mbps]: [u8; 3]) -> Result<Self> {
        let codec = match format {
            1 => Codec::Hevc444,
            2 => Codec::H264,
            3 => Codec::Hevc420,
            _ => anyhow::bail!("códec desconocido"),
        };
        ensure!(matches!(fps, 30 | 60 | 120), "se admiten 30, 60 o 120 fps");
        ensure!((10..=150).contains(&mbps), "tasa de 10 a 150 Mbps");
        Ok(Self { codec, fps, mbps })
    }
}

// Códigos físicos evdev. No se transmite el símbolo producido por la distribución.
pub const LEFT: u16 = 0x110;
pub const RIGHT: u16 = 0x111;
pub const MIDDLE: u16 = 0x112;

pub fn is_key(code: u16) -> bool {
    // Excluir KEY_RESERVED, BTN_* y los códigos fuera del espacio de EV_KEY.
    matches!(code, 1..=0xff | 0x160..=0x21f | 0x230..=0x2bf)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Move,
    Down(u16),
    Up(u16),
    Hold,
    /// Rueda en fracciones de 1/120 de un paso.
    Wheel(i16, i16),
    /// Panel táctil en dieciseisavos de píxel lógico.
    Scroll(i16, i16),
    ScrollStop,
    /// En Linux cambia solo la generación de audio. Cero silencia el monitor.
    /// En móvil también suspende el vídeo y cada superficie empieza por una clave.
    /// En móvil, x e y llevan el ancho y alto en píxeles. El prefijo de dos
    /// bytes de cada entrada indica la generación previa a aplicarla.
    Surface(u16),
    /// Un carácter confirmado que no existe en la distribución us.
    Text(char),
}

impl Kind {
    /// Los movimientos también deben esperar a los modificadores de un arrastre.
    pub fn orders_motion(self) -> bool {
        matches!(
            self,
            Self::Down(_)
                | Self::Up(_)
                | Self::Wheel(..)
                | Self::Scroll(..)
                | Self::Text(_)
                | Self::Surface(_)
        )
    }

    /// Una tecla por sí sola nunca recoloca el puntero.
    pub fn anchors_pointer(self) -> bool {
        match self {
            Self::Down(code) | Self::Up(code) => !is_key(code),
            Self::Wheel(..) | Self::Scroll(..) => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Input {
    pub sequence: u64,
    /// Para Move, secuencia de la última acción que ordena el movimiento o cero.
    pub after: u64,
    pub x: u16,
    pub y: u16,
    pub kind: Kind,
}

impl Input {
    pub fn encode(self) -> [u8; INPUT_LEN] {
        let (tag, a, b) = match self.kind {
            Kind::Move => (0, 0, 0),
            Kind::Down(code) => (1, code, 0),
            Kind::Up(code) => (2, code, 0),
            Kind::Hold => (3, 0, 0),
            Kind::Wheel(x, y) => (4, x as u16, y),
            Kind::Scroll(x, y) => (5, x as u16, y),
            Kind::ScrollStop => (6, 0, 0),
            Kind::Surface(id) => (7, id, 0),
            Kind::Text(c) => (8, (c as u32 >> 16) as u16, c as u32 as i16),
        };
        let mut buf = [0; INPUT_LEN];
        buf[..8].copy_from_slice(&self.sequence.to_be_bytes());
        buf[8..10].copy_from_slice(&self.x.to_be_bytes());
        buf[10..12].copy_from_slice(&self.y.to_be_bytes());
        buf[12] = tag;
        buf[13..21].copy_from_slice(&self.after.to_be_bytes());
        buf[21..23].copy_from_slice(&a.to_be_bytes());
        buf[23..].copy_from_slice(&b.to_be_bytes());
        buf
    }

    pub fn decode(buf: &[u8], datagram: bool) -> Result<Self> {
        ensure!(buf.len() == INPUT_LEN, "longitud de entrada inválida");
        let a = u16::from_be_bytes(buf[21..23].try_into()?);
        let b = i16::from_be_bytes(buf[23..].try_into()?);
        let valid = is_key(a) || matches!(a, LEFT | RIGHT | MIDDLE);
        let kind = match (buf[12], datagram) {
            (0, true) if (a, b) == (0, 0) => Kind::Move,
            (1, false) if valid && b == 0 => Kind::Down(a),
            (2, false) if valid && b == 0 => Kind::Up(a),
            (3, false) if (a, b) == (0, 0) => Kind::Hold,
            (4, false) if (a, b) != (0, 0) => Kind::Wheel(a as i16, b),
            (5, false) if (a, b) != (0, 0) => Kind::Scroll(a as i16, b),
            (6, false) if (a, b) == (0, 0) => Kind::ScrollStop,
            (7, false) if b == 0 => Kind::Surface(a),
            (8, false) => {
                let value = (u32::from(a) << 16) | u32::from(b as u16);
                let c = char::from_u32(value).ok_or_else(|| anyhow::anyhow!("Unicode inválido"))?;
                ensure!(!c.is_ascii() && !c.is_control(), "texto fuera de perfil");
                Kind::Text(c)
            }
            _ => anyhow::bail!("canal o tipo de entrada incorrecto"),
        };
        let sequence = u64::from_be_bytes(buf[..8].try_into()?);
        ensure!(sequence != 0, "secuencia inválida");
        let after = u64::from_be_bytes(buf[13..21].try_into()?);
        ensure!(
            after < sequence && (after == 0 || kind == Kind::Move),
            "transición inválida"
        );
        Ok(Self {
            sequence,
            after,
            x: u16::from_be_bytes(buf[8..10].try_into()?),
            y: u16::from_be_bytes(buf[10..12].try_into()?),
            kind,
        })
    }
}

#[test]
fn validates_channel_and_length() {
    for kind in [
        Kind::Move,
        Kind::Down(LEFT),
        Kind::Up(RIGHT),
        Kind::Down(MIDDLE),
        Kind::Down(29),
        Kind::Up(100),
        Kind::Hold,
        Kind::Wheel(-120, 15),
        Kind::Scroll(16, -3),
        Kind::ScrollStop,
        Kind::Surface(2),
        Kind::Text('ñ'),
        Kind::Text('😀'),
    ] {
        let input = Input {
            sequence: 42,
            after: if kind == Kind::Move { 40 } else { 0 },
            x: 0,
            y: 65535,
            kind,
        };
        let buf = input.encode();
        assert_eq!(Input::decode(&buf, kind == Kind::Move).unwrap(), input);
        assert!(Input::decode(&buf, kind != Kind::Move).is_err());
        let mut bad = buf;
        bad[13..21].copy_from_slice(&42u64.to_be_bytes());
        assert!(Input::decode(&bad, kind == Kind::Move).is_err());
        for n in 0..buf.len() {
            assert!(Input::decode(&buf[..n], false).is_err());
        }
    }
    for kind in [
        Kind::Down(0),
        Kind::Text('a'),
        Kind::Text('\u{85}'),
        Kind::Up(0x113),
        Kind::Up(0x220),
        Kind::Down(0x224),
        Kind::Down(u16::MAX),
        Kind::Scroll(0, 0),
    ] {
        let input = Input {
            sequence: 1,
            after: 0,
            x: 0,
            y: 0,
            kind,
        };
        assert!(Input::decode(&input.encode(), false).is_err());
    }
}

#[test]
fn video_profile() {
    let v = Video::default();
    assert_eq!(Video::decode(v.encode()).unwrap(), v);
    for bad in [[0, 60, 100], [1, 0, 100], [1, 60, 0], [2, 60, 151]] {
        assert!(Video::decode(bad).is_err());
    }
}
