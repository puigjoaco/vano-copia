//! La reserva de AAudio es independiente del búfer de red.
pub(super) enum Queue {
    Starting,
    Running,
    Safe,
}

pub(super) fn initial(burst: i32) -> i32 {
    burst.saturating_mul(2).max(960)
}

impl Queue {
    // Esperar a que el dispositivo haya consumido dos ciclos. Reducir la
    // reserva al abrir ya produjo vaciados en frío. Si la ruta no sostiene
    // el nuevo margen, volver al inicial hasta el próximo cambio de salida.
    pub(super) fn update(&mut self, burst: i32, read: i64, xruns: i32) -> Option<i32> {
        match self {
            Self::Starting if xruns != 0 => *self = Self::Safe,
            Self::Starting if read >= 2 * i64::from(burst) => {
                *self = Self::Running;
                // Un ciclo más los 10 ms de Opus, con un mínimo de 15 ms.
                return Some(burst.saturating_add(480).max(720));
            }
            Self::Running if xruns > 0 => {
                *self = Self::Safe;
                return Some(initial(burst));
            }
            _ => {}
        }
        None
    }
}

#[test]
fn warmup_and_first_xrun_only_change_the_queue_once() {
    for (burst, start, running) in [(192, 960, 720), (480, 960, 960), (2180, 4360, 2660)] {
        assert_eq!(initial(burst), start);
        let ready = 2 * i64::from(burst);
        let mut q = Queue::Starting;
        assert_eq!(q.update(burst, ready - 1, 0), None);
        assert_eq!(q.update(burst, ready, 0), Some(running));
        assert_eq!(q.update(burst, ready + 480, 0), None);
        assert_eq!(q.update(burst, ready + 960, 1), Some(start));
        assert_eq!(q.update(burst, ready + 1440, 2), None);
        let mut cold = Queue::Starting;
        assert_eq!(cold.update(burst, ready, 1), None);
        assert_eq!(cold.update(burst, ready + 480, 1), None);
    }
}
