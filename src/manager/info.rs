use super::util::{backup_folder, backup_summary, display_path, invalid, merge, read_json};
use super::*;
use crate::{auto_shutdown, process};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::Path,
    process::Command,
};

impl Manager {
    pub fn open_backups(&self, id: u64) -> Result<Value> {
        self.server(id)?;
        let folder = std::path::absolute(backup_folder(&self.home, id))?;
        let windows = std::env::var_os("SystemRoot")
            .ok_or_else(|| invalid("No se encontró la carpeta de Windows."))?;
        fs::create_dir_all(&folder)?;
        Command::new(Path::new(&windows).join("explorer.exe"))
            .arg(&folder)
            .spawn()
            .map_err(|error| {
                invalid(format!("No se pudo abrir la carpeta de respaldos. {error}"))
            })?;
        Ok(Value::Null)
    }

    pub fn list(&mut self) -> Value {
        if let Ok(mut tunnels) = self.tunnels.lock() {
            tunnels.maintain();
        }
        let mut result = Vec::with_capacity(self.servers.len());
        for server in &self.servers {
            let steam_busy = self.jobs.get(&server.id).is_some_and(|job| job.steamcmd);
            let host = server.host_lenient(steam_busy);
            let executable = server.executable();
            let installed = executable.is_file();
            let recorded = self.recorded_pid(server);
            let session = recorded.and_then(|pid| {
                process::server_started_at(pid, &executable).map(|started| (pid, started))
            });
            let state = if let Some(session) = session {
                let log = self.startup_logs.entry(server.id).or_insert(StartupLog {
                    session,
                    offset: 0,
                    ready: false,
                });
                if log.session != session {
                    *log = StartupLog {
                        session,
                        offset: 0,
                        ready: false,
                    };
                }
                startup_status(log, &server.log())
            } else {
                self.startup_logs.remove(&server.id);
                if !installed {
                    "uninstalled"
                } else {
                    match process::external_server(&executable) {
                        Ok(true) => "external",
                        Err(_) => "unknown",
                        Ok(false) if recorded.is_some() => "interrupted",
                        Ok(false) => "stopped",
                    }
                }
            };
            let (last_backup_ms, backup_count) = backup_summary(&self.home, server.id);
            let rcon_health = auto_shutdown::rcon_health_info(
                self.rcon_health.get(&server.id),
                session,
                self.rcon_check_inflight.contains(&server.id),
            );
            result.push(json!({
                "id":server.id, "name":host["Name"].as_str().unwrap_or(&server.label),
                "root":display_path(&server.root), "data":display_path(&server.data),
                "port":host["Port"], "query":host["QueryPort"], "running":session.is_some(), "state":state,
                "maxPlayers":host["MaxConnectedUsers"], "preset":host["GameSettingsPreset"],
                "lastBackupMs":last_backup_ms, "backupCount":backup_count,
                "installed":installed, "managed":server.managed, "setupPending":server.setup_pending,
                "steamJob":steam_busy, "job":self.jobs.get(&server.id).map(|job| &job.label),
                "message":self.messages.get(&server.id).map(|notice| &notice.text),
                "messageKind":self.messages.get(&server.id).map(|notice| notice.kind),
                "messageSeq":self.messages.get(&server.id).map(|notice| notice.seq),
                "autoShutdown":auto_shutdown::entry_info(&self.auto_shutdowns.get(&server.id), self.auto_shutdown_inflight.contains(&server.id)),
                "rconHealth":rcon_health
            }));
        }
        Value::Array(result)
    }

    pub(super) fn world_overlay(&self, server: &Server, host: &Value) -> Result<Value> {
        let mut overlay = json!({});
        if server.defaults(GAME).is_file() {
            for (key, folder) in [
                ("GameSettingsPreset", "GameSettingPresets"),
                ("GameDifficultyPreset", "GameDifficultyPresets"),
            ] {
                let name = host[key].as_str().unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    return Err(invalid("El nombre de un preajuste de reglas no es válido."));
                }
                let path = server
                    .root
                    .join("VRisingServer_Data/StreamingAssets")
                    .join(folder)
                    .join(format!("{name}.json"));
                if !path.is_file() {
                    return Err(invalid(format!(
                        "Esta instalación no contiene el preajuste {name}."
                    )));
                }
                merge(&mut overlay, read_json(&path)?);
            }
        }
        Ok(overlay)
    }

    pub(super) fn effective_world(
        &self,
        server: &Server,
        host: &Value,
        overlay: Value,
    ) -> Result<Value> {
        let has_preset = host["GameSettingsPreset"]
            .as_str()
            .is_some_and(|preset| !preset.is_empty());
        let mut game = if has_preset && server.defaults(GAME).is_file() {
            read_json(&server.defaults(GAME))?
        } else {
            server.config(GAME)?
        };
        merge(&mut game, overlay);
        Ok(game)
    }

    pub fn details(&self, id: u64) -> Result<Value> {
        let server = self.server(id)?;
        let steam_busy = self.jobs.get(&id).is_some_and(|job| job.steamcmd);
        let mut presets: Vec<String> = if steam_busy {
            Vec::new()
        } else {
            fs::read_dir(
                server
                    .root
                    .join("VRisingServer_Data/StreamingAssets/GameSettingPresets"),
            )
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                if path.extension()?.to_str()? != "json" {
                    return None;
                }
                Some(path.file_stem()?.to_string_lossy().into_owned())
            })
            .collect()
        };
        presets.sort();
        let mut host = server.host_lenient(steam_busy);
        let difficulty = host["GameDifficultyPreset"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let (game, world_error, world_installed) = if steam_busy {
            (
                read_json(&server.settings(GAME)).unwrap_or_default(),
                None,
                false,
            )
        } else {
            let game = match self
                .world_overlay(&server, &host)
                .and_then(|overlay| self.effective_world(&server, &host, overlay))
            {
                Ok(game) => (game, None),
                Err(error) => (json!({}), Some(error.to_string())),
            };
            (game.0, game.1, server.defaults(GAME).is_file())
        };
        if let Some(values) = host.as_object_mut() {
            values.retain(|key, _| {
                [
                    "Name",
                    "Password",
                    "Port",
                    "QueryPort",
                    "MaxConnectedUsers",
                    "GameSettingsPreset",
                    "ListOnSteam",
                    "ListOnEOS",
                ]
                .contains(&key.as_str())
            });
        }
        Ok(json!({
            "host":host, "game":game, "worldError":world_error, "difficulty":difficulty, "worldInstalled":world_installed,
            "presets":presets, "preparing":steam_busy, "setupPending":server.setup_pending
        }))
    }

    pub fn logs(&self, id: u64, install: bool) -> Result<Value> {
        let server = self.server(id)?;
        let path = if install {
            server.root.join("logs/steamcmd.log")
        } else {
            server.log()
        };
        let text = if !path.is_file() {
            String::new()
        } else {
            let mut file = fs::File::open(path)?;
            let length = file.metadata()?.len();
            file.seek(SeekFrom::Start(length.saturating_sub(65536)))?;
            let mut bytes = Vec::new();
            file.take(65536).read_to_end(&mut bytes)?;
            String::from_utf8_lossy(&bytes).into_owned()
        };
        Ok(json!({"log":text}))
    }

    pub fn has_active_tunnel_helpers(&self) -> bool {
        self.tunnels
            .lock()
            .map(|tunnels| tunnels.has_live_helpers())
            .unwrap_or(true)
    }

    pub fn tunnel_status(&self, id: u64) -> Result<Value> {
        self.server(id)?;
        let tunnels = self
            .tunnels
            .lock()
            .map_err(|_| invalid("Estado de túnel no disponible."))?;
        Ok(tunnels.status(id))
    }

    pub fn save_tunnel_config(&mut self, id: u64, input: &Value) -> Result<Value> {
        let server = self.server(id)?;
        if self.jobs.contains_key(&id) {
            return Err(invalid(
                "Hay una operación en curso en esta instancia; esperá a que termine para cambiar la configuración del túnel.",
            ));
        }
        drop(server);
        let mut tunnels = self
            .tunnels
            .lock()
            .map_err(|_| invalid("Estado de túnel no disponible."))?;
        tunnels.save_config(id, input)
    }

    pub fn network_context(&self, id: u64) -> Result<Value> {
        let server = self.server(id)?;
        let host = server.host_lenient(self.jobs.get(&id).is_some_and(|job| job.steamcmd));
        let running = self.pid(&server).is_some()
            || process::external_server(&server.executable()).unwrap_or(false);
        let game_port = host["Port"].as_u64().unwrap_or(0);
        let query_port = host["QueryPort"].as_u64().unwrap_or(0);
        let tunnels = self
            .tunnels
            .lock()
            .map_err(|_| invalid("Estado de túnel no disponible."))?;
        Ok(json!({
            "gamePort": game_port,
            "queryPort": query_port,
            "running": running,
            "tunnel": tunnels.status(id),
        }))
    }
}
