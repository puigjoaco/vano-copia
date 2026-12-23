use super::*;
use transport::Routes;

// Las consultas preparan una instantánea y sueltan el archivo antes de
// esperar a la red. Un toque puede abrir el escritorio inmediatamente.
static STORE: Mutex<()> = Mutex::new(());

fn access<T>(path: &str, f: impl FnOnce(Installation) -> Result<T>) -> Result<T> {
    let _guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    f(Installation::open(Path::new(path))?)
}

pub fn open(path: &str) -> Result<Installation> {
    access(path, Ok)
}

pub fn check_route(tower: bool, route: Route) -> Result<()> {
    ensure!(tower || route == Route::Lan, "sin ruta");
    Ok(())
}

pub fn select(app: &mut Installation, pin: &str) -> Result<String> {
    let peer = app
        .peers(Role::Viewer)?
        .into_iter()
        .find(|p| p.pin == pin)
        .context("equipo desconocido")?;
    app.select_viewer(Some(&peer.name))?;
    Ok(peer.name)
}

pub fn probe(path: &str, pin: &str) -> Result<(transport::Probe, bool)> {
    access(path, |mut app| {
        let tower = select(&mut app, pin)? == Role::Viewer.default_name();
        Ok((transport::Probe::new(&app)?, tower))
    })
}

pub fn save_lan(app: &Installation, lan: SocketAddr) -> Result<()> {
    Routes {
        lan,
        public: None,
        discovery: None,
    }
    .save(app)
}

pub fn list(path: &str, pending: &str, fallback: &str, forget: &str) -> Result<String> {
    use std::fmt::Write;
    access(path, |mut app| {
        if !forget.is_empty() {
            let name = select(&mut app, forget)?;
            app.revoke_named(Role::Viewer, &name)?;
        }
        let mut rows = String::new();
        for peer in app.peers(Role::Viewer)? {
            app.select_viewer(Some(&peer.name))?;
            let tower = peer.name == Role::Viewer.default_name();
            // SharedPreferences conserva la dirección antigua de Torre o
            // la de un alta interrumpida antes de guardar las rutas.
            let matches = if pending.is_empty() {
                tower
            } else {
                peer.name == pending
            };
            // Una ruta dañada no debe ocultar esta ficha ni las demás.
            let lan = match Routes::load(&app) {
                Ok(Some(routes)) => Some(routes.lan),
                Ok(None) if matches => address(fallback)
                    .ok()
                    .filter(|lan| save_lan(&app, *lan).is_ok()),
                _ => None,
            };
            let lan = lan.map(|addr| addr.to_string()).unwrap_or_default();
            let wake = transport::wake::available(&app);
            // El formato de session excluye tabuladores y saltos en nombres.
            writeln!(rows, "{}\t{}\t{lan}\t{wake}\t{tower}", peer.pin, peer.name)?;
        }
        Ok(rows)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tower_can_use_public_or_discovery_routes() {
        for route in [Route::Lan, Route::Public, Route::Discover] {
            assert!(check_route(true, route).is_ok());
            assert_eq!(check_route(false, route).is_ok(), route == Route::Lan);
        }
    }

    #[test]
    fn migration_before_and_after_first_session_preserves_routes_and_mac() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("phone");
        let path = path.to_str().unwrap();
        let pin = "a".repeat(64);
        let app = open(path)?;
        app.approve(Role::Viewer, &pin)?;
        drop(app);
        assert!(list(path, "", "invalid", "")?.contains("Torre\t\tfalse\ttrue"));
        let expected = format!("{pin}\tTorre\t192.168.1.10:48372\tfalse\ttrue\n");
        assert_eq!(list(path, "", "192.168.1.10", "")?, expected);
        assert_eq!(list(path, "", "", "")?, expected);

        let app = open(path)?;
        let routes = Routes {
            lan: address("192.168.1.10")?,
            public: Some("94.26.61.21".parse()?),
            discovery: Some("100.100.1.1".parse()?),
        };
        routes.save(&app)?;
        app.save_wake_data(&[192, 168, 1, 10, 2, 1, 2, 3, 4, 5, 192, 168, 1, 255])?;
        drop(app);
        let rows = list(path, "", "192.168.1.99", "")?;
        assert_eq!(rows, expected.replace("false", "true"));
        assert_eq!(Routes::load(&open(path)?)?, Some(routes));
        Ok(())
    }

    #[test]
    fn interrupted_pairing_only_fills_the_matching_route_and_forget_is_by_pin() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("phone");
        let path = path.to_str().unwrap();
        let tower = "a".repeat(64);
        let book = "b".repeat(64);
        let msi = "c".repeat(64);
        let mut app = open(path)?;
        for (name, pin) in [("Torre", &tower), ("Galaxy Book", &book), ("MSI", &msi)] {
            app.approve_named(Role::Viewer, pin, name)?;
        }
        select(&mut app, &tower)?;
        save_lan(&app, address("192.168.1.11")?)?;
        select(&mut app, &book)?;
        save_lan(&app, address("192.168.1.12")?)?;
        drop(app);
        let rows = list(path, "MSI", "192.168.1.13", "")?;
        assert_eq!(rows.lines().count(), 3);
        assert!(rows.contains("Galaxy Book\t192.168.1.12:48372\tfalse\tfalse"));
        assert!(rows.contains("MSI\t192.168.1.13:48372\tfalse\tfalse"));
        let (_probe, wan) = probe(path, &tower)?;
        assert!(wan);
        assert!(!probe(path, &msi)?.1);
        let mut app = open(path)?;
        select(&mut app, &book)?;
        app.save_route_data(&[0; 18])?;
        drop(app);
        let damaged = list(path, "Galaxy Book", "192.168.1.14", "")?;
        assert_eq!(damaged, rows.replace("192.168.1.12:48372", ""));
        let left = list(path, "", "", &book)?;
        assert_eq!(left.lines().count(), 2);
        assert!(left.contains("Torre\t192.168.1.11:48372"));
        assert!(!left.contains("Galaxy Book"));
        assert!(probe(path, &book).is_err());
        assert!(list(path, "", "", &book).is_err());
        assert_eq!(list(path, "", "", "")?, left);
        Ok(())
    }
}
