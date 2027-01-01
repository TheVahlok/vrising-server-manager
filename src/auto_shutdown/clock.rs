use super::invalid;
use crate::manager::Result;
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::Time::{
        FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
        TzSpecificLocalTimeToSystemTime,
    },
};

const UNIX_EPOCH_FILETIME_100NS: i128 = 116_444_736_000_000_000;
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}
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

pub(crate) fn local_systemtime(ms: i64) -> Option<SYSTEMTIME> {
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
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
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

pub(crate) fn reminder_message(deadline_ms: i64, now_ms: i64) -> String {
    format!(
        "[Gestor] Recordatorio: el servidor se apaga en {} (a las {}). El cierre guarda la partida automáticamente.",
        format_duration_es(deadline_ms - now_ms),
        local_hhmm(deadline_ms)
    )
}

pub(crate) fn cancel_message() -> &'static str {
    "[Gestor] El apagado automático fue cancelado. El servidor sigue activo."
}
