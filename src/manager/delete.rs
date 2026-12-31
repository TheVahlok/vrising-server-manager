use super::fsutil::reparse_free_dir;
use super::util::{display_path, invalid};
use super::*;
use crate::process;
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

pub enum DeleteAction {
    Done(Value),
    Staged {
        id: u64,
        home: PathBuf,
        staging: PathBuf,
    },
}

impl DeleteAction {
    // Rename and registry updates run briefly under the manager mutex; recursive file
    // removal runs outside the mutex while the job entry keeps exclusion and close/update locks.
    pub fn run(self, state: &Arc<Mutex<Manager>>) -> Result<Value> {
        let (id, home, staging) = match self {
            Self::Done(value) => return Ok(value),
            Self::Staged { id, home, staging } => (id, home, staging),
        };
        {
            let mut manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
            let move_result = (|| -> Result<()> {
                let server = manager.server(id)?;
                manager.validate_managed_root(&server)?;
                let running = manager.pid(&server).is_some()
                    || process::external_server(&server.executable()).map_err(|error| {
                        invalid(format!(
                            "No se pudo confirmar que la instancia esté detenida: {error}"
                        ))
                    })?;
                if running {
                    return Err(invalid(
                        "La instancia está activa o abierta fuera del gestor. Detenela antes de eliminarla.",
                    ));
                }
                if staging.exists() {
                    return Err(invalid(
                        "Ya existe una carpeta temporal de eliminación en uso; no se tocó ningún archivo.",
                    ));
                }
                reparse_free_dir(&manager.staging_base(), false)?;
                fs::create_dir_all(manager.staging_base())?;
                reparse_free_dir(&manager.staging_base(), true)?;
                fs::rename(&server.root, &staging).map_err(|error| {
                    invalid(format!(
                        "No se pudieron mover los archivos de la instancia para eliminarlos. Cerrá programas que usen su carpeta y reintentá; no se borró nada. ({error})"
                    ))
                })?;
                if let Err(persist_error) = manager.unregister_server(id, true) {
                    return match fs::rename(&staging, &server.root) {
                        Ok(()) => Err(invalid(format!(
                            "No se pudo guardar el registro del gestor; la eliminación se canceló y la instancia sigue intacta. ({persist_error})"
                        ))),
                        Err(rollback_error) => {
                            manager.set_message(
                                id,
                                format!(
                                    "Error: la eliminación se canceló pero los archivos quedaron a salvo en {}.",
                                    display_path(&staging)
                                ),
                                "error",
                            );
                            Err(invalid(format!(
                                "No se pudo guardar el registro del gestor y los archivos quedaron sin borrar en {}. Restauralos desde allí. (Registro: {persist_error}; error al revertir: {rollback_error})",
                                display_path(&staging)
                            )))
                        }
                    };
                }
                Ok(())
            })();
            if let Err(error) = move_result {
                manager.jobs.remove(&id);
                manager.set_message(id, format!("Error: {error}"), "error");
                return Err(error);
            }
        }

        let cleanup = fs::remove_dir_all(&staging);
        if let Ok(mut manager) = state.lock() {
            manager.jobs.remove(&id);
        }
        match cleanup {
            Ok(()) => {
                let backups = home.join("backups").join(id.to_string());
                let note = if backups.is_dir() {
                    format!(
                        " Los respaldos se conservaron en {}.",
                        display_path(&backups)
                    )
                } else {
                    String::new()
                };
                Ok(json!({
                    "message": format!("Servidor eliminado junto con su instalación y su partida.{note}")
                }))
            }
            Err(error) => Ok(json!({
                "warning": true,
                "message": format!(
                    "El servidor se retiró del gestor, pero quedaron archivos sin borrar en {} ({}). Podés borrar esa carpeta manualmente cuando Windows la libere.",
                    display_path(&staging), error
                )
            })),
        }
    }
}
