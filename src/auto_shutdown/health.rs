use super::{clock::now_ms, invalid, spec::RconHealth};
use crate::{
    manager::{HOST, Job, Manager, Result},
    process, rcon,
};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::Path,
    sync::{Arc, Mutex},
    thread,
};

const RCON_OK_RECHECK_MS: i64 = 10_000;
const RCON_RETRY_RECHECK_MS: i64 = 4_000;
pub fn rcon_health_info(
    health: Option<&RconHealth>,
    session: Option<(u32, u64)>,
    _inflight: bool,
) -> Value {
    if session.is_none() {
        return json!({
            "state": "not_running",
            "detail": "El servidor no está iniciado desde el gestor.",
        });
    }
    match health {
        // Stale-while-revalidate: keep showing the verified result for this exact process
        // session during background re-probes so the form never flickers every few seconds.
        Some(h) if h.session == session => json!({
            "state": h.state,
            "detail": h.detail,
            "checkedAtMs": h.checked_at_ms,
        }),
        _ => json!({
            "state": "checking",
            "detail": "Estamos comprobando que RCON responda en este servidor…",
        }),
    }
}
fn rcon_port_and_password(host: &Value) -> Option<(u16, String)> {
    let port = host["Rcon"]["Port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)?;
    let password = host["Rcon"]["Password"]
        .as_str()
        .filter(|s| !s.is_empty())?;
    Some((port, password.to_owned()))
}

pub(crate) fn rcon_settings(server: &crate::manager::Server) -> Result<(u16, String)> {
    let host = server.config(HOST)?;
    if host["Rcon"]["Enabled"] != true {
        return Err(invalid(
            "RCON está deshabilitado en los ajustes del servidor. Usá «Corregir RCON» para activarlo.",
        ));
    }
    rcon_port_and_password(&host).ok_or_else(|| {
        invalid("Falta el puerto o la contraseña de RCON en los ajustes del servidor.")
    })
}

// ---------- RCON live verification & assisted repair ----------

pub(crate) fn session_of(manager: &Manager, server: &crate::manager::Server) -> Option<(u32, u64)> {
    manager
        .pid(server)
        .and_then(|pid| process::server_started_at(pid, &server.executable()).map(|st| (pid, st)))
}

pub(crate) struct RconProbe {
    id: u64,
    port: u16,
    password: String,
    config_enabled: bool,
    session: (u32, u64),
}

pub(crate) fn collect_rcon_probes(manager: &mut Manager, now: i64) -> Vec<RconProbe> {
    let mut probes = Vec::new();
    for server in &manager.servers {
        let id = server.id;
        if manager.rcon_check_inflight.contains(&id) || manager.jobs.contains_key(&id) {
            continue;
        }
        let session = session_of(manager, server);
        let Some(session) = session else {
            if manager
                .rcon_health
                .get(&id)
                .is_none_or(|h| h.session.is_some())
            {
                manager.rcon_health.insert(
                    id,
                    RconHealth {
                        checked_at_ms: now,
                        session: None,
                        state: "not_running",
                        detail: "El servidor está detenido.".into(),
                    },
                );
            }
            continue;
        };
        if let Some(health) = manager.rcon_health.get(&id)
            && health.session == Some(session)
        {
            let interval = if health.state == "ok" {
                RCON_OK_RECHECK_MS
            } else {
                RCON_RETRY_RECHECK_MS
            };
            if now - health.checked_at_ms < interval {
                continue;
            }
        }
        let host = server.config(HOST).unwrap_or_default();
        let config_enabled = host["Rcon"]["Enabled"] == true;
        if let Some((port, password)) = rcon_port_and_password(&host) {
            manager.rcon_check_inflight.insert(id);
            probes.push(RconProbe {
                id,
                port,
                password,
                config_enabled,
                session,
            });
        } else {
            manager.rcon_health.insert(
                id,
                RconHealth {
                    checked_at_ms: now,
                    session: Some(session),
                    state: "config_invalid",
                    detail: "Falta el puerto o la contraseña de RCON en los ajustes del servidor."
                        .into(),
                },
            );
        }
    }
    probes
}

fn classify_probe(probe: &RconProbe, result: &io::Result<()>) -> RconHealth {
    match result {
        Ok(()) => RconHealth {
            checked_at_ms: now_ms(),
            session: Some(probe.session),
            state: "ok",
            detail: "RCON verificado y respondiendo en esta computadora.".into(),
        },
        Err(error) => {
            let state = if !probe.config_enabled {
                "disabled"
            } else if error.kind() == io::ErrorKind::PermissionDenied {
                "auth_failed"
            } else {
                "unreachable"
            };
            let detail = match state {
                "disabled" => "RCON está apagado en la configuración del servidor.",
                "config_invalid" => "Falta configurar el puerto o la contraseña de RCON.",
                "auth_failed" => {
                    "RCON responde, pero no acepta la contraseña guardada en la configuración."
                }
                _ => {
                    "RCON no contesta en la dirección local de esta computadora con la configuración actual."
                }
            };
            RconHealth {
                checked_at_ms: now_ms(),
                session: Some(probe.session),
                state,
                detail: detail.into(),
            }
        }
    }
}

pub(crate) fn spawn_rcon_probes(state: &Arc<Mutex<Manager>>, probes: Vec<RconProbe>) {
    for probe in probes {
        let shared = Arc::clone(state);
        let id = probe.id;
        let spawned = thread::Builder::new().spawn(move || {
            let result = rcon::check(probe.port, &probe.password);
            let health = classify_probe(&probe, &result);
            if let Ok(mut manager) = shared.lock() {
                manager.rcon_check_inflight.remove(&id);
                // Only store if this server session is still the current one.
                if let Ok(server) = manager.server(id)
                    && session_of(&manager, &server) == Some(probe.session)
                {
                    manager.rcon_health.insert(id, health);
                }
            }
        });
        if spawned.is_err()
            && let Ok(mut manager) = state.lock()
        {
            manager.rcon_check_inflight.remove(&id);
        }
    }
}

/// Synchronous live probe (runs outside Manager lock) for explicit user checks.
pub fn check_rcon_now(state: &Arc<Mutex<Manager>>, id: u64) -> Result<Value> {
    let (server, session) = {
        let manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
        let server = manager.server(id)?;
        let session = session_of(&manager, &server);
        (server, session)
    };
    let Some(session) = session else {
        if let Ok(mut manager) = state.lock() {
            manager.rcon_health.remove(&id);
        }
        return Ok(json!({
            "state": "not_running",
            "detail": "Iniciá el servidor desde el gestor para usar RCON."
        }));
    };
    let host = server.config(HOST).unwrap_or_default();
    let config_enabled = host["Rcon"]["Enabled"] == true;
    let health = match rcon_port_and_password(&host) {
        Some((port, password)) => {
            let result = rcon::check(port, &password);
            classify_probe(
                &RconProbe {
                    id,
                    port,
                    password,
                    config_enabled,
                    session,
                },
                &result,
            )
        }
        None => RconHealth {
            checked_at_ms: now_ms(),
            session: Some(session),
            state: "config_invalid",
            detail: "Falta el puerto o la contraseña de RCON en los ajustes del servidor.".into(),
        },
    };
    let info = {
        let mut manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
        if session_of(&manager, &server) == Some(session) {
            manager.rcon_health.insert(id, health.clone());
        }
        rcon_health_info(manager.rcon_health.get(&id), Some(session), false)
    };
    Ok(info)
}

pub enum RconFixOutcome {
    Done(Value),
    Restart(Job),
}

/// Writes corrected local RCON settings (with `.bak` backup of previous file) and either
/// explains the next step (stopped / external server) or asks confirmation to restart a
/// running instance so RCON is loaded for real.
pub fn prepare_rcon_fix(manager: &mut Manager, id: u64, confirmed: bool) -> Result<RconFixOutcome> {
    let server = manager.server(id)?;
    manager.idle(&server)?;
    let current_session = session_of(manager, &server);
    let mut host = server.config(HOST)?;
    if !host["Rcon"].is_object() {
        host["Rcon"] = json!({});
    }

    let port_used_by_other = |port: u16| {
        manager.servers.iter().any(|other| {
            other.id != id
                && other
                    .config(HOST)
                    .ok()
                    .and_then(|h| h["Rcon"]["Port"].as_u64())
                    == Some(u64::from(port))
        })
    };

    let existing_port = host["Rcon"]["Port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0);
    let port = match existing_port {
        Some(p) if !port_used_by_other(p) => p,
        _ => (25575u16..=26575)
            .find(|p| !port_used_by_other(*p) && std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok())
            .ok_or_else(|| {
                invalid(
                    "No encontramos un puerto local libre para RCON. Cerrá programas que usen los puertos del 25575 al 26575 y volvé a intentar.",
                )
            })?,
    };
    let password = match host["Rcon"]["Password"].as_str().filter(|s| !s.is_empty()) {
        Some(pw) => pw.to_owned(),
        None => rcon::password()?,
    };
    host["Rcon"]["Enabled"] = json!(true);
    host["Rcon"]["BindAddress"] = json!("127.0.0.1");
    host["Rcon"]["Port"] = json!(port);
    host["Rcon"]["Password"] = json!(password);

    let path = server.data.join("Settings").join(HOST);
    if path.is_file() {
        let backup = path.with_extension(format!("antes-de-rcon-{}.bak", rcon::password()?));
        write_atomic_file(&backup, &fs::read(&path)?)?;
    }
    write_atomic_file(&path, &serde_json::to_vec_pretty(&host)?)?;

    if current_session.is_none() {
        manager.rcon_health.insert(
            id,
            RconHealth {
                checked_at_ms: now_ms(),
                session: None,
                state: "not_running",
                detail: "RCON configurado en disco; se activará al iniciar.".into(),
            },
        );
        let external = process::external_server(&server.executable()).unwrap_or(false);
        return Ok(RconFixOutcome::Done(if external {
            json!({
                "needsExternalRestart": true,
                "message": "Ya corregimos el archivo de RCON (activado en 127.0.0.1, con puerto y contraseña válidos). Como este servidor se abrió fuera del gestor, cerralo por completo y volvé a iniciarlo desde el gestor para que tome los cambios."
            })
        } else {
            json!({
                "needsStart": true,
                "message": "Ya dejamos RCON configurado en los ajustes (activado sólo en esta computadora, con puerto y contraseña válidos). Ahora iniciá el servidor desde el gestor: en cuanto RCON responda se va a habilitar el apagado automático solo."
            })
        }));
    }

    if !confirmed {
        let had_schedule = manager.auto_shutdowns.contains_key(&id);
        return Ok(RconFixOutcome::Done(json!({
            "requiresConfirmation": true,
            "hadSchedule": had_schedule,
            "message": "Configuración de RCON corregida en disco."
        })));
    }

    let job = manager.action(id, "restart", true)?;
    Ok(RconFixOutcome::Restart(job))
}

fn write_atomic_file(path: &Path, bytes: &[u8]) -> Result<()> {
    crate::manager::write_atomic(path, bytes)
}
