use super::{Installation, Peer, Role, read_private, valid_name, valid_pin};
use anyhow::{Result, ensure};
use std::net::SocketAddrV4;
use unicode_width::UnicodeWidthChar;

pub fn valid_computer_name(name: &str) -> bool {
    // Los cuatro rellenos hangul son alfanuméricos e ignorables por
    // defecto. Algunos tienen anchura positiva aunque no dibujen nada.
    valid_name(name)
        && !name.starts_with('-')
        && name.chars().any(char::is_alphanumeric)
        && name.chars().all(|c| {
            !matches!(c, '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}')
                && c.width().is_some_and(|width| width > 0)
        })
}

/// Lo que vio el usuario al comparar el código. Una nueva confirmación es
/// necesaria si mientras tanto se revocó una de las direcciones existentes.
#[derive(Debug, PartialEq, Eq)]
pub struct ComputerPlan {
    suggestion: String,
    viewer: Peer,
    host: Peer,
    add_viewer: bool,
    add_host: bool,
}

impl ComputerPlan {
    /// Solo se propone un alias si los dos permisos son nuevos. Un alias
    /// existente pertenece a la identidad y se conserva al completar el alta.
    pub fn needs_alias(&self) -> bool {
        self.add_viewer && self.add_host && self.viewer.name != self.suggestion
    }

    pub fn names(&self) -> (&str, &str) {
        (&self.viewer.name, &self.host.name)
    }
}

fn available(base: &str, peers: &[Peer], pin: &str) -> String {
    let taken = |name: &str| {
        // «abrir» sin nombre da preferencia a Torre. Una sugerencia remota
        // no puede apropiarse de esa selección si ya hay destinos.
        peers.iter().any(|p| {
            p.pin != pin
                && (p.name.to_lowercase() == name.to_lowercase()
                    || (p.role == Role::Viewer
                        && name.eq_ignore_ascii_case(Role::Viewer.default_name())))
        })
    };
    if !taken(base) {
        return base.into();
    }
    for n in 2.. {
        let suffix = format!(" {n}");
        let prefix = &base[..base.floor_char_boundary((48 - suffix.len()).min(base.len()))];
        let name = format!("{}{suffix}", prefix.trim_end());
        if !taken(&name) {
            return name;
        }
    }
    unreachable!()
}

impl Installation {
    pub fn plan_computer(&self, pin: &str, suggestion: &str) -> Result<ComputerPlan> {
        ensure!(
            valid_pin(pin) && pin != self.identity.fingerprint() && valid_computer_name(suggestion),
            "equipo no admisible"
        );
        let mut all = self.devices()?;
        all.extend(self.peers(Role::Viewer)?);
        ensure!(
            !all.iter()
                .any(|p| p.pin == pin && p.role == Role::MobileHost),
            "huella ya registrada como teléfono"
        );
        let existing = |role| all.iter().find(|p| p.pin == pin && p.role == role);
        let viewer = existing(Role::Viewer);
        let host = existing(Role::Host);
        let base = viewer
            .or(host)
            .map(|p| p.name.as_str())
            .filter(|name| valid_computer_name(name))
            .unwrap_or(suggestion);
        let name = available(base, &all, pin);
        let direction = |role, peer: Option<&Peer>| -> Result<Peer> {
            if let Some(peer) = peer {
                return Ok(peer.clone());
            }
            self.check_pairing(role, &name, Some(pin))?;
            Ok(Peer {
                role,
                name: name.clone(),
                pin: pin.into(),
            })
        };
        Ok(ComputerPlan {
            suggestion: suggestion.into(),
            viewer: direction(Role::Viewer, viewer)?,
            host: direction(Role::Host, host)?,
            add_viewer: viewer.is_none(),
            add_host: host.is_none(),
        })
    }

    /// Solo tras ambas confirmaciones. Publicar primero la ruta, después
    /// el destino y al final el permiso de entrada. Repetir completa lo que falte.
    pub fn approve_computer(&self, plan: &ComputerPlan, lan: SocketAddrV4) -> Result<()> {
        let _edit = self.edit()?;
        let peer = &plan.viewer;
        ensure!(
            self.plan_computer(&peer.pin, &plan.suggestion)? == *plan,
            "cambiaron los vínculos durante el alta"
        );
        ensure!(
            (lan.ip().is_private() || lan.ip().is_loopback()) && lan.port() != 0,
            "ruta LAN inválida"
        );
        // Conservar las rutas externas aprendidas anteriormente para esta
        // misma huella. Un archivo huérfano no otorga ninguna confianza.
        let mut route = [0; 18];
        if !plan.add_viewer {
            if let Some(raw) = read_private(&self.route_path(peer))?
                && let Some(bytes) = raw.strip_prefix(peer.pin.as_bytes())
                && bytes.len() == route.len()
            {
                route.copy_from_slice(bytes);
            }
        } else if self.read_source()?.as_ref() == Some(&peer.pin) {
            self.write_source(None)?;
        }
        route[..4].copy_from_slice(&lan.ip().octets());
        if route[4..6] == [0, 0] {
            route[4..6].copy_from_slice(&lan.port().to_be_bytes());
        }
        self.write_route(peer, &route, false)?;
        for (add, p) in [(plan.add_viewer, peer), (plan.add_host, &plan.host)] {
            if add {
                let mut peers = self.peers(p.role)?;
                peers.push(p.clone());
                self.save_peers(p.role, &peers)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fingerprint;

    #[test]
    fn suggested_tower_cannot_become_the_default_over_an_existing_destination() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = Installation::open(&dir.path().join("app"))?;
        let home = fingerprint(b"casa");
        app.approve_named(Role::Viewer, &home, "Casa")?;
        let plan = app.plan_computer(&fingerprint(b"nuevo"), "Torre")?;
        assert_eq!(plan.names(), ("Torre 2", "Torre 2"));
        app.approve_computer(&plan, "192.168.1.1:48372".parse()?)?;
        assert!(app.select_viewer(None).is_err());
        app.select_viewer(Some("Casa"))?;
        assert_eq!(app.peer(Role::Viewer)?, Some(home));
        Ok(())
    }

    #[test]
    fn invisible_characters_cannot_disguise_an_alias() {
        for c in [
            '\u{115f}', '\u{1160}', '\u{3164}', '\u{ffa0}', '\u{0345}', '\u{200b}',
        ] {
            assert!(!valid_computer_name(&c.to_string()));
            assert!(!valid_computer_name(&format!("Torre{c}")));
        }
        assert!(valid_computer_name("Peña 서울"));
    }

    #[test]
    fn names_are_suggestions_and_never_replace_another_identity() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let app = Installation::open(&dir.path().join("app"))?;
        let pin = fingerprint(b"nuevo");
        for bad in [
            "",
            " ",
            "-mesa",
            "--cpu",
            " A",
            "B ",
            ".",
            "..",
            "a/b",
            "a\nb",
            "a\u{202e}b",
            "a%f",
            "A;B",
            &"á".repeat(25),
        ] {
            assert!(!valid_computer_name(bad));
            assert!(app.plan_computer(&pin, bad).is_err());
        }
        assert!(
            app.plan_computer(&app.identity.fingerprint(), "Local")
                .is_err()
        );
        let phone = fingerprint(b"movil");
        app.approve_named(Role::MobileHost, &phone, "MSI")?;
        assert!(app.plan_computer(&phone, "Nuevo").is_err());
        app.approve_named(Role::Viewer, &fingerprint(b"otro"), "MSI 2")?;
        let plan = app.plan_computer(&pin, "msi")?;
        assert_eq!(plan.names(), ("msi 3", "msi 3"));
        app.approve_computer(&plan, "192.168.1.5:48372".parse()?)?;
        assert!(app.peers(Role::MobileHost)?.iter().any(|p| p.pin == phone));
        assert_eq!(app.peers(Role::Viewer)?.len(), 2);
        let base = format!("{}X", "界".repeat(15));
        let long = format!("{base}á");
        app.approve_named(Role::Host, &fingerprint(b"largo"), &long)?;
        let suffix = app.plan_computer(&fingerprint(b"duplicado"), &long)?;
        assert_eq!(suffix.names().0, format!("{base} 2"));
        Ok(())
    }

    #[test]
    fn stale_plan_does_not_restore_revoked_access_or_overwrite_a_route() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("app");
        let app = Installation::open_shared(&path)?;
        let other = Installation::open_shared(&path)?;
        let pin = fingerprint(b"equipo");
        app.approve_named(Role::Host, &pin, "Nombre local")?;
        let plan = app.plan_computer(&pin, "Nombre remoto")?;
        assert_eq!(plan.names(), ("Nombre local", "Nombre local"));
        other.revoke_named(Role::Host, "Nombre local")?;
        assert!(
            app.approve_computer(&plan, "192.168.1.6:48372".parse()?)
                .is_err()
        );
        assert!(app.peers(Role::Host)?.is_empty());
        assert!(app.peers(Role::Viewer)?.is_empty());
        assert!(!app.route_path(&plan.viewer).exists());
        Ok(())
    }

    #[test]
    fn recover_published_viewer_without_implicit_update_grant_or_losing_routes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let pin = fingerprint(b"torre");
        // Estado después de publicar el destino pero antes de permitir.
        let path = dir.path().join("app");
        let app = Installation::open(&path)?;
        crate::write_new(&path, "routes", &[pin.as_bytes(), &[1; 18]].concat())?;
        crate::write_new(&path, "viewer", pin.as_bytes())?;
        app.save_wake_data(&[7; 14])?;
        let plan = app.plan_computer(&pin, "Torre")?;
        app.approve_computer(&plan, "192.168.2.7:48372".parse()?)?;
        assert_eq!(app.update_source()?, None);
        assert_eq!(app.peer(Role::Host)?, Some(pin.clone()));
        assert_eq!(&app.route_data()?.unwrap()[4..], &[1; 14]);
        assert_eq!(app.wake_data()?.unwrap(), [7; 14]);
        app.set_update_source(Some(&pin))?;
        let plan = app.plan_computer(&pin, "Sobrescribir")?;
        assert_eq!(plan.names(), ("Torre", "Torre"));
        app.approve_computer(&plan, "192.168.2.8:48372".parse()?)?;
        assert_eq!(&app.route_data()?.unwrap()[..6], &[192, 168, 2, 8, 1, 1]);
        assert_eq!(app.update_source()?, Some(pin));
        Ok(())
    }
}
