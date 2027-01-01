use super::{clock::next_clock_deadline, invalid};
use crate::manager::{Manager, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const MAX_DURATION_HOURS: u64 = 24 * 30; // 30 days max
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
    pub(crate) fn next_daily_after(&self, after_ms: i64) -> Self {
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

pub(crate) fn entries_path(home: &Path) -> PathBuf {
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
