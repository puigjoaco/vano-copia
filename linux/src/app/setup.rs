use super::{
    Controller, Op, State, Store, access, model,
    update::{self, install},
};
use anyhow::{Context, Result, ensure};
use linux::kwin::Output;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

#[derive(Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
enum Page {
    #[default]
    Name = 1,
    Access,
    Updates,
    Repair,
    Failed,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Draft {
    page: Page,
    name: Option<String>,
    allow: bool,
    automatic: bool,
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            page: Page::Name,
            name: None,
            allow: false,
            automatic: true,
        }
    }
}

fn suggestion(local: &str, hostname: &str) -> String {
    if local != "Este equipo" {
        return local.to_owned();
    }
    let name = hostname
        .trim()
        .split('.')
        .next()
        .unwrap_or_default()
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars.next().unwrap().to_uppercase().to_string() + chars.as_str()
        })
        .collect::<Vec<_>>()
        .join(" ");
    if model::valid_name(&name) {
        name
    } else {
        local.to_owned()
    }
}

impl Draft {
    pub(super) fn load(local: &str) -> Result<Option<Self>> {
        let Some(file) = install::draft("inicio.json")? else {
            return Ok(None);
        };
        let mut draft: Self = serde_json::from_slice(&fs::read(file)?)?;
        draft.name.get_or_insert_with(|| {
            suggestion(
                local,
                &fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default(),
            )
        });
        Ok(Some(draft))
    }

    pub(super) fn render(&self, store: &Store<'_>) {
        store.set_suggestion(self.name.as_deref().unwrap_or_default().into());
        store.set_allow(self.allow);
        store.set_update(self.automatic);
        store.set_setup(self.page as i32);
    }

    fn save(&self, path: &Path) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        serde_json::to_writer(&mut tmp, self)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path)?;
        Ok(())
    }
}

impl State {
    pub(super) async fn enable_access(&mut self, persist: bool) -> Result<()> {
        if Output::check_interfaces().await.is_err() {
            self.repair = true;
            anyhow::bail!("Falta un ajuste para compartir este escritorio.");
        }
        if let Err(error) = access::start(persist).await {
            self.access_error = access::failure().await.into();
            return Err(error.context("No se pudo activar el acceso."));
        }
        Ok(())
    }
}

impl Controller {
    pub(super) async fn setup(&mut self, op: Op, step: &str, value: &str) -> Result<()> {
        let s = &mut self.state;
        if op == Op::Repair && s.setup.is_none() {
            s.repair = true;
            install::repair_installed()
                .await
                .context("No se pudo reparar Vano. Vuelve a intentarlo.")?;
            s.repair = false;
            s.notice = "Listo. Ya puedes permitir que otros entren".into();
            return Ok(());
        }
        let Some(mut draft) = s.setup.clone() else {
            return Ok(());
        };
        if step != (draft.page as i32).to_string() {
            return Ok(());
        }
        let file =
            install::draft("inicio.json")?.context("No se pudo recuperar el primer inicio.")?;
        use Page::*;
        match (draft.page, op) {
            (Name, Op::Draft) => draft.name = Some(value.into()),
            (Name, Op::Next) => {
                ensure!(
                    !value.trim().is_empty(),
                    "Escribe un nombre para este equipo."
                );
                ensure!(value.len() <= 48, "Ese nombre es demasiado largo.");
                ensure!(
                    model::valid_name(value),
                    "Usa letras, números, espacios, puntos o guiones."
                );
                draft.name = Some(value.into());
                draft.page = Access;
            }
            (Access, Op::Previous) => draft.page = Name,
            (Access, Op::Draft) => draft.allow = value == "on",
            (Access, Op::Next) => {
                draft.page = if draft.allow && Output::check_interfaces().await.is_err() {
                    Repair
                } else {
                    Updates
                };
            }
            (Repair | Failed, Op::Repair) => {
                draft.page = if install::repair_installed().await.is_ok() {
                    s.notice = "Listo. Ya puedes permitir que otros entren".into();
                    Updates
                } else {
                    Failed
                };
            }
            (Repair | Failed, Op::Skip) => {
                draft.allow = false;
                draft.page = Updates;
            }
            (Updates | Repair | Failed, Op::Previous) => draft.page = Access,
            (Updates, Op::Draft) => draft.automatic = value == "on",
            (Updates, Op::Next | Op::Skip) => {
                if op == Op::Skip {
                    draft.allow = false;
                    draft.save(&file)?;
                    s.setup = Some(draft.clone());
                }
                let name = draft.name.clone().unwrap_or_default();
                ensure!(
                    model::valid_name(&name),
                    "Vuelve a escribir el nombre de este equipo."
                );
                s.save(|p| p.name.clone_from(&name))?;
                s.local = name;
                let result = finish(s, &draft, &file).await;
                let _ = self.refresh.try_send(());
                if s.repair {
                    draft.page = Repair;
                    s.repair = false;
                } else {
                    result?;
                    s.setup = None;
                    return Ok(());
                }
            }
            _ => return Ok(()),
        }
        draft
            .save(&file)
            .context("No se guardó el paso. Vuelve a intentarlo.")?;
        s.setup = Some(draft);
        Ok(())
    }
}

async fn cancel(file: &Path) -> Result<()> {
    let (service, timer) = tokio::join!(
        access::toggle(access::SERVICE, false),
        access::toggle(access::TIMER, false)
    );
    service
        .and(timer)
        .context("No se pudo confirmar que el acceso y las actualizaciones estén apagados.")?;
    let pending = file.with_file_name("aplicando.json");
    if pending.try_exists()? {
        fs::rename(pending, file)?;
    }
    Ok(())
}

pub(super) async fn recover() -> Result<()> {
    if let Some(pending) = install::draft("aplicando.json")? {
        cancel(&pending.with_file_name("inicio.json")).await?;
    } else if let Some(file) = install::draft("inicio.json")? {
        let draft: Draft = serde_json::from_slice(&fs::read(&file)?)?;
        if draft.page == Page::Updates {
            // Posible corte durante start, aún sin habilitar ninguna unidad.
            cancel(&file).await?;
        }
    }
    Ok(())
}

// Primero probar los arranques sin habilitarlos. Durante enable, systemd
// impide el arranque persistente mientras exista aplicando.json.
async fn finish(state: &mut State, draft: &Draft, file: &Path) -> Result<()> {
    let result = async {
        if draft.allow {
            state.enable_access(false).await?;
        }
        if draft.automatic {
            update::unit(access::TIMER, &["start"])
                .await
                .context("No se pudieron configurar las actualizaciones. Vuelve a intentarlo.")?;
        }
        let pending = file.with_file_name("aplicando.json");
        fs::rename(file, &pending)?;
        let dir = fs::File::open(file.parent().unwrap())?;
        dir.sync_all()?;
        for (name, on) in [
            (access::SERVICE, draft.allow),
            (access::TIMER, draft.automatic),
        ] {
            if on {
                update::unit(name, &["enable"])
                    .await
                    .context("No se pudieron aplicar tus elecciones.")?;
            }
        }
        fs::remove_file(pending).context("No se pudo guardar el inicio. Vuelve a intentarlo.")?;
        dir.sync_all()?;
        Ok(())
    }
    .await;
    if result.is_err() {
        cancel(file).await?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_start_and_interrupted_enable_are_undone() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        // Ejecutar systemctl solo con el PATH privado de este proceso hijo.
        if std::env::var_os("VANO_TEST_UNITS").is_none() {
            let tmp = tempfile::tempdir()?;
            let mock = tmp.path().join("systemctl");
            fs::write(
                &mock,
                "#!/bin/sh\necho \"$*\" >>acciones\n[ \"$2\" != start ]\n",
            )?;
            fs::set_permissions(&mock, fs::Permissions::from_mode(0o700))?;
            let status = std::process::Command::new(std::env::current_exe()?)
                .env_clear()
                .env("PATH", tmp.path())
                .env("VANO_TEST_UNITS", "1")
                .current_dir(tmp.path())
                .args([
                    "--exact",
                    "app::setup::tests::failed_start_and_interrupted_enable_are_undone",
                ])
                .status()?;
            assert!(status.success() && tmp.path().join("acciones").exists());
            return Ok(());
        }
        for persist in [true, false] {
            assert!(access::start(persist).await.is_err());
            assert_eq!(
                fs::read_to_string("acciones")?,
                "--user start vano.service\n--user disable --now vano.service\n"
            );
            fs::remove_file("acciones")?;
        }
        fs::write("aplicando.json", b"{}")?;
        cancel(Path::new("inicio.json")).await?;
        assert_eq!(fs::read("inicio.json")?, b"{}");
        assert!(!Path::new("aplicando.json").exists());
        let log = fs::read_to_string("acciones")?;
        for unit in [access::SERVICE, access::TIMER] {
            assert!(log.contains(&format!("disable --now {unit}")));
        }
        Ok(())
    }

    #[test]
    fn installation_defaults_and_names() -> Result<()> {
        let draft: Draft = serde_json::from_str("{}")?;
        assert!(draft.page == Page::Name && draft.automatic && !draft.allow);
        assert_eq!(suggestion("Torre", "otro-pc"), "Torre");
        assert_eq!(
            suggestion("Este equipo", "galaxy-book.local\n"),
            "Galaxy Book"
        );
        assert_eq!(suggestion("Este equipo", "-----"), "Este equipo");
        Ok(())
    }

    #[test]
    fn interrupted_setup_preserves_choices_separately() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("inicio.json");
        let draft = Draft {
            page: Page::Repair,
            name: Some("Oficina".into()),
            allow: true,
            automatic: false,
        };
        draft.save(&file)?;
        let recovered: Draft = serde_json::from_slice(&fs::read(file)?)?;
        assert!(recovered.page == Page::Repair && recovered.allow && !recovered.automatic);
        assert_eq!(recovered.name, draft.name);
        assert!(!dir.path().join("ajustes.json").exists());
        Ok(())
    }
}
