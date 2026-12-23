use super::fec::{Assembly, Frame};
use anyhow::{Result, ensure};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const GRACE: Duration = Duration::from_millis(16);
// El flujo fiable puede adelantar a los últimos 8 KiB encolados en Quinn.
// Un datagrama del cuadro siguiente sí prueba que el emisor ya pasó de largo.
const IDLE: Duration = Duration::from_millis(180);
pub(super) const KEY_TIME: Duration = Duration::from_secs(4);
pub(super) const DELTA_TIME: Duration = Duration::from_millis(300);

/// Secuencia por conexión. Una P depende de la inmediatamente anterior
/// en la misma superficie. Una IDR puede saltar cualquier hueco.
#[derive(Default)]
pub(super) struct Chain {
    through: u32,
    pub(super) key: u32,
    surface: Option<u16>,
    pending: BTreeMap<u32, (Instant, Assembly)>,
    gap: Option<Instant>,
    announced: u32,
}

pub(super) enum Action {
    Wait(Option<Instant>),
    Deliver(Frame, Vec<u8>, Duration),
    Refresh(u32),
}

impl Chain {
    // La confirmación fiable no es necesaria para entregar. Permite detectar
    // incluso la pérdida de TODOS los paquetes del último cambio estático.
    pub fn announce(&mut self, id: u32, key: bool) {
        if key || self.surface.is_some() || self.announced > self.through {
            self.announced = self.announced.max(id);
        }
    }

    pub fn insert(&mut self, packet: &[u8], now: Instant) -> Result<()> {
        let (frame, index, bytes) = Frame::parse(packet)?;
        if frame.id <= self.through {
            return Ok(());
        }
        if frame.key && !self.pending.contains_key(&frame.id) {
            self.key = frame.id;
            self.through = frame.id - 1;
            self.pending
                .retain(|&id, (_, unit)| id >= frame.id && unit.frame.surface == frame.surface);
            self.surface = Some(frame.surface);
            self.gap = None;
        }
        if self.surface.is_none() {
            return Ok(());
        }
        if self.surface != Some(frame.surface) || frame.id - self.through > 3 {
            self.announced = self.announced.max(frame.id);
            return Ok(());
        }
        let (_, unit) = self
            .pending
            .entry(frame.id)
            .or_insert_with(|| (now, Assembly::new(frame)));
        ensure!(unit.frame == frame, "fragmentos incompatibles");
        unit.insert(index, bytes);
        Ok(())
    }

    pub fn break_chain(&mut self) -> Action {
        self.through = self
            .through
            .max(self.announced)
            .max(self.pending.last_key_value().map_or(0, |(&id, _)| id));
        self.pending.clear();
        self.surface = None;
        self.gap = None;
        Action::Refresh(self.through)
    }

    pub fn expired(&self, id: u32) -> bool {
        self.surface.is_some() && id >= self.key
    }

    pub fn poll(&mut self, now: Instant) -> Result<Action> {
        let next = self.through + 1;
        let current = self.pending.get(&next);
        let mut deadline = current
            .map(|(start, unit)| *start + if unit.frame.key { KEY_TIME } else { DELTA_TIME });
        let newer = self
            .pending
            .last_key_value()
            .is_some_and(|(&id, _)| id > next);
        if newer || self.announced >= next {
            let due = now + if newer { GRACE } else { IDLE };
            let grace = self.gap.map_or(due, |d| d.min(due));
            self.gap = Some(grace);
            deadline = Some(deadline.map_or(grace, |d| d.min(grace)));
        }
        if deadline.is_some_and(|d| now >= d) {
            return Ok(self.break_chain());
        }
        if current.is_some_and(|(_, unit)| unit.complete()) {
            let (start, unit) = self.pending.remove(&next).unwrap();
            self.through = next;
            self.gap = None;
            return Ok(Action::Deliver(unit.frame, unit.finish()?, now - start));
        }
        Ok(Action::Wait(deadline))
    }
}
