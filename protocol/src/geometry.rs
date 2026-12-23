use anyhow::{Result, ensure};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub width: u16,
    pub height: u16,
    pub dpi: u16,
    /// Cuartos de vuelta respecto al panel en su posición natural.
    pub rotation: u8,
    /// Porcentaje de escala del escritorio, independiente de la densidad Android.
    pub scale: u16,
}

pub fn valid_size(width: u32, height: u32) -> bool {
    [width, height]
        .into_iter()
        .all(|n| (480..=4096).contains(&n) && n.is_multiple_of(2))
        && width * height <= 3840 * 2160
}

/// Modo físico de la salida del visor. La escala es un porcentaje de Plasma.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Panel {
    pub width: u16,
    pub height: u16,
    pub scale: u16,
    pub refresh_millihertz: u32,
}

impl Panel {
    pub const LEN: usize = 10;

    pub fn new(width: u32, height: u32, scale: u16, refresh_millihertz: u32) -> Result<Self> {
        ensure!(
            valid_size(width, height)
                && (100..=300).contains(&scale)
                && (24_000..=500_000).contains(&refresh_millihertz),
            "modo de pantalla no admitido"
        );
        Ok(Self {
            width: width as u16,
            height: height as u16,
            scale,
            refresh_millihertz,
        })
    }

    pub fn fps_limit(self) -> u8 {
        match self.refresh_millihertz {
            119_000.. => 120,
            59_000.. => 60,
            _ => 30,
        }
    }

    pub fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        bytes[..2].copy_from_slice(&self.width.to_be_bytes());
        bytes[2..4].copy_from_slice(&self.height.to_be_bytes());
        bytes[4..6].copy_from_slice(&self.scale.to_be_bytes());
        bytes[6..].copy_from_slice(&self.refresh_millihertz.to_be_bytes());
        bytes
    }

    pub fn decode(bytes: [u8; Self::LEN]) -> Result<Self> {
        let read = |i: usize| u16::from_be_bytes([bytes[i], bytes[i + 1]]);
        Self::new(
            read(0).into(),
            read(2).into(),
            read(4),
            u32::from_be_bytes(bytes[6..].try_into()?),
        )
    }
}

impl Geometry {
    pub const LEN: usize = 9;

    pub fn validate(self) -> Result<()> {
        ensure!(
            valid_size(self.width.into(), self.height.into())
                && self.rotation < 4
                && (72..=1200).contains(&self.dpi)
                && matches!(self.scale, 200 | 250 | 275),
            "geometría móvil no admitida"
        );
        Ok(())
    }

    pub fn panel(self) -> Result<Panel> {
        self.validate()?;
        Panel::new(self.width.into(), self.height.into(), self.scale, 60_000)
    }

    pub fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        for (chunk, value) in bytes.as_chunks_mut::<2>().0.iter_mut().zip([
            self.width,
            self.height,
            self.dpi,
            self.scale,
        ]) {
            chunk.copy_from_slice(&value.to_be_bytes());
        }
        bytes[8] = self.rotation;
        bytes
    }

    pub fn decode(bytes: [u8; Self::LEN]) -> Result<Self> {
        let read = |i: usize| u16::from_be_bytes([bytes[i], bytes[i + 1]]);
        let geometry = Self {
            width: read(0),
            height: read(2),
            dpi: read(4),
            scale: read(6),
            rotation: bytes[8],
        };
        geometry.validate()?;
        Ok(geometry)
    }
}

#[test]
fn laptop_modes() -> Result<()> {
    for (w, h, scale, hz, fps) in [
        (2880, 1800, 140, 120_000, 120),
        (1920, 1080, 100, 144_000, 120),
        (3840, 2160, 175, 59_940, 60),
        (1280, 720, 125, 30_000, 30),
    ] {
        let panel = Panel::new(w, h, scale, hz)?;
        assert_eq!(Panel::decode(panel.encode())?, panel);
        assert_eq!(panel.fps_limit(), fps);
    }
    for (w, h, scale, hz) in [
        (2881, 1800, 140, 120_000),
        (4096, 4096, 100, 60_000),
        (1920, 1080, 0, 60_000),
        (1920, 1080, 100, 0),
        (1920, 1080, 100, u32::MAX),
    ] {
        let panel = Panel {
            width: w,
            height: h,
            scale,
            refresh_millihertz: hz,
        };
        assert!(Panel::decode(panel.encode()).is_err());
    }
    Ok(())
}

#[test]
fn mobile_modes() {
    let phone = Geometry {
        width: 1440,
        height: 3120,
        rotation: 0,
        dpi: 600,
        scale: 250,
    };
    for mode in [
        phone,
        Geometry {
            width: 3120,
            height: 1440,
            rotation: 3,
            scale: 275,
            ..phone
        },
    ] {
        assert_eq!(Geometry::decode(mode.encode()).unwrap(), mode);
    }
    for invalid in [
        Geometry {
            width: 1439,
            ..phone
        },
        Geometry { height: 0, ..phone },
        Geometry {
            width: 4096,
            ..phone
        },
        Geometry {
            rotation: 4,
            ..phone
        },
        Geometry { dpi: 0, ..phone },
        Geometry { scale: 0, ..phone },
    ] {
        assert!(Geometry::decode(invalid.encode()).is_err());
    }
}
