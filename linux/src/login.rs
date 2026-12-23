//! Instalación de V16. Solo se eleva la semilla del paquete. Los programas
//! que leen la carpeta personal pierden antes los privilegios y los grupos.
use crate::app::Login;
use crate::update::{
    MAX_SIZE, file_hash,
    install::{SEED, replace},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fs::{self, File, Metadata, Permissions},
    io::ErrorKind,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    process::{Command, Stdio},
};

const DIR: &str = "/usr/local/lib/vano";
const MARK: &str = "/usr/local/lib/vano/.v16";
const BIN: &str = "/usr/local/lib/vano/vano-inicio";
const NET: &str = "/etc/systemd/system/vano-inicio.service";
const SOCKET: &str = "/etc/systemd/system/vano-pantalla.socket";
const SCREEN: &str = "/etc/systemd/system/vano-pantalla@.service";
const DESKTOP: &str = "/usr/local/share/applications/vano-inicio.desktop";
const FILES: [(&str, &str); 4] = [
    (NET, include_str!("../vano-inicio.service")),
    (SOCKET, include_str!("../vano-pantalla.socket")),
    (SCREEN, include_str!("../vano-pantalla@.service")),
    (DESKTOP, include_str!("../vano-inicio.desktop")),
];

fn metadata(path: &str) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn secure(m: &Metadata) -> bool {
    m.uid() == 0 && m.mode() & 0o6022 == 0
}

fn directory(path: &str) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    ensure!(m.is_dir() && secure(&m), "Directorio inseguro en {path}");
    Ok(())
}

fn present(path: &str) -> Result<bool> {
    let Some(m) = metadata(path)? else {
        return Ok(false);
    };
    ensure!(
        m.is_file() && m.nlink() == 1 && secure(&m),
        "Archivo inseguro en {path}"
    );
    Ok(true)
}

// El marcador antiguo estaba vacío. En ese caso solo la unidad de red
// identifica al propietario. Ante una discrepancia nunca asumir la cuenta.
fn owner(marker: &str, unit: Option<&str>) -> Result<String> {
    let mut users = unit
        .into_iter()
        .flat_map(str::lines)
        .filter_map(|l| l.strip_prefix("User="));
    let user = match unit {
        Some(_) => users.next().context("Unidad de Vano sin propietario")?,
        None => marker.trim_end(),
    };
    ensure!(
        users.next().is_none()
            && (marker.is_empty() || marker == format!("{user}\n"))
            && valid_user(user),
        "No se pudo confirmar el dueño del acceso"
    );
    Ok(user.into())
}

fn valid_user(name: &str) -> bool {
    matches!(name.as_bytes().first(), Some(b'a'..=b'z' | b'_'))
        && name
            .bytes()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

// Una retirada interrumpida entre borrar el marcador y quitar el directorio
// puede dejarlo vacío. Nunca adoptar un ejecutable sin su marcador.
fn marked(dir: &Path) -> Result<bool> {
    let mut marker = false;
    let mut binary = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        ensure!(entry.file_type()?.is_file(), "Archivo inseguro en {DIR}");
        match entry.file_name().to_str() {
            Some(".v16") => marker = true,
            Some("vano-inicio") => binary = true,
            _ => bail!("Archivos ajenos en {DIR}"),
        }
    }
    ensure!(marker || !binary, "Directorio ajeno en {DIR}");
    Ok(marker)
}

fn installed() -> Result<Option<String>> {
    let exists = if let Some(m) = metadata(DIR)? {
        ensure!(
            m.is_dir() && m.uid() == 0 && m.mode() & 0o7777 == 0o755,
            "Directorio ajeno en {DIR}"
        );
        present(BIN)?;
        marked(Path::new(DIR))? && present(MARK)?
    } else {
        false
    };
    let mut net = None;
    for (path, _) in FILES {
        if present(path)? {
            let text = fs::read_to_string(path)?;
            ensure!(
                exists && text.starts_with("# Vano V16\n"),
                "Archivo ajeno en {path}"
            );
            if path == NET {
                net = Some(text);
            }
        }
    }
    if !exists {
        return Ok(None);
    }
    Ok(Some(owner(&fs::read_to_string(MARK)?, net.as_deref())?))
}

fn program(name: &str) -> Command {
    let mut command = Command::new(name);
    command
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .current_dir("/");
    command
}

fn output(name: &str, args: &[&str]) -> Result<String> {
    let out = program(name).args(args).output()?;
    ensure!(out.status.success(), "Falló {name}");
    Ok(String::from_utf8(out.stdout)?)
}

fn systemctl(args: &[&str]) -> Result<()> {
    ensure!(
        program("/usr/bin/systemctl").args(args).status()?.success(),
        "Falló systemctl {args:?}"
    );
    Ok(())
}

struct User {
    name: String,
    uid: u32,
    gid: u32,
}

impl User {
    fn lookup(uid: u32) -> Result<Self> {
        let entry = output("/usr/bin/getent", &["passwd", &uid.to_string()])?;
        let fields: Vec<_> = entry.trim_end().split(':').collect();
        let [name, _, id, gid, _, home, _] = fields.as_slice() else {
            bail!("Cuenta desconocida")
        };
        ensure!(
            uid >= 1000
                && id.parse::<u32>()? == uid
                && valid_user(name)
                && *home == format!("/home/{name}"),
            "Se requiere una cuenta en /home"
        );
        Ok(Self {
            name: name.to_string(),
            uid,
            gid: gid.parse()?,
        })
    }

    fn command(&self) -> Command {
        let mut cmd = program("/usr/bin/timeout");
        cmd.args([
            "-k",
            "2",
            "20",
            "/usr/bin/setpriv",
            "--reuid",
            &self.uid.to_string(),
            "--regid",
            &self.gid.to_string(),
            "--clear-groups",
            "--no-new-privs",
        ]);
        cmd
    }

    fn read(&self, path: &str, max: u64) -> Result<Vec<u8>> {
        ensure!(
            self.command()
                .args(["/usr/bin/test", "-f", path])
                .status()?
                .success(),
            "Falta {path}"
        );
        let out = self
            .command()
            .args([
                "/usr/bin/dd",
                "iflag=nofollow,nonblock,count_bytes",
                "bs=65536",
                "status=none",
                &format!("if={path}"),
                &format!("count={}", max + 1),
            ])
            .output()?;
        ensure!(
            out.status.success() && !out.stdout.is_empty() && out.stdout.len() as u64 <= max,
            "Copia inválida"
        );
        Ok(out.stdout)
    }

    fn stage(&self, first: bool) -> Result<tempfile::NamedTempFile> {
        let home = format!("/home/{}", self.name);
        let bin = format!("{home}/.local/bin/vano");
        if first {
            let service =
                format!("{home}/.config/systemd/user/graphical-session.target.wants/vano.service");
            ensure!(
                self.command()
                    .args(["/usr/bin/test", "-f", &service])
                    .status()?
                    .success(),
                "Activa primero el servicio de Vano en Plasma"
            );
        }
        // La cuenta solo acredita que adoptó la semilla. Nunca aporta bytes
        // ejecutables, aunque controle tanto su copia como el inventario.
        let mut tmp = tempfile::NamedTempFile::new_in("/usr/local/lib")?;
        std::io::copy(&mut File::open("/proc/self/exe")?, &mut tmp)?;
        let digest = file_hash(tmp.path())?;
        let record = self.read(
            &format!("{home}/.local/state/vano-instalacion/vano.sha256"),
            512,
        )?;
        ensure!(
            record == format!("{digest}  {bin}\n").as_bytes()
                && session::fingerprint(&self.read(&bin, MAX_SIZE)?) == digest,
            "No coincide la copia instalada del usuario"
        );
        tmp.as_file()
            .set_permissions(Permissions::from_mode(0o755))?;
        tmp.as_file().sync_all()?;
        Ok(tmp)
    }
}

fn stop() -> Result<()> {
    if present(NET)? {
        systemctl(&["disable", "--now", "vano-inicio.service"])?;
    }
    if present(SOCKET)? {
        systemctl(&["stop", "vano-pantalla.socket"])?;
    }
    if present(SCREEN)? {
        systemctl(&["stop", "vano-pantalla@*.service"])?;
    }
    Ok(())
}

// Publicar el directorio ya marcado. Incluso al migrar el marcador antiguo,
// ningún archivo temporal aparece dentro del directorio en uso.
fn mark(dir: &Path, name: &str, exists: bool) -> Result<()> {
    let parent = dir.parent().unwrap();
    let stage = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let marker = stage.path().join(".v16");
    replace(&marker, format!("{name}\n").as_bytes(), 0o644)?;
    if exists {
        fs::rename(marker, dir.join(".v16"))?;
        File::open(dir)?.sync_all()?;
    } else {
        fs::set_permissions(stage.path(), Permissions::from_mode(0o755))?;
        fs::rename(stage.path(), dir)?;
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn remove(name: &str) -> Result<()> {
    // Tras quitar la unidad, el marcador debe identificar por sí solo al dueño.
    if fs::metadata(MARK)?.len() == 0 {
        mark(Path::new(DIR), name, true)?;
    }
    stop()?;
    for (path, _) in FILES.into_iter().rev() {
        if present(path)? {
            fs::remove_file(path)?;
        }
    }
    if present(BIN)? {
        fs::remove_file(BIN)?;
    }
    fs::remove_file(MARK)?;
    fs::remove_dir(DIR)?;
    systemctl(&["daemon-reload"])
}

fn sddm_uid(user: &User) -> Result<u32> {
    let sddm: u32 = output("/usr/bin/id", &["-u", "sddm"])?.trim().parse()?;
    ensure!(sddm != 0 && sddm != user.uid, "Cuenta de SDDM inválida");
    Ok(sddm)
}

fn templates(user: &User, sddm: u32, mut changing: impl FnMut(&str) -> Result<()>) -> Result<()> {
    let apps = "/usr/local/share/applications";
    if metadata(apps)?.is_none() {
        fs::create_dir(apps)?;
        fs::set_permissions(apps, Permissions::from_mode(0o755))?;
    }
    for (path, template) in FILES {
        let text = template
            .replace("@USER@", &user.name)
            .replace("@SDDM@", &sddm.to_string());
        if !present(path)? || fs::read_to_string(path)? != text {
            changing(path)?;
            replace(Path::new(path), text.as_bytes(), 0o644)?;
        }
    }
    Ok(())
}

fn install(user: &User, exists: bool) -> Result<()> {
    let version = output("/usr/bin/systemctl", &["--version"])?;
    ensure!(
        version
            .split_whitespace()
            .nth(1)
            .context("Sin systemd")?
            .parse::<u32>()?
            >= 253,
        "Se requiere systemd 253 o posterior"
    );
    let sddm = sddm_uid(user)?;
    let tmp = user.stage(!exists)?;
    mark(Path::new(DIR), &user.name, exists)?;
    if exists {
        stop()?;
    }
    templates(user, sddm, |_| Ok(()))?;
    tmp.persist(BIN)?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", "vano-inicio.service"])
}

// Antes de publicar, anotar en el bloqueo privado de /run qué falta aplicar.
// Al arrancar de nuevo systemd ya lee del disco tanto el binario como las unidades.
fn pending_restart(lock: &File, path: &str) -> Result<()> {
    if path == SOCKET {
        lock.write_all_at(b"S", 0)?;
    } else if matches!(path, BIN | NET | SCREEN) && lock.metadata()?.len() == 0 {
        lock.write_all_at(b"N", 0)?;
    }
    Ok(())
}

fn reload(lock: &File, mut run: impl FnMut(&[&str]) -> Result<()>) -> Result<()> {
    run(&["daemon-reload"])?;
    let mut pending = [0];
    if lock.read_at(&mut pending, 0)? != 0 {
        // Requires y After en vano-inicio propagan y ordenan el reinicio del
        // socket. OpenFile abre entonces otra conexión con la nueva plantilla.
        let unit = match pending[0] {
            b'S' => "vano-pantalla.socket",
            b'N' => "vano-inicio.service",
            _ => bail!("Reinicio pendiente desconocido"),
        };
        run(&["try-restart", unit])?;
        // try-restart no levanta una unidad caída: conservar la marca y avisar.
        let failed = run(&[
            "is-failed",
            "--quiet",
            "vano-pantalla.socket",
            "vano-inicio.service",
        ]);
        ensure!(
            failed.is_err(),
            "El acceso tras reiniciar quedó detenido por un fallo"
        );
        lock.set_len(0)?;
    }
    Ok(())
}

fn synchronize(user: &User, lock: &File) -> Result<()> {
    let tmp = user.stage(false)?;
    let binary = !present(BIN)? || file_hash(tmp.path())? != file_hash(Path::new(BIN))?;
    templates(user, sddm_uid(user)?, |path| pending_restart(lock, path))?;
    if binary {
        pending_restart(lock, BIN)?;
        tmp.persist(BIN)?;
    }
    reload(lock, systemctl)
}

// El diagnóstico puede fallar después de haber comprobado el dueño.
#[derive(Clone, Default, PartialEq)]
pub struct Status {
    pub state: Login,
    pub owned: bool,
    pub manual: bool,
    pub different_state: bool,
    pub detail: String,
}

impl Status {
    fn diagnose(&mut self, result: Result<Login>) {
        self.state = result.unwrap_or_else(|e| {
            self.detail = format!("{e:#}");
            Login::Failed
        });
    }
}

#[derive(Default)]
struct Comparison {
    files: Option<[(u64, u64, i64, i64); 2]>,
    same: bool,
}

impl Comparison {
    fn matches(&mut self, user: &Path, system: &Path) -> Result<bool> {
        let stamp = |file: &Path| -> Result<_> {
            let m = file.symlink_metadata()?;
            ensure!(
                m.is_file() && m.mode() & 0o111 != 0 && m.len() <= MAX_SIZE,
                "Ejecutable inválido"
            );
            Ok((m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
        };
        let files = [stamp(user)?, stamp(system)?];
        if self.files != Some(files) {
            self.same = file_hash(user)? == file_hash(system)?;
            self.files = Some(files);
        }
        Ok(self.same)
    }
}

#[derive(Default)]
pub struct Monitor {
    seed: Comparison,
    system: Comparison,
}

impl Monitor {
    pub fn status(&mut self) -> Status {
        let mut status = Status::default();
        let result = self.inspect(&mut status);
        status.diagnose(result);
        status
    }

    fn inspect(&mut self, status: &mut Status) -> Result<Login> {
        let installed = installed()?;
        status.manual = !Path::new(SEED).is_file();
        if installed.is_none() && status.manual {
            return Ok(Login::Unavailable);
        }
        let user = User::lookup(rustix::process::geteuid().as_raw())?;
        if let Some(owner) = installed {
            if owner != user.name {
                return Ok(Login::Foreign);
            }
            status.owned = true;
        }
        let home = format!("/home/{}", user.name);
        status.different_state = crate::state_dir()? != Path::new(&home).join(".local/state/vano");
        let bin = Path::new(&home).join(".local/bin/vano");
        let adopted = !status.manual && self.seed.matches(&bin, Path::new(SEED))?;
        if !status.owned {
            return Ok(if adopted { Login::Off } else { Login::Package });
        }
        if !Path::new(BIN).is_file() || !self.system.matches(&bin, Path::new(BIN))? {
            return Ok(if adopted {
                Login::Stale
            } else {
                Login::Package
            });
        }
        if FILES.iter().any(|(path, _)| !Path::new(path).is_file()) {
            return Ok(Login::Stopped);
        }
        let units = output(
            "/usr/bin/timeout",
            &[
                "5",
                "/usr/bin/systemctl",
                "show",
                "-p",
                "ActiveState",
                "-p",
                "UnitFileState",
                "vano-inicio.service",
                "vano-pantalla.socket",
            ],
        )?;
        unit_status(&units)
    }
}

fn unit_status(units: &str) -> Result<Login> {
    let (net, socket) = units
        .split_once("\n\n")
        .context("Faltan datos de las unidades de inicio")?;
    let active = |text: &str| -> Result<bool> {
        let state = text
            .lines()
            .find_map(|line| line.strip_prefix("ActiveState="))
            .context("No se pudo comprobar la actividad")?;
        Ok(state == "active")
    };
    let enabled = net
        .lines()
        .find_map(|line| line.strip_prefix("UnitFileState="))
        .context("No se pudo comprobar el arranque")?
        == "enabled";
    Ok(match (active(net)? && active(socket)?, enabled) {
        (true, true) => Login::Active,
        (true, false) => Login::Temporary,
        (false, true) => Login::OnBoot,
        (false, false) => Login::Stopped,
    })
}

pub async fn request(action: &str) -> Result<&'static str> {
    let mut pkexec = tokio::process::Command::new("/usr/bin/pkexec");
    pkexec.args(["--disable-internal-agent", SEED, "inicio-sesion", action]);
    Ok(
        match pkexec
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await?
            .code()
        {
            Some(0) => "",
            // KDE también devuelve 127 al pulsar Cancelar. No atribuir
            // una denegación de polkit a una contraseña incorrecta.
            Some(126 | 127) => "No se cambió nada.",
            _ => {
                "No se pudo guardar el cambio. Vuelve a intentarlo. Si sigue igual, instala Vano otra vez."
            }
        },
    )
}

pub async fn notify_suspended() {
    let status = Monitor::default().status();
    if status.owned && matches!(status.state, Login::Package | Login::Stale) {
        crate::service::notice(
            if status.state == Login::Package {
                "Vano se actualizó. Para volver a entrar después de reiniciar, instala la versión nueva de Vano en este equipo."
            } else {
                "Vano se actualizó. Ábrelo y pulsa Actualizar para seguir entrando después de reiniciar."
            },
            -1,
        ).await;
    }
}

fn admin_lock(path: &Path) -> Result<File> {
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = lock.metadata()?;
    ensure!(
        m.is_file() && m.nlink() == 1 && m.uid() == 0 && m.mode() & 0o7777 == 0o600,
        "Bloqueo de inicio inseguro"
    );
    lock.try_lock()?;
    Ok(lock)
}

pub fn admin() -> Result<()> {
    ensure!(
        env::current_exe()? == Path::new(SEED) && present(SEED)?,
        "Se requiere la semilla de Vano"
    );
    let args = env::args().skip(1).collect::<Vec<_>>();
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let script = env::var("DPKG_MAINTSCRIPT_NAME")
        .ok()
        .filter(|_| env::var("DPKG_MAINTSCRIPT_PACKAGE").as_deref() == Ok("vano"));
    let (uid, action) = parse(
        env::var("PKEXEC_UID").as_deref().ok(),
        &args,
        script.as_deref(),
    )?;
    for dir in [
        "/usr",
        "/usr/local",
        "/usr/local/lib",
        "/usr/local/share",
        "/etc",
        "/etc/systemd",
        "/etc/systemd/system",
    ] {
        directory(dir)?;
    }
    if metadata("/usr/local/share/applications")?.is_some() {
        directory("/usr/local/share/applications")?;
    }
    let lock = admin_lock(Path::new("/run/vano-inicio.lock"))?;
    let installed = installed()?;
    if action == "retirar-paquete" {
        if let Some(name) = installed {
            remove(&name)?;
        }
        return Ok(lock.set_len(0)?);
    }
    let user = User::lookup(uid)?;
    if action == "paquete" {
        if installed.as_ref() != Some(&user.name) || !present(BIN)? || !present(NET)? {
            return Ok(());
        }
        return synchronize(&user, &lock);
    }
    ensure!(
        installed.as_ref().is_none_or(|name| name == &user.name),
        "El acceso pertenece a otra cuenta"
    );
    ensure!(
        installed.is_some() == (action != "instalar"),
        "El estado del acceso cambió"
    );
    match action {
        "desinstalar" => remove(&user.name)?,
        "sincronizar" => return synchronize(&user, &lock),
        "instalar" | "reparar" => install(&user, installed.is_some())?,
        _ => bail!("Operación desconocida"),
    }
    Ok(lock.set_len(0)?)
}

fn parse<'a>(
    caller: Option<&str>,
    args: &[&'a str],
    script: Option<&str>,
) -> Result<(u32, &'a str)> {
    let (uid, action) = match (caller, args, script) {
        (
            Some(uid),
            [
                "inicio-sesion",
                action @ ("instalar" | "reparar" | "sincronizar" | "desinstalar"),
            ],
            None,
        ) => (uid, *action),
        (_, ["inicio-paquete", uid], Some("postinst")) => (*uid, "paquete"),
        (_, ["inicio-paquete", "retirar"], Some("prerm")) => return Ok((0, "retirar-paquete")),
        _ => bail!("Usa el interruptor de Este equipo"),
    };
    let uid = uid.parse()?;
    ensure!(uid >= 1000, "Se requiere una cuenta de escritorio");
    Ok((uid, action))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn retry_applies_pending_changes_once_even_when_files_already_match() -> Result<()> {
        let network = include_str!("../vano-inicio.service");
        assert!(network.contains("Requires=vano-pantalla.socket"));
        assert!(network.contains("After=vano-pantalla.socket"));
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("lock");
        let lock = File::create_new(&path)?;
        pending_restart(&lock, NET)?;
        pending_restart(&lock, SOCKET)?;
        pending_restart(&lock, SCREEN)?;
        pending_restart(&lock, BIN)?;
        assert!(
            reload(&lock, |args| {
                assert_eq!(args, ["daemon-reload"]);
                bail!("falló la recarga")
            })
            .is_err()
        );
        drop(lock);

        // El siguiente proceso ya no ve cambios al comparar las plantillas.
        let lock = File::options().read(true).write(true).open(path)?;
        let mut calls = Vec::new();
        // Falla el reinicio; después el socket sigue caído; después se recupera.
        for (restart, down) in [(false, false), (true, true), (true, false), (true, false)] {
            let result = reload(&lock, |args| {
                calls.push(args.join(" "));
                match args[0] {
                    "try-restart" => ensure!(restart, "falló el reinicio"),
                    "is-failed" => ensure!(down, "sin unidades fallidas"),
                    _ => {}
                }
                Ok(())
            });
            assert_eq!(result.is_err(), !restart || down);
        }
        let check = "is-failed --quiet vano-pantalla.socket vano-inicio.service";
        assert_eq!(
            calls,
            [
                "daemon-reload",
                "try-restart vano-pantalla.socket",
                "daemon-reload",
                "try-restart vano-pantalla.socket",
                check,
                "daemon-reload",
                "try-restart vano-pantalla.socket",
                check,
                "daemon-reload",
            ]
        );
        Ok(())
    }

    #[test]
    fn unchanged_units_and_desktop_do_not_interrupt_the_login_session() -> Result<()> {
        let lock = tempfile::tempfile()?;
        for path in [BIN, NET, SCREEN, DESKTOP] {
            pending_restart(&lock, path)?;
            let mut calls = Vec::new();
            reload(&lock, |args| {
                calls.push(args.join(" "));
                ensure!(args[0] != "is-failed", "sin unidades fallidas");
                Ok(())
            })?;
            if path == DESKTOP {
                assert_eq!(calls, ["daemon-reload"]);
            } else {
                assert_eq!(
                    calls,
                    [
                        "daemon-reload",
                        "try-restart vano-inicio.service",
                        "is-failed --quiet vano-pantalla.socket vano-inicio.service",
                    ]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn only_pkexec_selects_the_account_and_only_the_seed_is_accepted() -> Result<()> {
        for op in ["instalar", "reparar", "sincronizar", "desinstalar"] {
            let args = ["inicio-sesion", op];
            assert_eq!(parse(Some("1000"), &args, None)?, (1000, op));
            for caller in [None, Some("0"), Some("999"), Some("root"), Some("-1")] {
                assert!(parse(caller, &args, None).is_err());
            }
            for source in ["1001", "/home/otro/vano", &"a".repeat(64)] {
                assert!(parse(Some("1000"), &["inicio-sesion", op, source], None).is_err());
            }
        }
        for args in [&["app"][..], &["servicio"], &["inicio-sesion", "paquete"]] {
            assert!(parse(Some("1000"), args, None).is_err());
        }
        Ok(())
    }

    #[test]
    fn package_removal_is_exclusive_to_prerm() -> Result<()> {
        let refresh = ["inicio-paquete", "1001"];
        let remove = ["inicio-paquete", "retirar"];
        for caller in [None, Some("1002")] {
            assert_eq!(parse(caller, &remove, Some("prerm"))?.1, "retirar-paquete");
            assert_eq!(
                parse(caller, &refresh, Some("postinst"))?,
                (1001, "paquete")
            );
            assert!(parse(caller, &["inicio-sesion", "instalar"], Some("postinst")).is_err());
            assert!(parse(caller, &remove, None).is_err());
            assert!(parse(caller, &remove, Some("postinst")).is_err());
            assert!(parse(caller, &refresh, Some("prerm")).is_err());
        }
        Ok(())
    }

    #[test]
    fn private_lock_rejects_links_and_unsafe_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("lock");
        let target = dir.path().join("target");
        symlink(&target, &path)?;
        assert!(admin_lock(&path).is_err());
        assert!(!target.exists());
        fs::remove_file(&path)?;
        let lock = admin_lock(&path);
        let m = path.metadata()?;
        assert_eq!(m.mode() & 0o7777, 0o600);
        assert_eq!(lock.is_ok(), m.uid() == 0);
        drop(lock);
        fs::set_permissions(&path, Permissions::from_mode(0o644))?;
        assert!(admin_lock(&path).is_err());
        Ok(())
    }

    #[test]
    fn legacy_marker_requires_an_unambiguous_owner() -> Result<()> {
        let unit = "# Vano V16\n[Service]\nUser=primero\n";
        assert_eq!(owner("", Some(unit))?, "primero");
        assert_eq!(owner("primero\n", Some(unit))?, "primero");
        assert_eq!(owner("primero\n", None)?, "primero");
        assert!(owner("otro\n", Some(unit)).is_err());
        assert!(owner("", None).is_err());
        assert!(owner("", Some("User=a\nUser=b")).is_err());
        assert!(owner("primero\n", Some("UserX=otro")).is_err());
        for name in ["", "-a", "0", "a/b", "a\nExecStart=/otro", "a%h"] {
            assert!(!valid_user(name));
        }
        Ok(())
    }

    #[test]
    fn activity_and_persistent_enablement_are_independent() -> Result<()> {
        let units = "ActiveState=active\nUnitFileState=enabled\n\nActiveState=active\nUnitFileState=static\n";
        assert_eq!(unit_status(units)?, Login::Active);
        assert_eq!(
            unit_status(&units.replace("enabled", "disabled"))?,
            Login::Temporary
        );
        for stopped in [
            units.replacen("=active", "=failed", 1),
            units.replacen("=active", "=inactive", 1),
            units.replace("\n\nActiveState=active", "\n\nActiveState=inactive"),
        ] {
            assert_eq!(unit_status(&stopped)?, Login::OnBoot);
            assert_eq!(
                unit_status(&stopped.replace("enabled", "disabled"))?,
                Login::Stopped
            );
        }
        assert!(unit_status(&units.replace("UnitFileState=enabled", "")).is_err());
        Ok(())
    }

    #[test]
    fn interrupted_install_or_removal_keeps_a_recoverable_directory() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let dir = parent.path().join("vano");
        let marker = dir.join(".v16");
        let binary = dir.join("vano-inicio");
        mark(&dir, "primero", false)?;
        assert_eq!(dir.metadata()?.mode() & 0o7777, 0o755);
        assert!(marked(&dir)?);
        assert_eq!(owner(&fs::read_to_string(&marker)?, None)?, "primero");
        fs::write(&marker, "")?;
        fs::write(&binary, "vano")?;
        mark(&dir, "primero", true)?;
        assert_eq!(owner(&fs::read_to_string(&marker)?, None)?, "primero");
        fs::remove_file(&binary)?;
        assert!(marked(&dir)?);
        fs::remove_file(&marker)?;
        assert!(!marked(&dir)?);
        mark(&dir, "segundo", false)?;
        assert_eq!(owner(&fs::read_to_string(&marker)?, None)?, "segundo");
        fs::write(dir.join(".tmpajeno"), "ajeno")?;
        assert!(marked(&dir).is_err());
        fs::remove_file(dir.join(".tmpajeno"))?;
        fs::remove_file(&marker)?;
        fs::write(&binary, "ajeno")?;
        assert!(marked(&dir).is_err());
        symlink(&binary, &marker)?;
        assert!(marked(&dir).is_err());
        Ok(())
    }

    #[test]
    fn diagnostic_failure_keeps_confirmed_ownership() {
        let mut status = Status {
            owned: true,
            ..Default::default()
        };
        status.diagnose(unit_status(""));
        assert_eq!(status.state, Login::Failed);
        assert!(!status.detail.is_empty());
        assert!(status.owned);
    }

    #[test]
    fn detects_same_size_replacements_and_rejects_links() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bin = dir.path().join("usuario");
        let installed = dir.path().join("sistema");
        let mut monitor = Comparison::default();
        replace(&bin, &b"abc"[..], 0o755)?;
        replace(&installed, &b"abc"[..], 0o755)?;
        assert!(monitor.matches(&bin, &installed)?);
        replace(&bin, &b"def"[..], 0o755)?;
        assert!(!monitor.matches(&bin, &installed)?);
        replace(&installed, &b"def"[..], 0o755)?;
        assert!(monitor.matches(&bin, &installed)?);
        fs::remove_file(&bin)?;
        symlink(&installed, &bin)?;
        assert!(monitor.matches(&bin, &installed).is_err());
        assert!(present(bin.to_str().unwrap()).is_err());
        fs::remove_file(&installed)?;
        assert!(present(bin.to_str().unwrap()).is_err());
        Ok(())
    }
}
