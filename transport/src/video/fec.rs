//! /4. Todos los fragmentos repiten el encabezado para poder perder también
//! el primero. Datos en orden, luego paridad. Cada columna del intercalado
//! pertenece a un único grupo RS. Nunca se mezclan dos unidades de acceso.
use anyhow::{Result, ensure};
use reed_solomon_erasure::galois_8::ReedSolomon;

const PAYLOAD: usize = 1100;
pub(super) const HEADER: usize = 16;
pub(super) const MAX_PACKET: usize = HEADER + PAYLOAD;
const MAX_PARITY: usize = 256 * 1024;
const GROUP: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Frame {
    pub id: u32,
    pub surface: u16,
    pub key: bool,
    pub len: usize,
    pub percent: u8,
}

impl Frame {
    fn layout(self) -> Layout {
        let mut count = self.len.div_ceil(PAYLOAD);
        if self.percent > 0 {
            // Evitar perder una referencia por una sola baja en un cuadro
            // pequeño. Con 5, 10 o 16 datos cabe un mínimo de 1, 2 o 3
            // reparaciones al 21 %. Con 17 caben 4 al 24 %, aun redondeando.
            count = count.max(match self.len {
                ..128 => 1,
                128..1024 => 5,
                1024..2048 => 10,
                _ if self.percent < 24 => 16,
                _ => 17,
            });
        }
        let width = self.len.div_ceil(count);
        let parity = (self.len * self.percent as usize / 100).min(MAX_PARITY) / width;
        Layout {
            count,
            width,
            parity,
            groups: count.div_ceil(GROUP),
        }
    }

    fn header(self) -> Vec<u8> {
        let mut out = vec![0, 0, self.key as u8, self.percent];
        out.extend(self.id.to_be_bytes());
        out.extend(self.surface.to_be_bytes());
        out.extend((self.len as u32).to_be_bytes());
        out
    }

    pub fn parse(packet: &[u8]) -> Result<(Self, usize, &[u8])> {
        ensure!(
            (HEADER + 1..=MAX_PACKET).contains(&packet.len()),
            "tamaño de fragmento"
        );
        let frame = Self {
            id: u32::from_be_bytes(packet[4..8].try_into()?),
            surface: u16::from_be_bytes(packet[8..10].try_into()?),
            key: packet[2] != 0,
            len: u32::from_be_bytes(packet[10..14].try_into()?) as usize,
            percent: packet[3],
        };
        ensure!(
            packet[..2] == [0, 0]
                && packet[2] <= 1
                && (1..super::KEY).contains(&frame.id)
                && frame.percent <= 25
                && (1..=protocol::MAX_FRAME).contains(&frame.len),
            "cabecera de vídeo"
        );
        let index = u16::from_be_bytes(packet[14..16].try_into()?) as usize;
        let layout = frame.layout();
        ensure!(index < layout.count + layout.parity, "índice de vídeo");
        let size = if index + 1 == layout.count {
            frame.len - index * layout.width
        } else {
            layout.width
        };
        ensure!(packet.len() == HEADER + size, "carga de vídeo");
        Ok((frame, index, &packet[HEADER..]))
    }

    pub fn packets(self, data: &[u8]) -> Result<Vec<Vec<u8>>> {
        ensure!(
            data.len() == self.len
                && (1..=protocol::MAX_FRAME).contains(&self.len)
                && self.percent <= 25
                && (1..super::KEY).contains(&self.id),
            "cuadro fuera de límite"
        );
        let Layout {
            count,
            width,
            parity,
            groups,
        } = self.layout();
        let header = self.header();
        let packet = |index: usize, bytes: &[u8]| {
            let mut buf = Vec::with_capacity(HEADER + width);
            buf.extend(&header);
            buf.extend((index as u16).to_be_bytes());
            buf.extend(bytes);
            buf
        };
        let mut packets = Vec::with_capacity(count + parity);
        packets.extend(data.chunks(width).enumerate().map(|(i, b)| packet(i, b)));
        if parity != 0 {
            let mut repair = vec![vec![0; width]; parity];
            let mut tail = packets[count - 1][HEADER..].to_vec();
            tail.resize(width, 0);
            for group in 0..groups.min(parity) {
                let input: Vec<_> = (group..count)
                    .step_by(groups)
                    .map(|i| {
                        if i + 1 == count {
                            tail.as_slice()
                        } else {
                            &packets[i][HEADER..]
                        }
                    })
                    .collect();
                let mut output: Vec<_> = repair[group..].iter_mut().step_by(groups).collect();
                ReedSolomon::new(input.len(), output.len())
                    .and_then(|rs| rs.encode_sep(&input, &mut output))
                    .map_err(anyhow::Error::msg)?;
            }
            packets.extend(repair.iter().enumerate().map(|(i, b)| packet(count + i, b)));
        }
        Ok(packets)
    }
}

struct Layout {
    count: usize,
    width: usize,
    parity: usize,
    groups: usize,
}

pub(super) struct Assembly {
    pub frame: Frame,
    parts: Vec<Option<Vec<u8>>>,
    needed: Vec<usize>,
    remaining: usize,
}

impl Assembly {
    pub fn new(frame: Frame) -> Self {
        let Layout {
            count,
            parity,
            groups,
            ..
        } = frame.layout();
        Self {
            frame,
            parts: vec![None; count + parity],
            needed: (0..groups).map(|g| (count - g).div_ceil(groups)).collect(),
            remaining: count,
        }
    }

    /// Después de parse, con los mismos metadatos. Un duplicado o una
    /// columna ya completa no da crédito a las demás.
    pub fn insert(&mut self, index: usize, bytes: &[u8]) {
        let Layout {
            count,
            width,
            groups,
            ..
        } = self.frame.layout();
        let group = if index < count { index } else { index - count } % groups;
        if self.needed[group] > 0 && self.parts[index].is_none() {
            let part = self.parts[index].insert(bytes.to_vec());
            part.resize(width, 0);
            self.needed[group] -= 1;
            self.remaining -= 1;
        }
    }

    pub fn complete(&self) -> bool {
        self.remaining == 0
    }

    pub fn finish(mut self) -> Result<Vec<u8>> {
        ensure!(self.complete(), "faltan fragmentos");
        let Layout { count, groups, .. } = self.frame.layout();
        for group in 0..groups {
            let indices = || (group..count).step_by(groups);
            if indices().all(|i| self.parts[i].is_some()) {
                continue;
            }
            let k = indices().len();
            let mut shards: Vec<_> = indices()
                .chain((count + group..self.parts.len()).step_by(groups))
                .map(|i| self.parts[i].take())
                .collect();
            ReedSolomon::new(k, shards.len() - k)
                .and_then(|rs| rs.reconstruct_data(&mut shards))
                .map_err(anyhow::Error::msg)?;
            for (i, part) in indices().zip(shards) {
                self.parts[i] = part;
            }
        }
        let mut out = Vec::with_capacity(self.frame.len);
        for part in self.parts.into_iter().take(count).flatten() {
            out.extend(&part[..part.len().min(self.frame.len - out.len())]);
        }
        ensure!(out.len() == self.frame.len, "cuadro incompleto");
        Ok(out)
    }
}
