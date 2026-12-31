use super::util::{field, invalid, number, read_json, stamp, write_atomic, write_json};
use super::*;
use crate::{process, world_settings};
use serde_json::{Value, json};
use std::fs;

impl Manager {
    fn save_world(&self, server: &Server, request: &Value) -> Result<()> {
        let mut host = server.config(HOST)?;
        let preset = host["GameSettingsPreset"].as_str().unwrap_or("");
        let difficulty = host["GameDifficultyPreset"].as_str().unwrap_or("");
        if request["preset"].as_str() != Some(preset)
            || request["difficulty"].as_str() != Some(difficulty)
        {
            return Err(invalid("El preajuste cambió. Volvé a cargar el servidor."));
        }
        let converting = !preset.is_empty() || !difficulty.is_empty();
        if converting && (!server.defaults(GAME).is_file() || request["customize"] != true) {
            return Err(invalid(
                "Confirmá el cambio a reglas personalizadas antes de guardar.",
            ));
        }
        let overlay = self.world_overlay(server, &host)?;
        let effective = self.effective_world(server, &host, overlay.clone())?;
        let path = server.settings(GAME);
        let previous = if path.is_file() {
            Some(fs::read(&path)?)
        } else {
            None
        };
        let mut rules = if previous.is_some() {
            read_json(&path)?
        } else {
            json!({})
        };
        if converting {
            let mut converted = effective.clone();
            world_settings::preserve_advanced(&mut converted, rules, &overlay);
            rules = converted;
        }
        world_settings::apply_patch(&effective, &mut rules, &request["changes"])?;
        if converting && let Some(previous) = &previous {
            let backup = path.with_extension(format!("antes-de-personalizar-{}.bak", stamp()));
            write_atomic(&backup, previous)?;
        }
        write_json(&path, &rules)?;
        if converting {
            host["GameSettingsPreset"] = json!("");
            host["GameDifficultyPreset"] = json!("");
            if let Err(error) = write_json(&server.settings(HOST), &host) {
                if let Some(previous) = &previous {
                    write_atomic(&path, previous)?;
                } else {
                    fs::remove_file(&path)?;
                }
                return Err(error);
            }
        }
        Ok(())
    }

    pub fn save(&mut self, id: u64, request: &Value) -> Result<Value> {
        let server = self.server(id)?;
        let kind = field(request, "kind")?;
        let during_install = match self.jobs.get(&id) {
            Some(job) if job.steamcmd => {
                if kind != "host" {
                    return Err(invalid(
                        "Esperá a que termine la instalación para guardar las reglas del mundo.",
                    ));
                }
                true
            }
            Some(_) => return Err(invalid("Ya hay una operación en curso.")),
            None => false,
        };
        match kind {
            "host" => {
                // During SteamCMD runs, only read our atomically written settings file so a
                // partially written default from Steam is never parsed under the manager lock.
                let mut host = if during_install {
                    read_json(&server.settings(HOST)).unwrap_or_default()
                } else {
                    server.config(HOST)?
                };
                let values = request["value"]
                    .as_object()
                    .ok_or_else(|| invalid("Configuración inválida."))?;
                let name = values
                    .get("Name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if name.is_empty() || name.chars().count() > 100 {
                    return Err(invalid("Ingresá un nombre de hasta 100 caracteres."));
                }
                let port = number(values.get("Port"), 1, 65535, "Puerto de juego")?;
                let query = number(values.get("QueryPort"), 1, 65535, "Puerto de consulta")?;
                if port == query || self.ports_conflict(Some(id), port, query) {
                    return Err(invalid(
                        "Los puertos deben ser distintos y quedar libres respecto a las otras instancias.",
                    ));
                }
                let max = number(
                    values.get("MaxConnectedUsers"),
                    1,
                    128,
                    "Máximo de jugadores",
                )?;
                let preset = values
                    .get("GameSettingsPreset")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !preset
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    return Err(invalid("Nombre de preset inválido."));
                }
                for (key, value) in [
                    ("Name", json!(name)),
                    ("Port", json!(port)),
                    ("QueryPort", json!(query)),
                    ("MaxConnectedUsers", json!(max)),
                    ("GameSettingsPreset", json!(preset)),
                    (
                        "Password",
                        json!(values.get("Password").and_then(Value::as_str).unwrap_or("")),
                    ),
                    (
                        "ListOnSteam",
                        json!(
                            values
                                .get("ListOnSteam")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                        ),
                    ),
                    (
                        "ListOnEOS",
                        json!(
                            values
                                .get("ListOnEOS")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                        ),
                    ),
                ] {
                    host[key] = value;
                }
                write_json(&server.settings(HOST), &host)?;
            }
            "game" => self.save_world(&server, request)?,
            _ => return Err(invalid("Configuración desconocida.")),
        }
        let running = self.pid(&server).is_some()
            || process::external_server(&server.executable()).unwrap_or(false);
        Ok(json!({"message": if running {
            "Guardado. Reiniciá el servidor para aplicar la configuración."
        } else {
            "Guardado. Se aplicará en el próximo inicio del servidor."
        }}))
    }
}
