use super::{Candidate, Choice, Controller, Pair, State, Step, Vano, access};
use crate::pairing::{self, Action, Device, Error, Names, Pairing, State as Phase};
use slint::ComponentHandle;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Link {
    pub view: View,
    active: Option<Pairing>,
}

#[derive(Default, Clone)]
pub(super) struct View {
    serial: i32,
    step: Step,
    mobile: bool,
    incoming: bool,
    names: Option<Names>,
    ip: String,
    address: String,
    repeated: Option<(std::net::Ipv4Addr, String)>,
    code: String,
    devices: Vec<Device>,
    automatic: bool,
    ready: bool,
    saturated: bool,
    failure: Option<Error>,
    notice: String,
    closing: bool,
}

fn kind(name: &str) -> &'static str {
    match name {
        "Torre" => "tower",
        "MSI" => "msi",
        _ => "book",
    }
}

fn key(d: &Device) -> String {
    format!("{} {} {} {}", d.interface, d.ip, d.hint, d.name)
}

impl View {
    fn candidate(&self, d: &Device, state: &State) -> Candidate {
        // La pista solo etiqueta la fila. La autorización siempre requiere
        // la huella completa del canal y las dos confirmaciones.
        let target = state
            .targets
            .iter()
            .find(|t| t.peer.pin.starts_with(&d.hint));
        let host = state
            .devices
            .iter()
            .find(|p| p.role == session::Role::Host && p.pin.starts_with(&d.hint));
        let known = matches!((target, host), (Some(t), Some(p)) if t.peer.pin == p.pin);
        let missing = match (target, host) {
            (Some(_), None) => "Ya puedes entrar. Falta que pueda entrar aquí",
            (None, Some(_)) => "Ya puede entrar aquí. Falta que puedas entrar",
            _ => "",
        };
        let duplicate = self
            .devices
            .iter()
            .any(|other| other != d && other.ip == d.ip);
        Candidate {
            key: key(d).into(),
            name: d.name.as_str().into(),
            address: if duplicate {
                format!("{} · {} · {}", d.ip, d.interface, d.hint)
            } else {
                d.ip.to_string()
            }
            .into(),
            kind: kind(&d.name).into(),
            known,
            missing: missing.into(),
        }
    }

    pub fn render(&self, ui: &Vano, state: &State) {
        let pair = ui.global::<Pair>();
        if pair.get_serial() != self.serial {
            if !matches!(self.step, Step::Done | Step::Failed) {
                pair.set_left(120);
            }
            pair.set_serial(self.serial);
        }
        pair.set_closing(self.closing);
        pair.set_mobile(self.mobile);
        pair.set_off(state.access.off());
        pair.set_repeated(self.repeated.is_some());
        pair.set_manage(matches!(
            self.failure,
            Some(Error::KnownPhone(_) | Error::InvalidName)
        ));
        pair.set_permitted(
            state
                .devices
                .iter()
                .find(|p| p.role == session::Role::MobileHost)
                .map_or("", |p| p.name.as_str())
                .into(),
        );
        pair.set_incoming(self.incoming);
        pair.set_ip(self.ip.as_str().into());
        pair.set_address(self.address.as_str().into());
        pair.set_code(self.code.as_str().into());
        let (other, host) = self.names.as_ref().map_or(("", ""), |n| {
            (
                if self.mobile {
                    n.host.as_str()
                } else {
                    n.viewer.as_str()
                },
                n.host.as_str(),
            )
        });
        pair.set_other(other.into());
        pair.set_host(host.into());
        pair.set_kind(if self.mobile { "phone" } else { kind(other) }.into());
        pair.set_ready(self.ready);
        pair.set_automatic(self.automatic);
        pair.set_saturated(self.saturated);
        pair.set_devices(super::rows(
            pair.get_devices(),
            self.devices
                .iter()
                .map(|d| self.candidate(d, state))
                .collect(),
        ));
        let blocked = self.failure == Some(Error::Busy)
            && (state.access.occupied() || self.mobile && state.access.session.0 != 0);
        pair.set_blocked(blocked);
        pair.set_partial(matches!(self.failure, Some(Error::Partial(_))));
        let (title, text) = match &self.failure {
            Some(Error::Busy) if blocked && !state.access.occupied() => ("Hay una reconexión pendiente",
                format!("Para vincular el teléfono, cancela la reconexión de {}.", state.access.session.2)),
            Some(Error::Busy) if blocked => ("Hay una sesión en curso",
                format!("Para vincular un equipo, termina la sesión de {}.", state.access.session.2)),
            Some(Error::Mismatch) => ("Vinculación cancelada",
                "No se guardó nada. Otra persona pudo intentar conectarse. Comprueba que estás vinculando el equipo correcto.".into()),
            Some(Error::Expired) if self.mobile || other.is_empty() => ("Pasaron 2 minutos sin respuesta", if self.mobile {
                "Vuelve a iniciar la vinculación en el teléfono.".into()
            } else { Error::Expired.to_string() }),
            Some(Error::Interrupted) if self.mobile => ("Se canceló la vinculación",
                "Se canceló en el teléfono o se perdió la conexión. No se guardó nada.".into()),
            Some(e @ Error::KnownPhone(_)) => ("Este teléfono ya está vinculado", e.to_string()),
            Some(Error::Partial(_)) if self.mobile => ("Quizás no se guardó",
                "Revisa los permisos en Este equipo y la ficha del teléfono antes de volver a intentarlo.".into()),
            Some(Error::Interrupted | Error::Expired) => ("Se canceló la vinculación",
                format!("Se canceló en {}, se acabó el tiempo o se perdió la conexión. No se guardó nada.",
                    if other.is_empty() { "el otro equipo" } else { other })),
            Some(Error::NoLan) if self.mobile => ("Sin red local", "Conecta el teléfono y el computador a la misma red de confianza.".into()),
            Some(Error::Local(_)) => ("No se pudo vincular", "No se pudo preparar la vinculación. Revisa la red y vuelve a intentarlo.".into()),
            Some(e) => ("No se pudo vincular", e.to_string()),
            None if let Some((_, name)) = &self.repeated => ("", format!("Esa es la dirección de {name}, que ya está vinculado. Si quieres vincularlo otra vez, pulsa Continuar.")),
            None => ("", self.notice.clone()),
        };
        pair.set_title(title.into());
        pair.set_error(text.into());
        pair.set_step(self.step);
    }

    fn change(&mut self, phase: Phase) {
        // La cancelación de la espera no puede cerrar un resultado recién publicado.
        if matches!(&phase, Phase::Done(_) | Phase::Failed(_)) {
            self.serial = self.serial.wrapping_add(1);
        }
        if !matches!(&phase, Phase::Discovering { .. }) {
            self.repeated = None;
        }
        self.notice.clear();
        self.code.clear();
        self.devices.clear();
        self.ready = false;
        self.saturated = false;
        self.step = match phase {
            Phase::Starting => {
                self.address.clear();
                Step::Searching
            }
            Phase::Discovering {
                addresses,
                devices,
                automatic,
                saturated,
                notice,
            } => {
                self.devices = devices;
                self.names = None;
                self.ready = true;
                self.automatic = automatic;
                self.saturated = saturated;
                if let Some(error) = notice {
                    self.notice = match error {
                        Error::Unavailable | Error::Interrupted if !self.ip.is_empty() => format!(
                            "Nadie respondió en {}. Revisa la dirección y abre Vincular equipo en el otro computador.",
                            self.ip
                        ),
                        _ => error.to_string(),
                    };
                }
                self.address = addresses
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" · ");
                Step::Searching
            }
            Phase::Phone(addr, name) => {
                self.address = addr.ip().to_string();
                self.names = Some(Names {
                    host: name,
                    viewer: String::new(),
                });
                Step::Phone
            }
            Phase::Connecting => Step::Connecting,
            Phase::Code {
                names,
                ip,
                incoming,
                code,
                alias_error,
            } => {
                self.names = Some(names);
                self.ip = ip.to_string();
                self.incoming = incoming;
                if let Some(error) = alias_error {
                    self.notice = error;
                    Step::Alias
                } else {
                    self.code = code;
                    Step::Code
                }
            }
            Phase::Waiting => Step::Waiting,
            Phase::Saving => Step::Saving,
            Phase::Done(names) => {
                self.names = Some(names);
                Step::Done
            }
            Phase::Failed(error) => {
                self.failure = Some(error);
                Step::Failed
            }
        };
    }

    fn accepts(&self, serial: i32) -> bool {
        self.serial == serial && self.step != Step::Saving
    }
}

impl Link {
    pub async fn next(&mut self) -> Phase {
        let Some(pair) = self.active.as_mut() else {
            return std::future::pending().await;
        };
        if pair.states.changed().await.is_err() {
            return Phase::Failed(Error::Interrupted);
        }
        pair.states.borrow_and_update().clone()
    }

    pub async fn stop(&mut self) -> Phase {
        let Some(pair) = self.active.as_mut() else {
            return Phase::Failed(Error::Cancelled);
        };
        let _ = pair.actions.send(Action::Cancel).await;
        loop {
            let phase = self.next().await;
            if matches!(phase, Phase::Done(_) | Phase::Failed(_)) {
                self.active = None;
                return phase;
            }
        }
    }
}

impl Controller {
    pub(super) fn paired(&mut self, phase: Phase) {
        if matches!(phase, Phase::Done(_) | Phase::Failed(_)) {
            self.link.active = None;
            self.refresh();
            let _ = self.refresh.try_send(());
        }
        self.link.view.change(phase);
    }

    fn begin(&mut self, mobile: bool) {
        self.countdown.stop();
        self.state.clear();
        self.link.view = View {
            serial: self.link.view.serial.wrapping_add(1),
            mobile,
            step: Step::Searching,
            ..Default::default()
        };
        if self.state.access.occupied()
            || mobile && self.state.access.session.0 != 0
            || !self.state.outgoing.1.is_empty()
        {
            self.link.view.change(Phase::Failed(Error::Busy));
            return;
        }
        let mut pair = if mobile {
            pairing::mobile::start(self.bus.clone())
        } else if session::valid_computer_name(&self.state.local) {
            pairing::named(self.state.local.clone())
        } else {
            self.link.view.change(Phase::Failed(Error::InvalidName));
            return;
        };
        let phase = pair.states.borrow_and_update().clone();
        self.link.active = Some(pair);
        self.paired(phase);
    }

    pub(super) async fn choice(&mut self, op: Choice, value: String, serial: i32) {
        let view = &self.link.view;
        if !view.accepts(serial) {
            return;
        }
        let mobile = view.mobile;
        let action = match op {
            Choice::Cut if view.failure == Some(Error::Busy) => {
                let session = &self.state.access.session;
                if value != session.0.to_string() || session.0 == 0 {
                    return;
                }
                self.state.busy = true;
                self.publish();
                let result = access::cut(&self.bus, session.0, &session.2).await;
                self.state.busy = false;
                if let Err(e) = result {
                    self.state.notice = e.to_string();
                    self.state.last_cut = session.0;
                    self.state.level = 2;
                } else {
                    self.state.access.observe(Some(Default::default()));
                    self.begin(mobile);
                }
                return;
            }
            Choice::Enable if view.step == Step::Done && self.state.access.off() => {
                self.state.busy = true;
                self.publish();
                self.state.clear();
                let result = self.state.enable_access(true).await;
                self.state.busy = false;
                let _ = self.refresh.try_send(());
                if let Err(error) = result {
                    self.state.notice = error.to_string();
                    self.state.level = 2;
                } else {
                    self.link.view = View {
                        serial: serial.wrapping_add(1),
                        ..Default::default()
                    };
                }
                return;
            }
            Choice::Computers | Choice::Phone | Choice::Retry | Choice::Leave => {
                let back_to_search = op == Choice::Leave && view.step == Step::Connecting;
                if self.link.active.is_some() {
                    if op != Choice::Leave && view.step != Step::Searching {
                        return;
                    }
                    self.link.view.closing = true;
                    self.publish();
                    let phase = self.link.stop().await;
                    self.link.view.closing = false;
                    if matches!(phase, Phase::Done(_) | Phase::Failed(Error::Partial(_))) {
                        self.paired(phase);
                        return;
                    }
                }
                if op == Choice::Leave && !back_to_search {
                    self.link.view = View {
                        serial: serial.wrapping_add(1),
                        ..Default::default()
                    };
                } else {
                    self.begin(op == Choice::Phone || op == Choice::Retry && mobile);
                }
                return;
            }
            Choice::Choose if view.step == Step::Searching => {
                let Some(device) = view.devices.iter().find(|d| key(d) == value) else {
                    self.link.view.notice = Error::Gone.to_string();
                    return;
                };
                let device = device.clone();
                self.link.view.ip = device.ip.to_string();
                self.link.view.names = Some(Names {
                    viewer: device.name.clone(),
                    host: device.name.clone(),
                });
                Action::Choose(device)
            }
            Choice::Manual if view.step == Step::Searching && view.ready => {
                let repeated = self.link.view.repeated.take();
                let Ok(ip) = value.trim().parse() else {
                    self.link.view.notice = Error::InvalidAddress.to_string();
                    return;
                };
                // DHCP puede reasignar la IP. Permitir verificar la identidad
                // y completar un vínculo parcial tras avisar de la coincidencia.
                if repeated.map(|r| r.0) != Some(ip)
                    && let Some(t) = self.state.targets.iter().find(|t| {
                        t.routes
                            .is_some_and(|r| r.lan.ip() == std::net::IpAddr::V4(ip))
                    })
                {
                    self.link.view.repeated = Some((ip, t.peer.name.clone()));
                    return;
                }
                self.link.view.ip = ip.to_string();
                Action::Manual(ip)
            }
            Choice::Clear if view.step == Step::Searching => {
                self.link.view.repeated = None;
                self.link.view.notice.clear();
                self.link.view.ip.clear();
                Action::Clear
            }
            Choice::Alias if view.step == Step::Alias => Action::Alias(value),
            Choice::Approve if view.step == Step::Code && value == view.code => {
                Action::Confirm(value)
            }
            Choice::Reject if view.step == Step::Code => Action::Reject,
            _ => return,
        };
        if let Some(pair) = &self.link.active
            && pair.actions.send(action).await.is_err()
        {
            let phase = self.link.next().await;
            self.paired(phase);
        }
    }
}
