//! El servicio entrega por D-Bus un único extremo del canal local. Ni el
//! código ni la decisión pasan por señales, propiedades o el diario.
use super::{Action, Error, Names, Pairing, State, boottime, expiry};
use crate::control;
use anyhow::{Context, Result, ensure};
use session::{Installation, Role};
use std::{fs::File, net::SocketAddrV4, os::fd::OwnedFd, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, oneshot, watch},
    time::{sleep, timeout},
};
use transport::{Mode, Pending};
use zbus::{Connection, Proxy, proxy::MethodFlags};

pub struct Window {
    app: Installation,
    claim: File,
    address: SocketAddrV4,
    deadline: Duration,
    channel: UnixStream,
}

pub fn open() -> Result<(Window, UnixStream)> {
    let app = crate::shared()?;
    let ip = *transport::pairing::addresses()?
        .first()
        .context(Error::NoLan)?;
    reserve(app, SocketAddrV4::new(ip, 48372))
}

fn reserve(app: Installation, address: SocketAddrV4) -> Result<(Window, UnixStream)> {
    let deadline = boottime() + Duration::from_secs(120);
    let claim = app.claim()?.context(Error::Busy)?;
    let (channel, client) = UnixStream::pair()?;
    Ok((
        Window {
            app,
            claim,
            address,
            deadline,
            channel,
        },
        client,
    ))
}

impl Window {
    pub async fn run(&mut self) -> Result<()> {
        let limit = expiry(self.deadline);
        tokio::pin!(limit);
        let devices = self.app.devices()?;
        let name = (1..)
            .map(|i| {
                if i == 1 {
                    "S26 Ultra".into()
                } else {
                    format!("Teléfono {i}")
                }
            })
            .find(|name| devices.iter().all(|p| p.name != *name))
            .unwrap();
        // El controlador de QUIC puede tardar una vuelta en soltar el puerto.
        let mut retries = 0;
        let mut pending = loop {
            ensure!(boottime() < self.deadline, Error::Expired);
            match Pending::new(
                &mut self.app,
                Role::MobileHost,
                Mode::MobilePair,
                self.address.into(),
            ) {
                Err(e)
                    if retries < 40
                        && e.downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) =>
                {
                    retries += 1;
                    tokio::select! {
                        result = &mut limit => { result?; anyhow::bail!(Error::Expired) }
                        _ = sleep(Duration::from_millis(100)) => (),
                    }
                }
                result => break result?,
            }
        };
        let (read, mut write) = self.channel.split();
        // Una sola decisión por ventana. Acotar también el canal de control.
        let mut lines = BufReader::new(read.take(16)).lines();
        let mut saving = pending.notify_saving();
        let (display, mut code) = oneshot::channel();
        let (answer, approval) = oneshot::channel::<String>();
        let mut answer = Some(answer);
        let mut shown = false;
        ensure!(boottime() < self.deadline, Error::Expired);
        write
            .write_all(format!("IP {} {name}\n", pending.local_addr()?).as_bytes())
            .await?;
        let pair = pending.pair_named(&name, |code| async move {
            let _ = display.send(code.clone());
            Ok(approval.await? == code)
        });
        tokio::pin!(pair);
        loop {
            tokio::select! {
                biased;
                Ok(()) = &mut saving => {
                    let _ = write.write_all(b"SAVE\n").await;
                    return pair.await.context(Error::Partial(String::new()));
                }
                result = &mut limit => { result?; anyhow::bail!(Error::Expired) }
                Ok(digits) = &mut code, if !shown => {
                    write.write_all(format!("CODE {digits}\n").as_bytes()).await?;
                    shown = true;
                }
                line = lines.next_line() => {
                    let Some(line) = line? else { anyhow::bail!(Error::Cancelled) };
                    ensure!(shown, Error::Interrupted);
                    if line == "NO" { anyhow::bail!(Error::Mismatch) }
                    let _ = answer.take().context(Error::Cancelled)?.send(line);
                }
                result = &mut pair => {
                    // Un error de disco puede llegar en el mismo sondeo que LISTO.
                    if saving.try_recv().is_ok() {
                        return result.context(Error::Partial(String::new()));
                    }
                    return result.map_err(|e| match e.downcast::<session::AlreadyPaired>() {
                        Ok(existing) => Error::KnownPhone(existing.0).into(),
                        Err(_) => Error::Interrupted.into(),
                    });
                }
            }
        }
    }

    // La respuesta terminal implica que la escucha normal está restaurada.
    pub async fn finish(mut self, result: Result<()>) {
        drop(self.claim);
        let message: String = match result {
            Ok(()) => "DONE\n".into(),
            Err(e) => match e.downcast_ref::<Error>() {
                Some(Error::Expired) => "TIME\n".into(),
                Some(Error::Cancelled) => "CANCEL\n".into(),
                Some(Error::Mismatch) => "NO\n".into(),
                Some(Error::KnownPhone(name)) => format!("KNOWN {name}\n"),
                Some(Error::Partial(_)) => "PARTIAL\n".into(),
                Some(Error::Interrupted) => "LOST\n".into(),
                _ => "FAIL\n".into(),
            },
        };
        let _ = self.channel.write_all(message.as_bytes()).await;
    }
}

async fn channel(bus: &Connection) -> Result<UnixStream> {
    if !crate::shared()?.service_running()? {
        let (mut window, client) = open()?;
        tokio::spawn(async move {
            let result = window.run().await;
            window.finish(result).await;
        });
        return Ok(client);
    }
    let api = Proxy::new(bus, control::NAME, control::PATH, control::NAME).await?;
    let fd: zbus::zvariant::OwnedFd = api
        .call_with_flags("VincularTelefono", MethodFlags::NoAutoStart.into(), &())
        .await
        .map_err(|e| match control::Error::from(e) {
            control::Error::Ocupado(_) => Error::Busy,
            control::Error::SinRed(_) => Error::NoLan,
            _ => preparation_error(),
        })?
        .context("sin canal de alta")?;
    Ok(UnixStream::from_std(OwnedFd::from(fd).into())?)
}

fn preparation_error() -> Error {
    Error::Local("No se pudo preparar la vinculación. Revisa la red y vuelve a intentarlo.".into())
}

pub fn start(bus: Connection) -> Pairing {
    let (tx, states) = watch::channel(State::Starting);
    let (actions, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        let result = async {
            let socket = timeout(Duration::from_secs(5), channel(&bus)).await??;
            receive(socket, &tx, rx).await
        }
        .await;
        let state = match result {
            Ok(names) => State::Done(names),
            Err(e) => State::Failed(
                e.downcast::<Error>()
                    .unwrap_or_else(|_| preparation_error()),
            ),
        };
        tx.send_replace(state);
    });
    Pairing { states, actions }
}

async fn receive(
    mut channel: UnixStream,
    states: &watch::Sender<State>,
    mut actions: mpsc::Receiver<Action>,
) -> Result<Names> {
    let (read, mut write) = channel.split();
    let mut lines = BufReader::new(read.take(128)).lines();
    let mut names = None;
    let mut cancelling = false;
    loop {
        tokio::select! {
            action = actions.recv(), if !cancelling => match action {
                // Si el servicio ya cerró la ventana, la escritura falla: se
                // deja de aceptar acciones y se lee su motivo hasta el final.
                Some(Action::Confirm(code)) if matches!(&*states.borrow(), State::Code { code: shown, .. } if *shown == code) => {
                    if write.write_all(format!("{code}\n").as_bytes()).await.is_ok() {
                        states.send_replace(State::Waiting);
                    } else {
                        cancelling = true;
                    }
                }
                Some(Action::Reject) => {
                    let _ = write.write_all(b"NO\n").await;
                    cancelling = true;
                }
                Some(Action::Cancel) | None => {
                    let _ = write.shutdown().await;
                    cancelling = true;
                }
                _ => (),
            },
            next = lines.next_line() => {
                let Some(line) = next.ok().flatten() else {
                    anyhow::bail!(if matches!(*states.borrow(), State::Waiting | State::Saving) {
                        Error::Partial(String::new())
                    } else { Error::Interrupted });
                };
                if let Some(address) = line.strip_prefix("IP ") {
                    let (ip, name) = address.split_once(' ').context(Error::Interrupted)?;
                    names = Some(Names { viewer: String::new(), host: name.into() });
                    states.send_replace(State::Phone(ip.parse()?, name.into()));
                } else if let Some(code) = line.strip_prefix("CODE ") {
                    let State::Phone(addr, _) = *states.borrow() else { anyhow::bail!(Error::Interrupted) };
                    ensure!(
                        code.len() == 9 && code.bytes().enumerate().all(|(i, b)|
                            if i == 4 { b == b' ' } else { b.is_ascii_digit() }),
                        Error::Interrupted
                    );
                    states.send_replace(State::Code {
                        names: names.clone().context(Error::Interrupted)?,
                        ip: *addr.ip(), code: code.into(), incoming: true, alias_error: None,
                    });
                } else if line == "SAVE" {
                    states.send_replace(State::Saving);
                } else if let Some(name) = line.strip_prefix("KNOWN ") {
                    anyhow::bail!(Error::KnownPhone(name.into()));
                } else {
                    return match line.as_str() {
                        "DONE" => names.context(Error::Interrupted),
                        "TIME" => Err(Error::Expired.into()),
                        "CANCEL" => Err(Error::Cancelled.into()),
                        "NO" => Err(Error::Mismatch.into()),
                        "LOST" => Err(Error::Interrupted.into()),
                        "PARTIAL" => Err(Error::Partial(String::new()).into()),
                        _ => Err(preparation_error().into()),
                    };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
