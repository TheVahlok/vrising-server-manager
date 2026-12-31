use crate::{
    manager::{ActiveJob, HOST, Job, Manager, Result},
    process, rcon,
    tunnel::TunnelRegistry,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::Time::{
        FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
        TzSpecificLocalTimeToSystemTime,
    },
};

pub const REMINDER_LEAD_MS: i64 = 5 * 60 * 1000;
/// Clock-time targets closer than 30 seconds (or already past) roll over to tomorrow
/// so selecting the current minute never triggers an unexpected immediate shutdown.
const CLOCK_MIN_LEAD_MS: i64 = 30 * 1000;
/// Beyond this lateness after downtime / sleep, a pending shutdown is not fired by surprise.
const OVERDUE_GRACE_MS: i64 = 5 * 60 * 1000;
/// Don't emit a "5 minutes left" reminder when shutdown is imminent anyway.
const REMINDER_MIN_GAP_MS: i64 = 10 * 1000;
const REMINDER_RETRY_MS: i64 = 15 * 1000;
const INITIAL_RETRY_MS: i64 = 20 * 1000;
const RCON_OK_RECHECK_MS: i64 = 10_000;
const RCON_RETRY_RECHECK_MS: i64 = 4_000;
const MAX_DURATION_HOURS: u64 = 24 * 30; // 30 days max
const UNIX_EPOCH_FILETIME_100NS: i128 = 116_444_736_000_000_000;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Clock,
    Countdown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleSpec {
    pub mode: Mode,
    #[serde(default)]
    pub hour: u32,
    #[serde(default)]
    pub minute: u32,
    #[serde(default)]
    pub repeat_daily: bool,
    #[serde(default)]
    pub hours: u32,
    #[serde(default)]
    pub minutes: u32,
}

impl ScheduleSpec {
    pub fn from_input(input: &Value) -> Result<Self> {
        let mode = match input["mode"].as_str() {
            Some("clock") => Mode::Clock,
            Some("countdown") => Mode::Countdown,
            _ => return Err(invalid("Elegí una modalidad de apagado válida.")),
        };
        // Only fields belonging to the selected mode are read; the other mode is ignored
        // completely and normalized to zero so it can never have an effect.
        match mode {
            Mode::Clock => {
                let hour = int_field(input, "hour")?;
                let minute = int_field(input, "minute")?;
                if hour > 23 || minute > 59 {
                    return Err(invalid(
                        "La hora debe estar entre 00 y 23 y los minutos entre 00 y 59.",
                    ));
                }
                Ok(Self {
                    mode,
                    hour: hour as u32,
                    minute: minute as u32,
                    repeat_daily: input["repeatDaily"].as_bool().unwrap_or(false),
                    hours: 0,
                    minutes: 0,
                })
            }
            Mode::Countdown => {
                let hours = int_field(input, "hours")?;
                let minutes = int_field(input, "minutes")?;
                if minutes > 59 {
                    return Err(invalid(
                        "Los minutos del contador deben estar entre 0 y 59.",
                    ));
                }
                if hours > MAX_DURATION_HOURS {
                    return Err(invalid(
                        "El apagado automático admite como máximo 30 días de anticipación.",
                    ));
                }
                let total_minutes = hours * 60 + minutes;
                if total_minutes == 0 {
                    return Err(invalid(
                        "Ingresá al menos 1 minuto para el apagado automático.",
                    ));
                }
                if total_minutes > MAX_DURATION_HOURS * 60 {
                    return Err(invalid(
                        "El apagado automático admite como máximo 30 días de anticipación.",
                    ));
                }
                Ok(Self {
                    mode,
                    hour: 0,
                    minute: 0,
                    repeat_daily: false,
                    hours: hours as u32,
                    minutes: minutes as u32,
                })
            }
        }
    }

    pub fn is_daily(&self) -> bool {
        self.mode == Mode::Clock && self.repeat_daily
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub spec: ScheduleSpec,
    pub deadline_ms: i64,
    /// Process session (pid, creation FILETIME) that `initial_sent` refers to.
    #[serde(default)]
    pub session: Option<(u32, u64)>,
    pub initial_sent: bool,
    pub reminder_sent: bool,
    #[serde(default)]
    pub reminder_skipped: bool,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(skip)]
    pub next_retry_ms: i64,
}

impl Entry {
    fn next_daily_after(&self, after_ms: i64) -> Self {
        let reference = after_ms.max(self.deadline_ms);
        let deadline_ms = next_clock_deadline(self.spec.hour, self.spec.minute, reference, 1000)
            .unwrap_or_else(|_| reference + 86_400_000);
        Self {
            spec: self.spec.clone(),
            deadline_ms,
            session: None,
            initial_sent: false,
            reminder_sent: false,
            reminder_skipped: false,
            note: None,
            next_retry_ms: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RconHealth {
    pub checked_at_ms: i64,
    pub session: Option<(u32, u64)>,
    pub state: &'static str,
    pub detail: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Plan {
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

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

fn invalid(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::other(message.into()).into()
}

fn int_field(input: &Value, key: &str) -> Result<u64> {
    input[key]
        .as_u64()
        .or_else(|| {
            input[key]
                .as_str()
                .and_then(|s| s.trim().parse::<u64>().ok())
        })
        .ok_or_else(|| {
            invalid(format!(
                "El campo {key} debe ser un número entero no negativo."
            ))
        })
}

fn entries_path(home: &Path) -> PathBuf {
    home.join("auto-shutdown.json")
}

pub fn load_entries(home: &Path) -> BTreeMap<u64, Entry> {
    fs::read_to_string(entries_path(home))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn persist_entries(home: &Path, entries: &BTreeMap<u64, Entry>) -> Result<()> {
    crate::manager::write_atomic(&entries_path(home), &serde_json::to_vec_pretty(entries)?)
}

impl Manager {
    pub(crate) fn persist_auto_shutdowns(&self) -> Result<()> {
        persist_entries(&self.home, &self.auto_shutdowns)
    }

    pub fn has_pending_auto_shutdowns(&self) -> bool {
        !self.auto_shutdowns.is_empty()
    }
}

pub fn entry_info(entry: &Option<&Entry>, busy: bool) -> Value {
    let Some(entry) = entry else {
        return Value::Null;
    };
    json!({
        "mode": match entry.spec.mode { Mode::Clock => "clock", Mode::Countdown => "countdown" },
        "hour": entry.spec.hour,
        "minute": entry.spec.minute,
        "repeatDaily": entry.spec.repeat_daily,
        "hours": entry.spec.hours,
        "minutes": entry.spec.minutes,
        "deadlineMs": entry.deadline_ms,
        "initialSent": entry.initial_sent,
        "reminderSent": entry.reminder_sent,
        "reminderSkipped": entry.reminder_skipped,
        "note": entry.note,
        "busy": busy,
    })
}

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

// ---------- Local time helpers (Windows timezone + DST aware) ----------

fn ms_to_filetime(ms: i64) -> FILETIME {
    let ticks = (ms as i128 * 10_000 + UNIX_EPOCH_FILETIME_100NS).max(0) as u64;
    FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    }
}

fn utc_systemtime_to_ms(st: &SYSTEMTIME) -> Option<i64> {
    let mut ft = FILETIME::default();
    if unsafe { SystemTimeToFileTime(st, &mut ft) } == 0 {
        return None;
    }
    let ticks = ((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)) as i128;
    i64::try_from((ticks - UNIX_EPOCH_FILETIME_100NS) / 10_000).ok()
}

fn local_systemtime(ms: i64) -> Option<SYSTEMTIME> {
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        if FileTimeToSystemTime(&ms_to_filetime(ms), &mut utc) == 0 {
            return None;
        }
        if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0 {
            return None;
        }
    }
    Some(local)
}

fn local_fields_to_ms(year: u32, month: u32, day: u32, hour: u32, minute: u32) -> Option<i64> {
    let local = SYSTEMTIME {
        wYear: year as u16,
        wMonth: month as u16,
        wDay: day as u16,
        wHour: hour as u16,
        wMinute: minute as u16,
        wSecond: 0,
        wMilliseconds: 0,
        ..Default::default()
    };
    let mut utc = SYSTEMTIME::default();
    if unsafe { TzSpecificLocalTimeToSystemTime(std::ptr::null(), &local, &mut utc) } == 0 {
        return None;
    }
    utc_systemtime_to_ms(&utc)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        _ => 28,
    }
}

fn next_calendar_date(year: u32, month: u32, day: u32) -> (u32, u32, u32) {
    if day < days_in_month(year, month) {
        (year, month, day + 1)
    } else if month < 12 {
        (year, month + 1, 1)
    } else {
        (year + 1, 1, 1)
    }
}

/// Next local `hour:minute` whose UTC timestamp minus `after_ms` is >= `min_lead_ms`.
pub fn next_clock_deadline(hour: u32, minute: u32, after_ms: i64, min_lead_ms: i64) -> Result<i64> {
    let local = local_systemtime(after_ms)
        .ok_or_else(|| invalid("No se pudo convertir la hora local de Windows."))?;
    let (mut year, mut month, mut day) =
        (local.wYear as u32, local.wMonth as u32, local.wDay as u32);
    for _ in 0..4 {
        let candidate = local_fields_to_ms(year, month, day, hour, minute)
            .ok_or_else(|| invalid("No se pudo calcular la fecha de apagado."))?;
        if candidate - after_ms >= min_lead_ms {
            return Ok(candidate);
        }
        (year, month, day) = next_calendar_date(year, month, day);
    }
    Err(invalid(
        "No se pudo calcular la próxima ocurrencia del horario.",
    ))
}

pub fn local_hhmm(ms: i64) -> String {
    match local_systemtime(ms) {
        Some(st) => format!("{:02}:{:02}", st.wHour, st.wMinute),
        None => "--:--".into(),
    }
}

pub fn format_duration_es(ms: i64) -> String {
    let total_secs = ((ms.max(0) + 999) / 1000) as u64;
    if total_secs < 60 {
        return if total_secs <= 1 {
            "1 segundo".into()
        } else {
            format!("{total_secs} segundos")
        };
    }
    let total_min = total_secs / 60;
    if total_min < 60 {
        return plural_min(total_min);
    }
    let total_h = total_min / 60;
    if total_h < 24 {
        let rem_min = total_min % 60;
        return if rem_min == 0 {
            plural_hour(total_h)
        } else {
            format!("{} y {}", plural_hour(total_h), plural_min(rem_min))
        };
    }
    let days = total_h / 24;
    let rem_h = total_h % 24;
    let day_word = if days == 1 {
        "1 día".to_string()
    } else {
        format!("{days} días")
    };
    if rem_h == 0 {
        day_word
    } else {
        format!("{day_word} y {}", plural_hour(rem_h))
    }
}

fn plural_min(n: u64) -> String {
    if n <= 1 {
        "1 minuto".into()
    } else {
        format!("{n} minutos")
    }
}

fn plural_hour(n: u64) -> String {
    if n <= 1 {
        "1 hora".into()
    } else {
        format!("{n} horas")
    }
}

pub fn initial_message(deadline_ms: i64, now_ms: i64) -> String {
    format!(
        "[Gestor] Apagado automático en {} (a las {}). El cierre guarda la partida; ponete a salvo.",
        format_duration_es(deadline_ms - now_ms),
        local_hhmm(deadline_ms)
    )
}

fn reminder_message(deadline_ms: i64, now_ms: i64) -> String {
    format!(
        "[Gestor] Recordatorio: el servidor se apaga en {} (a las {}). El cierre guarda la partida automáticamente.",
        format_duration_es(deadline_ms - now_ms),
        local_hhmm(deadline_ms)
    )
}

fn cancel_message() -> &'static str {
    "[Gestor] El apagado automático fue cancelado. El servidor sigue activo."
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

fn rcon_settings(server: &crate::manager::Server) -> Result<(u16, String)> {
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

fn session_of(manager: &Manager, server: &crate::manager::Server) -> Option<(u32, u64)> {
    manager
        .pid(server)
        .and_then(|pid| process::server_started_at(pid, &server.executable()).map(|st| (pid, st)))
}

struct RconProbe {
    id: u64,
    port: u16,
    password: String,
    config_enabled: bool,
    session: (u32, u64),
}

fn collect_rcon_probes(manager: &mut Manager, now: i64) -> Vec<RconProbe> {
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

fn spawn_rcon_probes(state: &Arc<Mutex<Manager>>, probes: Vec<RconProbe>) {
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
    if initial_sent && let Some((port, password)) = rcon_target {
        if rcon::announce_with_timeout(
            port,
            &password,
            cancel_message(),
            Duration::from_millis(1500),
        )
        .is_err()
        {
            notice_failed = true;
        }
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

/// Cancels every pending schedule before intentional process exit (Tray -> Salir, confirmed).
pub fn cancel_all_for_exit(state: &Arc<Mutex<Manager>>) {
    let pending: Vec<(u64, bool, Option<(u16, String)>)> = {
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
    if let Ok(mut tunnels) = tunnels.lock() {
        if let Err(error) = tunnels.stop_server(server.id) {
            warnings.push(format!(
                "Servidor detenido, pero el cierre del túnel no se confirmó a tiempo: {error}"
            ));
        }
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

fn plan_tick(entry: &Entry, now_ms: i64, current_session: Option<(u32, u64)>) -> Plan {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_validation_ignores_inactive_mode_fields() {
        let clock = ScheduleSpec::from_input(&json!({
            "mode": "clock", "hour": 23, "minute": 30, "repeatDaily": true,
            "hours": 99, "minutes": 59
        }))
        .unwrap();
        assert_eq!(clock.mode, Mode::Clock);
        assert!(clock.repeat_daily && clock.is_daily());
        assert_eq!((clock.hours, clock.minutes), (0, 0));

        let countdown = ScheduleSpec::from_input(&json!({
            "mode": "countdown", "hours": 2, "minutes": 30,
            "repeatDaily": true, "hour": 5, "minute": 10
        }))
        .unwrap();
        assert_eq!(countdown.mode, Mode::Countdown);
        assert!(!countdown.repeat_daily && !countdown.is_daily());
        assert_eq!((countdown.hours, countdown.minutes), (2, 30));
        assert_eq!((countdown.hour, countdown.minute), (0, 0));
    }

    #[test]
    fn spec_validation_rejects_bad_ranges_and_zero_duration() {
        assert!(
            ScheduleSpec::from_input(&json!({"mode":"countdown","hours":0,"minutes":0})).is_err()
        );
        assert!(
            ScheduleSpec::from_input(&json!({"mode":"countdown","hours":0,"minutes":60})).is_err()
        );
        assert!(
            ScheduleSpec::from_input(&json!({"mode":"countdown","hours":721,"minutes":0})).is_err()
        );
        assert!(
            ScheduleSpec::from_input(&json!({"mode":"countdown","hours":720,"minutes":1})).is_err()
        );
        assert!(
            ScheduleSpec::from_input(&json!({"mode":"countdown","hours":-1,"minutes":5})).is_err()
        );
        assert!(ScheduleSpec::from_input(&json!({"mode":"clock","hour":24,"minute":0})).is_err());
        assert!(ScheduleSpec::from_input(&json!({"mode":"clock","hour":23,"minute":60})).is_err());
        assert!(ScheduleSpec::from_input(&json!({"mode":"weird"})).is_err());
    }

    #[test]
    fn clock_deadline_picks_today_or_tomorrow_with_minimum_lead() {
        let now = now_ms();
        let local = local_systemtime(now).unwrap();
        let target_h = ((local.wHour as u32) + 12) % 24;
        let target_m = (local.wMinute as u32 + 5) % 60;
        let deadline = next_clock_deadline(target_h, target_m, now, CLOCK_MIN_LEAD_MS).unwrap();
        assert!(deadline - now >= CLOCK_MIN_LEAD_MS);
        assert_eq!(local_hhmm(deadline), format!("{target_h:02}:{target_m:02}"));

        let same_time = next_clock_deadline(
            local.wHour as u32,
            local.wMinute as u32,
            now,
            CLOCK_MIN_LEAD_MS,
        )
        .unwrap();
        assert!(same_time - now >= 23 * 3_600_000);
    }

    #[test]
    fn duration_formatting_is_natural_spanish() {
        assert_eq!(format_duration_es(0), "1 segundo");
        assert_eq!(format_duration_es(45_000), "45 segundos");
        assert_eq!(format_duration_es(60_000), "1 minuto");
        assert_eq!(format_duration_es(300_000), "5 minutos");
        assert_eq!(format_duration_es(3_600_000), "1 hora");
        assert_eq!(format_duration_es(3_660_000), "1 hora y 1 minuto");
        assert_eq!(format_duration_es(7_200_000), "2 horas");
        assert_eq!(format_duration_es(86_400_000 + 3_600_000), "1 día y 1 hora");
    }

    fn one_shot_entry(deadline_ms: i64, session: Option<(u32, u64)>) -> Entry {
        Entry {
            spec: ScheduleSpec {
                mode: Mode::Countdown,
                hour: 0,
                minute: 0,
                repeat_daily: false,
                hours: 1,
                minutes: 0,
            },
            deadline_ms,
            session,
            initial_sent: true,
            reminder_sent: false,
            reminder_skipped: false,
            note: None,
            next_retry_ms: 0,
        }
    }

    #[test]
    fn one_shot_reminder_and_shutdown_windows_handle_edge_times() {
        let now = 1_000_000_000i64;
        let session = Some((1234, 5678));

        assert_eq!(
            plan_tick(&one_shot_entry(now + 600_000, session), now, session),
            Plan::None
        );

        match plan_tick(
            &one_shot_entry(now + REMINDER_LEAD_MS, session),
            now,
            session,
        ) {
            Plan::SendReminder { text, .. } => {
                assert!(text.contains("Recordatorio"), "{text}");
                assert!(text.contains("5 minutos"), "{text}");
            }
            other => panic!("expected reminder, got {other:?}"),
        }

        let mut skipped = one_shot_entry(now + 120_000, session);
        skipped.reminder_sent = true;
        skipped.reminder_skipped = true;
        assert_eq!(plan_tick(&skipped, now, session), Plan::None);

        assert_eq!(
            plan_tick(&one_shot_entry(now + 5_000, session), now, session),
            Plan::None
        );

        match plan_tick(&one_shot_entry(now + 120_000, session), now, session) {
            Plan::SendReminder { text, .. } => assert!(text.contains("2 minutos"), "{text}"),
            other => panic!("expected late reminder, got {other:?}"),
        }

        assert!(matches!(
            plan_tick(&one_shot_entry(now - 1_000, session), now, session),
            Plan::Shutdown {
                next_daily: None,
                ..
            }
        ));

        assert!(matches!(
            plan_tick(
                &one_shot_entry(now - OVERDUE_GRACE_MS - 1_000, session),
                now,
                session
            ),
            Plan::Cancel {
                kind: "warning",
                ..
            }
        ));
    }

    #[test]
    fn one_shot_never_shuts_down_a_stopped_or_restarted_process() {
        let now = 1_000_000_000i64;
        let entry = one_shot_entry(now, Some((1234, 5678)));
        assert!(matches!(plan_tick(&entry, now, None), Plan::Cancel { .. }));
        assert!(matches!(
            plan_tick(&entry, now, Some((9999, 5678))),
            Plan::Cancel { .. }
        ));
        assert!(matches!(
            plan_tick(&entry, now, Some((1234, 999999))),
            Plan::Cancel { .. }
        ));
    }

    #[test]
    fn daily_mode_arms_next_day_and_handles_stopped_server() {
        let now = now_ms();
        let tomorrow_h = local_systemtime(now).unwrap().wHour as u32;
        let target_h = (tomorrow_h + 2) % 24;
        let spec = ScheduleSpec {
            mode: Mode::Clock,
            hour: target_h,
            minute: 0,
            repeat_daily: true,
            hours: 0,
            minutes: 0,
        };
        let deadline = next_clock_deadline(target_h, 0, now, CLOCK_MIN_LEAD_MS).unwrap();
        let mut entry = Entry {
            spec,
            deadline_ms: deadline,
            session: Some((111, 222)),
            initial_sent: true,
            reminder_sent: false,
            reminder_skipped: false,
            note: None,
            next_retry_ms: 0,
        };

        assert_eq!(plan_tick(&entry, now, None), Plan::None);

        assert!(matches!(
            plan_tick(&entry, now, Some((333, 444))),
            Plan::SendInitial {
                session: (333, 444),
                ..
            }
        ));

        match plan_tick(&entry, deadline + 1_000, None) {
            Plan::AdvanceDaily { .. } => {}
            other => panic!("expected AdvanceDaily, got {other:?}"),
        }

        entry.session = Some((333, 444));
        match plan_tick(&entry, deadline + 500, Some((333, 444))) {
            Plan::Shutdown {
                session,
                next_daily,
            } => {
                assert_eq!(session, (333, 444));
                let next = next_daily.unwrap();
                assert!(next.deadline_ms > deadline + 500);
                assert!(next.deadline_ms - deadline >= 23 * 3_600_000);
                assert_eq!(local_hhmm(next.deadline_ms), format!("{target_h:02}:00"));
                assert!(!next.initial_sent && !next.reminder_sent && next.session.is_none());
            }
            other => panic!("expected daily Shutdown, got {other:?}"),
        }

        assert!(matches!(
            plan_tick(
                &entry,
                deadline + OVERDUE_GRACE_MS + 5_000,
                Some((333, 444))
            ),
            Plan::AdvanceDaily { .. }
        ));
    }

    #[test]
    fn rcon_health_info_never_shows_ok_for_stale_or_stopped_session() {
        let health = RconHealth {
            checked_at_ms: now_ms(),
            session: Some((10, 20)),
            state: "ok",
            detail: "ok".into(),
        };
        assert_eq!(
            rcon_health_info(Some(&health), Some((10, 20)), false)["state"],
            "ok"
        );
        assert_eq!(
            rcon_health_info(Some(&health), Some((11, 21)), false)["state"],
            "checking"
        );
        assert_eq!(
            rcon_health_info(Some(&health), None, false)["state"],
            "not_running"
        );
        // Background re-probe in flight on same session keeps last known result (no flicker).
        assert_eq!(
            rcon_health_info(Some(&health), Some((10, 20)), true)["state"],
            "ok"
        );
    }

    mod integration {
        use super::*;
        use crate::rcon::test_support::{MockOpts, spawn_mock};
        use std::os::windows::process::CommandExt;
        use std::process::{Child, Command};

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        struct ChildGuard(Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        fn new_home(tag: &str) -> (PathBuf, TempDirGuard) {
            let path = std::env::temp_dir()
                .join(format!("vrmanager-as-{tag}-{}", rcon::password().unwrap()));
            fs::create_dir_all(&path).unwrap();
            (path.clone(), TempDirGuard(path))
        }

        fn write_rcon_json(
            server: &crate::manager::Server,
            enabled: bool,
            port: u16,
            password: &str,
        ) {
            let path = server.data.join("Settings").join(HOST);
            let mut current: Value = fs::read_to_string(&path)
                .ok()
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_else(|| json!({}));
            current["Rcon"] = json!({
                "Enabled": enabled,
                "BindAddress": "127.0.0.1",
                "Port": port,
                "Password": password,
            });
            crate::manager::write_atomic(&path, &serde_json::to_vec_pretty(&current).unwrap())
                .unwrap();
        }

        fn spawn_dummy_process(server: &crate::manager::Server, home: &Path) -> ChildGuard {
            fs::create_dir_all(&server.root).unwrap();
            let system_root = std::env::var_os("SystemRoot").unwrap();
            let cmd = PathBuf::from(system_root).join("System32/cmd.exe");
            fs::copy(&cmd, server.executable()).unwrap();
            let child = Command::new(server.executable())
                .args(["/c", "ping", "-n", "45", "127.0.0.1"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .unwrap();
            crate::manager::write_atomic(
                &home.join(format!("{}.pid", server.id)),
                child.id().to_string().as_bytes(),
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(80));
            ChildGuard(child)
        }

        #[test]
        fn schedule_rejects_when_stopped_and_when_rcon_unreachable() {
            let mock = spawn_mock(MockOpts {
                password: "pw".into(),
                ..Default::default()
            });
            let (home, _temp) = new_home("stopped");
            let mut manager = Manager::open(home.clone()).unwrap();
            let id = manager.create(&json!({"name":"Uno"})).unwrap()["id"]
                .as_u64()
                .unwrap();
            manager.mark_prepared(id).unwrap();
            let server = manager.server(id).unwrap();
            write_rcon_json(&server, true, mock.port, "pw");
            let state = Arc::new(Mutex::new(manager));

            // Stopped server: rejected before any network traffic.
            let err = schedule(
                &state,
                id,
                &json!({"mode":"countdown","hours":0,"minutes":10}),
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("Iniciá el servidor"), "{err}");

            // Dummy process running, but RCON port closed: initial announce fails cleanly.
            let closed_port = {
                let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                l.local_addr().unwrap().port()
            };
            let server = state.lock().unwrap().server(id).unwrap();
            write_rcon_json(&server, true, closed_port, "pw");
            let _child = spawn_dummy_process(&server, &home);
            let err = schedule(
                &state,
                id,
                &json!({"mode":"countdown","hours":0,"minutes":10}),
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("aviso inicial"), "{err}");
            {
                let m = state.lock().unwrap();
                assert!(m.auto_shutdowns.is_empty());
                assert!(m.auto_shutdown_inflight.is_empty());
                assert!(!m.has_pending_auto_shutdowns());
            }
            assert!(!entries_path(&home).exists());
        }

        #[test]
        fn schedule_announces_persists_cancels_and_preserves_old_on_failure() {
            let mock = spawn_mock(MockOpts {
                password: "pw-secret".into(),
                reply_to_command: false, // exercise version barrier in full flow
                extra_auth_empty: true,
                ..Default::default()
            });
            let (home, _temp) = new_home("ok");
            let mut manager = Manager::open(home.clone()).unwrap();
            let id = manager.create(&json!({"name":"OkTest"})).unwrap()["id"]
                .as_u64()
                .unwrap();
            manager.mark_prepared(id).unwrap();
            let server = manager.server(id).unwrap();
            write_rcon_json(&server, true, mock.port, "pw-secret");
            let _child = spawn_dummy_process(&server, &home);
            let state = Arc::new(Mutex::new(manager));

            let health = check_rcon_now(&state, id).unwrap();
            assert_eq!(health["state"], "ok", "{health}");

            let res = schedule(
                &state,
                id,
                &json!({"mode":"countdown","hours":0,"minutes":30,"repeatDaily":true}),
            )
            .unwrap();
            assert_eq!(res["warning"], false, "{res}");
            let listed = state.lock().unwrap().list();
            let entry = &listed[0]["autoShutdown"];
            assert_eq!(entry["mode"], "countdown");
            assert_eq!(entry["repeatDaily"], false);
            assert_eq!(entry["initialSent"], true);
            assert_eq!(entry["reminderSent"], false);

            let cmds = mock.commands.lock().unwrap().clone();
            assert!(
                cmds.iter()
                    .any(|c| c.starts_with("announce ") && c.contains("30 minutos")),
                "commands: {cmds:?}"
            );
            assert!(entries_path(&home).is_file());
            let reopened = Manager::open(home.clone()).unwrap();
            assert_eq!(reopened.auto_shutdowns.len(), 1);
            assert!(reopened.has_pending_auto_shutdowns());

            tick(&state);
            std::thread::sleep(Duration::from_millis(200));
            let announce_count = mock
                .commands
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.starts_with("announce "))
                .count();
            assert_eq!(announce_count, 1);

            // Reconfigure while RCON rejects password: previous schedule must survive.
            let saved_deadline = state.lock().unwrap().auto_shutdowns[&id].deadline_ms;
            let server = state.lock().unwrap().server(id).unwrap();
            write_rcon_json(&server, true, mock.port, "wrong-password");
            let err = schedule(
                &state,
                id,
                &json!({"mode":"countdown","hours":2,"minutes":0}),
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("sigue vigente"), "{err}");
            {
                let m = state.lock().unwrap();
                assert_eq!(m.auto_shutdowns[&id].deadline_ms, saved_deadline);
                assert!(m.auto_shutdown_inflight.is_empty());
            }

            // Cancel with broken RCON still removes the schedule locally, flagging warning.
            let cancel_warn = cancel(&state, id).unwrap();
            assert_eq!(cancel_warn["warning"], true);
            assert!(state.lock().unwrap().auto_shutdowns.is_empty());
            assert!(load_entries(&home).is_empty());

            // Restore RCON credentials, schedule again and cancel -> player cancellation notice sent.
            write_rcon_json(&server, true, mock.port, "pw-secret");
            assert!(
                schedule(
                    &state,
                    id,
                    &json!({"mode":"countdown","hours":1,"minutes":0})
                )
                .is_ok()
            );
            let cancel_res = cancel(&state, id).unwrap();
            assert_eq!(cancel_res["warning"], false);
            assert!(state.lock().unwrap().auto_shutdowns.is_empty());
            let cmds = mock.commands.lock().unwrap().clone();
            assert!(
                cmds.iter()
                    .any(|c| c.starts_with("announce ") && c.contains("fue cancelado")),
                "commands: {cmds:?}"
            );
        }

        #[test]
        fn rcon_fix_writes_safe_config_backup_and_requests_restart_for_running_server() {
            let (home, _temp) = new_home("fix");
            let mut manager = Manager::open(home.clone()).unwrap();
            let id = manager.create(&json!({"name":"FixTest"})).unwrap()["id"]
                .as_u64()
                .unwrap();
            manager.mark_prepared(id).unwrap();
            let server = manager.server(id).unwrap();
            write_rcon_json(&server, false, 0, "");

            match prepare_rcon_fix(&mut manager, id, false).unwrap() {
                RconFixOutcome::Done(value) => {
                    assert_eq!(value["needsStart"], true, "{value}");
                }
                _ => panic!("expected Done for stopped server"),
            }
            let raw_path = server.data.join("Settings").join(HOST);
            let fixed: Value =
                serde_json::from_str(&fs::read_to_string(&raw_path).unwrap()).unwrap();
            assert_eq!(fixed["Rcon"]["Enabled"], true);
            assert_eq!(fixed["Rcon"]["BindAddress"], "127.0.0.1");
            assert!(fixed["Rcon"]["Port"].as_u64().unwrap() > 0);
            assert!(!fixed["Rcon"]["Password"].as_str().unwrap().is_empty());

            write_rcon_json(&server, false, 25579, "");
            let child = spawn_dummy_process(&server, &home);
            let mut m1 = Manager::open(home.clone()).unwrap();
            match prepare_rcon_fix(&mut m1, id, false).unwrap() {
                RconFixOutcome::Done(value) => {
                    assert_eq!(value["requiresConfirmation"], true);
                    assert_eq!(value["hadSchedule"], false);
                }
                _ => panic!("expected requiresConfirmation"),
            }
            assert!(process::server_process(child.0.id(), &server.executable()));
            let has_bak = fs::read_dir(server.data.join("Settings"))
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().contains("antes-de-rcon"));
            assert!(has_bak);

            let mut m2 = Manager::open(home.clone()).unwrap();
            match prepare_rcon_fix(&mut m2, id, true).unwrap() {
                RconFixOutcome::Restart(job) => assert_eq!(job.id(), id),
                _ => panic!("expected Restart job"),
            }
            drop(child);
        }

        #[test]
        fn rcon_fix_on_stopped_server_then_mock_rcon_enables_scheduling() {
            let (home, _temp) = new_home("fixstart");
            let mut manager = Manager::open(home.clone()).unwrap();
            let id = manager.create(&json!({"name":"FixStart"})).unwrap()["id"]
                .as_u64()
                .unwrap();
            manager.mark_prepared(id).unwrap();
            let server = manager.server(id).unwrap();
            write_rcon_json(&server, false, 0, "");
            let _ = prepare_rcon_fix(&mut manager, id, false).unwrap();

            let fixed: Value = serde_json::from_str(
                &fs::read_to_string(server.data.join("Settings").join(HOST)).unwrap(),
            )
            .unwrap();
            let port = fixed["Rcon"]["Port"].as_u64().unwrap() as u16;
            let pw = fixed["Rcon"]["Password"].as_str().unwrap().to_owned();
            let mock = spawn_mock(MockOpts {
                password: pw,
                port: Some(port),
                ..Default::default()
            });
            assert_eq!(mock.port, port);

            let _child = spawn_dummy_process(&server, &home);
            let state = Arc::new(Mutex::new(manager));
            assert_eq!(check_rcon_now(&state, id).unwrap()["state"], "ok");
            assert!(
                schedule(
                    &state,
                    id,
                    &json!({"mode":"clock","hour":23,"minute":45,"repeatDaily":true})
                )
                .is_ok()
            );
        }

        #[test]
        fn due_shutdown_claims_job_and_stops_server_via_rcon() {
            let (home, _temp) = new_home("doshut");
            let mut base_manager = Manager::open(home.clone()).unwrap();
            let id = base_manager.create(&json!({"name":"ShutTest"})).unwrap()["id"]
                .as_u64()
                .unwrap();
            base_manager.mark_prepared(id).unwrap();
            let server = base_manager.server(id).unwrap();

            let child_guard = spawn_dummy_process(&server, &home);
            let pid = child_guard.0.id();
            let child_slot = Arc::new(std::sync::Mutex::new(Some(child_guard)));
            let pid_cb = Arc::clone(&child_slot);
            let mock = spawn_mock(MockOpts {
                password: "shutpw".into(),
                close_on_shutdown: true,
                on_shutdown: Some(Arc::new(move || {
                    if let Some(mut guard) = pid_cb.lock().unwrap().take() {
                        let _ = guard.0.kill(); // simulate V Rising exiting on shutdown command
                        let _ = guard.0.wait();
                    }
                })),
                ..Default::default()
            });
            write_rcon_json(&server, true, mock.port, "shutpw");

            let mut manager = Manager::open(home.clone()).unwrap();
            assert_eq!(manager.pid(&server), Some(pid));
            let session = session_of(&manager, &server).unwrap();
            manager.auto_shutdowns.insert(
                id,
                Entry {
                    spec: ScheduleSpec {
                        mode: Mode::Countdown,
                        hour: 0,
                        minute: 0,
                        repeat_daily: false,
                        hours: 0,
                        minutes: 10,
                    },
                    deadline_ms: now_ms() - 500,
                    session: Some(session),
                    initial_sent: true,
                    reminder_sent: true,
                    reminder_skipped: false,
                    note: None,
                    next_retry_ms: 0,
                },
            );
            manager.persist_auto_shutdowns().unwrap();
            let state = Arc::new(Mutex::new(manager));

            tick(&state);
            {
                let m = state.lock().unwrap();
                assert!(
                    m.jobs.contains_key(&id),
                    "shutdown job must be claimed immediately"
                );
                assert!(
                    !m.has_pending_auto_shutdowns(),
                    "one-shot entry consumed on claim"
                );
            }

            for _ in 0..40 {
                if state.lock().unwrap().jobs.is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let m = state.lock().unwrap();
            assert!(m.jobs.is_empty());
            assert!(!process::server_process(pid, &server.executable()));
            assert!(!home.join(format!("{id}.pid")).exists());
            let msg = m.messages.get(&id).unwrap();
            assert_eq!(msg.kind, "success");
            assert!(msg.text.contains("guardado"));
            let cmds = mock.commands.lock().unwrap().clone();
            assert!(cmds.iter().any(|c| c.starts_with("shutdown ")));
            drop(child_slot);
        }
    }
}
