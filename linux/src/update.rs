//! Actualizaciones de visor. La consulta no concede acceso al escritorio.
pub mod install;
pub mod menu;

use anyhow::{Context, Result, bail, ensure};
use ring::digest::{self, SHA256};
use session::{AccessError, Installation, Role};
use std::{
    env,
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tempfile::{NamedTempFile, TempPath};
use tokio::{process::Command, time::timeout};

pub const VERSION: &str = env!("VANO_VERSION");
pub(crate) const MAX_SIZE: u64 = 128 * 1024 * 1024;

fn number(version: &str) -> Result<u64> {
    let (number, commit) = version.split_once(' ').context("versión sin commit")?;
    ensure!(
        number.len() == 20
            && number.bytes().all(|b| b.is_ascii_digit())
            && commit.len() == 40
            && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "versión inválida"
    );
    let n = number.parse()?;
    ensure!(n > 0, "versión sin numerar");
    Ok(n)
}

fn newer(local: &str, remote: &str) -> Result<bool> {
    let (here, there) = (number(local)?, number(remote)?);
    ensure!(
        here != there || local == remote,
        "dos commits con el mismo número"
    );
    Ok(there > here)
}

pub async fn configure(args: &[&str]) -> Result<()> {
    let mut app = crate::shared()?;
    match args {
        ["permitir", name] => {
            app.select_viewer(Some(name))?;
            let pin = app.peer(Role::Viewer)?.context(AccessError::Unknown)?;
            crate::control::set_source(&app, Some(&pin)).await?;
            println!("Origen de actualizaciones autorizado: {name} {pin}");
        }
        ["revocar"] => {
            crate::control::set_source(&app, None).await?;
            println!("Origen de actualizaciones: ninguno.");
        }
        _ => bail!("{}", crate::HELP),
    }
    Ok(())
}

fn select(app: &mut Installation) -> Result<Option<String>> {
    let Some(pin) = app.update_source()? else {
        return Ok(None);
    };
    let Some(peer) = app.peers(Role::Viewer)?.into_iter().find(|p| p.pin == pin) else {
        return Ok(None);
    };
    app.select_viewer(Some(&peer.name))?;
    Ok(Some(peer.name))
}

pub(crate) struct Paths {
    state: PathBuf,
    pub(crate) bin: PathBuf,
}

impl Paths {
    pub(crate) fn installed() -> Result<Self> {
        let home = PathBuf::from(env::var_os("HOME").context("sin HOME")?);
        let state = home.join(".local/state/vano-instalacion");
        let meta = state.symlink_metadata()?;
        ensure!(
            home.is_absolute()
                && meta.is_dir()
                && meta.mode() & 0o077 == 0
                && meta.uid() == fs::metadata("/proc/self")?.uid()
                && state.join("instalacion").is_file(),
            "instalación insegura"
        );
        Ok(Self {
            state,
            bin: home.join(".local/bin/vano"),
        })
    }

    fn running(&self) -> Result<()> {
        let installed = self.bin.symlink_metadata()?;
        let running = fs::metadata("/proc/self/exe")?;
        ensure!(
            installed.is_file()
                && installed.dev() == running.dev()
                && installed.ino() == running.ino(),
            "no se ejecuta el binario instalado"
        );
        Ok(())
    }

    fn can_offer(&self, version: &str) -> bool {
        self.state.join("torre").is_file() && self.running().is_ok() && number(version).is_ok()
    }

    pub(crate) fn distribution(&self) -> Option<bool> {
        self.state
            .join("torre")
            .is_file()
            .then(|| self.can_offer(VERSION))
    }

    fn checksum(&self, hash: &str) -> String {
        format!("{hash}  {}\n", self.bin.display())
    }

    fn verify(&self) -> Result<String> {
        self.running()?;
        let hash = file_hash(Path::new("/proc/self/exe"))?;
        ensure!(
            fs::read_to_string(self.state.join("vano.sha256"))? == self.checksum(&hash),
            "el binario cambió fuera del instalador"
        );
        Ok(hash)
    }
}

// Solo lo activa el servicio de Plasma instalado como torre. SDDM no publica.
pub fn offer(server: &mut transport::Service<'_>) {
    if let Ok(paths) = Paths::installed()
        && paths.can_offer(VERSION)
    {
        server.offer_updates(|tx, rx| Box::pin(send(tx, rx)));
    }
}

async fn send(tx: &mut quinn::SendStream, rx: &mut quinn::RecvStream) -> Result<()> {
    let request = rx.read_to_end(122).await?;
    let (current, rejected) = request
        .split_at_checked(61)
        .context("consulta incompleta")?;
    let upgrade = newer(std::str::from_utf8(current)?, VERSION)? && rejected != VERSION.as_bytes();
    tx.write_all(VERSION.as_bytes()).await?;
    if upgrade {
        let paths = Paths::installed()?;
        ensure!(paths.state.join("torre").is_file(), "solo publica la torre");
        let mut file = File::open("/proc/self/exe")?;
        let size = file.metadata()?.len();
        ensure!(size <= MAX_SIZE, "ejecutable demasiado grande");
        let hash = paths.verify()?;
        eprintln!("Enviando Vano {VERSION} ({size} bytes, SHA-256 {hash})");
        tx.write_all(&size.to_be_bytes()).await?;
        tx.write_all(hash.as_bytes()).await?;
        let mut buf = vec![0; 65536];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            tx.write_all(&buf[..n]).await?;
        }
    }
    Ok(())
}

fn hex(digest: digest::Digest) -> String {
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn file_hash(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut digest = digest::Context::new(&SHA256);
    let mut buf = vec![0; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hex(digest.finish()));
        }
        digest.update(&buf[..n]);
    }
}

fn check(bytes: u64, size: u64, digest: digest::Digest, expected: &[u8]) -> Result<String> {
    ensure!(bytes == size, "tamaño incorrecto");
    let hash = hex(digest);
    ensure!(hash.as_bytes() == expected, "SHA-256 incorrecto");
    Ok(hash)
}

async fn download(
    app: &Installation,
    paths: &Paths,
    local: &str,
) -> Result<Option<(TempPath, String, String)>> {
    let rejected = paths.state.join("rechazada");
    let rejected = if rejected.try_exists()? {
        fs::read_to_string(rejected)?
    } else {
        String::new()
    };
    let mut link = transport::connect_update(app).await?;
    link.tx.write_all(local.as_bytes()).await?;
    link.tx.write_all(rejected.as_bytes()).await?;
    link.tx.finish()?;
    let mut version = [0; 61];
    link.rx.read_exact(&mut version).await?;
    let version = std::str::from_utf8(&version)?;
    if version == rejected {
        eprintln!("Se omite Vano {version} por fallo de arranque");
        return Ok(None);
    }
    if !newer(local, version)? {
        eprintln!("Sin actualización (local {local}, remoto {version})");
        return Ok(None);
    }
    let mut size = [0; 8];
    let mut expected = [0; 64];
    link.rx.read_exact(&mut size).await?;
    link.rx.read_exact(&mut expected).await?;
    let size = u64::from_be_bytes(size);
    ensure!((1..=MAX_SIZE).contains(&size), "tamaño inadmisible");
    let mut temp = paths.temporary("descarga")?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    let mut digest = digest::Context::new(&SHA256);
    let mut bytes = 0;
    while let Some(chunk) = link.rx.read_chunk(65536, true).await? {
        bytes += chunk.bytes.len() as u64;
        ensure!(bytes <= size, "exceso de datos");
        digest.update(&chunk.bytes);
        temp.write_all(&chunk.bytes)?;
    }
    let hash = check(bytes, size, digest.finish(), &expected)?;
    eprintln!("Recibido Vano {version} ({size} bytes, SHA-256 {hash})");
    temp.as_file().sync_all()?;
    let temp = temp.into_temp_path();
    let child = {
        let _permission = app.authorize_update()?;
        Command::new(&temp)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?
    };
    let output = timeout(Duration::from_secs(4), child.wait_with_output()).await??;
    ensure!(
        output.status.success() && output.stdout == format!("{version}\n").as_bytes(),
        "el ejecutable no confirma la versión ofrecida"
    );
    Ok(Some((temp, hash, version.to_owned())))
}

async fn systemctl(args: &[&str]) -> Result<String> {
    unit("vano.service", args).await
}

pub(crate) async fn unit(name: &str, args: &[&str]) -> Result<String> {
    let output = timeout(
        Duration::from_secs(25),
        Command::new("systemctl")
            .arg("--user")
            .args(args)
            .arg(name)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    ensure!(
        output.status.success(),
        "systemctl {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

async fn service_state() -> Result<String> {
    systemctl(&["show", "--property=ActiveState", "--value"]).await
}

async fn active() -> Result<bool> {
    match service_state().await?.as_str() {
        "active" => Ok(true),
        "inactive" | "failed" => Ok(false),
        _ => bail!("el servicio cambia de estado"),
    }
}

async fn restart(action: &str) -> Result<()> {
    // Type=notify: systemd espera READY tras abrir D-Bus y el puerto.
    systemctl(&[action]).await?;
    ensure!(active().await?, "vano.service no quedó activo");
    Ok(())
}

impl Paths {
    // El bloqueo de instalación es exclusivo. El enlace a «previo» comprueba
    // que este directorio admite rename al destino antes de reemplazarlo.
    fn temporary(&self, name: &str) -> Result<NamedTempFile> {
        Ok(tempfile::Builder::new()
            .prefix(name)
            .rand_bytes(0)
            .tempfile_in(&self.state)?)
    }

    fn record(&self, name: &str, value: &str) -> Result<()> {
        let mut temp = self.temporary("registro")?;
        temp.write_all(value.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(self.state.join(name))?;
        Ok(File::open(&self.state)?.sync_all()?)
    }

    fn done(&self) -> Result<()> {
        fs::remove_file(self.state.join("pendiente"))?;
        Ok(File::open(&self.state)?.sync_all()?)
    }

    fn replace(&self, temp: TempPath, hash: &str) -> Result<()> {
        temp.persist(&self.bin)?;
        File::open(self.bin.parent().unwrap())?.sync_all()?;
        self.record("vano.sha256", &self.checksum(hash))
    }

    fn save(&self, hash: &str, next: &str, running: bool) -> Result<()> {
        // El inventario vano.anterior pertenece al instalador y se reserva para desinstalar.
        let previous = self.state.join("previo");
        if previous.try_exists()? {
            fs::remove_file(&previous)?;
        }
        fs::hard_link(&self.bin, previous)?;
        self.record("pendiente", &format!("{running} {hash} {next}"))
    }

    async fn rollback(&self) -> Result<()> {
        let pending = fs::read_to_string(self.state.join("pendiente"))?;
        let (running, hashes) = pending.split_once(' ').context("rescate incompleto")?;
        let (hash, next) = hashes.split_once(' ').context("rescate incompleto")?;
        let previous = self.state.join("previo");
        ensure!(file_hash(&previous)? == hash, "copia anterior dañada");
        let current = file_hash(&self.bin)?;
        if current == hash {
            self.record("vano.sha256", &self.checksum(hash))?;
        } else {
            ensure!(current == next, "cambio externo durante el rescate");
            let tmp = self.state.join("reponer");
            if tmp.try_exists()? {
                fs::remove_file(&tmp)?;
            }
            fs::hard_link(previous, &tmp)?;
            self.replace(TempPath::try_from_path(tmp)?, hash)?;
        }
        self.done()?;
        eprintln!("Se restauró el binario anterior ({hash})");
        // Tampoco reactivar una escucha que el usuario detuvo durante el cambio.
        if running.parse()?
            && matches!(
                service_state().await?.as_str(),
                "active" | "activating" | "failed"
            )
        {
            systemctl(&["reset-failed"]).await?;
            restart("restart")
                .await
                .context("reinicio tras restaurar")?;
        }
        Ok(())
    }

    async fn install(
        &self,
        app: &Installation,
        temp: TempPath,
        hash: &str,
        version: &str,
    ) -> Result<()> {
        let running = active().await?;
        let previous = self.verify()?;
        let replaced = {
            let _permission = app.authorize_update()?;
            self.save(&previous, hash, running)?;
            self.replace(temp, hash)
        };
        let apply = async {
            replaced?;
            if running && let Err(e) = restart("try-restart").await {
                self.record("rechazada", version)?;
                return Err(e);
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(error) = apply {
            eprintln!("Falló la actualización: {error:#}. Restaurando…");
            self.rollback().await?;
            return Err(error);
        }
        self.done()?;
        eprintln!("Actualización instalada ({hash}), escucha activa: {running}");
        Ok(())
    }
}

// La consulta manual recoge el resultado de su propia ejecución, no el código
// de systemctl (que también es cero si la consulta se aplazó).
pub async fn check_now(origin: &str) -> Result<String> {
    let paths = Paths::installed()?;
    let bin = if paths.state.join("pendiente").try_exists()? {
        paths.state.join("previo")
    } else {
        paths.bin
    };
    let out = timeout(
        Duration::from_secs(245),
        Command::new(bin)
            .arg("actualizar")
            .env("VANO_ORIGEN", origin)
            .stdin(Stdio::null())
            .output(),
    )
    .await??;
    ensure!(
        out.status.success() && !out.stdout.is_empty(),
        "Falló la comprobación"
    );
    Ok(String::from_utf8(out.stdout)?.trim().into())
}

pub async fn run() -> Result<()> {
    let result = check_installed().await?;
    if env::var_os("VANO_ORIGEN").is_some() {
        println!("{result}");
    }
    Ok(())
}

async fn check_installed() -> Result<&'static str> {
    let paths = Paths::installed()?;
    let lock = File::open(&paths.state)?;
    lock.try_lock().context("instalador en uso")?;
    ensure!(
        paths.state.join("visor").is_file() && !paths.state.join("torre").try_exists()?,
        "solo se actualizan los visores"
    );
    for name in ["registro", "descarga", "reponer"] {
        let path = paths.state.join(name);
        if path.try_exists()? {
            fs::remove_file(path)?;
        }
    }
    let mut app = crate::shared()?;
    let Some(_claim) = app.claim()? else {
        eprintln!("Comprobación aplazada por sesión activa");
        return Ok("Comprobación aplazada por sesión activa");
    };
    if paths.state.join("pendiente").try_exists()? {
        eprintln!("Actualización interrumpida. Restaurando…");
        paths.rollback().await?;
        return Ok("Se restauró la versión anterior");
    }
    paths.running()?;
    // La primera versión con menú puede haber llegado por un actualizador anterior.
    if let Err(error) = paths.sync_menu(&app, false) {
        eprintln!("No se pudo sincronizar el menú de Vano: {error:#}");
    }
    number(VERSION)?;
    let Some(source) = select(&mut app)? else {
        eprintln!("Sin origen vinculado o sin permiso para actualizar");
        return Ok("Falta elegir un origen");
    };
    if let Ok(pin) = env::var("VANO_ORIGEN") {
        ensure!(
            app.peer(Role::Viewer)?.as_ref() == Some(&pin),
            "El origen cambió"
        );
    }
    eprintln!("Consultando actualizaciones en {source}");
    match timeout(Duration::from_secs(45), download(&app, &paths, VERSION)).await? {
        Ok(Some((temp, hash, version))) => {
            paths.install(&app, temp, &hash, &version).await?;
            drop(lock);
            crate::login::notify_suspended().await;
            // El menú pertenece al ejecutable nuevo. Un fallo aquí no deshace la instalación.
            if !Command::new(&paths.bin)
                .arg("menu")
                .status()
                .await
                .is_ok_and(|s| s.success())
            {
                eprintln!("Actualización instalada, pero no se pudo sincronizar el menú de Vano.");
            }
            Ok("Se instaló una versión nueva")
        }
        Ok(None) => Ok("No hay una versión nueva disponible"),
        Err(e)
            if matches!(
                AccessError::of(&e),
                Some(AccessError::NoRoute | AccessError::Busy)
            ) =>
        {
            eprintln!("Actualización aplazada: {e}");
            Ok("Comprobación aplazada. El equipo no está disponible.")
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests;
