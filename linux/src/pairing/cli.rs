use super::{Action, Device, Error, Names, State, start};
use anyhow::Result;
use std::io::{self, Write};

// Una terminal cerrada no debe interrumpir un guardado ya acordado.
macro_rules! say {
    ($($arg:tt)*) => {{ let _ = writeln!(io::stdout(), $($arg)*); }};
}

fn labels(names: &Names) -> String {
    if names.viewer == names.host {
        names.viewer.clone()
    } else {
        format!("conectar «{}», permitir «{}»", names.viewer, names.host)
    }
}

pub async fn run() -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut hangup = signal(SignalKind::hangup())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut pairing = start();
    let mut rows: Vec<(usize, Device)> = Vec::new();
    let mut next = 0;
    let mut state = State::Starting;
    let mut shown_notice = None;
    let mut read = Box::pin(crate::line());
    say!("Abre Vincular en ambos computadores. Tienes dos minutos. Para salir escribe cancelar.");
    loop {
        let action = tokio::select! {
            biased;
            result = pairing.states.changed() => {
                result?;
                state = pairing.states.borrow_and_update().clone();
                match &state {
                    State::Starting => rows.clear(),
                    State::Discovering { devices, automatic, saturated, notice, .. } => {
                        if let Some(error) = notice && shown_notice.as_ref() != Some(error) {
                            say!("{error}");
                        }
                        shown_notice = notice.clone();
                        if *saturated {
                            say!("Hay demasiados anuncios. Puedes escribir la IPv4 local si falta tu equipo.");
                        }
                        if *automatic {
                            say!("Elige el número de un equipo o escribe su IPv4 local. También puedes esperar aquí.");
                        } else {
                            say!("Sin descubrimiento automático. Escribe la IPv4 local del otro equipo o espera aquí.");
                        }
                        rows.retain(|(_, d)| devices.contains(d));
                        for device in devices {
                            // Conservar los números si aparece o se retira otro anuncio.
                            let n = if let Some((n, _)) = rows.iter().find(|(_, d)| d == device) {
                                *n
                            } else {
                                next += 1;
                                rows.push((next, device.clone()));
                                next
                            };
                            say!("{n}. {} · En tu red · {}", device.name, device.ip);
                        }
                    }
                    State::Connecting => {
                        shown_notice = None;
                        say!("Conectando…");
                    }
                    State::Phone(..) => unreachable!(),
                    State::Code { names, ip, code, .. } => {
                        say!("Vincular en ambos sentidos con {} ({ip})", labels(names));
                        say!("Código {code}\nCompara los ocho dígitos en ambas pantallas. Si coinciden, escribe coincide. Si difieren, escribe no.");
                    }
                    State::Waiting => say!("Esperando la confirmación del otro equipo…"),
                    State::Saving => say!("Guardando el vínculo…"),
                    State::Done(names) => {
                        say!("Vínculo guardado en ambos sentidos con {}.", labels(names));
                        return Ok(());
                    }
                    State::Failed(Error::Cancelled) => {
                        say!("Vinculación cancelada.");
                        return Ok(());
                    }
                    State::Failed(error) => return Err(error.clone().into()),
                }
                let _ = io::stdout().flush();
                continue;
            }
            signal = tokio::signal::ctrl_c() => { signal?; Action::Cancel },
            _ = hangup.recv() => Action::Cancel,
            _ = terminate.recv() => Action::Cancel,
            line = &mut read, if state != State::Saving => {
                let line = line.unwrap_or_default();
                let input = line.trim().to_ascii_lowercase();
                read = Box::pin(crate::line());
                match (&state, input.as_str()) {
                    _ if line.is_empty() => Action::Cancel,
                    (_, "cancelar") => Action::Cancel,
                    (State::Discovering { .. }, _) => {
                        if let Ok(ip) = input.parse() {
                            Action::Manual(ip)
                        } else if let Some((_, device)) = input.parse::<usize>().ok()
                            .and_then(|n| rows.iter().find(|(id, _)| *id == n))
                        {
                            Action::Choose(device.clone())
                        } else {
                            say!("Escribe un número de la lista o una IPv4 local.");
                            continue;
                        }
                    }
                    (State::Code { code, .. }, "coincide") => Action::Confirm(code.clone()),
                    (State::Code { .. }, "no") => Action::Reject,
                    (State::Code { .. }, _) => {
                        say!("Escribe coincide si los códigos coinciden o no si son distintos.");
                        continue;
                    }
                    _ => continue,
                }
            }
        };
        // Una nueva entrada puede provocar el mismo aviso otra vez.
        shown_notice = None;
        let _ = pairing.actions.send(action).await;
    }
}
