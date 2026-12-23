//! Bloques de 10 ms. Los plazos avanzan con el altavoz, no con la llegada de UDP.
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub struct Block {
    pub index: u32,
    pub received: Instant,
    pub age_us: u16,
    pub payload: Vec<u8>,
}

const MIN: usize = 2;
const MAX: usize = 8;

pub struct Buffer {
    blocks: BTreeMap<u32, Block>,
    head: Option<u32>,
    waiting: u32,
    pub target: usize,
    stable: u16,
    pub missing: u32,
    pub skipped: u32,
    pub evicted: u32,
    overflow: bool,
}

impl Default for Buffer {
    fn default() -> Self {
        Self {
            blocks: BTreeMap::new(),
            head: None,
            waiting: 0,
            target: 3,
            stable: 0,
            missing: 0,
            skipped: 0,
            evicted: 0,
            overflow: false,
        }
    }
}

impl Buffer {
    // El altavoz sigue abierto. Al volver, esperar la reserva inicial desde
    // el audio actual en lugar de subir el retardo por cada bloque de silencio.
    pub fn interrupt(&mut self) {
        self.blocks.clear();
        self.head = None;
        self.overflow = false;
        self.waiting = 0;
        self.target = Self::default().target;
        self.stable = 0;
    }

    pub fn insert(&mut self, block: Block) {
        if self.head.is_some_and(|n| block.index < n) {
            return;
        }
        self.blocks.entry(block.index).or_insert(block);
        if self.blocks.len() > MAX + 4 {
            self.blocks.pop_first();
            self.evicted = self.evicted.saturating_add(1);
            self.overflow = true;
            // Con reproducción en curso el salto se cuenta al avanzar head.
            if self.head.is_none() {
                self.skipped = self.skipped.saturating_add(1);
            }
        }
    }

    pub fn ready(&self) -> bool {
        self.head.is_some() || self.blocks.len() >= self.target
    }

    /// Tras un hueco, el siguiente paquete Opus puede llevar la reparación
    /// del anterior. No lo consumimos hasta su propio turno.
    pub fn following(&self) -> Option<&[u8]> {
        self.blocks.get(&self.head?).map(|b| b.payload.as_slice())
    }

    /// Si la ruta se alarga de golpe, no dar por perdido el bloque en vuelo.
    /// Al volver los datos, descontar los huecos que ya cubrió el PLC.
    pub fn pull_or_wait(&mut self) -> (Option<Block>, usize) {
        if let Some((&first, _)) = self.blocks.first_key_value() {
            if let Some(head) = &mut self.head {
                *head += self.waiting.min(first.saturating_sub(*head));
            }
            self.waiting = 0;
        } else {
            self.waiting = self.waiting.saturating_add(1);
        }
        let wait = self.waiting != 0;
        if let Some((&first, _)) = self.blocks.first_key_value() {
            let n = self.head.get_or_insert(first);
            // Una escritura larga al altavoz acumula bloques contiguos. El
            // reloj ya va a recuperarlos, adelantar head consumiría audio futuro.
            if first.saturating_sub(*n) > MAX as u32 {
                // Hay un hueco mayor que la reserva al regresar el enlace.
                while self.blocks.len() > self.target {
                    self.blocks.pop_first();
                }
                let next = *self.blocks.first_key_value().unwrap().0;
                self.skipped = self.skipped.saturating_add(next.saturating_sub(*n));
                *n = next;
            } else if self.overflow && first > *n {
                // La cola expulsó audio pendiente. Pedir PLC por él deja
                // la cola llena y cada llegada expulsa el siguiente bloque.
                self.skipped = self.skipped.saturating_add(first - *n);
                *n = first;
            }
            self.overflow = false;
        }
        let n = self.head.expect("prebuffer");
        let depth = self.blocks.len();
        let block = self.blocks.remove(&n);
        if !wait {
            self.head = Some(n.wrapping_add(1));
        }
        if block.is_some() {
            self.stable += 1;
            if self.stable >= 500 {
                self.target = self.target.saturating_sub(1).max(MIN);
                self.stable = 0;
            }
        } else {
            self.stable = 0;
            self.missing += 1;
            self.target = (self.target + 1).min(MAX);
        }
        // Corregir la deriva de los relojes en pasos de hasta el 1 %.
        let frames = if depth < self.target {
            485
        } else if depth > self.target + 1 {
            475
        } else {
            480
        };
        (block, frames)
    }
}

/// Realimentación del reloj del dispositivo. La reserva crece si el DAC
/// va más lento, así que esperamos un poco más. Se corrige 1/64 del error
/// en cada escritura con un límite de 100 µs para suavizar las ráfagas.
pub fn period(frames: usize, queued: i64, target: i64) -> Duration {
    let error = queued.saturating_sub(target).clamp(-480, 480);
    let correction = (error * 1_000_000_000 / (48000 * 64)).clamp(-100_000, 100_000);
    Duration::from_nanos((frames as i64 * 1_000_000_000 / 48000 + correction) as u64)
}

// Interpolación estéreo. Un bloque de Opus siempre representa 480 muestras por canal.
pub fn adjust<'a>(input: &'a [i16; 960], n: usize, out: &'a mut [i16; 970]) -> &'a [i16] {
    if n == 480 {
        return input;
    }
    for (i, pair) in out[..n * 2].as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let pos = i * 480;
        let left = pos / n;
        let mix = (pos % n) as i32;
        for channel in 0..2 {
            let a = i32::from(input[left * 2 + channel]);
            let b = i32::from(input[(left + 1).min(479) * 2 + channel]);
            pair[channel] = (a + (b - a) * mix / n as i32) as i16;
        }
    }
    &out[..n * 2]
}

#[cfg(test)]
mod tests {
    use super::*;
    fn push(q: &mut Buffer, index: u32) {
        q.insert(Block {
            index,
            received: Instant::now(),
            age_us: 5,
            payload: vec![0],
        });
    }

    #[test]
    fn reorder_duplicates_loss_and_recovery() {
        let mut q = Buffer::default();
        for i in [2, 1, 2] {
            push(&mut q, i)
        }
        assert!(!q.ready());
        push(&mut q, 0);
        assert!(q.ready());
        for i in 0..3 {
            let block = q.pull_or_wait().0.unwrap();
            assert_eq!(block.index, i);
            assert_eq!(block.payload, [0]);
            assert_eq!(block.age_us, 5);
            assert!(block.received <= Instant::now());
        }
        push(&mut q, 1);
        push(&mut q, 4);
        assert!(q.pull_or_wait().0.is_none());
        assert_eq!((q.target, q.missing), (4, 1));
        assert_eq!(q.pull_or_wait().0.unwrap().index, 4);
        for i in 5..1005 {
            push(&mut q, i);
            assert_eq!(q.pull_or_wait().0.unwrap().index, i);
        }
        assert_eq!(q.target, MIN);
        for _ in 0..12 {
            assert!(q.pull_or_wait().0.is_none());
        }
        assert_eq!(q.target, MAX);
        for i in 2000..2100 {
            push(&mut q, i)
        }
        assert!(q.blocks.len() <= 12);
        assert_eq!(q.pull_or_wait().0.unwrap().index, 2092);
        assert_eq!(q.skipped, 2092 - 1017);
    }

    #[test]
    fn increased_delay_and_lost_datagrams_only_use_plc_once() {
        for lost in [0, 2, 6] {
            let mut q = Buffer::default();
            for i in 0..3 {
                push(&mut q, i);
            }
            for i in 0..3 {
                assert_eq!(q.pull_or_wait().0.unwrap().index, i);
            }
            for _ in 0..6 {
                assert!(q.pull_or_wait().0.is_none());
            }
            assert_eq!(q.target, MAX);
            // El nuevo trayecto tardó 60 ms más, o parte de ese hueco
            // corresponde a pérdidas reales. No volver a ocultarlas.
            push(&mut q, 4 + lost);
            push(&mut q, 3 + lost);
            assert_eq!(q.pull_or_wait().0.unwrap().index, 3 + lost);
            assert_eq!(q.pull_or_wait().0.unwrap().index, 4 + lost);
            assert_eq!((q.missing, q.skipped), (6, 0));
            push(&mut q, 6 + lost);
            assert!(q.pull_or_wait().0.is_none());
            assert_eq!(q.pull_or_wait().0.unwrap().index, 6 + lost);
        }
    }

    #[test]
    fn after_silence_prebuffer_starts_at_the_new_sound() {
        let mut q = Buffer::default();
        for i in 0..3 {
            push(&mut q, i);
        }
        for _ in 0..12 {
            q.pull_or_wait();
        }
        assert_eq!(q.target, MAX);
        q.interrupt();
        assert_eq!(q.target, 3);
        push(&mut q, 600);
        push(&mut q, 601);
        assert!(!q.ready());
        push(&mut q, 602);
        assert!(q.ready());
        assert_eq!(q.pull_or_wait().0.unwrap().index, 600);
    }

    #[test]
    fn burst_after_a_blocked_write_does_not_advance_the_sample_clock() {
        let mut q = Buffer::default();
        for i in 0..3 {
            push(&mut q, i);
        }
        assert_eq!(q.pull_or_wait().0.unwrap().index, 0);
        for i in 3..10 {
            push(&mut q, i);
        }
        for i in 1..10 {
            assert_eq!(q.pull_or_wait().0.unwrap().index, i);
        }
        assert_eq!((q.skipped, q.missing), (0, 0));
    }

    #[test]
    fn after_a_slow_open_only_evicted_blocks_are_skipped() {
        let mut q = Buffer::default();
        for i in 0..3 {
            push(&mut q, i);
        }
        assert_eq!(q.pull_or_wait().0.unwrap().index, 0);
        // Mientras arranca AAudio se acumulan 14 bloques para 12 plazas.
        for i in 3..=14 {
            push(&mut q, i);
        }
        for i in 3..103 {
            assert_eq!(q.pull_or_wait().0.unwrap().index, i);
            push(&mut q, i + 12);
        }
        assert_eq!((q.evicted, q.skipped, q.missing, q.target), (2, 2, 0, 3));
        // Llegan juntos 114 y 115 con la cola aún al límite. Se pierde
        // solo el 103, sin recortar también el resto de la reserva.
        push(&mut q, 115);
        for i in 104..=115 {
            assert_eq!(q.pull_or_wait().0.unwrap().index, i);
        }
        assert_eq!((q.evicted, q.skipped, q.missing), (3, 3, 0));
    }

    #[test]
    fn a_full_queue_without_eviction_still_conceals_a_network_loss() {
        let mut q = Buffer::default();
        for i in [0, 2, 3] {
            push(&mut q, i);
        }
        assert_eq!(q.pull_or_wait().0.unwrap().index, 0);
        for i in 4..=13 {
            push(&mut q, i);
        }
        assert!(q.pull_or_wait().0.is_none());
        assert_eq!(q.pull_or_wait().0.unwrap().index, 2);
        assert_eq!((q.skipped, q.missing), (0, 1));
    }

    #[test]
    fn device_clock_drift_does_not_drain_or_fill_the_speaker() {
        // Media hora de altavoz con el reloj 50 ppm más lento o más rápido.
        for ppm in [-50., 50.] {
            let rate = 48000. * (1. + ppm / 1_000_000.);
            let mut queued = 480.;
            let mut written = 0i64;
            for i in 0..180000 {
                let frames = [475, 480, 485][i % 3];
                queued += frames as f64;
                written += frames as i64;
                // El dispositivo actualiza su contador en ráfagas de 192.
                let read = (written - queued as i64).div_euclid(192) * 192;
                let delay = period(frames, written - read, 960);
                queued -= rate * delay.as_secs_f64();
                assert!((200.0..600.0).contains(&queued), "{ppm} ppm: {queued}");
            }
        }
    }

    #[test]
    fn stereo_and_bounds() {
        let input = std::array::from_fn(|i| if i % 2 == 0 { i16::MAX } else { i16::MIN });
        for n in [475, 480, 485] {
            let mut scratch = [0; 970];
            let pcm = adjust(&input, n, &mut scratch);
            assert_eq!(pcm.len(), n * 2);
            assert!(
                pcm.as_chunks::<2>()
                    .0
                    .iter()
                    .all(|p| *p == [i16::MAX, i16::MIN])
            );
        }
    }
}
