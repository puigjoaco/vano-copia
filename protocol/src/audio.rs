//! La secuencia también es reloj de muestras, un bloque de 480 por canal.
use anyhow::{Result, ensure};
pub struct Audio<'a> {
    pub surface: u16,
    pub index: u32,
    pub age_us: u16,
    pub payload: &'a [u8],
}

impl<'a> Audio<'a> {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + self.payload.len());
        out.extend(self.surface.to_be_bytes());
        out.extend(self.index.to_be_bytes());
        out.extend(self.age_us.to_be_bytes());
        out.extend(self.payload);
        out
    }
    pub fn decode(data: &'a [u8]) -> Result<Self> {
        ensure!((9..=1008).contains(&data.len()), "tamaño Opus");
        let surface = u16::from_be_bytes(data[..2].try_into()?);
        ensure!(surface >= 2, "audio sin superficie");
        Ok(Self {
            surface,
            index: u32::from_be_bytes(data[2..6].try_into()?),
            age_us: u16::from_be_bytes(data[6..8].try_into()?),
            payload: &data[8..],
        })
    }
}

#[test]
fn packet_bounds_and_epoch() {
    let mut data = Audio {
        surface: 3,
        index: 456789,
        age_us: 345,
        payload: &[7; 1000],
    }
    .encode();
    let parsed = Audio::decode(&data).unwrap();
    assert_eq!(
        (parsed.surface, parsed.index, parsed.age_us),
        (3, 456789, 345)
    );
    assert_eq!(parsed.payload, &[7; 1000]);
    for n in 0..9 {
        assert!(Audio::decode(&data[..n]).is_err());
    }
    data.push(0);
    assert!(Audio::decode(&data).is_err());
    data[1] = 0;
    assert!(Audio::decode(&data[..9]).is_err());
}
