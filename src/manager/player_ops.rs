use super::util::{field, invalid, write_atomic};
use super::*;
use crate::{items, players, process};
use serde_json::{Value, json};
use std::path::PathBuf;

impl Manager {
    pub fn players(&self, id: u64) -> Result<Value> {
        let server = self.server(id)?;
        let pid = self.pid(&server);
        let running = pid.is_some();
        let busy = self.jobs.contains_key(&id);
        let (mut players, coverage) = match players::from_log(&server.log()) {
            Ok((players, truncated)) => (players, if truncated { "recent" } else { "full" }),
            Err(_) => (Default::default(), "unavailable"),
        };
        for (file, default) in [
            (ADMIN_LIST, false),
            (BAN_LIST, false),
            (ADMIN_LIST, true),
            (BAN_LIST, true),
        ] {
            let path = if default {
                server.defaults(file)
            } else {
                server.settings(file)
            };
            let list = players::read_list(&path)?;
            for id in players::list_ids(&list) {
                let player = players.entry(id.into()).or_default();
                if file == ADMIN_LIST {
                    player.admin = true;
                    player.default_admin |= default;
                } else {
                    player.banned = true;
                    player.default_ban |= default;
                }
            }
        }
        let state = if busy {
            "busy"
        } else if running {
            "running"
        } else {
            match process::external_server(&server.executable()) {
                Ok(false) => "stopped",
                Ok(true) | Err(_) => "unknown",
            }
        };
        let players = players
            .into_iter()
            .map(|(id, mut player)| {
                player.online = match state {
                    "running" => player.online,
                    "stopped" => Some(false),
                    _ => None,
                };
                json!({"id":id, "player":player})
            })
            .collect::<Vec<_>>();
        let delivery =
            if busy || state == "unknown" || !server.executable().is_file() || server.setup_pending
            {
                "unavailable"
            } else if !items::installed(&server.root) {
                "setup"
            } else if !items::current(&server.root) {
                "upgrade"
            } else if let Some(pid) = pid {
                if items::running_session(&self.home, id, pid).is_some() {
                    "ready"
                } else if process::server_started_at(pid, &server.executable())
                    .is_some_and(startup_timed_out)
                {
                    "failed"
                } else {
                    "waiting"
                }
            } else {
                "stopped"
            };
        Ok(json!({"players":players, "state":state, "coverage":coverage, "delivery":delivery}))
    }

    pub fn prepare_gift(&self, id: u64, request: &Value) -> Result<items::Gift> {
        let path = self.plugin_session(id)?;
        let steam_id = field(request, "steamId")?;
        if !players::valid_id(steam_id) {
            return Err(invalid("SteamID64 inválido."));
        }
        let item = request["item"]
            .as_i64()
            .and_then(|id| i32::try_from(id).ok())
            .ok_or_else(|| invalid("Seleccioná un objeto del catálogo."))?;
        let amount = request["amount"]
            .as_u64()
            .ok_or_else(|| invalid("Ingresá una cantidad válida."))?;
        items::Gift::new(path, steam_id, item, amount)
    }

    pub fn prepare_teleport(&self, id: u64, request: &Value) -> Result<items::Teleport> {
        let path = self.plugin_session(id)?;
        let steam_id = field(request, "steamId")?;
        if !players::valid_id(steam_id) {
            return Err(invalid("Elegí un jugador válido."));
        }
        let destination = if let Some(target) = request["targetSteamId"].as_str() {
            if !players::valid_id(target) || target == steam_id {
                return Err(invalid("Elegí otro jugador como destino."));
            }
            items::Destination::Player(target.into())
        } else {
            let x = request["x"]
                .as_f64()
                .filter(|x| (-2700.0..=-250.0).contains(x));
            let z = request["z"]
                .as_f64()
                .filter(|z| (-2050.0..=350.0).contains(z));
            let (x, z) = x
                .zip(z)
                .ok_or_else(|| invalid("Elegí un punto en el mapa."))?;
            items::Destination::Map { x, z }
        };
        Ok(items::Teleport {
            path,
            steam_id: steam_id.into(),
            destination,
        })
    }

    fn plugin_session(&self, id: u64) -> Result<PathBuf> {
        let server = self.server(id)?;
        self.idle(&server)?;
        self.pid(&server)
            .and_then(|pid| items::running_session(&self.home, id, pid))
            .ok_or_else(|| invalid("El complemento todavía no está activo en este servidor."))
    }

    pub fn player_action(&self, id: u64, request: &Value) -> Result<Value> {
        let server = self.server(id)?;
        self.idle(&server)?;
        let steam_id = field(request, "steamId")?.trim();
        if !players::valid_id(steam_id) {
            return Err(invalid("Ingresá un SteamID64 de 17 dígitos."));
        }
        let (file, add, message) = match field(request, "operation")? {
            "grant" => (
                ADMIN_LIST,
                true,
                "Permiso guardado. El jugador puede activarlo con adminauth en el juego.",
            ),
            "revoke" => (
                ADMIN_LIST,
                false,
                "Permiso retirado de la lista. Reiniciá la instancia si el jugador ya lo tenía activo.",
            ),
            "ban" => (
                BAN_LIST,
                true,
                "Baneo guardado. Reiniciá la instancia para garantizar que se aplique.",
            ),
            "unban" => (
                BAN_LIST,
                false,
                "Baneo retirado de la lista. Reiniciá la instancia para garantizar que se aplique.",
            ),
            _ => return Err(invalid("Acción de jugador desconocida.")),
        };
        let defaults = players::read_list(&server.defaults(file))?;
        if players::list_ids(&defaults).any(|id| id == steam_id) {
            if add {
                return Ok(
                    json!({"message":"Este jugador ya está en la lista de la instalación."}),
                );
            }
            return Err(invalid(
                "Esta entrada pertenece a la lista predeterminada de la instalación.",
            ));
        }
        let path = server.settings(file);
        let current = players::read_list(&path)?;
        if let Some(next) = players::edit_list(&current, steam_id, add) {
            write_atomic(&path, next.as_bytes())?;
            Ok(json!({"message":message}))
        } else {
            Ok(json!({"message":"La lista ya estaba actualizada."}))
        }
    }
}
