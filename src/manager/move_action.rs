use super::fsutil::{
    clean_canonical, remove_verified_child_folder, reparse_free_dir, verify_tree_identical,
    write_managed_marker,
};
use super::util::{copy_tree, display_path, invalid, running_now};
use super::*;
use crate::{rcon, tunnel};
use serde_json::{Value, json};
use std::{
    fs, io,
    sync::{Arc, Mutex},
};

pub struct MoveAction {
    pub(super) id: u64,
    pub(super) home: PathBuf,
    pub(super) old_root: PathBuf,
    pub(super) old_data: PathBuf,
    pub(super) base: PathBuf,
    pub(super) new_root: PathBuf,
    pub(super) new_data: PathBuf,
    pub(super) managed: bool,
    pub(super) updated_tunnel_config: Option<tunnel::TunnelConfig>,
    pub(super) same_drive: bool,
}

impl MoveAction {
    fn verify_context(
        &self,
        manager: &Manager,
        server: &Server,
        require_new_missing: bool,
    ) -> Result<()> {
        if server.root != self.old_root || server.data != self.old_data {
            return Err(invalid(
                "Las rutas de la instancia cambiaron durante el traslado.",
            ));
        }
        if running_now(&self.home, server) {
            return Err(invalid(
                "La instancia está activa o se inició durante el traslado.",
            ));
        }
        if require_new_missing {
            manager.validate_move_target(server, &self.new_root, &self.new_data)
        } else {
            manager.ensure_no_other_overlap(self.id, &self.new_root, &self.new_data, "El destino")
        }
    }

    // Exclusion (jobs + move_sources) is released ONLY by end_move_reservation at API boundary.
    pub fn run(&self, state: &Arc<Mutex<Manager>>) -> Result<Value> {
        let mut value = self.run_inner(state)?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert(
                "tunnelExeChanged".into(),
                self.updated_tunnel_config.is_some().into(),
            );
            obj.insert(
                "tunnelClientExe".into(),
                self.updated_tunnel_config
                    .as_ref()
                    .map(|cfg| json!(cfg.executable))
                    .unwrap_or(Value::Null),
            );
        }
        Ok(value)
    }

    fn run_inner(&self, state: &Arc<Mutex<Manager>>) -> Result<Value> {
        if self.same_drive {
            if let Some(done) = self.try_same_volume(state)? {
                return Ok(done);
            }
        }
        self.cross_volume_move(state)
    }

    fn try_same_volume(&self, state: &Arc<Mutex<Manager>>) -> Result<Option<Value>> {
        let mut manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
        let outcome = (|| -> Result<bool> {
            let server = manager.server(self.id)?;
            self.verify_context(&manager, &server, true)?;
            match fs::rename(&self.old_root, &self.new_root) {
                Ok(()) => Ok(true),
                Err(error) if error.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE) => Ok(false),
                Err(error) => Err(invalid(format!(
                    "Windows no pudo mover la carpeta de instalación: {error}. No se movió ningún archivo."
                ))),
            }
        })();
        let renamed = match outcome {
            Ok(true) => true,
            Ok(false) => return Ok(None), // Cross-volume mount point: use verified copy path, keep job.
            Err(error) => {
                manager.set_message(self.id, format!("Error: {error}"), "error");
                return Err(error);
            }
        };
        if !renamed {
            return Ok(None);
        }
        let commit = (|| -> Result<()> {
            if self.managed {
                write_managed_marker(&self.new_root, self.id)?;
            }
            manager.commit_move_registry(
                self.id,
                self.new_root.clone(),
                self.new_data.clone(),
                &self.updated_tunnel_config,
            )
        })();
        match commit {
            Ok(()) => {
                let mut message = format!(
                    "Instalación movida a {}. Configuración, partida, ID, complementos, logs y respaldos se conservaron.",
                    display_path(&self.new_root)
                );
                if self.old_data == self.new_data && !self.managed {
                    message.push_str(&format!(
                        " La carpeta de datos externa sigue en {}.",
                        display_path(&self.new_data)
                    ));
                }
                if self.updated_tunnel_config.is_some() {
                    message.push_str(" También se ajustó la ruta del cliente de túnel que estaba dentro de la instalación.");
                }
                Ok(Some(json!({"warning": false, "message": message})))
            }
            Err(error) => {
                let rollback = fs::rename(&self.new_root, &self.old_root);
                match rollback {
                    Ok(()) => {
                        manager.set_message(
                            self.id,
                            format!("Error: el traslado se canceló y la instalación sigue en su lugar original ({error})."),
                            "error",
                        );
                        Err(invalid(format!(
                            "No se pudo guardar el traslado en el registro; se revirtió el movimiento y la instalación sigue intacta en su ubicación original. ({error})"
                        )))
                    }
                    Err(rollback_error) => {
                        let detail = format!(
                            "Error: no se pudo guardar el traslado ni revertir la carpeta. Los archivos quedaron sin borrar en {} (error al revertir: {rollback_error}).",
                            display_path(&self.new_root)
                        );
                        manager.set_message(self.id, detail.clone(), "error");
                        Err(invalid(format!("{detail} ({error})")))
                    }
                }
            }
        }
    }

    pub(super) fn cross_volume_move(&self, state: &Arc<Mutex<Manager>>) -> Result<Value> {
        {
            let mut manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
            if !manager.jobs.contains_key(&self.id) {
                if !manager.move_sources.contains(&self.old_root) {
                    manager.move_sources.push(self.old_root.clone());
                }
                manager.jobs.insert(
                    self.id,
                    ActiveJob {
                        label: "Moviendo instalación".into(),
                        steamcmd: false,
                        move_job: true,
                    },
                );
            }
            manager.update_job_phase(self.id, "Moviendo instalación: copiando archivos…");
        }

        let staging = self
            .base
            .join(format!(".vrmanager-move-{}-{}", self.id, rcon::password()?));
        let staging_name = staging
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let cleanup_staging = || {
            remove_verified_child_folder(&self.base, &staging, &staging_name, ".vrmanager-move-")
        };
        let abort_copy = |error: String, state: &Arc<Mutex<Manager>>| {
            let cleanup = cleanup_staging(); // Recursive cleanup outside manager lock.
            if let Ok(mut manager) = state.lock() {
                manager.set_message(self.id, format!("Error: {error}"), "error");
            }
            match cleanup {
                Ok(()) => invalid(format!(
                    "No se completó el traslado en otra unidad; la instalación original sigue intacta en {}. ({error})",
                    display_path(&self.old_root)
                )),
                Err(clean_error) => invalid(format!(
                    "No se completó el traslado; el origen sigue intacto en {} pero quedó copia parcial en {} ({clean_error}). ({error})",
                    display_path(&self.old_root),
                    display_path(&staging)
                )),
            }
        };

        if let Err(error) = copy_tree(&self.old_root, &staging) {
            return Err(abort_copy(format!("{error}"), state));
        }
        let verified = (|| -> Result<()> {
            verify_tree_identical(&self.old_root, &staging)?;
            if self.managed {
                write_managed_marker(&staging, self.id)?;
            }
            Ok(())
        })();
        if let Err(error) = verified {
            return Err(abort_copy(format!("{error}"), state));
        }

        // Publish staging -> new_root and commit registry in ONE manager lock so no import can
        // race between publication and commit. Rollback rename also happens inside the lock.
        enum PublishResult {
            Committed,
            RolledBack(String),
            KeptCopy(String),
        }
        let publish = {
            let mut manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
            manager.update_job_phase(self.id, "Moviendo instalación: activando carpeta destino…");
            let step = (|| -> Result<PublishResult> {
                let server = manager.server(self.id)?;
                self.verify_context(&manager, &server, true)?;
                fs::rename(&staging, &self.new_root).map_err(|error| {
                    invalid(format!(
                        "No se pudo publicar la carpeta copiada como destino final ({error}). El origen sigue intacto."
                    ))
                })?;
                match manager.commit_move_registry(
                    self.id,
                    self.new_root.clone(),
                    self.new_data.clone(),
                    &self.updated_tunnel_config,
                ) {
                    Ok(()) => Ok(PublishResult::Committed),
                    Err(error) => match fs::rename(&self.new_root, &staging) {
                        Ok(()) => Ok(PublishResult::RolledBack(error.to_string())),
                        Err(rb) => Ok(PublishResult::KeptCopy(format!(
                            "error de registro: {error}; error al revertir a staging: {rb}"
                        ))),
                    },
                }
            })();
            match step {
                Ok(result) => {
                    if let PublishResult::Committed = result {
                        manager.update_job_phase(
                            self.id,
                            "Moviendo instalación: verificando origen anterior…",
                        );
                    }
                    result
                }
                Err(error) => PublishResult::RolledBack(error.to_string()),
            }
        };
        let failure_message = match publish {
            PublishResult::Committed => None,
            PublishResult::RolledBack(error) => {
                // Only ever clean the verified staging folder, NEVER new_root.
                let clean = remove_verified_child_folder(
                    &self.base,
                    &staging,
                    &staging_name,
                    ".vrmanager-move-",
                );
                if let Ok(mut manager) = state.lock() {
                    manager.set_message(
                        self.id,
                        format!("Error: traslado cancelado; el origen sigue intacto ({error})."),
                        "error",
                    );
                }
                Some(match clean {
                    Ok(()) => invalid(format!(
                        "No se completó el traslado; la instalación original quedó intacta en {}. ({error})",
                        display_path(&self.old_root)
                    )),
                    Err(clean_error) => invalid(format!(
                        "La instalación original quedó intacta en {} y la copia temporal quedó en {} ({clean_error}). ({error})",
                        display_path(&self.old_root),
                        display_path(&staging)
                    )),
                })
            }
            PublishResult::KeptCopy(detail) => {
                if let Ok(mut manager) = state.lock() {
                    manager.set_message(
                        self.id,
                        format!("Error: la instalación original sigue registrada; copia completa en {}.", display_path(&self.new_root)),
                        "error",
                    );
                }
                Some(invalid(format!(
                    "No se pudo confirmar el traslado; la instalación original sigue intacta en {} y una copia completa quedó conservada en {} ({detail}).",
                    display_path(&self.old_root),
                    display_path(&self.new_root)
                )))
            }
        };
        if let Some(error) = failure_message {
            return Err(error);
        }

        // Reserve old_root for cleanup by renaming to sibling staging under lock, ONLY if it is still
        // the expected tree and the server is not running there. Never delete under manager lock.
        let source_reservation = {
            let manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
            let proof = Server {
                id: self.id,
                root: self.old_root.clone(),
                data: self.old_data.clone(),
                label: String::new(),
                managed: self.managed,
                setup_pending: false,
            };
            (|| -> Result<(PathBuf, PathBuf, String)> {
                if self.old_root == self.new_root || running_now(&self.home, &proof) {
                    return Err(invalid("La instancia está activa en la carpeta origen.").into());
                }
                reparse_free_dir(&self.old_root, true)?;
                let parent = self
                    .old_root
                    .parent()
                    .ok_or_else(|| invalid("Origen sin carpeta padre."))?;
                reparse_free_dir(parent, true)?;
                manager.ensure_no_other_overlap(
                    self.id,
                    &self.old_root,
                    &self.old_data,
                    "La carpeta origen",
                )?;
                if self.managed {
                    manager.validate_managed_root(&proof)?;
                }
                let clean_parent = clean_canonical(parent)?;
                let staging_name =
                    format!(".vrmanager-delete-{}-src-{}", self.id, rcon::password()?);
                let source_staging = clean_parent.join(&staging_name);
                match fs::symlink_metadata(&source_staging) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    _ => return Err(invalid("Ya existe la carpeta temporal de origen.").into()),
                }
                fs::rename(&self.old_root, &source_staging)?;
                Ok((source_staging, clean_parent, staging_name))
            })()
        };

        let (source_staging, clean_parent, source_staging_name) = match source_reservation {
            Ok(paths) => paths,
            Err(reason) => {
                return Ok(json!({
                    "warning": true,
                    "message": format!(
                        "La instalación ya está movida a {} y registrada, pero el origen anterior se conservó sin borrar en {} por precaución ({reason}). Revisá esa carpeta antes de borrarla manualmente.",
                        display_path(&self.new_root), display_path(&self.old_root)
                    )
                }));
            }
        };

        // Outside manager lock: verify source tree did not diverge from destination before deleting it.
        if let Err(diverged) = verify_tree_identical(&source_staging, &self.new_root) {
            return Ok(json!({
                "warning": true,
                "message": format!(
                    "La instalación ya está movida a {}, pero el origen cambió o no pudo verificarse durante la copia. Se conservó intacto en {} para que revises o recuperes lo diferente ({diverged}).",
                    display_path(&self.new_root), display_path(&source_staging)
                )
            }));
        }
        match remove_verified_child_folder(
            &clean_parent,
            &source_staging,
            &source_staging_name,
            ".vrmanager-delete-",
        ) {
            Ok(()) => {
                let mut message = format!(
                    "Instalación movida a {}. Configuración, partida, ID, complementos, logs y respaldos se conservaron.",
                    display_path(&self.new_root)
                );
                if !self.managed && self.old_data == self.new_data {
                    message.push_str(&format!(
                        " La carpeta de datos externa sigue en {}.",
                        display_path(&self.new_data)
                    ));
                }
                if self.updated_tunnel_config.is_some() {
                    message.push_str(" También se ajustó la ruta del cliente de túnel que estaba dentro de la instalación.");
                }
                Ok(json!({"warning": false, "message": message}))
            }
            Err(error) => Ok(json!({
                "warning": true,
                "message": format!(
                    "La instalación ya está movida y en uso desde {}, pero el origen quedó sin borrar en {} ({error}). Borrá esa carpeta temporal manualmente cuando Windows la libere.",
                    display_path(&self.new_root), display_path(&source_staging)
                )
            })),
        }
    }
}
