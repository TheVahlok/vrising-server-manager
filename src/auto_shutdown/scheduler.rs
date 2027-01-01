use super::{
    clock::{
        cancel_message, initial_message, local_hhmm, next_clock_deadline, now_ms, reminder_message,
    },
    health::{RconProbe, collect_rcon_probes, rcon_settings, session_of, spawn_rcon_probes},
    invalid,
    spec::{Entry, Mode, ScheduleSpec, persist_entries},
};
use crate::{
    manager::{ActiveJob, HOST, Manager, Result},
    process, rcon,
    tunnel::TunnelRegistry,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

pub const REMINDER_LEAD_MS: i64 = 5 * 60 * 1000;
/// Clock-time targets closer than 30 seconds (or already past) roll over to tomorrow
/// so selecting the current minute never triggers an unexpected immediate shutdown.
pub(crate) const CLOCK_MIN_LEAD_MS: i64 = 30 * 1000;
/// Beyond this lateness after downtime / sleep, a pending shutdown is not fired by surprise.
pub(crate) const OVERDUE_GRACE_MS: i64 = 5 * 60 * 1000;
/// Don't emit a "5 minutes left" reminder when shutdown is imminent anyway.
const REMINDER_MIN_GAP_MS: i64 = 10 * 1000;
const REMINDER_RETRY_MS: i64 = 15 * 1000;
const INITIAL_RETRY_MS: i64 = 20 * 1000;
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    None,
    Cancel {
        reason: String,
        kind: &'static str,
    },
    AdvanceDaily {
        note: String,
    },
    SendInitial {
        session: (u32, u64),
        text: String,
    },
    SendReminder {
        session: (u32, u64),
        text: String,
    },
    Shutdown {
        session: (u32, u64),
        next_daily: Option<Box<Entry>>,
    },
}
// ---------- Auto-shutdown API actions ----------

pub fn schedule(state: &Arc<Mutex<Manager>>, id: u64, input: &Value) -> Result<Value> {
    let spec = ScheduleSpec::from_input(input)?;

    // Phase 1: validate and capture everything under lock; insert inflight guard last so
    // no early error can leak the guard. Never send network traffic while holding the lock.
    let (server, session, port, password, deadline_ms, text) = {
        let mut manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
        if manager.auto_shutdown_inflight.contains(&id) {
            return Err(invalid(
                "Ya se está procesando un cambio de apagado automático en esta instancia; esperá un momento.",
            ));
        }
        let server = manager.server(id)?;
        manager.idle(&server)?;
        let session = session_of(&manager, &server).ok_or_else(|| {
            invalid("Iniciá el servidor desde el gestor antes de programar el apagado automático.")
        })?;
        let (port, password) = rcon_settings(&server)?;
        let now = now_ms();
        let deadline_ms = match spec.mode {
            Mode::Clock => next_clock_deadline(spec.hour, spec.minute, now, CLOCK_MIN_LEAD_MS)?,
            Mode::Countdown => {
                let total_ms = (spec.hours as i64 * 60 + spec.minutes as i64) * 60_000;
                now.checked_add(total_ms)
                    .ok_or_else(|| invalid("El tiempo de apagado queda fuera de rango."))?
            }
        };
        let text = initial_message(deadline_ms, now);
        manager.auto_shutdown_inflight.insert(id);
        (server, session, port, password, deadline_ms, text)
    };

    // Phase 2: verify RCON live by sending the mandatory initial announcement outside the
    // lock. Do NOT touch `auto_shutdowns` yet so a previously configured schedule survives failure.
    let announced = rcon::announce(port, &password, &text);

    // Phase 3: commit under lock. There is no `?` between this point and removing the guard.
    let commit = {
        let mut manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
        manager.auto_shutdown_inflight.remove(&id);
        let result: Result<Value> = (|| {
            if let Err(error) = announced {
                let replaced_note = if manager.auto_shutdowns.contains_key(&id) {
                    " El apagado automático que ya tenías programado sigue vigente sin cambios."
                } else {
                    " No se programó ningún apagado."
                };
                return Err(invalid(format!(
                    "No se pudo confirmar el envío del aviso inicial por RCON ({error}).{replaced_note} Usá «Comprobar RCON» o «Corregir RCON» en la tarjeta de apagado automático."
                )));
            }

            let same_session = manager
                .server(id)
                .ok()
                .and_then(|s| session_of(&manager, &s))
                == Some(session);
            if !same_session {
                return Err(invalid(
                    "El servidor se reinició mientras se programaba; no se activó el apagado automático. Revisá RCON y volvé a programarlo.",
                ));
            }

            let now = now_ms();
            let skip_reminder = deadline_ms - now <= REMINDER_LEAD_MS;
            let entry = Entry {
                spec,
                deadline_ms,
                session: Some(session),
                initial_sent: true,
                reminder_sent: skip_reminder,
                reminder_skipped: skip_reminder,
                note: skip_reminder.then(|| "El apagado es en 5 minutos o menos: el aviso inicial ya cubre este tiempo y no se envía un recordatorio aparte.".into()),
                next_retry_ms: 0,
            };

            let mut next_map = manager.auto_shutdowns.clone();
            next_map.insert(id, entry);
            let persist_result = persist_entries(&manager.home, &next_map);
            manager.auto_shutdowns = next_map;

            let target_hhmm = local_hhmm(deadline_ms);
            let reminder_note = if skip_reminder {
                " Como el apagado es en 5 minutos o menos, no se enviará un segundo recordatorio."
            } else {
                " Se enviará un recordatorio 5 minutos antes."
            };
            if let Err(error) = persist_result {
                return Ok(json!({
                    "warning": true,
                    "message": format!("Aviso enviado y apagado programado a las {target_hhmm} en memoria, pero no se pudo guardar en disco ({error}). Mantené abierto el gestor.{reminder_note}"),
                    "deadlineMs": deadline_ms,
                }));
            }
            Ok(json!({
                "warning": false,
                "message": format!("Aviso inicial enviado a los jugadores. Apagado con guardado programado para las {target_hhmm}.{reminder_note}"),
                "deadlineMs": deadline_ms,
            }))
        })();
        drop(manager);
        result
    };
    drop(server);
    commit
}

pub fn cancel(state: &Arc<Mutex<Manager>>, id: u64) -> Result<Value> {
    let (initial_sent, rcon_target, server_running) = {
        let mut manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
        manager.server(id)?;
        let Some(entry) = manager.auto_shutdowns.get(&id).cloned() else {
            return Err(invalid(
                "Esta instancia no tiene un apagado automático programado.",
            ));
        };
        let mut next = manager.auto_shutdowns.clone();
        next.remove(&id);
        // Persist first so a disk failure never leaves memory and file disagreeing.
        persist_entries(&manager.home, &next)?;
        manager.auto_shutdowns = next;

        let running = manager.pid(&manager.server(id)?).is_some();
        let target = if entry.initial_sent && running {
            rcon_settings(&manager.server(id)?).ok()
        } else {
            None
        };
        (entry.initial_sent, target, running)
    };

    let mut notice_failed = false;
    if initial_sent
        && let Some((port, password)) = rcon_target
        && rcon::announce_with_timeout(
            port,
            &password,
            cancel_message(),
            Duration::from_millis(1500),
        )
        .is_err()
    {
        notice_failed = true;
    }

    if notice_failed {
        Ok(json!({
            "warning": true,
            "message": "Apagado automático cancelado en el gestor. No se pudo enviar por RCON el aviso de cancelación a los jugadores."
        }))
    } else if server_running {
        Ok(
            json!({"warning": false, "message": "Apagado automático cancelado. El servidor sigue activo."}),
        )
    } else {
        Ok(json!({"warning": false, "message": "Apagado automático cancelado."}))
    }
}

/// (server id, whether the initial notice was sent, live RCON target if reachable)
type PendingCancel = (u64, bool, Option<(u16, String)>);

/// Cancels every pending schedule before intentional process exit (Tray -> Salir, confirmed).
pub fn cancel_all_for_exit(state: &Arc<Mutex<Manager>>) {
    let pending: Vec<PendingCancel> = {
        let Ok(mut manager) = state.lock() else {
            return;
        };
        let mut items = Vec::new();
        for (id, entry) in std::mem::take(&mut manager.auto_shutdowns) {
            let target = if entry.initial_sent {
                manager
                    .server(id)
                    .ok()
                    .filter(|server| manager.pid(server).is_some())
                    .and_then(|server| rcon_settings(&server).ok())
            } else {
                None
            };
            items.push((id, entry.initial_sent, target));
        }
        let _ = persist_entries(&manager.home, &manager.auto_shutdowns);
        items
    };
    for (_, initial_sent, target) in pending {
        if initial_sent && let Some((port, password)) = target {
            let _ = rcon::announce_with_timeout(
                port,
                &password,
                "[Gestor] El apagado automático fue cancelado porque se cerró el gestor. El servidor sigue activo.",
                Duration::from_millis(1200),
            );
        }
    }
}

// ---------- Controlled shutdown with save ----------

fn execute_controlled_shutdown(
    home: &Path,
    server: &crate::manager::Server,
    pid: u32,
    tunnels: &Arc<Mutex<TunnelRegistry>>,
) -> Result<(String, bool)> {
    let exe = server.executable();
    if !process::server_process(pid, &exe) {
        // Server already exited on its own right at the deadline.
        let _ = fs::remove_file(home.join(format!("{}.pid", server.id)));
        if let Ok(mut tunnels) = tunnels.lock() {
            let _ = tunnels.stop_server(server.id);
        }
        return Ok((
            "El servidor ya se había detenido; se confirmó el cierre de la instancia y su túnel."
                .into(),
            false,
        ));
    }

    // 1) Ask V Rising itself to shut down via RCON (`shutdown 0`), which saves the world on exit.
    let host = server.config(HOST).unwrap_or_default();
    let cfg = &host["Rcon"];
    let rcon_requested = cfg["Enabled"] == true
        && cfg["BindAddress"] == "127.0.0.1"
        && cfg["Port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .zip(cfg["Password"].as_str().filter(|pw| !pw.is_empty()))
            .is_some_and(|(port, password)| rcon::shutdown(port, password).is_ok());

    if rcon_requested {
        // Give the world save ample time before considering console fallback (poll every 250 ms).
        for _ in 0..120 {
            if !process::server_process(pid, &exe) {
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
    }

    // 2) Graceful console Ctrl+C fallback (V Rising also saves on exit). NEVER force-kill.
    if process::server_process(pid, &exe) {
        process::stop(pid, &exe)?;
    }
    if process::server_process(pid, &exe) {
        return Err(invalid(
            "El servidor no terminó de apagarse con el cierre controlado. Sigue activo y no se forzó su finalización para proteger la partida.",
        ));
    }

    let _ = fs::remove_file(home.join(format!("{}.pid", server.id)));
    let mut warnings: Vec<String> = Vec::new();
    if let Ok(mut tunnels) = tunnels.lock()
        && let Err(error) = tunnels.stop_server(server.id)
    {
        warnings.push(format!(
            "Servidor detenido, pero el cierre del túnel no se confirmó a tiempo: {error}"
        ));
    }
    let has_warning = !warnings.is_empty();
    let text = if has_warning {
        format!(
            "Servidor apagado automáticamente de forma controlada con guardado de la partida. {}",
            warnings.join(" ")
        )
    } else {
        "Servidor apagado automáticamente de forma controlada con guardado de la partida.".into()
    };
    Ok((text, has_warning))
}

// ---------- Background ticker ----------

enum DueWork {
    Initial {
        id: u64,
        port: u16,
        password: String,
        text: String,
        session: (u32, u64),
        planned_deadline_ms: i64,
    },
    Reminder {
        id: u64,
        port: u16,
        password: String,
        text: String,
        planned_deadline_ms: i64,
    },
    Shutdown {
        id: u64,
        server: crate::manager::Server,
        pid: u32,
        home: PathBuf,
        tunnels: Arc<Mutex<TunnelRegistry>>,
    },
}

impl DueWork {
    fn id(&self) -> u64 {
        match self {
            Self::Initial { id, .. } | Self::Reminder { id, .. } | Self::Shutdown { id, .. } => *id,
        }
    }

    fn is_shutdown(&self) -> bool {
        matches!(self, Self::Shutdown { .. })
    }
}

pub fn spawn_scheduler(state: Arc<Mutex<Manager>>) {
    let _ = thread::Builder::new()
        .name("auto-shutdown-scheduler".into())
        .spawn(move || {
            loop {
                thread::sleep(Duration::from_secs(1));
                // Never let a panic kill the background thread; tick handles lock poisoning internally.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tick(&state)));
            }
        });
}

pub fn tick(state: &Arc<Mutex<Manager>>) {
    let mut works: Vec<DueWork> = Vec::new();
    let probes: Vec<RconProbe>;
    {
        let Ok(mut manager) = state.lock() else {
            return; // Poisoned mutex: main calls handle it with "Reiniciá el panel."
        };
        let now = now_ms();
        probes = collect_rcon_probes(&mut manager, now);
        let ids: Vec<u64> = manager.auto_shutdowns.keys().copied().collect();
        for id in ids {
            if manager.auto_shutdown_inflight.contains(&id) || manager.jobs.contains_key(&id) {
                continue;
            }
            let Some(entry) = manager.auto_shutdowns.get(&id).cloned() else {
                continue;
            };
            let Ok(server) = manager.server(id) else {
                manager.auto_shutdowns.remove(&id);
                let _ = manager.persist_auto_shutdowns();
                continue;
            };
            let current_session = session_of(&manager, &server);

            match plan_tick(&entry, now, current_session) {
                Plan::None => {}
                Plan::Cancel { reason, kind } => {
                    manager.auto_shutdowns.remove(&id);
                    let _ = manager.persist_auto_shutdowns();
                    manager.set_message(id, reason, kind);
                }
                Plan::AdvanceDaily { note } => {
                    let mut next = entry.next_daily_after(now);
                    next.note = Some(note);
                    manager.auto_shutdowns.insert(id, next);
                    let _ = manager.persist_auto_shutdowns();
                }
                Plan::SendInitial { session, text } => {
                    let Ok((port, password)) = rcon_settings(&server) else {
                        if let Some(e) = manager.auto_shutdowns.get_mut(&id) {
                            e.next_retry_ms = now + INITIAL_RETRY_MS;
                        }
                        continue;
                    };
                    manager.auto_shutdown_inflight.insert(id);
                    works.push(DueWork::Initial {
                        id,
                        port,
                        password,
                        text,
                        session,
                        planned_deadline_ms: entry.deadline_ms,
                    });
                }
                Plan::SendReminder { session: _, text } => {
                    let Ok((port, password)) = rcon_settings(&server) else {
                        if let Some(e) = manager.auto_shutdowns.get_mut(&id) {
                            e.next_retry_ms = now + REMINDER_RETRY_MS;
                        }
                        continue;
                    };
                    manager.auto_shutdown_inflight.insert(id);
                    works.push(DueWork::Reminder {
                        id,
                        port,
                        password,
                        text,
                        planned_deadline_ms: entry.deadline_ms,
                    });
                }
                Plan::Shutdown {
                    session,
                    next_daily,
                } => {
                    if manager.idle(&server).is_err() || current_session != Some(session) {
                        continue;
                    }
                    manager.auto_shutdowns.remove(&id);
                    if let Some(next) = next_daily {
                        manager.auto_shutdowns.insert(id, *next);
                    }
                    let _ = manager.persist_auto_shutdowns();
                    manager.jobs.insert(
                        id,
                        ActiveJob {
                            label: "Apagado automático: guardando y cerrando".into(),
                            steamcmd: false,
                            move_job: false,
                        },
                    );
                    works.push(DueWork::Shutdown {
                        id,
                        server,
                        pid: session.0,
                        home: manager.home.clone(),
                        tunnels: manager.tunnels.clone(),
                    });
                }
            }
        }
    }

    spawn_rcon_probes(state, probes);

    for work in works {
        let shared = Arc::clone(state);
        let work_id = work.id();
        let is_shutdown = work.is_shutdown();
        let spawned = thread::Builder::new().spawn(move || match work {
            DueWork::Initial {
                id,
                port,
                password,
                text,
                session,
                planned_deadline_ms,
            } => {
                let sent = rcon::announce(port, &password, &text);
                if let Ok(mut manager) = shared.lock() {
                    manager.auto_shutdown_inflight.remove(&id);
                    let now = now_ms();
                    if let Some(entry) = manager.auto_shutdowns.get_mut(&id)
                        && entry.deadline_ms == planned_deadline_ms
                        && (entry.session != Some(session) || !entry.initial_sent)
                    {
                        if sent.is_ok() {
                            entry.session = Some(session);
                            entry.initial_sent = true;
                            entry.note = None;
                            let skip = entry.deadline_ms - now <= REMINDER_LEAD_MS;
                            entry.reminder_skipped = skip;
                            entry.reminder_sent = skip;
                        } else {
                            entry.next_retry_ms = now + INITIAL_RETRY_MS;
                            entry.note = Some(
                                "Todavía no se pudo enviar el aviso inicial por RCON; se reintentará automáticamente mientras el servidor siga activo."
                                    .into(),
                            );
                        }
                        let _ = manager.persist_auto_shutdowns();
                    }
                }
            }
            DueWork::Reminder {
                id,
                port,
                password,
                text,
                planned_deadline_ms,
            } => {
                let sent = rcon::announce(port, &password, &text);
                if let Ok(mut manager) = shared.lock() {
                    manager.auto_shutdown_inflight.remove(&id);
                    let now = now_ms();
                    if let Some(entry) = manager.auto_shutdowns.get_mut(&id)
                        && entry.deadline_ms == planned_deadline_ms
                        && now < entry.deadline_ms
                    {
                        if sent.is_ok() {
                            entry.reminder_sent = true;
                            entry.note = None;
                        } else {
                            entry.next_retry_ms = now + REMINDER_RETRY_MS;
                            entry.note = Some(
                                "No se pudo confirmar el envío del recordatorio por RCON; se reintentará automáticamente mientras quede tiempo."
                                    .into(),
                            );
                        }
                        let _ = manager.persist_auto_shutdowns();
                    }
                }
            }
            DueWork::Shutdown {
                id,
                server,
                pid,
                home,
                tunnels,
            } => {
                let result = execute_controlled_shutdown(&home, &server, pid, &tunnels);
                if let Ok(mut manager) = shared.lock() {
                    manager.finish_job(id, result);
                }
            }
        });
        if spawned.is_err() {
            // Thread spawn failed: release inflight guards so a transient resource shortage
            // never wedges auto-shutdown permanently.
            if let Ok(mut manager) = state.lock() {
                manager.auto_shutdown_inflight.remove(&work_id);
                if is_shutdown {
                    manager.finish_job(
                        work_id,
                        Err(invalid(
                            "No se pudo iniciar el proceso de apagado en segundo plano. El servidor sigue activo.",
                        )),
                    );
                }
            }
        }
    }
}

// ---------- Pure scheduling decision engine ----------

pub(crate) fn plan_tick(entry: &Entry, now_ms: i64, current_session: Option<(u32, u64)>) -> Plan {
    if !entry.spec.is_daily() {
        let Some(session) = entry.session else {
            return Plan::Cancel {
                reason: "El apagado automático se canceló porque la instancia cambió de proceso."
                    .into(),
                kind: "info",
            };
        };
        if current_session != Some(session) {
            return Plan::Cancel {
                reason:
                    "El apagado automático se canceló porque el servidor se detuvo o reinició manualmente."
                        .into(),
                kind: "info",
            };
        }
        if now_ms >= entry.deadline_ms {
            if now_ms - entry.deadline_ms > OVERDUE_GRACE_MS {
                return Plan::Cancel {
                    reason: "El horario de apagado automático venció mientras el gestor estuvo cerrado o suspendido y no se ejecutó para evitar un cierre sorpresa. El servidor sigue en su estado actual.".into(),
                    kind: "warning",
                };
            }
            return Plan::Shutdown {
                session,
                next_daily: None,
            };
        }
        if !entry.reminder_sent
            && !entry.reminder_skipped
            && now_ms >= entry.deadline_ms - REMINDER_LEAD_MS
            && now_ms < entry.deadline_ms - REMINDER_MIN_GAP_MS
            && now_ms >= entry.next_retry_ms
        {
            return Plan::SendReminder {
                session,
                text: reminder_message(entry.deadline_ms, now_ms),
            };
        }
        return Plan::None;
    }

    // Daily repeat mode: standing rule across process restarts and stopped days.
    if now_ms >= entry.deadline_ms {
        if now_ms - entry.deadline_ms > OVERDUE_GRACE_MS {
            return Plan::AdvanceDaily {
                note: "Se omitió una hora de apagado que venció mientras el gestor estuvo cerrado o suspendido; queda programada la próxima.".into(),
            };
        }
        if let Some(session) = current_session {
            let mut next = entry.next_daily_after(now_ms);
            next.note = None;
            return Plan::Shutdown {
                session,
                next_daily: Some(Box::new(next)),
            };
        }
        return Plan::AdvanceDaily {
            note: "El servidor estaba detenido a la hora prevista; el apagado de hoy se omitió y queda programado para el próximo día.".into(),
        };
    }

    if let Some(cur) = current_session {
        if entry.session != Some(cur) || !entry.initial_sent {
            if now_ms >= entry.next_retry_ms {
                return Plan::SendInitial {
                    session: cur,
                    text: initial_message(entry.deadline_ms, now_ms),
                };
            }
            return Plan::None;
        }
        if !entry.reminder_sent
            && !entry.reminder_skipped
            && now_ms >= entry.deadline_ms - REMINDER_LEAD_MS
            && now_ms < entry.deadline_ms - REMINDER_MIN_GAP_MS
            && now_ms >= entry.next_retry_ms
        {
            return Plan::SendReminder {
                session: cur,
                text: reminder_message(entry.deadline_ms, now_ms),
            };
        }
    }
    Plan::None
}
