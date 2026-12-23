//! Una sola sesión por instalación. Las concesiones son direccionales.
#[cfg(target_os = "linux")]
mod computer;
#[cfg(target_os = "linux")]
pub use computer::{ComputerPlan, valid_computer_name};

use anyhow::{Context, Result, ensure};
use rcgen::{CertificateParams, KeyPair, PKCS_ED25519};
use ring::digest::{SHA256, digest};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Host,
    /// Concesión separada para el teléfono, con el mismo permiso de escritorio.
    MobileHost,
    Viewer,
}

/// Diagnósticos públicos que pueden guiar una decisión de la aplicación.
/// El texto sigue siendo compatible con los clientes de terminal y Android.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessError {
    Busy,
    LocalBusy,
    MissingWake,
    Ambiguous,
    Unknown,
    Unpaired,
    Vpn,
    NoRoute,
    MissingRoute,
    Revoked,
    Ended,
}

impl AccessError {
    pub fn of(error: &anyhow::Error) -> Option<Self> {
        error.downcast_ref().copied()
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Busy => "equipo ocupado",
            Self::LocalBusy => "Este equipo ya controla otro escritorio o está siendo controlado.",
            Self::MissingWake => "Conecta primero con el equipo encendido para aprender su MAC.",
            Self::Ambiguous => "indica el nombre del equipo",
            Self::Unknown => "emisor desconocido",
            Self::Unpaired => "primero debes emparejar los equipos",
            Self::Vpn => "VPN",
            Self::NoRoute => "sin ruta",
            Self::MissingRoute => "guarda la dirección con vano rutas LAN:PUERTO",
            Self::Revoked => "acceso revocado",
            Self::Ended => "sesión terminada",
        }
    }
}

impl std::fmt::Display for AccessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for AccessError {}

#[derive(Debug)]
pub struct AlreadyPaired(pub String);

impl std::fmt::Display for AlreadyPaired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("el equipo o su nombre ya está registrado")
    }
}

impl std::error::Error for AlreadyPaired {}

pub fn fingerprint(der: &[u8]) -> String {
    digest(&SHA256, der)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    pub role: Role,
    pub name: String,
    pub pin: String,
}

fn valid_pin(pin: &str) -> bool {
    pin.len() == 64
        && pin
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name.trim() == name
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || " ._-".contains(c))
}

pub struct Identity {
    pub certificate: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

impl Identity {
    pub fn key(&self) -> PrivateKeyDer<'static> {
        self.key.clone_key()
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.certificate)
    }
}

pub struct Installation {
    directory: PathBuf,
    _lock: File,
    selected: Option<String>,
    pub identity: Identity,
}

pub struct GestureHint {
    directory: std::path::PathBuf,
    next: u8,
}

impl GestureHint {
    /// Solo después de que Plasma acepte mostrar la pista en este visor.
    pub fn shown(self) -> Result<()> {
        let mut temp = NamedTempFile::new_in(&self.directory)?;
        temp.write_all(&[self.next])?;
        temp.persist(self.directory.join("pistas"))?;
        Ok(())
    }
}

fn write_new(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(dir.join(name))?;
    File::open(dir).and_then(|f| f.sync_all())
        .context("archivo guardado y activo, durabilidad sin confirmar. Revoca si no deseas conservar el vínculo")?;
    Ok(())
}

fn read_private(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.mode() & 0o077 == 0 && meta.uid() == uid(),
        "archivo de identidad inseguro"
    );
    let mut bytes = Vec::new();
    file.take(8193).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 8192, "archivo de identidad demasiado grande");
    Ok(Some(bytes))
}

fn uid() -> u32 {
    // SAFETY: geteuid no toma argumentos ni modifica memoria del proceso.
    unsafe { libc::geteuid() }
}

impl Installation {
    pub fn gesture_hint(&self) -> Result<Option<GestureHint>> {
        let count = match read_private(&self.directory.join("pistas"))?.as_deref() {
            None => 0,
            Some(&[n @ 0..=2]) => n,
            _ => return Ok(None),
        };
        Ok(Some(GestureHint {
            directory: self.directory.clone(),
            next: count + 1,
        }))
    }

    pub fn open(dir: &Path) -> Result<Self> {
        Self::load(dir, false)
    }

    /// La escucha y el visor excluyen las altas antiguas. El alta recíproca
    /// reserva el escritorio con claim() y escribe bajo el bloqueo breve.
    pub fn open_shared(dir: &Path) -> Result<Self> {
        Self::load(dir, true)
    }

    fn load(dir: &Path, shared: bool) -> Result<Self> {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let meta = dir.symlink_metadata()?;
        ensure!(
            meta.is_dir() && meta.uid() == uid() && meta.mode() & 0o077 == 0,
            "Vano necesita un directorio privado del usuario con modo 0700"
        );
        let lock = File::open(dir)?;
        if shared {
            lock.try_lock_shared()
                .context("Vano está en uso exclusivo")?;
        } else {
            lock.try_lock()
                .context("Vano ya está activo. Detén vano.service o cierra la sesión antes de administrar los equipos")?;
        }
        let data = match read_private(&dir.join("identity"))? {
            Some(data) => data,
            None => {
                ensure!(
                    !dir.join("host").try_exists()?
                        && !dir.join("mobile").try_exists()?
                        && !dir.join("viewer").try_exists()?,
                    "falta la identidad de los equipos emparejados"
                );
                let key = KeyPair::generate_for(&PKCS_ED25519)?;
                let cert = CertificateParams::new(vec!["vano.local".into()])?.self_signed(&key)?;
                let mut data = (cert.der().len() as u32).to_be_bytes().to_vec();
                data.extend_from_slice(cert.der());
                data.extend(key.serialize_der());
                // El servicio y el visor pueden arrancar juntos por primera vez.
                // Si el otro publicó su identidad antes, cargar esa misma.
                match write_new(dir, "identity", &data) {
                    Ok(()) => data,
                    Err(e)
                        if e.downcast_ref::<tempfile::PersistError>()
                            .is_some_and(|p| p.error.kind() == ErrorKind::AlreadyExists) =>
                    {
                        read_private(&dir.join("identity"))?.context("falta la identidad")?
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        let mut data = data.as_slice();
        let mut size = [0; 4];
        data.read_exact(&mut size)?;
        let (cert, key) = data
            .split_at_checked(u32::from_be_bytes(size) as usize)
            .context("identidad truncada")?;
        let identity = Identity {
            certificate: CertificateDer::from(cert.to_vec()),
            key: PrivatePkcs8KeyDer::from(key.to_vec()).into(),
        };
        rustls::sign::CertifiedKey::from_der(
            vec![identity.certificate.clone()],
            identity.key(),
            &rustls::crypto::aws_lc_rs::default_provider(),
        )
        .context("identidad dañada")?;
        Ok(Self {
            directory: dir.into(),
            _lock: lock,
            selected: None,
            identity,
        })
    }

    /// Un único escritorio por instalación. La identidad no se reemplaza
    /// al actualizar vínculos o rutas. El sistema libera el bloqueo si el proceso muere.
    pub fn claim(&self) -> Result<Option<File>> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.directory.join("identity"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn peers(&self, role: Role) -> Result<Vec<Peer>> {
        let Some(raw) = read_private(&self.directory.join(role.file()))? else {
            return Ok(Vec::new());
        };
        let raw = String::from_utf8(raw)?;
        // El formato anterior guarda una huella sin salto final. Se convierte
        // en lista solo cuando se añade un vínculo, en una sustitución atómica.
        if valid_pin(&raw) {
            return Ok(vec![Peer {
                role,
                pin: raw,
                name: role.default_name().into(),
            }]);
        }
        ensure!(raw.ends_with('\n'), "vínculo dañado");
        let mut peers = Vec::<Peer>::new();
        for line in raw.lines() {
            let (pin, name) = line.split_once(' ').context("vínculo incompleto")?;
            ensure!(
                valid_pin(pin)
                    && valid_name(name)
                    && !peers.iter().any(|p| p.name == name || p.pin == pin),
                "vínculo dañado"
            );
            peers.push(Peer {
                role,
                pin: pin.into(),
                name: name.into(),
            });
        }
        Ok(peers)
    }

    pub fn devices(&self) -> Result<Vec<Peer>> {
        let mut devices = self.peers(Role::Host)?;
        devices.extend(self.peers(Role::MobileHost)?);
        Ok(devices)
    }

    fn lock_file(&self, name: &str) -> Result<File> {
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.directory.join(name))?;
        let meta = lock.metadata()?;
        ensure!(
            meta.is_file() && meta.mode() & 0o077 == 0 && meta.uid() == uid(),
            "archivo de bloqueo inseguro"
        );
        Ok(lock)
    }

    /// Distinguir un servicio apagado de uno en marcha sin bus accesible.
    pub fn claim_service(&self) -> Result<Option<File>> {
        let lock = self.lock_file("servicio.lock")?;
        // Una consulta de service_running() puede coincidir con el arranque.
        for attempt in 0..=5 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            match lock.try_lock() {
                Ok(()) => return Ok(Some(lock)),
                Err(fs::TryLockError::WouldBlock) => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(None)
    }

    pub fn service_running(&self) -> Result<bool> {
        match self.lock_file("servicio.lock")?.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(fs::TryLockError::WouldBlock) => Ok(true),
            Err(e) => Err(e.into()),
        }
    }

    // Nunca bloquear un archivo que se sustituye mediante rename. Mantener el
    // bloqueo solo mientras se leen y escriben los archivos, nunca durante IPC.
    fn edit(&self) -> Result<File> {
        let mut lock = self.lock_file("vinculos.lock")?;
        lock.lock()?;
        // Antes del primer cambio, incluso del primer emparejamiento. SDDM
        // solo lee devices() y puede seguir usando su montaje de solo lectura.
        if cfg!(target_os = "linux") && lock.metadata()?.len() == 0 {
            if read_private(&self.directory.join("actualizaciones"))?.is_none() {
                let hosts = self.peers(Role::Host)?;
                let inherited = self.peers(Role::Viewer)?.into_iter().find(|p| {
                    p.name == Role::Viewer.default_name() && hosts.iter().any(|h| h.pin == p.pin)
                });
                self.write_source(inherited.as_ref().map(|p| p.pin.as_str()))?;
            }
            // Tras una interrupción se conserva el origen ya publicado. Una
            // baja posterior o la pérdida del archivo no repite la migración.
            lock.write_all(b"1")?;
            lock.sync_all()?;
            File::open(&self.directory)?.sync_all()?;
        }
        Ok(lock)
    }

    /// Permiso local de recibir ejecutables. No se añade a devices() ni a TLS de entrada.
    pub fn update_source(&self) -> Result<Option<String>> {
        let _edit = self.edit()?;
        self.read_source()
    }

    fn read_source(&self) -> Result<Option<String>> {
        let Some(raw) = read_private(&self.directory.join("actualizaciones"))? else {
            return Ok(None);
        };
        if raw == b"ninguno" {
            return Ok(None);
        }
        let pin = String::from_utf8(raw)?;
        ensure!(valid_pin(&pin), "origen de actualizaciones dañado");
        Ok(Some(pin))
    }

    pub fn set_update_source(&self, pin: Option<&str>) -> Result<()> {
        let _edit = self.edit()?;
        if let Some(pin) = pin {
            ensure!(
                self.peers(Role::Viewer)?.iter().any(|p| p.pin == pin),
                AccessError::Unknown
            );
        }
        self.write_source(pin)
    }

    /// Revalidar la huella seleccionada tras la descarga y mantener el
    /// permiso hasta lanzar la prueba o sustituir el ejecutable. Soltar el
    /// bloqueo antes de esperar al proceso hijo o reiniciar la escucha.
    pub fn authorize_update(&self) -> Result<File> {
        let edit = self.edit()?;
        let pin = self.peer(Role::Viewer)?.context(AccessError::Revoked)?;
        ensure!(
            self.read_source()?.as_ref() == Some(&pin),
            "origen de actualizaciones revocado"
        );
        Ok(edit)
    }

    fn write_source(&self, pin: Option<&str>) -> Result<()> {
        let mut temp = NamedTempFile::new_in(&self.directory)?;
        temp.write_all(pin.unwrap_or("ninguno").as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(self.directory.join("actualizaciones"))?;
        Ok(File::open(&self.directory)?.sync_all()?)
    }

    pub fn peer(&self, role: Role) -> Result<Option<String>> {
        Ok(self.selected_peer(role)?.map(|p| p.pin))
    }

    fn selected_peer(&self, role: Role) -> Result<Option<Peer>> {
        let mut peers = self.peers(role)?;
        if role == Role::Viewer
            && let Some(pin) = &self.selected
        {
            peers.retain(|p| p.pin == *pin);
        }
        ensure!(peers.len() <= 1, AccessError::Ambiguous);
        Ok(peers.pop())
    }

    /// Fijar la huella una vez. Una revocación no puede cambiar el destino
    /// de una reconexión, ni siquiera si se reutiliza el nombre.
    pub fn select_viewer(&mut self, name: Option<&str>) -> Result<()> {
        let peers = self.peers(Role::Viewer)?;
        let peer = match name {
            Some(name) => peers
                .iter()
                .find(|p| p.name == name)
                .context(AccessError::Unknown)?,
            None => match peers.as_slice() {
                [] => anyhow::bail!(AccessError::Unpaired),
                [only] => only,
                _ => peers
                    .iter()
                    .find(|p| p.name == Role::Viewer.default_name())
                    .context(AccessError::Ambiguous)?,
            },
        };
        self.selected = Some(peer.pin.clone());
        Ok(())
    }

    pub fn approve(&self, role: Role, peer: &str) -> Result<()> {
        self.approve_named(role, peer, role.default_name())
    }

    pub fn approve_named(&self, role: Role, pin: &str, name: &str) -> Result<()> {
        let _edit = self.edit()?;
        ensure!(
            pin != self.identity.fingerprint() && valid_pin(pin),
            "huella no admisible"
        );
        self.check_pairing(role, name, Some(pin))?;
        let mut peers = self.peers(role)?;
        peers.push(Peer {
            role,
            pin: pin.into(),
            name: name.into(),
        });
        self.save_peers(role, &peers)
    }

    pub fn check_pairing(&self, role: Role, name: &str, pin: Option<&str>) -> Result<()> {
        ensure!(
            valid_name(name) && (role != Role::Viewer || name != "--cpu"),
            "nombre de equipo no admisible"
        );
        let peers = if role == Role::Viewer {
            self.peers(role)?
        } else {
            self.devices()?
        };
        if let Some(p) = peers.iter().find(|p| Some(p.pin.as_str()) == pin) {
            ensure!(p.role == role, "el equipo o su nombre ya está registrado");
            anyhow::bail!(AlreadyPaired(p.name.clone()));
        }
        ensure!(
            peers.iter().all(|p| p.name != name),
            "el equipo o su nombre ya está registrado"
        );
        // No confirmar al otro extremo un alta que ya no cabe en este archivo.
        if let Some(pin) = pin {
            let used: usize = peers
                .iter()
                .filter(|p| p.role == role)
                .map(|p| p.pin.len() + p.name.len() + 2)
                .sum();
            ensure!(
                used + pin.len() + name.len() + 2 <= 8192,
                "lista de equipos llena"
            );
        }
        Ok(())
    }

    fn save_peers(&self, role: Role, peers: &[Peer]) -> Result<()> {
        let path = self.directory.join(role.file());
        if peers.is_empty() {
            fs::remove_file(path)?;
        } else {
            let mut temp = NamedTempFile::new_in(&self.directory)?;
            if role == Role::Viewer && peers.len() == 1 && peers[0].name == role.default_name() {
                temp.write_all(peers[0].pin.as_bytes())?;
            } else {
                for peer in peers {
                    writeln!(temp, "{} {}", peer.pin, peer.name)?;
                }
            }
            ensure!(
                temp.as_file().metadata()?.len() <= 8192,
                "lista de equipos llena"
            );
            temp.as_file().sync_all()?;
            temp.persist(path)?;
        }
        File::open(&self.directory)?.sync_all()?;
        Ok(())
    }

    pub fn revoke_named(&self, role: Role, name: &str) -> Result<()> {
        let _edit = self.edit()?;
        self.remove_peer(role, name)
    }

    /// El diálogo puede haber quedado abierto mientras la CLI cambió el vínculo.
    pub fn revoke_checked(&self, peer: &Peer, keep_source: bool) -> Result<()> {
        let _edit = self.edit()?;
        ensure!(self.peers(peer.role)?.contains(peer), AccessError::Revoked);
        if peer.role != Role::Viewer
            && !keep_source
            && self.read_source()?.as_ref() == Some(&peer.pin)
        {
            self.write_source(None)?;
        }
        self.remove_peer(peer.role, &peer.name)
    }

    fn remove_peer(&self, role: Role, name: &str) -> Result<()> {
        let mut peers = self.peers(role)?;
        let index = peers
            .iter()
            .position(|p| p.name == name)
            .context("equipo desconocido")?;
        let peer = peers.remove(index);
        if role == Role::Viewer && self.read_source()?.as_deref() == Some(&peer.pin) {
            self.write_source(None)?;
        }
        self.save_peers(role, &peers)?;
        if role == Role::Viewer {
            let path = self.route_path(&peer);
            for file in [path.with_extension("wake"), path] {
                match fs::remove_file(file) {
                    Err(e) if e.kind() == ErrorKind::NotFound => (),
                    result => result?,
                }
            }
            File::open(&self.directory)?.sync_all()?;
        }
        Ok(())
    }

    fn route_path(&self, peer: &Peer) -> PathBuf {
        if peer.name == Role::Viewer.default_name() {
            self.directory.join("routes")
        } else {
            self.directory.join(format!("routes-{}", peer.pin))
        }
    }

    // La dirección no autoriza el acceso. Ignorar datos de una torre
    // anterior incluso si la última revocación no alcanzó a limpiarlos.
    pub fn route_data(&self) -> Result<Option<Vec<u8>>> {
        self.read_route_file(false)
    }

    // Un visor anterior exige exactamente 18 bytes en routes. Vincular el
    // complemento a la misma huella, también para la ruta histórica de Torre.
    pub fn wake_data(&self) -> Result<Option<Vec<u8>>> {
        self.read_route_file(true)
    }

    fn read_route_file(&self, wake: bool) -> Result<Option<Vec<u8>>> {
        let Some(peer) = self.selected_peer(Role::Viewer)? else {
            return Ok(None);
        };
        let mut path = self.route_path(&peer);
        if wake {
            path.set_extension("wake");
        }
        Ok(read_private(&path)?
            .and_then(|b| b.strip_prefix(peer.pin.as_bytes()).map(<[u8]>::to_vec)))
    }

    pub fn save_route_data(&self, data: &[u8]) -> Result<()> {
        ensure!(data.len() == 18, "rutas inválidas");
        self.save_route_file(data, false)
    }

    pub fn save_wake_data(&self, data: &[u8; 14]) -> Result<()> {
        self.save_route_file(data, true)
    }

    fn save_route_file(&self, data: &[u8], wake: bool) -> Result<()> {
        let _edit = self.edit()?;
        let peer = self
            .selected_peer(Role::Viewer)?
            .context("emisor sin vínculo")?;
        self.write_route(&peer, data, wake)
    }

    fn write_route(&self, peer: &Peer, data: &[u8], wake: bool) -> Result<()> {
        let mut path = self.route_path(peer);
        if wake {
            path.set_extension("wake");
        }
        let mut temp = NamedTempFile::new_in(&self.directory)?;
        temp.write_all(peer.pin.as_bytes())?;
        temp.write_all(data)?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        File::open(&self.directory)?.sync_all()?;
        Ok(())
    }

    /// Llave del portal para restaurar el permiso de la torre sin diálogo.
    pub fn portal_token(&self) -> Result<Option<String>> {
        let Some(raw) = read_private(&self.directory.join(PORTAL))? else {
            return Ok(None);
        };
        ensure!(token_ok(&raw), "llave del portal dañada");
        Ok(Some(String::from_utf8(raw)?))
    }

    /// Guarda la llave nueva o retira la anterior. Cada llave sirve una vez.
    pub fn set_portal_token(&self, token: Option<&str>) -> Result<()> {
        let path = self.directory.join(PORTAL);
        match token {
            Some(token) => {
                ensure!(token_ok(token.as_bytes()), "llave del portal no admisible");
                let mut temp = NamedTempFile::new_in(&self.directory)?;
                temp.write_all(token.as_bytes())?;
                temp.as_file().sync_all()?;
                temp.persist(&path)?;
            }
            None => match fs::remove_file(&path) {
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                result => result?,
            },
        }
        File::open(&self.directory)
            .and_then(|f| f.sync_all())
            .context("llave del portal sin durabilidad confirmada")
    }

    pub fn revoke(&self, role: Role) -> Result<()> {
        let _edit = self.edit()?;
        if let Some(peer) = self.selected_peer(role)? {
            self.remove_peer(role, &peer.name)?;
        }
        Ok(())
    }
}

const PORTAL: &str = "portal";

fn token_ok(raw: &[u8]) -> bool {
    !raw.is_empty() && raw.len() <= 512 && raw.iter().all(u8::is_ascii_graphic)
}

impl Role {
    pub fn default_name(self) -> &'static str {
        match self {
            Self::Host => "Galaxy Book",
            Self::MobileHost => "S26 Ultra",
            Self::Viewer => "Torre",
        }
    }

    fn file(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::MobileHost => "mobile",
            Self::Viewer => "viewer",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn migrate_legacy_tower_once_before_any_new_grant() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("vano");
        let tower = fingerprint(b"torre");
        let other = fingerprint(b"otro");
        let app = Installation::open_shared(&path)?;
        write_new(&path, "viewer", tower.as_bytes())?;
        write_new(&path, "host", format!("{tower} Casa\n").as_bytes())?;
        assert_eq!(app.update_source()?.as_ref(), Some(&tower));
        let source = path.join("actualizaciones");
        assert_eq!(fs::read_to_string(&source)?, tower);
        assert_eq!(fs::metadata(&source)?.mode() & 0o777, 0o600);
        app.set_update_source(None)?;
        drop(app);
        let app = Installation::open_shared(&path)?;
        assert_eq!(app.update_source()?, None);
        assert_eq!(fs::read_to_string(&source)?, "ninguno");
        fs::remove_file(source)?;
        assert_eq!(app.update_source()?, None);

        for (dir, file, pin, explicit) in [
            ("movil", "mobile", &tower, false),
            ("distinta", "host", &other, false),
            ("explicito", "host", &tower, true),
        ] {
            let path = tmp.path().join(dir);
            let app = Installation::open(&path)?;
            write_new(
                &path,
                "viewer",
                format!("{tower} Torre\n{other} Casa\n").as_bytes(),
            )?;
            write_new(&path, file, pin.as_bytes())?;
            if explicit {
                write_new(&path, "actualizaciones", other.as_bytes())?;
            } else if file == "host" {
                app.approve_named(Role::Host, &tower, "Nueva")?;
            }
            assert_eq!(app.update_source()?.as_ref(), explicit.then_some(&other));
        }
        Ok(())
    }

    #[test]
    fn concurrent_edits_preserve_other_revocations_and_do_not_restore_a_source() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("app");
        let service = Installation::open_shared(&path)?;
        let _screen = service.claim()?.unwrap();
        let pin = fingerprint(b"torre");
        service.approve(Role::Viewer, &pin)?;
        for i in 0..10 {
            service.approve_named(Role::Host, &fingerprint(&[i]), &format!("PC{i}"))?;
        }
        let barrier = std::sync::Barrier::new(12);
        std::thread::scope(|s| {
            for i in 0..12 {
                let app = Installation::open_shared(&path).unwrap();
                let (barrier, pin) = (&barrier, &pin);
                s.spawn(move || {
                    barrier.wait();
                    match i {
                        10 => app.revoke(Role::Viewer).unwrap(),
                        11 => {
                            let _ = app.set_update_source(Some(pin));
                        }
                        _ => app.revoke_named(Role::Host, &format!("PC{i}")).unwrap(),
                    }
                });
            }
        });
        assert!(service.devices()?.is_empty());
        assert_eq!(service.peer(Role::Viewer)?, None);
        assert_eq!(service.update_source()?, None);
        Ok(())
    }

    #[test]
    fn gesture_hint_counts_only_displays_and_stops_after_three() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("vano");
        for _ in 0..3 {
            let app = Installation::open(&path)?;
            drop(app.gesture_hint()?);
            app.gesture_hint()?.unwrap().shown()?;
        }
        assert!(Installation::open(&path)?.gesture_hint()?.is_none());
        assert_eq!(
            std::fs::metadata(path.join("pistas"))?.permissions().mode() & 0o777,
            0o600
        );
        Ok(())
    }

    #[test]
    fn legacy_files_survive_adding_and_revoking_a_second_laptop() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("vano");
        let app = Installation::open(&path)?;
        let id = app.identity.fingerprint();
        let (book, mobile, msi) = (
            fingerprint(b"book"),
            fingerprint(b"phone"),
            fingerprint(b"msi"),
        );
        write_new(&path, "host", book.as_bytes())?;
        write_new(&path, "mobile", mobile.as_bytes())?;
        app.set_portal_token(Some("permiso"))?;
        drop(app);
        let app = Installation::open(&path)?;
        assert_eq!(app.identity.fingerprint(), id);
        assert!(app.approve_named(Role::Host, &mobile, "MSI").is_err());
        assert!(app.approve_named(Role::Host, &msi, "MSI\nX").is_err());
        app.approve_named(Role::Host, &msi, "MSI")?;
        assert_eq!(app.devices()?.len(), 3);
        assert!(app.revoke(Role::Host).is_err());
        assert!(app.revoke_named(Role::Host, "otro").is_err());
        drop(app);
        let app = Installation::open(&path)?;
        assert_eq!(app.peers(Role::Host)?[1].pin, msi);
        app.revoke_named(Role::Host, "MSI")?;
        assert_eq!(app.peer(Role::Host)?, Some(book));
        assert_eq!(app.peer(Role::MobileHost)?, Some(mobile));
        assert_eq!(app.portal_token()?.as_deref(), Some("permiso"));
        assert_eq!(fs::metadata(path.join("host"))?.mode() & 0o777, 0o600);
        Ok(())
    }

    #[test]
    fn viewer_preserves_legacy_routes_and_revokes_only_the_named_direction() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("vano");
        let mut app = Installation::open(&path)?;
        let tower = fingerprint(b"torre");
        let book = fingerprint(b"book");
        let viewer = Role::Viewer;
        write_new(&path, "viewer", tower.as_bytes())?;
        write_new(&path, "routes", &[tower.as_bytes(), &[1; 18]].concat())?;
        app.approve_named(Role::Host, &book, "Book")?;
        app.approve_named(viewer, &book, "Book")?;
        assert!(app.approve_named(viewer, &book, "Otro").is_err());
        assert!(
            app.approve_named(viewer, &fingerprint(b"otro"), "Book")
                .is_err()
        );
        assert!(app.revoke(viewer).is_err());
        assert!(app.save_route_data(&[2; 18]).is_err());
        app.select_viewer(None)?;
        assert_eq!(app.route_data()?, Some(vec![1; 18]));
        app.select_viewer(Some("Book"))?;
        assert_eq!(app.route_data()?, None);
        app.save_route_data(&[2; 18])?;
        drop(app);

        let mut app = Installation::open(&path)?;
        app.select_viewer(Some("Book"))?;
        assert_eq!(app.route_data()?, Some(vec![2; 18]));
        app.revoke_named(viewer, "Book")?;
        assert_eq!(app.peer(viewer)?, None);
        assert_eq!(app.peer(Role::Host)?, Some(book.clone()));
        assert!(app.select_viewer(Some("Book")).is_err());
        assert_eq!(fs::read(path.join("viewer"))?, tower.as_bytes());
        app.approve_named(viewer, &book, "Book")?;
        app.select_viewer(Some("Book"))?;
        assert_eq!(app.route_data()?, None);
        app.select_viewer(None)?;
        assert_eq!(app.route_data()?, Some(vec![1; 18]));
        app.revoke_named(viewer, "Torre")?;
        assert_eq!(app.peer(viewer)?, None);
        app.select_viewer(None)?;
        assert_eq!(app.peer(viewer)?, Some(book));
        app.approve_named(viewer, &tower, "PC")?;
        assert!(app.select_viewer(None).is_err());
        Ok(())
    }

    #[test]
    fn full_list_rejects_pairing_before_confirmation() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("vano");
        let app = Installation::open(&path)?;
        let list: String = (0..72).map(|i| format!("{i:064x} {i:047}\n")).collect();
        write_new(&path, "viewer", list.as_bytes())?;
        assert_eq!(app.peers(Role::Viewer)?.len(), 72);
        let err = app
            .check_pairing(Role::Viewer, "MSI", Some(&fingerprint(b"nuevo")))
            .unwrap_err();
        assert_eq!(err.to_string(), "lista de equipos llena");
        assert_eq!(fs::read_to_string(path.join("viewer"))?, list);
        Ok(())
    }

    #[test]
    fn first_shared_open_uses_the_same_identity() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("vano");
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        Installation::open_shared(&path)
                            .unwrap()
                            .identity
                            .fingerprint()
                    })
                })
                .collect();
            let pins: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
            assert!(pins.iter().all(|pin| *pin == pins[0]));
        });
        Ok(())
    }

    #[test]
    fn service_start_retries_a_concurrent_status_check() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let app = Installation::open_shared(&tmp.path().join("vano"))?;
        let query = app.lock_file("servicio.lock")?;
        query.try_lock_shared()?;
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(2));
            drop(query);
        });
        let service = app.claim_service()?;
        release.join().unwrap();
        assert!(service.is_some());
        assert!(app.service_running()?);
        assert!(app.claim_service()?.is_none());
        Ok(())
    }

    #[test]
    fn control_is_exclusive_while_idle_service_allows_a_viewer() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("vano");
        let service = Installation::open_shared(&path)?;
        let viewer = Installation::open_shared(&path)?;
        assert!(Installation::open(&path).is_err());
        let lease = viewer.claim()?.unwrap();
        assert!(service.claim()?.is_none());
        assert!(viewer.claim()?.is_none());
        drop(lease);
        let lease = service.claim()?.unwrap();
        assert!(viewer.claim()?.is_none());
        drop((lease, viewer, service));
        let _admin = Installation::open(&path)?;
        assert!(Installation::open_shared(&path).is_err());
        Ok(())
    }

    #[test]
    fn persistent_private_and_directional() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("vano");
        let app = Installation::open(&path)?;
        assert!(Installation::open(&path).is_err());
        let id = app.identity.fingerprint();
        assert!(app.approve(Role::Host, &id).is_err());
        let peer = fingerprint(b"otro");
        app.approve(Role::Host, &peer)?;
        assert!(app.approve(Role::Host, &fingerprint(b"tercero")).is_err());
        drop(app);
        let app = Installation::open(&path)?;
        assert_eq!(app.identity.fingerprint(), id);
        assert_eq!(app.peer(Role::Host)?.as_deref(), Some(peer.as_str()));
        assert_eq!(app.peer(Role::Viewer)?, None);
        assert_eq!(app.portal_token()?, None);
        app.set_portal_token(Some("primera"))?;
        app.set_portal_token(Some("segunda"))?;
        assert_eq!(app.portal_token()?.as_deref(), Some("segunda"));
        assert!(app.set_portal_token(Some("con espacio")).is_err());
        let phone = fingerprint(b"movil");
        app.approve(Role::MobileHost, &phone)?;
        assert!(app.approve(Role::MobileHost, &peer).is_err());
        assert_eq!(app.peer(Role::MobileHost)?, Some(phone));
        assert_eq!(app.peer(Role::Host)?, Some(peer.clone()));
        assert_eq!(app.portal_token()?.as_deref(), Some("segunda"));
        app.revoke(Role::MobileHost)?;
        assert_eq!(app.peer(Role::MobileHost)?, None);
        assert_eq!(app.peer(Role::Host)?, Some(peer.clone()));
        app.revoke(Role::Viewer)?;
        assert_eq!(app.portal_token()?.as_deref(), Some("segunda"));
        app.revoke(Role::Host)?;
        app.revoke(Role::Host)?;
        assert_eq!(app.peer(Role::Host)?, None);
        assert_eq!(app.portal_token()?.as_deref(), Some("segunda"));
        app.set_portal_token(None)?;
        assert_eq!(app.portal_token()?, None);
        drop(app);
        fs::set_permissions(path.join("identity"), fs::Permissions::from_mode(0o644))?;
        assert!(Installation::open(&path).is_err());
        Ok(())
    }
}
