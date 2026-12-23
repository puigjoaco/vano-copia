//! Quinn construye un controlador por ruta al aceptar la conexión.
//! Solo el emisor de /4 puede dar la señal, una vez y al cambiar a FEC.
//! Antes de eso, incluso para /2 y /3, delegar todo en CUBIC.
use quinn::congestion::{BbrConfig, Controller, ControllerFactory, ControllerMetrics, CubicConfig};
use quinn_proto::RttEstimator;
use std::{
    any::Any,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

pub(crate) struct Adaptive;

impl ControllerFactory for Adaptive {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        Box::new(Path {
            current: Arc::new(CubicConfig::default()).build(now, mtu),
            switch: Some(Arc::default()),
            bbr_since: None,
            mtu,
        })
    }
}

struct Path {
    current: Box<dyn Controller>,
    switch: Option<Arc<AtomicBool>>,
    bbr_since: Option<Instant>,
    mtu: u16,
}

pub(super) fn activate(conn: &quinn::Connection) {
    // La copia de diagnóstico comparte solo la señal con la ruta viva.
    if let Ok(path) = conn.congestion_state().into_any().downcast::<Path>()
        && let Some(signal) = &path.switch
    {
        signal.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
pub(super) fn activated(conn: &quinn::Connection) -> bool {
    conn.congestion_state()
        .into_any()
        .downcast::<Path>()
        .is_ok_and(|path| path.switch.is_none())
}

impl Controller for Path {
    fn on_sent(&mut self, now: Instant, bytes: u64, last: u64) {
        if self
            .switch
            .as_ref()
            .is_some_and(|s| s.load(Ordering::Relaxed))
        {
            self.current = Arc::new(BbrConfig::default()).build(now, self.mtu);
            self.switch = None;
            self.bbr_since = Some(now);
        }
        self.current.on_sent(now, bytes, last);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        limited: bool,
        rtt: &RttEstimator,
    ) {
        // BBR solo conoce sus propios envíos. El cierre del lote de ACK
        // sigue llegando aunque haya acuses anteriores al cambio.
        if self.bbr_since.is_none_or(|start| sent >= start) {
            self.current.on_ack(now, sent, bytes, limited, rtt);
        }
    }

    fn on_end_acks(&mut self, now: Instant, flight: u64, limited: bool, largest: Option<u64>) {
        self.current.on_end_acks(now, flight, limited, largest);
    }

    fn on_congestion_event(&mut self, now: Instant, sent: Instant, persistent: bool, lost: u64) {
        self.current
            .on_congestion_event(now, sent, persistent, lost);
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        self.mtu = mtu;
        self.current.on_mtu_update(mtu);
    }

    fn window(&self) -> u64 {
        self.current.window()
    }

    fn metrics(&self) -> ControllerMetrics {
        self.current.metrics()
    }

    fn initial_window(&self) -> u64 {
        self.current.initial_window()
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self {
            current: self.current.clone_box(),
            switch: self.switch.clone(),
            bbr_since: self.bbr_since,
            mtu: self.mtu,
        })
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}
