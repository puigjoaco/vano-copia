//! Una conexión independiente por sesión. Al cerrarla KWin retira únicamente
//! la fuente de Vano, sin borrar la selección posterior de otra aplicación.
use anyhow::{Context, Result, ensure};
use std::{
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, unix::AsyncFd},
    net::unix::pipe,
    task::JoinSet,
    time::timeout,
};
use transport::clipboard::{Clip, Command, Device, MAX_PNG, MAX_TEXT};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::WaylandError,
    delegate_noop, event_created_child,
    protocol::{
        wl_callback::WlCallback,
        wl_registry::{Event as Global, WlRegistry},
        wl_seat::WlSeat,
    },
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{Event, ExtDataControlDeviceV1 as Control},
    ext_data_control_manager_v1::ExtDataControlManagerV1 as Manager,
    ext_data_control_offer_v1::{Event as Offered, ExtDataControlOfferV1 as Offer},
    ext_data_control_source_v1::{Event as Request, ExtDataControlSourceV1 as Source},
};

const HINT: &str = "x-kde-passwordManagerHint";
const PNG: &str = "image/png";
const UTF8: &str = "text/plain;charset=utf-8";
const TEXT: &str = "text/plain";
const LIMIT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Formats {
    mime: Option<String>,
    private: bool,
}

impl Formats {
    fn add(&mut self, mime: String) {
        // Si hay una pista de gestor de contraseñas ni siquiera solicitamos los datos.
        self.private |= mime.eq_ignore_ascii_case(HINT);
        let rank = |s: &str| {
            [TEXT, "UTF8_STRING", "text/plain; charset=utf-8", UTF8, PNG]
                .iter()
                .position(|m| s.eq_ignore_ascii_case(m))
        };
        if rank(&mime) > self.mime.as_deref().and_then(rank) {
            self.mime = Some(mime);
        }
    }

    fn public(&self) -> Option<&String> {
        self.mime.as_ref().filter(|_| !self.private)
    }
}

#[derive(Default)]
struct State {
    manager: Option<Manager>,
    seat: Option<WlSeat>,
    formats: Formats,
    current: Option<(Offer, Formats)>,
    cached: Option<Clip>,
    source: Option<Source>,
    writes: JoinSet<()>,
    changed: bool,
    synced: bool,
    finished: bool,
}

delegate_noop!(State: Manager);
delegate_noop!(State: ignore WlSeat);

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        s: &mut Self,
        r: &WlRegistry,
        event: Global,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let Global::Global {
            name, interface, ..
        } = event
        {
            if interface == Manager::interface().name {
                s.manager = Some(r.bind(name, 1, q, ()));
            } else if interface == WlSeat::interface().name && s.seat.is_none() {
                s.seat = Some(r.bind(name, 1, q, ()));
            }
        }
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(
        s: &mut Self,
        _: &WlCallback,
        _: wayland_client::protocol::wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.synced = true;
    }
}

impl Dispatch<Offer, ()> for State {
    fn event(
        s: &mut Self,
        _: &Offer,
        event: Offered,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Offered::Offer { mime_type } = event {
            s.formats.add(mime_type);
        }
    }
}

impl Dispatch<Control, ()> for State {
    event_created_child!(State, Control, [0 => (Offer, ())]);

    fn event(
        s: &mut Self,
        _: &Control,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            // El protocolo agrupa data_offer, sus formatos y la selección, en ese orden.
            Event::DataOffer { .. } => s.formats = Formats::default(),
            Event::PrimarySelection { id: Some(id) } => id.destroy(),
            Event::Selection { id } => {
                s.cached = None;
                if let Some((old, _)) = s.current.take() {
                    old.destroy();
                }
                s.current = id.map(|offer| (offer, std::mem::take(&mut s.formats)));
                s.changed = true;
            }
            Event::Finished => s.finished = true,
            _ => {}
        }
    }
}

impl Dispatch<Source, Arc<Clip>> for State {
    fn event(
        s: &mut Self,
        src: &Source,
        event: Request,
        clip: &Arc<Clip>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            Request::Cancelled => {
                if s.source.as_ref() == Some(src) {
                    s.source = None;
                }
                src.destroy();
            }
            Request::Send { mime_type, fd } => {
                while s.writes.try_join_next().is_some() {}
                if s.writes.len() >= 16 {
                    return;
                }
                let clip = clip.clone();
                s.writes.spawn(async move {
                    let bytes: &[u8] = match (mime_type.as_str(), clip.as_ref()) {
                        (HINT, _) => b"secret",
                        (TEXT | UTF8, Clip::Text(data)) | (PNG, Clip::Png(data)) => data,
                        _ => return,
                    };
                    if let Ok(mut write) = pipe::Sender::from_owned_fd(fd) {
                        let _ = timeout(LIMIT, write.write_all(bytes)).await;
                    }
                });
            }
            _ => {}
        }
    }
}

struct Clipboard<'a> {
    conn: &'a Connection,
    socket: AsyncFd<OwnedFd>,
    queue: EventQueue<State>,
    state: State,
}

impl Clipboard<'_> {
    async fn dispatch(&mut self) -> Result<()> {
        self.conn.flush()?;
        if let Some(read) = self.conn.prepare_read() {
            let mut ready = self.socket.readable().await?;
            match read.read() {
                Ok(0) => ready.clear_ready(),
                Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    ready.clear_ready()
                }
                result => {
                    result?;
                }
            }
        }
        self.queue.dispatch_pending(&mut self.state)?;
        ensure!(!self.state.finished, "KWin retiró el portapapeles");
        Ok(())
    }

    async fn sync(&mut self) -> Result<()> {
        self.state.synced = false;
        self.conn.display().sync(&self.queue.handle(), ());
        timeout(LIMIT, async {
            while !self.state.synced {
                self.dispatch().await?;
            }
            Ok(())
        })
        .await?
    }

    async fn read(&mut self) -> Result<Option<Clip>> {
        if let Some(source) = &self.state.source {
            return Ok(source.data::<Arc<Clip>>().map(|clip| (**clip).clone()));
        }
        if self.state.cached.is_some() {
            return Ok(self.state.cached.clone());
        }
        let Some((offer, formats)) = &self.state.current else {
            return Ok(None);
        };
        let Some(mime) = formats.public() else {
            return Ok(None);
        };
        let (write, read) = pipe::pipe()?;
        offer.receive(mime.clone(), write.into_blocking_fd()?.as_fd());
        self.conn.flush()?;
        // Una oferta Wayland identifica una única selección. Pedir de
        // nuevo el PNG podría forzar otra codificación al pulsar Ctrl+V.
        self.state.cached = receive(read, mime.eq_ignore_ascii_case(PNG)).await;
        Ok(self.state.cached.clone())
    }
}

async fn receive(read: pipe::Receiver, png: bool) -> Option<Clip> {
    let max = if png { MAX_PNG } else { MAX_TEXT };
    let mut data = Vec::new();
    let mut bounded = read.take(max as u64 + 1);
    timeout(LIMIT, bounded.read_to_end(&mut data))
        .await
        .ok()?
        .ok()?;
    let clip = if png {
        Clip::Png(data)
    } else {
        Clip::Text(data)
    };
    clip.valid().then_some(clip)
}

pub async fn run(mut device: Device) -> Result<()> {
    let conn = Connection::connect_to_env()?;
    let mut cb = Clipboard {
        conn: &conn,
        // SAFETY: AsyncFd posee el descriptor duplicado hasta su Drop.
        socket: unsafe { AsyncFd::register(conn.as_fd().try_clone_to_owned()?)? },
        queue: conn.new_event_queue(),
        state: State::default(),
    };
    let q = cb.queue.handle();
    conn.display().get_registry(&q, ());
    cb.sync().await?;
    let manager = cb.state.manager.take().context("sin ext-data-control")?;
    let seat = cb.state.seat.as_ref().context("sin asiento Wayland")?;
    let control = manager.get_data_device(seat, &q, ());
    cb.sync().await?;
    // No leer la selección previa al entrar. Sigue disponible para un pegado explícito.
    cb.state.changed = false;
    loop {
        if std::mem::take(&mut cb.state.changed) && cb.state.source.is_none() {
            let base = device.revision();
            let clip = cb.read().await?;
            cb.sync().await?;
            if !cb.state.changed {
                device.changes.send_replace((base, clip));
            }
            continue;
        }
        let command = tokio::select! {
            result = cb.dispatch() => { result?; continue; },
            cmd = device.commands.recv() => match cmd { Some(c) => c, None => return Ok(()) },
        };
        cb.sync().await?;
        match command {
            Command::Read(reply) => {
                if reply.is_closed() {
                    continue;
                }
                let changed = std::mem::take(&mut cb.state.changed);
                let base = device.revision();
                let clip = cb.read().await?;
                cb.sync().await?;
                if changed && cb.state.source.is_none() && !cb.state.changed {
                    device.changes.send_replace((base, clip.clone()));
                }
                let _ = reply.send(if cb.state.changed { None } else { clip });
            }
            Command::Set(clip, reply, guard) => {
                // El sync recoge una posible copia local posterior a la oferta
                // remota. No sobrescribirla, incluso si aún no la hemos leído.
                if reply.is_closed()
                    || !matches!(guard.has_changed(), Ok(false))
                    || (cb.state.changed && cb.state.source.is_none())
                    || !clip.valid()
                {
                    let _ = reply.send(false);
                    continue;
                }
                let is_png = matches!(clip, Clip::Png(_));
                let src = manager.create_data_source(&q, Arc::new(clip));
                // Klipper debe excluir el contenido remoto de su historial y su restauración.
                src.offer(HINT.to_owned());
                if is_png {
                    src.offer(PNG.to_owned());
                } else {
                    src.offer(UTF8.to_owned());
                    src.offer(TEXT.to_owned());
                }
                control.set_selection(Some(&src));
                cb.state.source = Some(src);
                cb.sync().await?;
                let _ = reply.send(cb.state.source.is_some());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_read_password_offers_regardless_of_mime_order() {
        for offered in [[TEXT, HINT, PNG], [HINT, PNG, UTF8], [PNG, UTF8, HINT]] {
            let mut formats = Formats::default();
            for mime in offered {
                formats.add(mime.to_owned());
            }
            assert!(formats.public().is_none());
        }
    }

    #[test]
    fn request_original_mime_and_prefer_png_to_its_text_description() {
        let mut formats = Formats::default();
        for mime in ["text/html", "text/uri-list", "image/jpeg"] {
            formats.add(mime.to_owned());
        }
        assert!(formats.public().is_none());
        formats.add("text/plain;charset=UTF-8".into());
        formats.add(TEXT.into());
        assert_eq!(formats.public().unwrap(), "text/plain;charset=UTF-8");
        formats.add(PNG.into());
        formats.add(UTF8.into());
        assert_eq!(formats.public().unwrap(), PNG);
    }

    #[tokio::test]
    async fn pipe_rejects_invalid_text_and_stops_before_an_oversize_writer_closes() -> Result<()> {
        let (mut tx, rx) = pipe::pipe()?;
        tx.write_all(&[0xff]).await?;
        drop(tx);
        assert!(receive(rx, false).await.is_none());
        for n in [MAX_TEXT, MAX_TEXT + 1] {
            let (mut tx, rx) = pipe::pipe()?;
            let data = vec![b'a'; n];
            let (result, write) = tokio::join!(receive(rx, false), async {
                tx.write_all(&data).await?;
                if n == MAX_TEXT {
                    drop(tx);
                }
                Ok::<_, std::io::Error>(())
            });
            write?;
            assert_eq!(result.is_some(), n == MAX_TEXT);
        }
        Ok(())
    }
}
