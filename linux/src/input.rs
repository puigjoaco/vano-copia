//! Coordenadas físicas del visor y estado de entrada de una sola conexión.
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use protocol::{Input, Kind};

/// Rectángulo realmente presentado en el búfer. Derecha e inferior exclusivos.
#[derive(Clone, Copy)]
pub(crate) struct Viewport {
    pub size: (u32, u32),
    pub bounds: [f32; 4],
}

impl Viewport {
    pub fn new(size: (u32, u32), video: (u32, u32)) -> Self {
        let (width, height) = size;
        let (native_w, native_h) = video;
        let bounds = if width >= native_w && height >= native_h {
            // Los bordes enteros conservan el texto nítido en ventanas impares.
            let x = (width - native_w) / 2;
            let y = (height - native_h) / 2;
            [
                x as f32,
                y as f32,
                (x + native_w) as f32,
                (y + native_h) as f32,
            ]
        } else {
            let (w, h) = (f64::from(width), f64::from(height));
            let (vw, vh) = (f64::from(native_w), f64::from(native_h));
            let x = ((w - h * vw / vh) / 2.).max(0.);
            let y = ((h - w * vh / vw) / 2.).max(0.);
            [x as f32, y as f32, (w - x) as f32, (h - y) as f32]
        };
        Self { size, bounds }
    }

    pub fn normalize(self, x: f64, y: f64) -> Option<(u16, u16)> {
        fn axis(value: f64, start: f32, end: f32) -> Option<u16> {
            let (start, end) = (f64::from(start), f64::from(end));
            if !(start..end).contains(&value) {
                return None;
            }
            // Primer y último índice entero dentro del intervalo semiabierto.
            let first = start.ceil();
            let last = end.ceil() - 1.0;
            if last <= first {
                return Some(0);
            }
            let fraction = ((value - first) / (last - first)).clamp(0.0, 1.0);
            Some((fraction * f64::from(u16::MAX)).round() as u16)
        }

        let [left, top, right, bottom] = self.bounds;
        Some((axis(x, left, right)?, axis(y, top, bottom)?))
    }
}

#[derive(Default)]
pub struct Controls {
    last_position: u64,
    edge: u64,
    deferred: Option<Input>,
    last_reliable: u64,
    renewed: Option<Instant>,
    held: BTreeSet<u16>,
    expired: BTreeSet<u16>,
}

type Injection = (u16, u16, Kind);

/// Una transición repetida no genera eventos ni renueva la autorización.
pub(crate) fn changed(held: &mut BTreeSet<u16>, kind: Kind) -> bool {
    match kind {
        Kind::Down(code) => held.insert(code),
        Kind::Up(code) => held.remove(&code),
        _ => true,
    }
}

impl Controls {
    /// Un error termina la sesión. Al cerrar, el dueño de la pantalla virtual
    /// libera todas las pulsaciones.
    pub fn tick(&mut self, now: Instant) -> Result<()> {
        if let Some(last) = self.renewed {
            ensure!(
                now.duration_since(last) < Duration::from_millis(500),
                "caducó la pulsación remota"
            );
        }
        Ok(())
    }

    /// Caducar el control aunque llegue un Hold tardío justo antes del
    /// siguiente tick. Se conservan las secuencias ya consumidas.
    pub fn expire_mobile(&mut self, now: Instant) -> bool {
        if self.tick(now).is_ok() {
            return false;
        }
        self.expired.append(&mut self.held);
        self.renewed = None;
        self.deferred = None;
        true
    }

    /// Si un movimiento adelantó a su pulsación o liberación, aplicarlo solo
    /// después de inyectar esa transición y antes de leer el siguiente evento.
    pub fn after_transition(&mut self) -> Option<(u16, u16)> {
        self.deferred
            .take_if(|m| m.after == self.edge)
            .map(|m| (m.x, m.y))
    }

    /// Los gestos llevan su propia posición aunque un datagrama los adelante.
    pub fn receive(&mut self, msg: Input, now: Instant) -> Result<Option<Injection>> {
        self.tick(now)?;
        if msg.kind == Kind::Move {
            if msg.sequence <= self.last_position || msg.after < self.edge {
                return Ok(None);
            }
            self.last_position = msg.sequence;
            if msg.after > self.edge {
                self.deferred = Some(msg);
                return Ok(None);
            }
        } else {
            if msg.sequence <= self.last_reliable {
                return Ok(None);
            }
            self.last_reliable = msg.sequence;
            if matches!(msg.kind, Kind::Surface(_)) {
                self.held.clear();
                self.expired.clear();
                self.deferred = None;
            }
            if msg.kind == Kind::Hold {
                if !self.held.is_empty() {
                    self.renewed = Some(now);
                }
                return Ok(None);
            }
            // El Up de una pulsación caducada sigue ordenando movimientos,
            // aunque la torre ya soltó el botón y no debe inyectarlo otra vez.
            let released = match msg.kind {
                Kind::Down(code) | Kind::Up(code) => self.expired.remove(&code),
                _ => false,
            };
            let inject = changed(&mut self.held, msg.kind);
            if !inject && !released {
                return Ok(None);
            }
            if self.held.is_empty() {
                self.renewed = None;
            } else {
                self.renewed.get_or_insert(now);
            }
            if msg.kind.orders_motion() {
                self.edge = msg.sequence;
                self.last_position = self.last_position.max(msg.sequence);
            }
            if !inject {
                return Ok(self.after_transition().map(|(x, y)| (x, y, Kind::Move)));
            }
        }
        Ok(Some((msg.x, msg.y, msg.kind)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::{Hold, Move};
    const DOWN: Kind = Kind::Down(protocol::LEFT);
    const UP: Kind = Kind::Up(protocol::LEFT);

    fn viewport(w: u32, h: u32) -> [f32; 4] {
        Viewport::new((w, h), (2560, 1440)).bounds
    }

    fn normalize(w: u32, h: u32, x: f64, y: f64) -> Option<(u16, u16)> {
        Viewport::new((w, h), (2560, 1440)).normalize(x, y)
    }

    #[test]
    fn native_video_fills_each_laptop_including_the_last_pixel() {
        for size @ (w, h) in [(2880, 1800), (1920, 1080)] {
            let view = Viewport::new(size, size);
            assert_eq!(view.bounds, [0., 0., w as f32, h as f32]);
            assert_eq!(view.normalize(0., 0.), Some((0, 0)));
            assert_eq!(
                view.normalize(f64::from(w - 1), f64::from(h - 1)),
                Some((65535, 65535))
            );
            assert_eq!(view.normalize(f64::from(w), 0.), None);
        }
        let small = Viewport::new((1920, 1080), (2880, 1800));
        assert_eq!(small.bounds, [96., 0., 1824., 1080.]);
        assert_eq!(small.normalize(95., 0.), None);
        assert_eq!(small.normalize(1823., 1079.), Some((65535, 65535)));
    }

    #[test]
    fn fullscreen_native_pixels_and_odd_extent() {
        for (w, h) in [(2880, 1800), (2881, 1801)] {
            assert_eq!(viewport(w, h), [160., 180., 2720., 1620.]);
            assert_eq!(normalize(w, h, 160., 180.), Some((0, 0)));
            assert_eq!(normalize(w, h, 2719., 1619.), Some((65535, 65535)));
            assert_eq!(normalize(w, h, 2720., 180.), None);
            assert_eq!(normalize(w, h, 160., 179.), None);
        }
    }

    #[test]
    fn chord_and_wheel_do_not_mask_an_expired_key() -> Result<()> {
        let mut c = Controls::default();
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        for (i, kind) in [
            Kind::Down(29),
            DOWN,
            Kind::Down(protocol::RIGHT),
            Kind::Down(46),
            Kind::Up(46),
            UP,
            Kind::Up(protocol::RIGHT),
        ]
        .into_iter()
        .enumerate()
        {
            assert!(c.receive(event((i + 1) as u64, kind), now)?.is_some());
        }
        c.receive(event(8, Hold), at(100))?;
        let motion = Input {
            after: 9,
            ..event(10, Move)
        };
        assert_eq!(c.receive(motion, at(150))?, None);
        assert_eq!(
            c.receive(event(9, Kind::Wheel(0, 30)), at(200))?,
            Some((9, 42, Kind::Wheel(0, 30)))
        );
        assert_eq!(c.after_transition(), Some((10, 42)));
        c.tick(at(599))?;
        assert!(c.receive(event(11, Kind::Up(29)), at(600)).is_err());
        Ok(())
    }

    #[test]
    fn physical_pixels_at_140_percent() {
        // 1280 × 720 lógicos a escala 1,4.
        let point = |x, y| normalize(1792, 1008, x, y);
        assert_eq!(point(0.0, 0.0), Some((0, 0)));
        assert_eq!(point(895.5, 503.5), Some((32768, 32768)));
        assert_eq!(point(1791.0, 1007.0), Some((65535, 65535)));
        assert_eq!(point(1791.9, 1007.9), Some((65535, 65535)));
        assert_eq!(point(1792.0, 0.0), None);
        assert_eq!(point(f64::NAN, 0.0), None);
        assert_eq!(normalize(0, 720, 0.0, 0.0), None);
        assert_eq!(normalize(1, 1, 0.5, 0.5), Some((0, 0)));
    }

    #[test]
    fn excludes_bars_on_both_axes() {
        assert_eq!(viewport(1920, 1200), [0.0, 60.0, 1920.0, 1140.0]);
        assert_eq!(normalize(1920, 1200, 0.0, 59.9), None);
        assert_eq!(normalize(1920, 1200, 0.0, 1140.0), None);
        assert_eq!(normalize(1920, 1200, 0.0, 1139.0), Some((0, 65535)));
        assert_eq!(viewport(1601, 720), [160.5, 0.0, 1440.5, 720.0]);
        assert_eq!(normalize(1601, 720, 160.0, 0.0), None);
        assert_eq!(normalize(1601, 720, 161.0, 0.0), Some((0, 0)));
        assert_eq!(normalize(1601, 720, 1439.0, 0.0), Some((65484, 0)));
        assert_eq!(normalize(1601, 720, 1440.0, 0.0), Some((65535, 0)));
        assert_eq!(normalize(1601, 720, 1440.5, 0.0), None);
    }

    fn event(sequence: u64, kind: Kind) -> Input {
        Input {
            sequence,
            after: 0,
            kind,
            x: sequence as u16,
            y: 42,
        }
    }

    #[test]
    fn mobile_hold_expires_once_and_late_input_cannot_revive_it() -> Result<()> {
        let mut c = Controls::default();
        let t = Instant::now();
        c.receive(event(1, DOWN), t)?;
        c.receive(event(2, Kind::Down(29)), t)?;
        assert!(!c.expire_mobile(t + Duration::from_millis(499)));
        let late = t + Duration::from_millis(500);
        assert!(c.expire_mobile(late));
        for (i, k) in [(3, Hold), (4, UP), (5, Kind::Up(29)), (1, DOWN)] {
            assert_eq!(c.receive(event(i, k), late)?, None);
        }
        assert!(!c.expire_mobile(late + Duration::from_secs(1)));
        c.receive(event(6, Kind::Surface(3)), late)?;
        assert_eq!(c.receive(event(7, DOWN), late)?, Some((7, 42, DOWN)));
        Ok(())
    }

    #[test]
    fn late_release_unblocks_motion_without_a_new_surface() -> Result<()> {
        let mut c = Controls::default();
        let t = Instant::now();
        c.receive(event(1, DOWN), t)?;
        let late = t + Duration::from_millis(520);
        assert!(c.expire_mobile(late));
        let motion = |seq| Input {
            after: 2,
            ..event(seq, Move)
        };
        assert_eq!(c.receive(motion(3), late)?, None);
        assert_eq!(c.receive(event(2, UP), late)?, Some((3, 42, Move)));
        assert_eq!(c.receive(motion(4), late)?, Some((4, 42, Move)));
        assert_eq!(c.receive(event(5, DOWN), late)?, Some((5, 42, DOWN)));
        assert_eq!(c.receive(event(6, UP), late)?, Some((6, 42, UP)));
        Ok(())
    }

    #[test]
    fn changing_surface_releases_keys_and_preserves_motion_order() -> Result<()> {
        let mut c = Controls::default();
        let now = Instant::now();
        c.receive(event(1, DOWN), now)?;
        c.receive(event(2, Kind::Surface(0)), now)?;
        c.tick(now + Duration::from_secs(1))?;
        c.receive(event(3, Kind::Surface(4)), now)?;
        assert_eq!(
            c.receive(
                Input {
                    after: 1,
                    ..event(4, Move)
                },
                now
            )?,
            None
        );
        assert_eq!(
            c.receive(
                Input {
                    after: 3,
                    ..event(5, Move)
                },
                now
            )?,
            Some((5, 42, Move))
        );
        Ok(())
    }

    #[test]
    fn later_motion_cannot_cancel_a_click_or_replay_old_positions() -> Result<()> {
        let now = Instant::now();
        let mut c = Controls::default();
        let mut send = |seq, kind| {
            let mut e = event(seq, kind);
            if kind == Move {
                e.after = match seq {
                    3 => 2,
                    5 | 6 => 4,
                    8 => 7,
                    _ => 0,
                };
            }
            c.receive(e, now)
        };
        assert_eq!(send(5, Move)?, None);
        assert_eq!(send(2, DOWN)?, Some((2, 42, DOWN)));
        assert_eq!(send(2, DOWN)?, None);
        assert_eq!(send(3, Move)?, None);
        assert_eq!(send(4, UP)?, Some((4, 42, UP)));
        assert_eq!(send(5, Move)?, None);
        assert_eq!(send(2, DOWN)?, None);
        assert_eq!(send(7, DOWN)?, Some((7, 42, DOWN)));
        assert_eq!(send(6, Move)?, None);
        assert_eq!(send(4, UP)?, None);
        assert_eq!(send(8, Move)?, Some((8, 42, Move)));
        Ok(())
    }

    #[test]
    fn motion_is_injected_only_after_its_button_transition() -> Result<()> {
        let mut c = Controls::default();
        let now = Instant::now();
        let motion = |n, after| Input {
            after,
            ..event(n, Move)
        };
        assert_eq!(c.receive(motion(3, 2), now)?, None);
        assert_eq!(c.receive(event(2, DOWN), now)?, Some((2, 42, DOWN)));
        assert_eq!(c.after_transition(), Some((3, 42)));
        assert_eq!(c.receive(motion(4, 2), now)?, Some((4, 42, Move)));
        // UP se retrasa. Mover aquí causaría un arrastre accidental.
        assert_eq!(c.receive(motion(6, 5), now)?, None);
        assert_eq!(c.receive(motion(7, 5), now)?, None);
        assert_eq!(c.after_transition(), None);
        assert_eq!(c.receive(event(5, UP), now)?, Some((5, 42, UP)));
        assert_eq!(c.after_transition(), Some((7, 42)));
        assert_eq!(c.after_transition(), None);
        assert_eq!(c.receive(motion(9, 8), now)?, None);
        assert_eq!(c.receive(event(8, DOWN), now)?, Some((8, 42, DOWN)));
        assert_eq!(c.after_transition(), Some((9, 42)));
        // El datagrama del arrastre adelanta a Mayús por el flujo fiable.
        assert_eq!(c.receive(motion(11, 10), now)?, None);
        c.receive(event(10, Kind::Down(42)), now)?;
        assert_eq!(c.after_transition(), Some((11, 42)));
        Ok(())
    }

    #[test]
    fn only_fresh_holds_renew_and_expiry_precedes_input() -> Result<()> {
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let mut c = Controls::default();
        c.receive(event(1, DOWN), now)?;
        assert_eq!(c.receive(event(2, Hold), at(100))?, None);
        assert_eq!(c.receive(event(2, Hold), at(200))?, None);
        assert_eq!(c.receive(event(3, DOWN), at(300))?, None);
        c.receive(event(4, Move), at(400))?;
        c.tick(at(599))?;
        for kind in [Hold, DOWN, UP, Move] {
            assert!(c.receive(event(5, kind), at(600)).is_err());
        }
        assert!(c.tick(at(600)).is_err());
        Ok(())
    }

    #[test]
    fn release_and_reconnection_leave_no_active_button() -> Result<()> {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        let mut c = Controls::default();
        c.receive(event(1, DOWN), now)?;
        c.receive(event(2, UP), now)?;
        assert_eq!(c.receive(event(3, Hold), now)?, None);
        c.tick(later)?;
        c.receive(event(4, DOWN), later)?;
        assert!(c.tick(later + Duration::from_millis(500)).is_err());
        let mut fresh = Controls::default();
        assert_eq!(fresh.receive(event(1, UP), later)?, None);
        assert_eq!(fresh.receive(event(2, DOWN), later)?, Some((2, 42, DOWN)));
        Ok(())
    }
}
