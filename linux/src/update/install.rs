//! Una instalación por cuenta. El paquete y el actualizador comparten el
//! inventario de instalar.sh y el mismo bloqueo sobre el directorio privado.
use super::{Paths, VERSION, file_hash, menu, newer};
use anyhow::{Context, Result, ensure};
use session::{Installation, fingerprint};
use std::{
    env,
    fs::{self, File, Permissions},
    io,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
};

pub(crate) const SEED: &str = "/usr/lib/vano/vano";
const SERVICE: &str = "vano.service";
const TIMER: &str = "vano-actualizar.timer";
const UPDATE: &str = "vano-actualizar.service";
const MENU: &str = "vano.desktop";
const PERMISSION: &str = "vano-servicio.desktop";
pub(super) const ICON: &str = "vano.svg";
const FILES: [&str; 7] = ["vano", MENU, PERMISSION, ICON, SERVICE, UPDATE, TIMER];

pub fn draft(name: &str) -> Result<Option<PathBuf>> {
    let Ok(p) = Paths::installed() else {
        return Ok(None);
    };
    let file = p.state.join(name);
    Ok((p.running().is_ok() && file.try_exists()?).then_some(file))
}

pub async fn repair_installed() -> Result<()> {
    let paths = Paths::installed()?;
    ensure!(
        crate::state_dir()? == menu::state_dir()?,
        "Otra instalación"
    );
    menu::bounded(paths.bin, "reparar", "12").await
}

pub fn check_package() -> Result<()> {
    if let Some(home) = env::var_os("HOME") {
        let home = Path::new(&home);
        let state = home.join(".local/state/vano-instalacion");
        if state.join("paquete").try_exists()? && !Path::new(SEED).is_file() {
            let running = fs::metadata("/proc/self/exe")?;
            let same = |path: PathBuf| -> io::Result<bool> {
                match fs::metadata(path) {
                    Ok(m) => Ok(m.dev() == running.dev() && m.ino() == running.ino()),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                    Err(error) => Err(error),
                }
            };
            ensure!(
                !same(home.join(".local/bin/vano"))? && !same(state.join("previo"))?,
                "Se quitó Vano. Vuelve a instalarlo con Discover."
            );
        }
    }
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        res => Ok(res?),
    }
}

pub(crate) fn replace(path: &Path, mut data: impl io::Read, mode: u32) -> Result<()> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    io::copy(&mut data, &mut temp)?;
    temp.as_file()
        .set_permissions(Permissions::from_mode(mode))?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn prepare(state: &Path, package: bool) -> Result<()> {
    let parent = state.parent().unwrap();
    fs::create_dir_all(parent)?;
    let temp = tempfile::tempdir_in(parent)?;
    fs::set_permissions(temp.path(), Permissions::from_mode(0o700))?;
    replace(&temp.path().join("instalacion"), io::empty(), 0o600)?;
    if package {
        replace(&temp.path().join("inicio.json"), &b"{}"[..], 0o600)?;
    }
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, temp.path(), CWD, state, RenameFlags::NOREPLACE)?;
    Ok(File::open(parent)?.sync_all()?)
}

impl Paths {
    fn lock_installer(&self, package: bool) -> Result<File> {
        let lock = File::open(&self.state)?;
        if package {
            lock.lock()?;
            if self.state.join("pendiente").try_exists()? {
                lock.unlock()?;
                // La unidad de usuario ya ejecuta «previo actualizar» para recuperar.
                let status = Command::new("systemctl")
                    .env_clear()
                    .envs(menu::plasma()?)
                    .args(["--user", "start", UPDATE])
                    .status()?;
                ensure!(status.success(), "Falló la recuperación pendiente.");
                lock.lock()?;
            }
        } else {
            lock.try_lock().context("Hay una actualización en curso.")?;
        }
        ensure!(
            !self.state.join("pendiente").try_exists()?,
            "Hay una actualización pendiente de recuperación."
        );
        self.reconcile()?;
        Ok(lock)
    }

    // Un corte puede dejar el archivo y su inventario en lados distintos del rename.
    pub(super) fn reconcile(&self) -> Result<()> {
        remove(&self.state.join("registro"))?;
        let journal = self.state.join("cambio");
        if !journal.try_exists()? {
            return Ok(());
        }
        let change = fs::read_to_string(&journal)?;
        let mut fields = change.split_ascii_whitespace();
        let (Some(name), Some(before), Some(next), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            anyhow::bail!("Registro de instalación inválido");
        };
        ensure!(FILES.contains(&name), "Destino de instalación desconocido");
        let path = self.target(name);
        ensure!(!path.is_symlink(), "Destino inesperado");
        let hash = if path.try_exists()? {
            file_hash(&path)?
        } else {
            "-".into()
        };
        if hash == next {
            self.record(
                &format!("{name}.sha256"),
                &format!("{next}  {}\n", path.display()),
            )?;
        } else {
            ensure!(
                hash == before,
                "Cambio externo durante la instalación de {name}"
            );
        }
        remove(&journal)
    }

    fn target(&self, name: &str) -> PathBuf {
        let home = self.bin.ancestors().nth(3).unwrap();
        match name {
            "vano" => self.bin.clone(),
            ICON => home.join(".local/share/icons/hicolor/scalable/apps/vano.svg"),
            SERVICE | UPDATE | TIMER => home.join(".config/systemd/user").join(name),
            _ => home.join(".local/share/applications").join(name),
        }
    }

    // Reparar regenera el registro de KDE, pero nunca pisa un icono cambiado.
    fn check_repair(&self) -> Result<()> {
        for name in [MENU, PERMISSION] {
            self.validate(name, true)?;
            ensure!(self.tracked(name), "Registro de KDE desconocido");
        }
        self.validate(ICON, true)
    }

    fn tracked(&self, name: &str) -> bool {
        self.state.join(format!("{name}.sha256")).is_file()
    }

    fn validate(&self, name: &str, repair: bool) -> Result<()> {
        let path = self.target(name);
        let missing = !path.try_exists()?;
        ensure!(
            !path.is_symlink() && (missing || path.is_file()),
            "Destino inesperado: {}",
            path.display()
        );
        if self.tracked(name) {
            // El paquete repone archivos ausentes y regenera el registro de KDE.
            // Nunca ejecutar ni reemplazar un binario cuya huella haya cambiado.
            if !(repair && (missing || matches!(name, MENU | PERMISSION))) {
                let record = fs::read_to_string(self.state.join(format!("{name}.sha256")))?;
                ensure!(
                    path.is_file()
                        && record == format!("{}  {}\n", file_hash(&path)?, path.display()),
                    "Cambió {} fuera del instalador.",
                    path.display()
                );
            }
        } else {
            ensure!(
                matches!(name, "vano" | MENU) || !path.exists(),
                "Archivo ajeno: {}",
                path.display()
            );
        }
        Ok(())
    }

    pub(super) fn begin_change(&self, name: &str, before: &str, hash: &str) -> Result<()> {
        self.record("cambio", &format!("{name} {before} {hash}"))
    }

    fn put(&self, name: &str, data: impl io::Read, hash: &str) -> Result<()> {
        let path = self.target(name);
        let mode = if name == "vano" { 0o755 } else { 0o644 };
        if !self.tracked(name) && path.is_file() {
            let backup = self.state.join(format!("{name}.anterior"));
            if !backup.try_exists()? {
                replace(
                    &backup,
                    File::open(&path)?,
                    path.metadata()?.permissions().mode(),
                )?;
            }
        }
        let before = if path.is_file() {
            file_hash(&path)?
        } else {
            "-".into()
        };
        if before != hash || path.metadata()?.permissions().mode() & 0o7777 != mode {
            if matches!(name, "vano" | SERVICE) {
                self.record("reiniciar", "")?;
            }
            self.begin_change(name, &before, hash)?;
            replace(&path, data, mode)?;
        }
        self.record(
            &format!("{name}.sha256"),
            &format!("{hash}  {}\n", path.display()),
        )?;
        remove(&self.state.join("cambio"))
    }

    fn put_text(&self, name: &str, text: &str) -> Result<()> {
        self.put(name, text.as_bytes(), &fingerprint(text.as_bytes()))
    }

    fn retire(&self, name: &str) -> Result<()> {
        if !self.tracked(name) {
            return Ok(());
        }
        let path = self.target(name);
        let backup = self.state.join(format!("{name}.anterior"));
        if name.starts_with("vano-equipo-") && self.validate(name, false).is_err() {
            eprintln!("Vano: se conserva el acceso modificado {}.", path.display());
        } else if backup.is_file() {
            replace(
                &path,
                File::open(&backup)?,
                backup.metadata()?.permissions().mode(),
            )?;
            fs::remove_file(backup)?;
        } else {
            remove(&path)?;
        }
        fs::remove_file(self.state.join(format!("{name}.sha256")))?;
        Ok(())
    }

    fn register(&self, package: bool) -> Result<()> {
        let bin = self.bin.to_str().context("Ruta de Vano inválida")?;
        ensure!(
            bin.chars()
                .all(|c| c.is_alphanumeric() || "/-_. ".contains(c)),
            "Ruta de HOME incompatible con Exec."
        );
        let exec = if bin.contains(' ') {
            format!("\"{bin}\"")
        } else {
            bin.to_owned()
        };
        let mut desktop = include_str!("../../vano.desktop.in").replace("@VANO@", &exec);
        if package {
            desktop.push_str(&format!("TryExec={SEED}\n"));
        }
        let permission = desktop
            .replace(" app\n", "\n")
            .replace("Categories=Network;RemoteAccess;", "NoDisplay=true");
        self.put_text(PERMISSION, &permission)?;
        self.put_text(MENU, &desktop)?;
        // El icono también pasa por el registro de cambios: un corte entre el
        // reemplazo y la huella se reconcilia en vez de bloquear la adopción.
        let icon = include_str!("../../vano.svg");
        let path = self.target(ICON);
        let icon_changed = !(path.is_file() && file_hash(&path)? == fingerprint(icon.as_bytes()));
        self.put_text(ICON, icon)?;
        let app = Installation::open_shared(&menu::state_dir()?)?;
        self.sync_menu(&app, true)?;
        if icon_changed {
            menu::refresh(true)?;
        }
        Ok(())
    }

    fn should_copy(&self, package: bool) -> Result<bool> {
        if package {
            super::number(VERSION)?;
        }
        if self.tracked("vano") && self.bin.is_file() && self.running().is_err() {
            let out = Command::new(&self.bin).arg("--version").output()?;
            ensure!(
                out.status.success(),
                "No se pudo comprobar la versión instalada."
            );
            let current = std::str::from_utf8(&out.stdout)?.trim();
            return copy_version(current, VERSION, package);
        }
        Ok(true)
    }
}

fn copy_version(current: &str, candidate: &str, package: bool) -> Result<bool> {
    Ok(
        current == "sin versión"
            || newer(current, candidate)?
            || (!package && current == candidate),
    )
}

pub fn repair() -> Result<()> {
    let p = Paths::installed()?;
    p.running()?;
    let _lock = p.lock_installer(false)?;
    p.check_repair()?;
    p.register(p.state.join("paquete").is_file())
}

pub fn run(mode: &str) -> Result<()> {
    let home = env::var("HOME")?;
    ensure!(
        home.starts_with('/')
            && home
                .chars()
                .all(|c| c.is_alphanumeric() || "/-_. ".contains(c)),
        "Ruta de HOME incompatible con Exec."
    );
    let state = Path::new(&home).join(".local/state/vano-instalacion");
    let package = matches!(mode, "paquete" | "adoptar" | "reinstalar");
    let uninstall = mode == "desinstalar";
    if package {
        ensure!(
            env::current_exe()? == Path::new(SEED),
            "Abre Vano desde el menú de KDE."
        );
    }
    let fresh = !state.is_symlink() && !state.try_exists()?;
    if fresh && (uninstall || matches!(mode, "adoptar" | "reinstalar")) {
        return Ok(());
    }
    ensure!(
        Command::new("pgrep")
            .args(["-o", "-u", &env::var("USER")?, "-x", "plasmashell"])
            .output()?
            .status
            .success(),
        "Falta la sesión de Plasma."
    );
    let vars = menu::plasma()?;
    let systemctl = |args: &[&str]| -> Result<()> {
        let status = Command::new("systemctl")
            .env_clear()
            .envs(vars.clone())
            .arg("--user")
            .args(args)
            .status()?;
        ensure!(status.success(), "Falló systemctl {args:?}");
        Ok(())
    };
    if !uninstall {
        systemctl(&["is-active", "--quiet", "graphical-session.target"])?;
    }
    if fresh {
        prepare(&state, package)?;
    }
    let p = Paths::installed()?;
    let lock = p.lock_installer(package)?;
    let same = package && fs::read_to_string(state.join("paquete")).is_ok_and(|v| v == VERSION);
    if same && mode == "adoptar" && p.bin.is_file() {
        return Ok(());
    }
    if same && mode == "reinstalar" {
        // Si la reinstalación falla, el próximo inicio de sesión debe reintentarla.
        p.record("paquete", "")?;
    }
    ensure!(
        package || !state.join("paquete").try_exists()?,
        "Gestiona esta instalación con Discover."
    );
    for name in FILES {
        p.validate(name, package)?;
    }
    let copy = !uninstall && p.should_copy(package)?;
    let tower = mode == "torre" || (package && state.join("torre").is_file());
    if uninstall || tower {
        if p.tracked(TIMER) {
            systemctl(&["disable", "--now", TIMER])?;
            p.retire(TIMER)?;
        }
        p.retire(UPDATE)?;
        for file in ["previo", "reponer", "activar", "descarga", "rechazada"] {
            remove(&state.join(file))?;
        }
    }
    if uninstall {
        if p.tracked(SERVICE) {
            systemctl(&["disable", "--now", SERVICE])?;
            p.retire(SERVICE)?;
            systemctl(&["daemon-reload"])?;
        }
        for item in fs::read_dir(&state)? {
            let filename = item?.file_name();
            if let Some(name) = filename.to_str().and_then(|n| n.strip_suffix(".sha256"))
                && name.starts_with("vano-equipo-")
                && name.ends_with(".desktop")
            {
                p.retire(name)?;
            }
        }
        for name in [PERMISSION, MENU, ICON, "vano"] {
            p.retire(name)?;
        }
        menu::refresh(true)?;
        for file in ["reiniciar", "menu", "visor", "torre", "instalacion"] {
            remove(&state.join(file))?;
        }
        fs::remove_dir(state)?;
        return Ok(());
    }

    if package && !same {
        p.record("paquete", "")?;
    }
    if copy {
        let source = Path::new("/proc/self/exe");
        p.put("vano", File::open(source)?, &file_hash(source)?)?;
    }
    let unit = |text: &str| {
        if package {
            text.replace("[Unit]\n", &format!("[Unit]\nConditionPathExists={SEED}\nConditionPathExists=!%h/.local/state/vano-instalacion/aplicando.json\n"))
        } else {
            text.to_owned()
        }
    };
    p.put_text(SERVICE, &unit(include_str!("../../vano.service")))?;
    if tower {
        if !state.join("torre").is_file() {
            p.record("reiniciar", "")?;
        }
        remove(&state.join("visor"))?;
        p.record("torre", "")?;
    } else {
        remove(&state.join("torre"))?;
        p.put_text(UPDATE, &unit(include_str!("../../vano-actualizar.service")))?;
        if !package && !p.tracked(TIMER) {
            p.record("activar", "")?;
        }
        p.put_text(TIMER, &unit(include_str!("../../vano-actualizar.timer")))?;
    }
    p.register(package)?;
    systemctl(&["daemon-reload"])?;
    let restart = state.join("reiniciar").is_file();
    if mode == "torre" {
        systemctl(&["enable", SERVICE])?;
        systemctl(&[if restart { "restart" } else { "start" }, SERVICE])?;
        systemctl(&["is-active", "--quiet", SERVICE])?;
    } else if mode == "visor" && !state.join("visor").is_file() {
        systemctl(&["disable", "--now", SERVICE])?;
    } else if restart && !fresh {
        systemctl(&["try-restart", SERVICE])?;
    }
    if !tower {
        p.record("visor", "")?;
        if state.join("activar").is_file() {
            systemctl(&["enable", "--now", TIMER])?;
            fs::remove_file(state.join("activar"))?;
        }
    }
    remove(&state.join("reiniciar"))?;
    if package {
        p.record("paquete", VERSION)?;
    }
    drop(lock);
    if mode == "paquete" {
        return Err(Command::new(p.bin).arg("app").exec().into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_never_downgrades_or_replaces_an_equal_version() -> Result<()> {
        let old = format!("{:020} {:040}", 110, 1);
        let new = format!("{:020} {:040}", 111, 2);
        let other = format!("{:020} {:040}", 111, 3);
        assert!(copy_version(&old, &new, true)?);
        assert!(!copy_version(&new, &old, true)?);
        assert!(!copy_version(&new, &new, true)?);
        assert!(copy_version("sin versión", &new, true)?);
        assert!(copy_version(&new, &other, true).is_err());
        assert!(copy_version(&new, &new, false)?);
        Ok(())
    }

    #[test]
    fn package_upgrade_restores_missing_files_and_interrupted_registration() -> Result<()> {
        let home = tempfile::tempdir()?;
        let p = Paths {
            state: home.path().join("estado"),
            bin: home.path().join(".local/bin/vano"),
        };
        prepare(&p.state, false)?;
        p.record("paquete", &format!("{:020} {:040}", 110, 1))?;
        for name in FILES {
            p.put_text(name, "anterior")?;
            fs::remove_file(p.target(name))?;
            assert!(p.validate(name, false).is_err());
            p.validate(name, true)?;
            p.put_text(name, "nuevo")?;
            p.validate(name, false)?;
        }
        // El icono se reemplazó con registro, pero sin llegar a su huella.
        p.put_text(ICON, "anterior")?;
        let change = format!(
            "{ICON} {} {}",
            fingerprint(b"anterior"),
            fingerprint(b"nuevo")
        );
        p.record("cambio", &change)?;
        fs::write(p.target(ICON), "nuevo")?;
        p.reconcile()?;
        p.validate(ICON, false)?;
        // Reparar no acepta un icono modificado por el usuario.
        fs::write(p.target(ICON), "propio")?;
        assert!(p.check_repair().is_err());
        p.put_text(ICON, "nuevo")?;
        p.check_repair()?;
        // El menú se reemplazó, pero no se llegó a registrar su huella.
        p.record("paquete", "")?;
        for name in FILES {
            fs::write(p.target(name), "modificado")?;
            assert_eq!(
                p.validate(name, true).is_ok(),
                matches!(name, MENU | PERMISSION)
            );
        }
        Ok(())
    }

    #[test]
    fn private_draft_is_published_once() -> Result<()> {
        let home = tempfile::tempdir()?;
        let state = home.path().join("estado");
        prepare(&state, true)?;
        for (name, mode) in [("", 0o700), ("instalacion", 0o600), ("inicio.json", 0o600)] {
            assert_eq!(
                state.join(name).metadata()?.permissions().mode() & 0o777,
                mode
            );
        }
        assert!(prepare(&state, false).is_err());
        assert_eq!(fs::read(state.join("inicio.json"))?, b"{}");
        Ok(())
    }

    #[test]
    fn interrupted_copy_accepts_only_the_two_known_hashes() -> Result<()> {
        let home = tempfile::tempdir()?;
        let p = Paths {
            state: home.path().join("estado"),
            bin: home.path().join(".local/bin/vano"),
        };
        prepare(&p.state, false)?;
        p.put_text("vano", "original")?;
        let change = format!(
            "vano {} {}",
            fingerprint(b"original"),
            fingerprint(b"nuevo")
        );
        p.record("cambio", &change)?;
        p.reconcile()?;
        p.validate("vano", false)?;
        p.record("cambio", &change)?;
        fs::write(&p.bin, "ajeno")?;
        assert!(p.reconcile().is_err());
        assert!(p.validate("vano", false).is_err());
        fs::write(&p.bin, "nuevo")?;
        p.reconcile()?;
        p.validate("vano", false)?;
        assert!(!p.state.join("cambio").exists());
        Ok(())
    }
}
