//! Panel táctil relativo. Todos los tiempos vienen del reloj monotónico de Android.

use protocol::{Kind, LEFT, RIGHT};
use std::collections::VecDeque;

#[cfg(test)]
mod tests;

const DOWN: i32 = 0;
const UP: i32 = 1;
const MOVE: i32 = 2;
const CANCEL: i32 = 3;
const TICK: i32 = 4;
const TAP_MS: u64 = 250;
const RIGHT_MS: u64 = 600;
const DECAY_MS: f64 = 320.;

type Output = (Kind, u16, u16);

#[derive(Clone, Copy, PartialEq)]
struct Point {
    x: f64,
    y: f64,
}

impl Point {
    fn minus(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }

    fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    fn times(self, factor: f64) -> Self {
        Self {
            x: self.x * factor,
            y: self.y * factor,
        }
    }
}

#[derive(Clone, Copy)]
struct Sample {
    point: Point,
    ms: u64,
}

#[derive(Clone, Copy)]
enum State {
    Idle,
    Pending {
        origin: Point,
        up: u64,
    },
    Contact {
        start: Sample,
        path: f64,
        second: bool,
    },
    Moving,
    Dragging,
    Scroll {
        origin: [f64; 2],
        seen: [bool; 2],
        sent: Option<f64>,
    },
    // Derecho ya enviado o gesto múltiple terminado.
    Consumed,
    Glide {
        start: u64,
        velocity: Point,
        elapsed: f64,
        duration: f64,
    },
}

pub struct Gesture {
    cursor: Point,
    video: Point,
    scroll_units: f64,
    slop: f64,
    double_slop: f64,
    double_ms: u64,
    state: State,
    // Durante un arrastre manda el primero. Los demás se preparan para el relevo.
    fingers: Vec<(i32, Point)>,
    history: VecDeque<Sample>,
}

impl Default for Gesture {
    fn default() -> Self {
        Self::new()
    }
}

impl Gesture {
    pub fn new() -> Self {
        Self {
            cursor: Point { x: 0.5, y: 0.5 },
            video: Point { x: 1., y: 1. },
            scroll_units: 16.,
            slop: 0.,
            double_slop: 0.,
            double_ms: 300,
            state: State::Idle,
            fingers: Vec::new(),
            history: VecDeque::new(),
        }
    }

    // Persistir solo las coordenadas normalizadas, nunca dedos, botones o inercia.
    pub fn packed_position(&self) -> i64 {
        let (x, y) = self.position();
        (i64::from(x) << 16) | i64::from(y)
    }

    pub fn restored(position: i64) -> Self {
        let mut pad = Self::new();
        if let Ok(packed) = u32::try_from(position) {
            pad.cursor.x = f64::from(packed >> 16) / f64::from(u16::MAX);
            pad.cursor.y = f64::from(packed & 0xffff) / f64::from(u16::MAX);
        }
        pad
    }

    pub fn set_desktop_scale(&mut self, percent: u16) {
        // La superficie y Virtual-Vano tienen el mismo tamaño físico incluso
        // al girar. Scroll usa dieciseisavos de píxel lógico de Plasma.
        self.scroll_units = 16. * 100. / f64::from(percent);
    }

    /// Enviar CANCEL antes de reconfigurar para entregar cualquier liberación.
    /// El tamaño es el del vídeo visible en píxeles, sin las bandas exteriores.
    pub fn configure(
        &mut self,
        width: f32,
        height: f32,
        slop: f32,
        double_slop: f32,
        double_ms: u64,
    ) {
        self.video = Point {
            x: width.max(1.) as f64,
            y: height.max(1.) as f64,
        };
        self.slop = slop.max(0.) as f64;
        self.double_slop = double_slop.max(0.) as f64;
        self.double_ms = double_ms;
    }

    pub fn position(&self) -> (u16, u16) {
        let axis = |v: f64| (v * u16::MAX as f64).round() as u16;
        (axis(self.cursor.x), axis(self.cursor.y))
    }

    /// 0 baja, 1 sube, 2 mueve un ID, 3 cancela todo, 4 avanza el reloj.
    pub fn event(&mut self, action: i32, id: i32, x: f32, y: f32, ms: u64) -> Vec<Output> {
        let mut out = Vec::new();
        let point = Point {
            x: x as f64,
            y: y as f64,
        };
        match action {
            CANCEL => {
                // Ni siquiera un plazo vencido debe causar un clic al perder el foco.
                if matches!(self.state, State::Dragging) {
                    out.push(self.at_cursor(Kind::Up(LEFT)));
                }
                self.stop_scroll(&mut out);
                self.state = State::Idle;
                self.fingers.clear();
                self.history.clear();
            }
            TICK => {
                self.resolve(ms, &mut out);
                self.glide(ms, &mut out);
            }
            DOWN if !self.fingers.iter().any(|&(key, _)| key == id) => {
                self.down(id, point, ms, &mut out);
            }
            MOVE | UP => {
                let Some(index) = self.fingers.iter().position(|&(key, _)| key == id) else {
                    return out;
                };
                self.resolve(ms, &mut out);
                let previous = std::mem::replace(&mut self.fingers[index].1, point);
                if matches!(self.state, State::Scroll { .. }) {
                    self.scroll(index, &mut out);
                } else if index == 0
                    && previous != point
                    && (action == MOVE || self.fingers.len() == 1)
                {
                    self.motion(previous, Sample { point, ms }, &mut out);
                }
                if action == UP {
                    self.stop_scroll(&mut out);
                    self.fingers.remove(index);
                    if self.fingers.is_empty() {
                        self.finish(ms, &mut out);
                    }
                }
            }
            _ => {}
        }
        out
    }

    fn at_cursor(&self, kind: Kind) -> Output {
        let (x, y) = self.position();
        (kind, x, y)
    }

    fn click(&self, button: u16, out: &mut Vec<Output>) {
        out.push(self.at_cursor(Kind::Down(button)));
        out.push(self.at_cursor(Kind::Up(button)));
    }

    // También se llama antes de procesar un contacto por si se retrasó el reloj.
    fn resolve(&mut self, ms: u64, out: &mut Vec<Output>) {
        match self.state {
            State::Pending { up, .. } if ms.saturating_sub(up) > self.double_ms => {
                self.click(LEFT, out);
                self.state = State::Idle;
            }
            State::Contact { start, second, .. } => {
                let held = ms.saturating_sub(start.ms);
                if second && held >= TAP_MS {
                    out.push(self.at_cursor(Kind::Down(LEFT)));
                    self.state = State::Dragging;
                } else if !second && held >= RIGHT_MS {
                    self.click(RIGHT, out);
                    self.state = State::Consumed;
                }
            }
            _ => {}
        }
    }

    fn down(&mut self, id: i32, point: Point, ms: u64, out: &mut Vec<Output>) {
        self.fingers.push((id, point));
        if self.fingers.len() > 1 {
            self.resolve(ms, out);
            if matches!(self.state, State::Contact { second: true, .. }) {
                self.click(LEFT, out);
            }
            if matches!(self.state, State::Contact { .. } | State::Moving) {
                self.state = State::Scroll {
                    origin: [self.fingers[0].1.y, point.y],
                    seen: [false; 2],
                    sent: None,
                };
            } else {
                self.stop_scroll(out);
            }
            return;
        }
        let mut second = false;
        if let State::Pending { origin, up } = self.state {
            // En el límite se admite el segundo si el simple sigue pendiente.
            second = ms.saturating_sub(up) <= self.double_ms
                && point.minus(origin).length() <= self.double_slop;
            if !second {
                self.click(LEFT, out);
            }
        }
        // Sustituir Glide aquí lo detiene en el último punto ya presentado.
        let start = Sample { point, ms };
        self.state = State::Contact {
            start,
            path: 0.,
            second,
        };
        self.history.clear();
        self.history.push_back(start);
    }

    fn scroll(&mut self, index: usize, out: &mut Vec<Output>) {
        let State::Scroll { origin, seen, sent } = &mut self.state else {
            return;
        };
        // Android entrega cada muestra ID por ID, también al levantar un dedo.
        seen[index] = true;
        if !seen[1 - index] {
            return;
        }
        *seen = [false; 2];
        let a = origin[0] - self.fingers[0].1.y;
        let b = origin[1] - self.fingers[1].1.y;
        if sent.is_none() && (a * b <= 0. || a.abs().min(b.abs()) <= self.slop / 4.) {
            return;
        }
        // Al subir los dedos avanza la página. Redondear el recorrido total
        // del punto medio para conservar las fracciones entre muestras.
        let total = ((a + b) * 0.5 * self.scroll_units).round();
        let previous = sent.unwrap_or(0.);
        let dy = (total - previous) as i16;
        if dy != 0 {
            *sent = Some(previous + f64::from(dy));
            out.push(self.at_cursor(Kind::Scroll(0, dy)));
        }
    }

    fn stop_scroll(&mut self, out: &mut Vec<Output>) {
        if let State::Scroll { sent, .. } = self.state {
            if sent.is_some() {
                out.push(self.at_cursor(Kind::ScrollStop));
            }
            self.state = State::Consumed;
        }
    }

    fn motion(&mut self, previous: Point, sample: Sample, out: &mut Vec<Output>) {
        let mut delta = sample.point.minus(previous);
        if matches!(
            self.state,
            State::Moving | State::Contact { second: false, .. }
        ) {
            self.record_motion(sample);
        }
        match &mut self.state {
            State::Contact {
                start,
                path,
                second,
            } => {
                *path += delta.length();
                delta = sample.point.minus(start.point);
                if delta.length() <= self.slop && *path < 3. * self.slop {
                    return;
                }
                // Recuperar el trayecto inicial completo al cruzar la tolerancia.
                self.state = if *second {
                    out.push(self.at_cursor(Kind::Down(LEFT)));
                    State::Dragging
                } else {
                    State::Moving
                };
            }
            State::Moving | State::Dragging => {}
            _ => return,
        }
        self.move_cursor(delta, out);
    }

    fn move_cursor(&mut self, delta: Point, out: &mut Vec<Output>) {
        let before = self.position();
        // Acumular sin redondear. Cada eje recorre un píxel visible por píxel táctil.
        self.cursor.x = (self.cursor.x + delta.x / self.video.x).clamp(0., 1.);
        self.cursor.y = (self.cursor.y + delta.y / self.video.y).clamp(0., 1.);
        if self.position() != before {
            out.push(self.at_cursor(Kind::Move));
        }
    }

    fn finish(&mut self, ms: u64, out: &mut Vec<Output>) {
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Contact { second: true, .. } => {
                self.click(LEFT, out);
                self.click(LEFT, out);
            }
            State::Contact { start, .. } if ms.saturating_sub(start.ms) < TAP_MS => {
                self.state = State::Pending {
                    origin: start.point,
                    up: ms,
                };
            }
            State::Dragging => out.push(self.at_cursor(Kind::Up(LEFT))),
            State::Moving => self.start_glide(ms),
            _ => {}
        }
    }

    fn record_motion(&mut self, sample: Sample) {
        if self
            .history
            .back()
            .is_some_and(|s| sample.ms.saturating_sub(s.ms) >= 50)
        {
            self.history.clear();
        }
        while self
            .history
            .front()
            .is_some_and(|s| sample.ms.saturating_sub(s.ms) > 70)
        {
            self.history.pop_front();
        }
        if self.history.back().is_some_and(|s| s.ms == sample.ms) {
            self.history.pop_back();
        }
        self.history.push_back(sample);
    }

    fn start_glide(&mut self, ms: u64) {
        let (Some(first), Some(last)) = (self.history.front(), self.history.back()) else {
            return;
        };
        let span = last.ms.saturating_sub(first.ms);
        if span < 8 || ms.saturating_sub(last.ms) >= 50 {
            return;
        }
        let velocity = last.point.minus(first.point).times(1. / span as f64);
        let speed = velocity.length(); // píxeles/ms
        if speed >= 0.300 {
            self.state = State::Glide {
                start: ms,
                velocity,
                elapsed: 0.,
                duration: (DECAY_MS * (speed / 0.035).ln()).min(1000.),
            };
        }
    }

    fn glide(&mut self, ms: u64, out: &mut Vec<Output>) {
        let State::Glide {
            start,
            velocity,
            elapsed,
            duration,
        } = &mut self.state
        else {
            return;
        };
        let next = (ms.saturating_sub(*start) as f64).min(*duration);
        if next <= *elapsed {
            return;
        }
        // Integral exacta de la velocidad exponencial entre dos instantes reales.
        let decay = |t: f64| (-t / DECAY_MS).exp();
        let delta = velocity.times(DECAY_MS * (decay(*elapsed) - decay(next)));
        *elapsed = next;
        if next >= *duration {
            self.state = State::Idle;
        }
        self.move_cursor(delta, out);
    }
}
