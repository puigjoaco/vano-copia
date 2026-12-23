//! Lanzadores de Plasma. El instalador conserva el original y comparte su inventario.
use super::{Paths, install::ICON};
use anyhow::{Context, Result, ensure};
use session::{Installation, Role, fingerprint};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::Write,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    process::Command,
};

fn entries(base: &str, names: &[String]) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    let mut actions = String::new();
    let mut sections = String::new();
    let exec = base
        .lines()
        .find(|l| l.starts_with("Exec="))
        .context("falta Exec")?;
    // Una actualización de solo el binario también migra el lanzador antiguo.
    let bin = exec
        .strip_suffix(" app")
        .or_else(|| exec.strip_suffix(" abrir"))
        .context("lanzador de Vano desconocido")?;
    for name in names {
        // La misma lista permitida que al emparejar excluye comillas, %, \ y saltos.
        ensure!(
            session::valid_name(name) && name != "--cpu",
            "nombre de equipo inválido"
        );
        let id = fingerprint(name.as_bytes());
        let open = format!("{bin} abrir \"{name}\"");
        let entry = base
            .replace("Name=Vano\n", &format!("Name=Vano · {name}\n"))
            .replace(exec, &open);
        files.insert(format!("vano-equipo-{id}.desktop"), entry);
        actions.push_str(&format!("{id};"));
        sections.push_str(&format!(
            "\n[Desktop Action {id}]\nName={name}\n{open}\nIcon=vano\n"
        ));
    }
    let mut main = base.replace(exec, &format!("{bin} app"));
    if !actions.is_empty() {
        main.push_str(&format!("Actions={actions}\n{sections}"));
    }
    files.insert("vano.desktop".into(), main);
    Ok(files)
}

impl Paths {
    pub(super) fn sync_menu(&self, app: &Installation, force: bool) -> Result<()> {
        self.reconcile()?;
        let local = self
            .bin
            .ancestors()
            .nth(2)
            .context("instalación inválida")?;
        let share = local.join("share");
        let target = |name: &str| match name {
            ICON => share.join("icons/hicolor/scalable/apps/vano.svg"),
            _ => share.join("applications").join(name),
        };
        let mut current = BTreeMap::new();
        let mut preserved = Vec::new();
        // Verificar todo antes de retirar o reemplazar un archivo del menú.
        for item in fs::read_dir(&self.state)? {
            let item = item?;
            let filename = item.file_name();
            let Some(name) = filename.to_str().and_then(|s| s.strip_suffix(".sha256")) else {
                continue;
            };
            if !matches!(name, "vano.desktop" | "vano-servicio.desktop" | ICON)
                && !(name.starts_with("vano-equipo-") && name.ends_with(".desktop"))
            {
                continue;
            }
            let path = target(name);
            let launcher = name.starts_with("vano-equipo-");
            if (launcher || name == ICON) && !path.is_symlink() && !path.try_exists()? {
                if launcher {
                    fs::remove_file(item.path())?;
                }
                continue;
            }
            let meta = path
                .symlink_metadata()
                .with_context(|| path.display().to_string())?;
            let record = fs::read_to_string(item.path())
                .with_context(|| item.path().display().to_string())?;
            let bytes = if meta.is_file() {
                fs::read(&path).with_context(|| path.display().to_string())?
            } else {
                Vec::new()
            };
            let hash = fingerprint(&bytes);
            let valid =
                meta.is_file() && record.split_ascii_whitespace().next() == Some(hash.as_str());
            if launcher && !valid {
                eprintln!("Vano: se conserva el acceso modificado {}.", path.display());
                preserved.push(name.to_owned());
                continue;
            }
            ensure!(valid, "cambió {} fuera del instalador", path.display());
            current.insert(name.to_owned(), String::from_utf8(bytes)?);
        }
        // El instalador ya validó HOME y citó la ruta en la entrada principal.
        let main = current
            .get("vano.desktop")
            .context("falta el menú de Vano")?;
        let base = main
            .split_once("Actions=")
            .map_or(main.as_str(), |(base, _)| base);
        let names = app
            .peers(Role::Viewer)?
            .into_iter()
            .map(|p| p.name)
            .collect::<Vec<_>>();
        // La actualización automática solo transporta el ejecutable. Migrar también
        // las dos entradas anteriores y llevar el SVG dentro del binario.
        let base = base.replace("Icon=preferences-desktop-remote-desktop\n", "Icon=vano\n");
        let mut files = entries(&base, &names)?;
        let mut service = current
            .get("vano-servicio.desktop")
            .context("falta la entrada del servicio")?
            .clone();
        if !service.lines().any(|l| l.starts_with("Icon=")) {
            service.push_str("Icon=vano\n");
        }
        files.insert("vano-servicio.desktop".into(), service);
        files.insert(ICON.into(), include_str!("../../vano.svg").into());
        for (name, text) in &files {
            if current.contains_key(name) || preserved.contains(name) {
                continue;
            }
            let path = target(name);
            if !path.is_symlink() && !path.try_exists()? {
                continue;
            }
            ensure!(
                name.starts_with("vano-equipo-"),
                "archivo ajeno: {}",
                path.display()
            );
            // Un corte tras el rename puede dejar un acceso idéntico sin firma.
            if !path.is_symlink() && path.is_file() && fs::read(&path)? == text.as_bytes() {
                self.record(
                    &format!("{name}.sha256"),
                    &format!("{}  {}\n", fingerprint(text.as_bytes()), path.display()),
                )?;
            } else {
                eprintln!("Vano: se conserva el acceso ajeno {}.", path.display());
            }
            preserved.push(name.clone());
        }
        for name in preserved {
            files.remove(&name);
        }
        if !force && files == current {
            return Ok(());
        }
        let icon_changed = files.get(ICON) != current.get(ICON);
        for (name, text) in files {
            let previous = current.remove(&name);
            if previous.as_ref() == Some(&text) {
                continue;
            }
            let path = target(&name);
            let dir = path.parent().unwrap();
            fs::create_dir_all(dir)?;
            let record = format!("{name}.sha256");
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            temp.write_all(text.as_bytes())?;
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o644))?;
            if name == ICON {
                temp.as_file().sync_all()?;
                let before = previous.as_ref().map(|s| fingerprint(s.as_bytes()));
                self.begin_change(
                    ICON,
                    before.as_deref().unwrap_or("-"),
                    &fingerprint(text.as_bytes()),
                )?;
            }
            if previous.is_some() {
                temp.persist(&path)?;
            } else {
                temp.persist_noclobber(&path)?;
            }
            if name == ICON {
                File::open(dir)?.sync_all()?;
                self.reconcile()?;
                continue;
            }
            self.record(
                &record,
                &format!("{}  {}\n", fingerprint(text.as_bytes()), path.display()),
            )?;
        }
        for name in current.into_keys() {
            fs::remove_file(target(&name))?;
            fs::remove_file(self.state.join(format!("{name}.sha256")))?;
        }
        refresh(icon_changed)
    }
}

// También al emparejar por SSH se necesita el entorno completo de Plasma.
pub(super) fn plasma() -> Result<Vec<(OsString, OsString)>> {
    let pid = Command::new("pgrep")
        .args(["-o", "-u", &std::env::var("USER")?, "-x", "kded6"])
        .output()?;
    ensure!(pid.status.success(), "falta kded6");
    let pid: u32 = std::str::from_utf8(&pid.stdout)?.trim().parse()?;
    let env = fs::read(format!("/proc/{pid}/environ"))?;
    let vars: Vec<_> = env
        .split(|b| *b == 0)
        .filter_map(|var| {
            let i = var.iter().position(|b| *b == b'=')?;
            Some((
                OsStr::from_bytes(&var[..i]).to_owned(),
                OsStr::from_bytes(&var[i + 1..]).to_owned(),
            ))
        })
        .collect();
    let get = |key: &str| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    ensure!(
        get("HOME").map(std::path::Path::new)
            == std::env::var_os("HOME").as_ref().map(std::path::Path::new)
            && [
                "WAYLAND_DISPLAY",
                "DBUS_SESSION_BUS_ADDRESS",
                "XDG_RUNTIME_DIR"
            ]
            .iter()
            .all(|key| get(key).is_some_and(|v| !v.is_empty())),
        "Sesión de Plasma Wayland incompleta."
    );
    Ok(vars)
}

pub(super) fn state_dir() -> Result<std::path::PathBuf> {
    use std::path::PathBuf;
    let vars = plasma()?;
    let path = |name: &str| {
        vars.iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| PathBuf::from(v))
    };
    Ok(path("XDG_STATE_HOME")
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| path("HOME").unwrap().join(".local/state"))
        .join("vano"))
}

pub(super) fn refresh(icon_changed: bool) -> Result<()> {
    let vars = plasma()?;
    let run = |program: &str, args: &[&str]| -> Result<()> {
        let status = Command::new(program)
            .env_clear()
            .envs(vars.iter().map(|(key, value)| (key, value)))
            .args(args)
            .status()?;
        ensure!(status.success(), "falló {program}");
        Ok(())
    };
    run("kbuildsycoca6", &[])?;
    // Plasma ya abierto mantiene otra caché para los iconos del escritorio.
    if icon_changed {
        run(
            "dbus-send",
            &[
                "--session",
                "--type=signal",
                "/KIconLoader",
                "org.kde.KIconLoader.iconChanged",
                "int32:0",
            ],
        )?;
    }
    Ok(())
}

pub fn run(app: &Installation) -> Result<()> {
    let paths = Paths::installed()?;
    let lock = File::open(&paths.state)?;
    match lock.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => {
            eprintln!("Vano: instalador en uso. Se aplaza la actualización del menú.");
            // El instalador ya terminó. El gestor sí necesita ofrecer Reintentar.
            ensure!(
                std::env::var_os("VANO_CONFIRMAR_MENU").is_none(),
                "Menú pendiente"
            );
            return Ok(());
        }
        result => result?,
    }
    paths.running()?;
    paths.sync_menu(app, true)
}

/// El gestor abierto puede seguir ejecutando la versión anterior tras una actualización.
pub async fn refresh_installed() -> Result<()> {
    let paths = Paths::installed()?;
    ensure!(crate::state_dir()? == state_dir()?, "otra instalación");
    bounded(paths.bin, "menu", "10").await
}

fn installed() -> bool {
    Paths::installed().is_ok_and(|paths| {
        paths.running().is_ok()
            && crate::state_dir().is_ok_and(|d| state_dir().is_ok_and(|p| d == p))
    })
}

pub fn changed(app: &Installation, role: Role) {
    if role == Role::Viewer
        && installed()
        && let Err(error) = run(app)
    {
        eprintln!("Vínculo modificado, pero no se actualizó el menú de Vano: {error:#}");
    }
}

// El plazo de GNU timeout abarca también los hijos del comando menu
// (kbuildsycoca6, dbus-send). El grupo se cierra aunque termine la app.
pub(super) async fn bounded(program: impl AsRef<OsStr>, arg: &str, limit: &str) -> Result<()> {
    let status = tokio::process::Command::new("/usr/bin/timeout")
        .args(["-k", "1", limit])
        .arg(program)
        .arg(arg)
        .env("VANO_CONFIRMAR_MENU", "1")
        .status()
        .await?;
    ensure!(
        status.success(),
        "el proceso de actualización terminó con {status}"
    );
    Ok(())
}

pub async fn after_pairing() {
    if installed()
        && let Err(error) = bounded(format!("/proc/{}/exe", std::process::id()), "menu", "5").await
    {
        eprintln!("Vínculo modificado, pero no se actualizó el menú de Vano: {error:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::file_hash;

    #[tokio::test]
    async fn a_stalled_menu_refresh_has_a_deadline() {
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            bounded("/usr/bin/sleep", "10", "0.1"),
        )
        .await
        .unwrap();
        assert!(result.unwrap_err().to_string().contains("124"));
    }

    const BASE: &str = "[Desktop Entry]\nName=Vano\nExec=\"/mi ruta/vano\" abrir\nX-KDE-Wayland-Interfaces=interfaz\n";

    #[test]
    fn each_destination_is_one_argument_and_one_stable_action() -> Result<()> {
        let names = ["Galaxy Book", "Galaxy_Book", "Ñandú 2.0", ".."].map(String::from);
        let entries = entries(BASE, &names)?;
        let main = &entries["vano.desktop"];
        assert!(main.contains("Exec=\"/mi ruta/vano\" app\n"));
        assert_eq!(
            entries,
            self::entries(&BASE.replace(" abrir", " app"), &names)?
        );
        assert_eq!(entries.len(), names.len() + 1);
        let actions = main
            .lines()
            .find_map(|l| l.strip_prefix("Actions="))
            .unwrap();
        let ids: Vec<_> = actions.split_terminator(';').collect();
        assert_eq!(ids.len(), names.len());
        for (name, id) in names.iter().zip(ids) {
            assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
            let entry = &entries[&format!("vano-equipo-{id}.desktop")];
            let exec = format!("Exec=\"/mi ruta/vano\" abrir \"{name}\"\n");
            assert!(entry.contains(&format!("Name=Vano · {name}\n{exec}")));
            assert!(entry.contains("X-KDE-Wayland-Interfaces=interfaz"));
            assert!(main.contains(&format!("[Desktop Action {id}]\nName={name}\n{exec}")));
            assert!(!entry.contains("Actions="));
        }
        Ok(())
    }

    #[test]
    fn no_destination_and_no_injection() -> Result<()> {
        assert_eq!(
            entries(BASE, &[])?,
            BTreeMap::from([("vano.desktop".into(), BASE.replace(" abrir", " app"))])
        );
        for name in [
            "",
            "--cpu",
            "../otra",
            "PC\nExec=otro",
            "PC\rOculto",
            "a\" b",
            "a\\b",
            "%F",
            "$(otro)",
            "a;otro",
            "a' b",
            "a\tb",
            "a\0b",
        ] {
            assert!(entries(BASE, &[name.into()]).is_err(), "{name:?}");
        }
        Ok(())
    }

    #[test]
    fn updater_recovers_an_icon_published_before_its_checksum() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let app = Installation::open(&tmp.path().join("vano"))?;
        let paths = Paths {
            bin: tmp.path().join(".local/bin/vano"),
            state: tmp.path().join("instalacion"),
        };
        fs::create_dir(&paths.state)?;
        let dir = tmp.path().join(".local/share/applications");
        fs::create_dir_all(&dir)?;
        for name in ["vano.desktop", "vano-servicio.desktop"] {
            let path = dir.join(name);
            fs::write(&path, BASE.replace(" abrir", " app") + "Icon=vano\n")?;
            paths.record(
                &format!("{name}.sha256"),
                &format!("{}  {}\n", file_hash(&path)?, path.display()),
            )?;
        }
        let icon = tmp
            .path()
            .join(".local/share/icons/hicolor/scalable/apps/vano.svg");
        let record = paths.state.join("vano.svg.sha256");
        let journal = paths.state.join("cambio");
        // Impedir solo el rename de la huella, después de publicar el SVG.
        fs::create_dir(&record)?;
        assert!(paths.sync_menu(&app, false).is_err());
        let hash = file_hash(&icon)?;
        assert_eq!(fs::read_to_string(&journal)?, format!("{ICON} - {hash}"));
        fs::remove_dir(&record)?;
        fs::write(paths.state.join("registro"), "incompleto")?;
        paths.sync_menu(&app, false)?;
        assert!(!journal.exists());
        assert_eq!(
            fs::read_to_string(&record)?,
            format!("{hash}  {}\n", icon.display())
        );

        // En un reemplazo, tampoco adoptar una edición posterior al corte.
        paths.begin_change(ICON, &hash, &fingerprint(b"nuevo"))?;
        fs::write(&icon, "propio")?;
        assert!(paths.sync_menu(&app, false).is_err());
        assert_eq!(fs::read_to_string(&icon)?, "propio");
        assert!(journal.exists());
        Ok(())
    }

    #[test]
    fn untracked_files_are_never_replaced() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let app = Installation::open(&tmp.path().join("vano"))?;
        app.approve(Role::Viewer, &fingerprint(b"servidor"))?;
        let paths = Paths {
            bin: tmp.path().join("bin/vano"),
            state: tmp.path().join("instalacion"),
        };
        let dir = tmp.path().join("share/applications");
        fs::create_dir_all(&dir)?;
        fs::create_dir(&paths.state)?;
        let main = dir.join("vano.desktop");
        for name in ["vano.desktop", "vano-servicio.desktop"] {
            let path = dir.join(name);
            fs::write(&path, BASE)?;
            paths.record(
                &format!("{name}.sha256"),
                &format!("{}  {}\n", file_hash(&path)?, path.display()),
            )?;
        }
        let other = tmp
            .path()
            .join("share/icons/hicolor/scalable/apps/vano.svg");
        fs::create_dir_all(other.parent().unwrap())?;
        fs::write(&other, "ajeno")?;
        let error = paths.sync_menu(&app, false).unwrap_err();
        assert!(error.to_string().contains("archivo ajeno"));
        assert_eq!(fs::read_to_string(other)?, "ajeno");
        assert_eq!(fs::read_to_string(main)?, BASE);
        Ok(())
    }
}
