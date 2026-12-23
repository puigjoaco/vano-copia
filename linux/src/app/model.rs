use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use session::{AccessError, Installation, Peer, Role};
use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Read},
    net::SocketAddr,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use transport::{Probe, Route, Routes};

pub fn valid_name(name: &str) -> bool {
    session::valid_computer_name(name)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub name: String,
    pub theme: i32,
    pub glass: bool,
    pub microphone: bool,
    pub camera: bool,
    pub sound: bool,
    pub preferred: String,
    pub last: String,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub hardware: std::collections::BTreeMap<String, String>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            name: String::new(),
            theme: 0,
            glass: true,
            microphone: true,
            camera: true,
            sound: true,
            preferred: String::new(),
            last: String::new(),
            hardware: Default::default(),
        }
    }
}

impl Preferences {
    // Las llama el gestor (único escritor) y el visor después de abrir la instalación privada.
    pub fn load(dir: &Path) -> Result<Self> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join("ajustes.json"))
        {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            result => result?,
        };
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.mode() & 0o077 == 0
                && meta.len() <= 4096
                && meta.uid() == dir.metadata()?.uid(),
            "Archivo de ajustes inseguro"
        );
        let settings: Self =
            serde_json::from_reader(file.take(4097)).context("Ajustes ilegibles")?;
        ensure!(
            (0..=2).contains(&settings.theme)
                // Los nombres antiguos se pueden corregir en Este equipo.
                && (settings.name.is_empty() || settings.name != "--cpu" && session::valid_name(&settings.name)),
            "Ajustes inválidos"
        );
        Ok(settings)
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, self)?;
        ensure!(
            file.as_file().metadata()?.len() <= 4096,
            "Demasiados ajustes"
        );
        file.as_file().sync_all()?;
        file.persist(dir.join("ajustes.json"))?;
        Ok(File::open(dir)?.sync_all()?)
    }

    pub fn local(&self, tower: bool, dmi: &Path) -> (String, &'static str) {
        let read = |key| {
            std::fs::read_to_string(dmi.join(key))
                .unwrap_or_default()
                .to_ascii_lowercase()
        };
        let vendor = read("sys_vendor");
        let product = read("product_name");
        let (name, kind) = if tower || matches!(read("chassis_type").trim(), "3" | "6" | "7") {
            ("Torre", "tower")
        } else if vendor.contains("micro-star") || vendor.trim() == "msi" || product.contains("msi")
        {
            ("MSI", "msi")
        } else if vendor.contains("samsung") || product.contains("galaxy book") {
            ("Galaxy Book", "book")
        } else {
            ("Este equipo", "book")
        };
        (
            if self.name.is_empty() {
                name.into()
            } else {
                self.name.clone()
            },
            kind,
        )
    }

    pub fn order(&self, peers: &mut [Target]) {
        peers.sort_by_key(|t| (t.peer.pin != self.preferred, t.peer.pin != self.last));
    }

    // Las instalaciones antiguas no anunciaban el modelo. Conservar la primera
    // identificación por huella para que un cambio de alias no cambie el dibujo.
    pub fn identify(&mut self, peers: &[Target], devices: &[Peer]) -> bool {
        let previous = self.hardware.clone();
        self.hardware.retain(|pin, _| {
            peers.iter().any(|p| p.peer.pin == *pin) || devices.iter().any(|p| p.pin == *pin)
        });
        for p in peers.iter().map(|t| &t.peer).chain(devices) {
            if p.role == Role::MobileHost {
                continue;
            }
            let kind = match p.name.as_str() {
                "Torre" => "tower",
                "MSI" => "msi",
                _ => continue,
            };
            self.hardware
                .entry(p.pin.clone())
                .or_insert_with(|| kind.into());
        }
        previous != self.hardware
    }

    pub fn forget(&mut self, pin: &str) {
        if self.preferred == pin {
            self.preferred.clear();
        }
        if self.last == pin {
            self.last.clear();
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub peer: Peer,
    pub routes: Option<Routes>,
    pub wake: bool,
    pub fallback: bool,
    pub status: &'static str,
}

pub const READY: &str = "Disponible";
pub const BUSY: &str = "En uso";
pub const HOME: &str = "Solo en casa";
pub const OFFLINE: &str = "No responde";
pub const VPN: &str = "VPN";

impl Target {
    pub fn outside(&self) -> bool {
        self.routes
            .is_some_and(|r| r.public.is_some() || r.discovery.is_some() || self.fallback)
    }

    pub fn rejection(&self, auto: bool) -> Option<&'static str> {
        match self.status {
            HOME => Some("home"),
            BUSY if auto => Some("busy"),
            OFFLINE if auto && !self.fallback => Some("offline"),
            VPN if auto => Some("vpn"),
            _ if self.routes.is_none() => Some("address"),
            _ => None,
        }
    }
}

pub fn grouped(pin: &str) -> String {
    let mut text = String::new();
    for (i, ch) in pin.chars().enumerate() {
        if i == 32 {
            text.push('\n');
        } else if i > 0 && i % 4 == 0 {
            text.push(' ');
        }
        text.push(ch);
    }
    text
}

pub fn select(app: &mut Installation, peer: &Peer) -> Result<()> {
    app.select_viewer(Some(&peer.name))?;
    ensure!(
        app.peer(Role::Viewer)?.as_ref() == Some(&peer.pin),
        AccessError::Revoked
    );
    Ok(())
}

pub fn targets(app: &mut Installation) -> Result<Vec<Target>> {
    let own = app.identity.fingerprint();
    let mut targets = Vec::new();
    for peer in app.peers(Role::Viewer)? {
        if peer.pin == own {
            continue;
        }
        select(app, &peer)?;
        let (routes, fallback) = Routes::for_probe(app)
            .unwrap_or_default()
            .map_or((None, false), |(r, backup)| (Some(r), backup));
        targets.push(Target {
            status: if routes.is_none() {
                "Sin dirección"
            } else {
                "Comprobando…"
            },
            peer,
            routes,
            fallback,
            wake: transport::wake::available(app),
        });
    }
    Ok(targets)
}

pub fn edit_address(app: &mut Installation, peer: &Peer, text: &str) -> Result<()> {
    let text = text.trim();
    let address: SocketAddr = if text.contains(':') {
        text.to_owned()
    } else {
        format!("{text}:48372")
    }
    .parse()
    .context("Escribe la dirección del equipo en tu red, por ejemplo 192.168.4.27")?;
    ensure!(
        address.port() != 0
            && matches!(address.ip(), std::net::IpAddr::V4(ip) if ip.is_private() || ip.is_loopback()),
        "Escribe la dirección del equipo en tu red, por ejemplo 192.168.4.27"
    );
    ensure!(
        !targets(app)?
            .iter()
            .any(|t| t.peer.pin != peer.pin && t.routes.as_ref().is_some_and(|r| r.lan == address)),
        "Otro equipo ya usa esa dirección"
    );
    select(app, peer)?;
    let _claim = app.claim()?.context(AccessError::LocalBusy)?;
    Routes::save_lan(app, address)
}

pub async fn availability(probe: Probe, outside: bool) -> &'static str {
    let lan = AtomicBool::new(false);
    let result = probe
        .available(|_, _, kind| {
            if kind == Route::Lan {
                lan.store(true, Ordering::Relaxed);
            }
            Ok(())
        })
        .await;
    match result {
        Ok(true) => READY,
        Ok(false) => BUSY,
        Err(e) if AccessError::of(&e) == Some(AccessError::Vpn) => VPN,
        Err(_) if !outside && !lan.into_inner() => HOME,
        Err(_) => OFFLINE,
    }
}

#[derive(Default)]
pub struct Countdown {
    pub seconds: i32,
    pub undo: String,
    started: bool,
}

impl Countdown {
    pub fn start(&mut self, eligible: bool) {
        if !std::mem::replace(&mut self.started, true) && eligible {
            self.seconds = 4;
        }
    }

    pub fn stop(&mut self) {
        // El primer estado del bus puede llegar después de una acción manual.
        self.started = true;
        self.seconds = 0;
    }

    pub fn tick(&mut self, immediate: bool) -> bool {
        if self.seconds == 0 {
            return false;
        }
        self.seconds = if immediate { 0 } else { self.seconds - 1 };
        self.seconds == 0
    }
}
