//! Composición local. La torre recibe únicamente pulsaciones confirmadas.
use protocol::Kind::{self, Down, Up};
use std::collections::{BTreeSet, VecDeque};

const SHIFT: u16 = 42;
const CTRL: u16 = 29;
const MODIFIERS: [u16; 4] = [SHIFT, CTRL, 56, 125];

#[derive(Default)]
pub struct Keyboard {
    composing: String,
    // Longitudes, nunca el contenido anterior. El IME puede borrar en UTF-16.
    widths: VecDeque<usize>,
    modifiers: BTreeSet<u16>,
    // Estado al final de la cola. App::held solo incluye lo ya enviado.
    hardware: BTreeSet<u16>,
    queue: VecDeque<Vec<Kind>>,
    pub unicode: bool,
}

fn stroke(out: &mut Vec<Kind>, key: u16) {
    out.extend([Down(key), Up(key)]);
}

fn physical(c: char) -> Option<(u16, bool)> {
    for (base, plain, shifted) in [
        (2, "1234567890-=", "!@#$%^&*()_+"),
        (16, "qwertyuiop[]", "QWERTYUIOP{}"),
        (30, "asdfghjkl;'", "ASDFGHJKL:\""),
        (44, "zxcvbnm,./", "ZXCVBNM<>?"),
        (41, "`", "~"),
        (43, "\\", "|"),
        (57, " ", ""),
        (28, "\n", ""),
        (15, "\t", ""),
    ] {
        if let Some(i) = plain.find(c) {
            return Some((base + i as u16, false));
        }
        if let Some(i) = shifted.find(c) {
            return Some((base + i as u16, true));
        }
    }
    None
}

impl Keyboard {
    pub fn pointer_contact(&mut self) {
        // El siguiente clic puede enfocar otra aplicación.
        self.widths.clear();
    }

    pub fn pressed(&self, code: u16) -> bool {
        self.modifiers.contains(&code)
    }

    pub fn hardware(&mut self, scan: i32, down: bool) -> bool {
        // Teclado, bloque numérico y F13–F24. Excluir también botones y
        // controles multimedia aunque el dispositivo no los identifique.
        if !matches!(scan, 1..=111 | 117..=119 | 121..=139 | 179..=194) {
            return false;
        }
        let code = scan as u16;
        if down {
            if self.queue.len() >= 1024 || !self.hardware.insert(code) {
                return true;
            }
        } else if !self.hardware.remove(&code) {
            return true;
        }
        self.widths.clear();
        if !self.pressed(code) {
            self.queue
                .push_back(vec![if down { Down(code) } else { Up(code) }]);
        }
        true
    }

    pub fn key(&mut self, code: u16) {
        if self.queue.len() >= 1024 && !self.pressed(code) {
            return;
        }
        self.widths.clear();
        if MODIFIERS.contains(&code) {
            let event = if self.modifiers.insert(code) {
                Down(code)
            } else {
                self.modifiers.remove(&code);
                Up(code)
            };
            if !self.hardware.contains(&code) {
                self.queue.push_back(vec![event]);
            }
        } else if !self.hardware.contains(&code) {
            self.queue.push_back(vec![Down(code), Up(code)]);
        }
    }

    // El reloj de la UI reparte las ráfagas del IME sin cortar un carácter
    // entre pulsaciones ni exceder el límite de entrada de la torre.
    pub fn drain(&mut self) -> Vec<Kind> {
        let mut events = Vec::new();
        let mut symbol = false;
        while self
            .queue
            .front()
            .is_some_and(|q| events.len() + q.len() <= 48)
        {
            let next_symbol = matches!(self.queue[0][0], Kind::Text(_));
            // Hay una barrera EIS y otra Wayland por símbolo especial.
            if symbol && next_symbol {
                break;
            }
            symbol |= next_symbol;
            events.extend(self.queue.pop_front().unwrap());
        }
        events
    }

    pub fn edit(&mut self, op: i32, text: String, before: usize, after: usize) -> bool {
        if op == 6 {
            if self.hardware.contains(&47)
                || !self.edit(2, String::new(), 0, 0)
                || self.queue.len() >= 1024
            {
                return false;
            }
            self.widths.clear();
            self.queue.push_back(
                if self.pressed(CTRL)
                    || self.hardware.contains(&CTRL)
                    || self.hardware.contains(&97)
                {
                    vec![Down(47), Up(47)]
                } else {
                    vec![Down(CTRL), Down(47), Up(47), Up(CTRL)]
                },
            );
            return true;
        }
        if op == 2 && self.composing.is_empty() {
            return true;
        }
        let added = if op == 2 {
            self.composing.chars().count()
        } else {
            text.chars().count()
        };
        if self.queue.len() + before + after + added > 1024 {
            return false;
        }
        match op {
            0 => self.composing = text,
            1 | 2 => {
                let local = std::mem::take(&mut self.composing);
                let commit = if op == 1 { text } else { local };
                let modified = !self.modifiers.is_empty()
                    || self
                        .hardware
                        .iter()
                        .any(|k| matches!(k, 29 | 42 | 54 | 56 | 97 | 100 | 125 | 126));
                if commit.chars().any(|c| match physical(c) {
                    Some((code, _)) => self.hardware.contains(&code),
                    None => {
                        !self.unicode || c.is_control() || modified || !self.hardware.is_empty()
                    }
                }) {
                    return false;
                }
                for c in commit.chars() {
                    let mut out = Vec::new();
                    if let Some((code, shift)) = physical(c) {
                        let automatic = shift && !modified;
                        if automatic {
                            out.push(Down(SHIFT));
                        }
                        stroke(&mut out, code);
                        if automatic {
                            out.push(Up(SHIFT));
                        }
                    } else {
                        out.push(Kind::Text(c));
                    }
                    self.queue.push_back(out);
                    if self.widths.len() == 256 {
                        self.widths.pop_front();
                    }
                    self.widths.push_back(c.len_utf16());
                }
            }
            // Un retroceso físico puede editar la composición. En cambio,
            // deleteSurroundingText borra fuera del tramo en composición.
            5 if !self.composing.is_empty() => {
                self.composing.pop();
            }
            3..=5 => {
                if (before > 0 && self.hardware.contains(&14))
                    || (after > 0 && self.hardware.contains(&111))
                {
                    return false;
                }
                let mut n = before;
                while n > 0 {
                    self.queue.push_back(vec![Down(14), Up(14)]);
                    let units = self.widths.pop_back().unwrap_or(1);
                    n = n.saturating_sub(if op == 3 { units } else { 1 });
                }
                for _ in 0..after {
                    self.queue.push_back(vec![Down(111), Up(111)]);
                }
            }
            _ => return false,
        }
        true
    }
    pub fn cancel(&mut self) {
        *self = Self {
            unicode: self.unicode,
            ..Default::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ready() -> Keyboard {
        Keyboard {
            unicode: true,
            ..Default::default()
        }
    }

    #[test]
    fn physical_keys_repeat_on_the_host_and_never_toggle_the_toolbar() {
        let mut k = ready();
        for scan in [-1, 0, 113, 114, 115, 116, 158, 164, 212, 272, 65537] {
            assert!(!k.hardware(scan, true));
        }
        for code in [1, 29, 30, 42, 54, 56, 97, 100, 125, 126, 194] {
            let scan = i32::from(code);
            assert!(k.hardware(scan, true));
            assert!(k.hardware(scan, true));
            assert!(!k.pressed(code));
            assert!(!k.edit(1, "ñ".into(), 0, 0));
            k.hardware(scan, false);
            k.hardware(scan, false);
            assert_eq!(k.drain(), [Down(code), Up(code)]);
        }
    }

    #[test]
    fn release_only_the_last_owner_even_when_pasting_or_the_queue_is_full() {
        let mut k = ready();
        k.key(CTRL);
        k.hardware(29, true);
        k.key(CTRL);
        assert!(k.edit(6, String::new(), 0, 0));
        k.hardware(29, false);
        assert_eq!(k.drain(), [Down(CTRL), Down(47), Up(47), Up(CTRL)]);
        k.hardware(42, true);
        k.key(SHIFT);
        k.hardware(42, false);
        assert!(k.pressed(SHIFT));
        k.edit(1, "A".into(), 0, 0);
        k.key(SHIFT);
        assert_eq!(k.drain(), [Down(SHIFT), Down(30), Up(30), Up(SHIFT)]);
        k.hardware(30, true);
        assert!(!k.edit(1, "a".into(), 0, 0));
        assert!(k.edit(1, "b".repeat(1023), 0, 0));
        k.hardware(30, false);
        assert_eq!(k.queue.back().unwrap(), &[Up(30)]);
    }

    #[test]
    fn virtual_strokes_do_not_release_a_held_key() {
        let mut k = ready();
        for (code, op, before, after) in [(14, 5, 1, 0), (111, 4, 0, 1), (47, 6, 0, 0)] {
            k.hardware(code, true);
            assert!(!k.edit(op, String::new(), before, after));
            k.hardware(code, false);
            assert_eq!(k.drain(), [Down(code as u16), Up(code as u16)]);
        }
    }

    #[test]
    fn paste_finishes_composition_and_preserves_the_ctrl_button() {
        let mut k = ready();
        k.edit(0, "a".into(), 0, 0);
        assert!(k.edit(6, String::new(), 0, 0));
        assert_eq!(
            k.drain(),
            [Down(30), Up(30), Down(CTRL), Down(47), Up(47), Up(CTRL)]
        );
        k.key(CTRL);
        assert!(k.edit(6, String::new(), 0, 0));
        assert!(k.pressed(CTRL));
        k.key(CTRL);
        assert_eq!(k.drain(), [Down(CTRL), Down(47), Up(47), Up(CTRL)]);
    }

    #[test]
    fn composition_commits_once_in_order() {
        let mut k = ready();
        for word in ["ma", "man", "mañan", "mañana"] {
            assert!(k.edit(0, word.into(), 0, 0));
            assert!(k.drain().is_empty());
        }
        assert!(k.edit(1, "mañana".into(), 0, 0));
        k.edit(2, String::new(), 0, 0);
        assert_eq!(
            k.drain(),
            [
                Down(50),
                Up(50),
                Down(30),
                Up(30),
                Kind::Text('ñ'),
                Down(30),
                Up(30),
                Down(49),
                Up(49),
                Down(30),
                Up(30)
            ]
        );
        k.edit(0, "¿qué tal? pingüino 😀".into(), 0, 0);
        assert!(k.edit(2, String::new(), 0, 0));
        let symbols: String = (0..4)
            .flat_map(|_| k.drain())
            .filter_map(|e| match e {
                Kind::Text(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(symbols, "¿éü😀");
        k.edit(2, String::new(), 0, 0);
        assert!(k.drain().is_empty());
        k.edit(3, String::new(), 2, 0);
        assert_eq!(k.drain(), [Down(14), Up(14)]);
    }

    #[test]
    fn deletion_and_shortcuts() {
        let mut k = ready();
        for (op, n) in [(3, 1), (3, 2), (4, 1)] {
            k.edit(1, "😀".into(), 0, 0);
            k.edit(0, "a😀".into(), 0, 0);
            k.edit(op, String::new(), n, 0);
            assert_eq!(k.drain(), [Kind::Text('😀'), Down(14), Up(14)]);
            k.edit(5, String::new(), 1, 0);
            k.edit(2, String::new(), 0, 0);
            assert_eq!(k.drain(), [Down(30), Up(30)]);
        }
        k.key(CTRL);
        assert!(!k.edit(1, "á".into(), 0, 0));
        k.edit(1, "A".into(), 0, 0);
        k.key(CTRL);
        assert_eq!(k.drain(), [Down(CTRL), Down(30), Up(30), Up(CTRL)]);
    }

    #[test]
    fn ascii_only_never_sends_a_partial_word_or_a_shortcut() {
        let mut k = Keyboard::default();
        assert!(!k.edit(1, "mañana".into(), 0, 0));
        assert!(k.drain().is_empty());
        assert!(k.edit(1, "Hi".into(), 0, 0));
        assert_eq!(
            k.drain(),
            [Down(SHIFT), Down(35), Up(35), Up(SHIFT), Down(23), Up(23)]
        );
    }

    #[test]
    fn bounded_whole_strokes() {
        let mut k = ready();
        assert!(!k.edit(1, "😀".repeat(1025), 0, 0));
        assert!(k.edit(1, "A".repeat(100), 0, 0));
        let mut count = 0;
        loop {
            let batch = k.drain();
            if batch.is_empty() {
                break;
            }
            assert!(batch.len() <= 48);
            assert_eq!(batch.last(), Some(&Up(SHIFT)));
            count += batch.len() / 4;
        }
        assert_eq!(count, 100);
    }
}
