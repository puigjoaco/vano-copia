use quinn::Connection;
use std::time::{Duration, Instant};

/// Ventanas locales. No se restan relojes de equipos distintos.
pub struct Stats<'a> {
    conn: &'a Connection,
    log: std::sync::mpsc::SyncSender<String>,
    start: Instant,
    total: u64,
    count: u64,
    bytes: usize,
    stages: [u128; 4],
    copies: u64,
    fresh: u64,
    queue: usize,
    worst: Duration,
    last: Instant,
    labels: &'static str,
}

impl<'a> Stats<'a> {
    pub fn new(conn: &'a Connection, labels: &'static str) -> Self {
        // Una tubería de diagnóstico sin lector nunca debe impedir soltar
        // el botón ni atender una revocación. La cola del registro es acotada.
        let (log, lines) = std::sync::mpsc::sync_channel::<String>(2);
        std::thread::spawn(move || {
            use std::io::Write;
            for line in lines {
                if writeln!(std::io::stderr(), "{line}").is_err() {
                    break;
                }
            }
        });
        let start = Instant::now();
        Self {
            conn,
            log,
            start,
            total: 0,
            count: 0,
            bytes: 0,
            stages: [0; 4],
            copies: 0,
            fresh: 0,
            queue: 0,
            worst: Duration::ZERO,
            last: start,
            labels,
        }
    }
    pub fn frame(&mut self, bytes: usize, times: [Duration; 4], copies: u32, queue: usize) {
        let now = Instant::now();
        if self.total > 0 {
            self.worst = self.worst.max(now - self.last)
        }
        self.last = now;
        self.count += 1;
        self.total += 1;
        self.bytes += bytes;
        for (sum, t) in self.stages.iter_mut().zip(times) {
            *sum += t.as_micros();
        }
        self.copies += u64::from(copies);
        self.fresh += u64::from(copies > 0);
        self.queue = self.queue.max(queue);
        if now - self.start >= Duration::from_secs(5) {
            self.report()
        }
    }
    pub fn log(&self, line: String) {
        let _ = self.log.try_send(line);
    }
    fn report(&mut self) {
        if self.count == 0 {
            return;
        }
        let span = self.start.elapsed().as_secs_f64();
        let means = self.stages.map(|s| s / u128::from(self.count));
        self.log(format!(
            "cuadros={} fps={:.2} bytes={} medias_us({})={:?} rtt_us={} cola_max={} intervalo_max_us={} copias_planos={} capturas_fps={:.2}",
            self.total,
            self.count as f64 / span,
            self.bytes,
            self.labels,
            means,
            self.conn.rtt().as_micros(),
            self.queue,
            self.worst.as_micros(),
            self.copies,self.fresh as f64/span
        ));
        self.start = Instant::now();
        self.count = 0;
        self.bytes = 0;
        self.stages = [0; 4];
        self.copies = 0;
        self.fresh = 0;
        self.queue = 0;
        self.worst = Duration::ZERO;
    }
}

impl Drop for Stats<'_> {
    fn drop(&mut self) {
        self.report()
    }
}
