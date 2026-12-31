use super::{Result, Server};
use crate::process;
use serde_json::Value;
use std::{
    fs,
    io::{self, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) fn backup_folder(home: &Path, id: u64) -> PathBuf {
    home.join("backups").join(id.to_string())
}

// Read-only summary of finished backups for the Overview panel. Partial staging folders are ignored.
pub(crate) fn backup_summary(home: &Path, id: u64) -> (Option<u64>, usize) {
    let Ok(entries) = fs::read_dir(backup_folder(home, id)) else {
        return (None, 0);
    };
    let mut count = 0usize;
    let mut latest_ms: Option<u64> = None;
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().ends_with(".partial") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        count += 1;
        if let Some(ms) = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis() as u64)
        {
            latest_ms = Some(latest_ms.map_or(ms, |prev| prev.max(ms)));
        }
    }
    (latest_ms, count)
}

pub(crate) fn running_now(home: &Path, server: &Server) -> bool {
    let recorded = fs::read_to_string(home.join(format!("{}.pid", server.id)))
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok());
    recorded.is_some_and(|pid| process::server_process(pid, &server.executable()))
        || process::external_server(&server.executable()).unwrap_or(true)
}

pub(crate) fn append_install_log(root: &Path, line: &str) {
    let path = root.join("logs/steamcmd.log");
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
        let _ = file.flush();
    }
}

pub(crate) fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if fs::symlink_metadata(entry.path())?.file_attributes() & 0x400 != 0 {
            return Err(invalid(
                "La copia contiene un enlace y quedó marcada como parcial.",
            ));
        }
        let to = destination.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), to)?;
        } else {
            return Err(invalid(
                "La copia contiene un enlace y quedó marcada como parcial.",
            ));
        }
    }
    Ok(())
}

pub(crate) fn number(input: Option<&Value>, min: u16, max: u16, name: &str) -> Result<u16> {
    input
        .and_then(Value::as_u64)
        .filter(|value| *value >= u64::from(min) && *value <= u64::from(max))
        .map(|value| value as u16)
        .ok_or_else(|| invalid(format!("{name} debe estar entre {min} y {max}.")))
}

pub(crate) fn merge(base: &mut Value, extra: Value) {
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            merge(base.entry(key).or_insert(Value::Null), value.clone());
        }
    } else {
        *base = extra;
    }
}

pub(crate) fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("Falta el campo {key}.")))
}

pub(crate) fn read_json(path: &Path) -> Result<Value> {
    let raw = fs::read_to_string(path)?;
    let parsed: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
    if !parsed.is_object()
        && path.file_name().and_then(|name| name.to_str()) != Some("servers.json")
    {
        return Err(invalid(format!(
            "{} debe contener un objeto JSON.",
            display_path(path)
        )));
    }
    Ok(parsed)
}

pub(crate) fn write_json(path: &Path, data: &Value) -> Result<()> {
    write_atomic(path, &serde_json::to_vec_pretty(data)?)
}

pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension(format!("{}.tmp", stamp()));
    fs::write(&tmp, data)?;
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(tmp);
        return Err(error.into());
    }
    Ok(())
}

pub(crate) fn display_path(path: &Path) -> String {
    path.to_string_lossy().trim_start_matches(r"\\?\").into()
}
pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    display_path(&fs::canonicalize(a).unwrap_or_else(|_| a.into())).eq_ignore_ascii_case(
        &display_path(&fs::canonicalize(b).unwrap_or_else(|_| b.into())),
    )
}
pub(crate) fn stamp() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        .to_string()
}
pub(crate) fn invalid(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::other(message.into()).into()
}
