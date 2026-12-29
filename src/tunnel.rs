use crate::{
    manager::{Result, Server, write_atomic},
    process, rcon,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, Ipv6Addr},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const MAX_ARGS: usize = 64;
const MAX_ARG_LEN: usize = 1000;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub executable: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub public_endpoint: String,
}

#[derive(Serialize, Deserialize)]
pub struct TunnelSpec {
    pub server_id: u64,
    pub server_pid: u32,
    pub server_started_at: u64,
    pub server_exe: PathBuf,
    pub client_exe: PathBuf,
    pub client_args: Vec<String>,
    pub log_path: PathBuf,
    pub stop_flag: PathBuf,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct TunnelRecord {
    pub helper_pid: u32,
    pub helper_started_at: u64,
    pub server_pid: u32,
    pub server_started_at: u64,
    pub server_exe: PathBuf,
    pub spec_path: PathBuf,
    pub stop_flag: PathBuf,
    pub log_path: PathBuf,
    pub log_offset: u64,
    pub detected_endpoint: Option<String>,
}

pub struct TunnelRegistry {
    home: PathBuf,
    configs: BTreeMap<u64, TunnelConfig>,
    records: HashMap<u64, TunnelRecord>,
}

fn configs_path(home: &Path) -> PathBuf {
    home.join("tunnel-config.json")
}

fn active_path(home: &Path) -> PathBuf {
    home.join("tunnels-active.json")
}

fn helper_exe() -> Result<PathBuf> {
    Ok(std::env::current_exe()?)
}

fn helper_alive(record: &TunnelRecord) -> bool {
    let Ok(exe) = helper_exe() else {
        return false;
    };
    process::server_started_at(record.helper_pid, &exe) == Some(record.helper_started_at)
}

fn load_configs(home: &Path) -> BTreeMap<u64, TunnelConfig> {
    fs::read_to_string(configs_path(home))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn load_records(home: &Path) -> HashMap<u64, TunnelRecord> {
    let map: BTreeMap<u64, TunnelRecord> = fs::read_to_string(active_path(home))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    map.into_iter().collect()
}

impl TunnelRegistry {
    pub fn open(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            configs: load_configs(home),
            records: load_records(home),
        }
    }

    // Re-adopt helpers whose exact process instance is still alive and whose server is still
    // running. Never kill by bare PID; orphan helpers notice server exit themselves and stop their child.
    pub fn reconcile(&mut self) -> Result<()> {
        let before = self.records.len();
        self.records.retain(|_, record| {
            if !helper_alive(record) {
                return false;
            }
            if process::server_started_at(record.server_pid, &record.server_exe)
                != Some(record.server_started_at)
            {
                let _ = fs::write(&record.stop_flag, b"stop");
                return false;
            }
            true
        });
        if self.records.len() != before {
            self.persist_active()?;
        }
        Ok(())
    }

    fn persist_active(&self) -> Result<()> {
        let map: BTreeMap<u64, &TunnelRecord> =
            self.records.iter().map(|(id, rec)| (*id, rec)).collect();
        write_atomic(&active_path(&self.home), &serde_json::to_vec_pretty(&map)?)
    }

    pub fn config(&self, id: u64) -> TunnelConfig {
        self.configs.get(&id).cloned().unwrap_or_default()
    }

    pub fn configs_map(&self) -> BTreeMap<u64, TunnelConfig> {
        self.configs.clone()
    }

    pub fn replace_configs_memory(&mut self, configs: BTreeMap<u64, TunnelConfig>) {
        self.configs = configs;
    }

    pub fn has_live_helpers(&self) -> bool {
        self.records.values().any(helper_alive)
    }

    pub fn remove_config_for_retired(&mut self, id: u64) {
        let _ = self.records.remove(&id);
        if self.configs.remove(&id).is_some() {
            let _ = write_atomic(
                &configs_path(&self.home),
                &serde_json::to_vec_pretty(&self.configs).unwrap_or_default(),
            );
            let _ = self.persist_active();
        }
    }

    pub fn save_config(&mut self, id: u64, input: &Value) -> Result<Value> {
        let args: Vec<String> = if let Some(list) = input["args"].as_array() {
            list.iter()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect()
        } else {
            Vec::new()
        };
        let config = TunnelConfig {
            enabled: input["enabled"] == true,
            executable: input["executable"].as_str().unwrap_or("").trim().to_owned(),
            args,
            public_endpoint: input["publicEndpoint"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_owned(),
        };
        validate_config(&config)?;
        let mut next = self.configs.clone();
        if !config.enabled && config.executable.is_empty() {
            next.remove(&id);
        } else {
            next.insert(id, config);
        }
        write_atomic(
            &configs_path(&self.home),
            &serde_json::to_vec_pretty(&next)?,
        )?;
        self.configs = next;
        let active = self.records.get(&id).is_some_and(helper_alive);
        Ok(json!({
            "message": if active {
                "Configuración guardada. El túnel activo sigue con la configuración anterior hasta reiniciar el servidor."
            } else {
                "Configuración del túnel guardada."
            },
            "persistent": active,
        }))
    }

    // Called from Job::run (outside Manager mutex). Foreground tunnel clients only: clients that
    // detach as a Windows service or spawn detached child processes are not supported here.
    pub fn start_configured(
        &mut self,
        server: &Server,
        server_pid: u32,
        host: &Value,
    ) -> Result<bool> {
        let config = self.config(server.id);
        if !config.enabled {
            return Ok(false);
        }
        validate_config(&config)?;
        self.stop_server(server.id)?;
        let server_exe = server.executable();
        let server_started_at =
            process::server_started_at(server_pid, &server_exe).ok_or_else(|| {
                io::Error::other(
                    "No se pudo verificar el proceso del servidor para iniciar el túnel.",
                )
            })?;
        let game_port = host["Port"].as_u64().unwrap_or(0).to_string();
        let query_port = host["QueryPort"].as_u64().unwrap_or(0).to_string();
        let args: Vec<String> = config
            .args
            .iter()
            .map(|arg| {
                arg.replace("{game_port}", &game_port)
                    .replace("{query_port}", &query_port)
            })
            .collect();

        let session_dir = self.home.join(format!("tunnel-{}", server.id));
        fs::create_dir_all(&session_dir)?;
        let token = rcon::password()?;
        let spec_path = session_dir.join(format!("session-{token}.json"));
        let stop_flag = session_dir.join(format!("stop-{token}.flag"));
        let logs_dir = self.home.join("logs");
        fs::create_dir_all(&logs_dir)?;
        let log_path = logs_dir.join(format!("tunnel-{}.log", server.id));
        truncate_log(&log_path)?;

        let spec = TunnelSpec {
            server_id: server.id,
            server_pid,
            server_started_at,
            server_exe: server_exe.clone(),
            client_exe: PathBuf::from(&config.executable),
            client_args: args,
            log_path: log_path.clone(),
            stop_flag: stop_flag.clone(),
        };
        write_atomic(&spec_path, &serde_json::to_vec_pretty(&spec)?)?;

        let exe = helper_exe()?;
        let child = Command::new(&exe)
            .arg("--tunnel-helper")
            .arg(&spec_path)
            .current_dir(&self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let helper_pid = child.id();
        drop(child); // Helper outlives the panel so tunnel survives closing it while server runs.

        let mut started_at = None;
        for _ in 0..20 {
            started_at = process::server_started_at(helper_pid, &exe);
            if started_at.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let Some(helper_started_at) = started_at else {
            let tail = read_log_tail(&log_path, 1500);
            return Err(io::Error::other(format!(
                "El cliente de túnel terminó al arrancar. Revisá el log: {tail}"
            ))
            .into());
        };
        let record = TunnelRecord {
            helper_pid,
            helper_started_at,
            server_pid,
            server_started_at,
            server_exe: server_exe.clone(),
            spec_path,
            stop_flag,
            log_path,
            log_offset: 0,
            detected_endpoint: None,
        };
        let mut next = self.records.clone();
        next.insert(server.id, record.clone());
        write_atomic(
            &active_path(&self.home),
            &serde_json::to_vec_pretty(&next.iter().collect::<BTreeMap<_, _>>())?,
        )
        .inspect_err(|_| {
            // Keep identity recoverable and stop our own helper if it could not be persisted.
            let _ = fs::write(&record.stop_flag, b"stop");
        })?;
        self.records = next;
        Ok(true)
    }

    // Only called outside the Manager mutex (job threads). Retains identity until exit is confirmed.
    // Writes only the unique stop flag; the helper stops its own Child handle and exits cleanly.
    pub fn stop_server(&mut self, id: u64) -> Result<bool> {
        let Some(record) = self.records.get(&id).cloned() else {
            return Ok(false);
        };
        if helper_alive(&record) {
            fs::write(&record.stop_flag, b"stop")?;
            for _ in 0..80 {
                if !helper_alive(&record) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
        if helper_alive(&record) {
            return Err(io::Error::other(
                "El túnel anterior sigue cerrándose. No se inició otro para evitar duplicados; reintentá en unos segundos.",
            )
            .into());
        }
        // Helper has exited (or its PID was reused by another process): safe to drop registry entry.
        let mut next = self.records.clone();
        next.remove(&id);
        write_atomic(
            &active_path(&self.home),
            &serde_json::to_vec_pretty(&next.iter().collect::<BTreeMap<_, _>>())?,
        )?;
        self.records = next;
        let _ = fs::remove_file(&record.stop_flag);
        let _ = fs::remove_file(&record.spec_path);
        Ok(true)
    }

    // Called periodically from manager list (under manager lock): fast local checks and bounded file reads only.
    pub fn maintain(&mut self) {
        let before = self.records.len();
        self.records.retain(|_, record| helper_alive(record));
        if self.records.len() != before {
            let _ = self.persist_active();
        }
        for record in self.records.values_mut() {
            if let Some(endpoint) = read_log_endpoint(&record.log_path, &mut record.log_offset) {
                if record.detected_endpoint.as_deref() != Some(endpoint.as_str()) {
                    record.detected_endpoint = Some(endpoint);
                }
            }
        }
    }

    pub fn status(&self, id: u64) -> Value {
        let config = self.config(id);
        let active_record = self.records.get(&id).filter(|rec| helper_alive(rec));
        let running = active_record.is_some();
        let (endpoint, source, note) = if let Some(detected) =
            active_record.and_then(|rec| rec.detected_endpoint.as_ref())
        {
            (
                json!(detected),
                "client_log",
                "Endpoint publicado por el cliente (PUBLIC_UDP_ENDPOINT). No verificado desde Internet.",
            )
        } else if !config.public_endpoint.is_empty() {
            (
                json!(config.public_endpoint),
                "configured_fallback",
                "Fallback manual configurado por vos. El cliente no publicó endpoint y el gestor no verificó su acceso desde Internet.",
            )
        } else {
            (
                Value::Null,
                "not_detected",
                "No detectado: el cliente no publicó PUBLIC_UDP_ENDPOINT=host:port.",
            )
        };
        json!({
            "config": config,
            "running": running,
            "endpoint": endpoint,
            "endpointSource": source,
            "endpointNote": note,
            "log": read_log_tail(
                &self.home.join("logs").join(format!("tunnel-{id}.log")),
                4096,
            ),
            "documentedLine": "PUBLIC_UDP_ENDPOINT=host:port",
        })
    }
}

fn truncate_log(path: &Path) -> io::Result<()> {
    std::fs::File::create(path).map(drop)
}

pub fn validate_client_exe_args(exe_text: &str, args: &[String], require_file: bool) -> Result<()> {
    if exe_text.contains('\0') || args.iter().any(|arg| arg.contains('\0')) {
        return Err(io::Error::other("Argumentos o ruta del túnel inválidos.").into());
    }
    if args.len() > MAX_ARGS
        || args
            .iter()
            .any(|arg| arg.len() > MAX_ARG_LEN || arg.contains(['\n', '\r']))
    {
        return Err(io::Error::other(
            "Demasiados argumentos o argumento demasiado largo (máximo 64, uno por línea).",
        )
        .into());
    }
    let path = PathBuf::from(exe_text);
    if !path.is_absolute()
        || !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(io::Error::other(
            "El ejecutable del túnel debe ser una ruta absoluta a un archivo .exe (sin scripts de shell).",
        )
        .into());
    }
    if require_file && !path.is_file() {
        return Err(io::Error::other(
            "No existe el ejecutable .exe elegido. Seleccioná un cliente ya instalado en tu equipo.",
        )
        .into());
    }
    Ok(())
}

pub fn validate_config(config: &TunnelConfig) -> Result<()> {
    if config.executable.trim().is_empty() {
        if config.enabled {
            return Err(io::Error::other(
                "Indicá el ejecutable .exe del cliente de túnel ya instalado.",
            )
            .into());
        }
        if config.public_endpoint.is_empty() {
            return Ok(());
        }
    } else {
        validate_client_exe_args(&config.executable, &config.args, config.enabled)?;
    }
    if !config.public_endpoint.is_empty()
        && parse_public_endpoint(&config.public_endpoint).is_none()
    {
        return Err(io::Error::other("Endpoint público fallback inválido. Usá host:puerto (ejemplo: juego.example.com:25565).").into());
    }
    Ok(())
}

pub fn parse_public_endpoint(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty()
        || value.len() > 320
        || value.chars().any(char::is_whitespace)
        || value.chars().any(char::is_control)
    {
        return None;
    }
    let (host, port_text) = if let Some(rest) = value.strip_prefix('[') {
        let (v6, tail) = rest.split_once(']')?;
        let port = tail.strip_prefix(':')?;
        v6.parse::<Ipv6Addr>().ok()?;
        (format!("[{}]", v6), port.to_owned())
    } else {
        let (host, port) = value.rsplit_once(':')?;
        if host.contains(':') {
            return None;
        }
        (host.to_owned(), port.to_owned())
    };
    let port_num = port_text.parse::<u16>().ok().filter(|port| *port > 0)?;
    let host_valid = if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        inner.parse::<Ipv6Addr>().is_ok()
    } else if host.parse::<Ipv4Addr>().is_ok() {
        true
    } else {
        !host.is_empty()
            && host.len() <= 253
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    && !label.starts_with('-')
                    && !label.ends_with('-')
            })
    };
    if !host_valid {
        return None;
    }
    Some(format!("{host}:{port_num}"))
}

pub fn read_log_endpoint(log_path: &Path, offset: &mut u64) -> Option<String> {
    let Ok(mut file) = fs::File::open(log_path) else {
        return None;
    };
    let Ok(meta) = file.metadata() else {
        return None;
    };
    if meta.len() < *offset {
        *offset = 0;
    }
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return None;
    }
    let mut bytes = Vec::new();
    if file.take(256 * 1024).read_to_end(&mut bytes).is_err() {
        return None;
    }
    let complete = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map(|index| index + 1)?;
    *offset += complete as u64;
    let mut found = None;
    for line in String::from_utf8_lossy(&bytes[..complete]).lines() {
        if let Some(rest) = line.trim().strip_prefix("PUBLIC_UDP_ENDPOINT=") {
            if let Some(endpoint) = parse_public_endpoint(rest) {
                found = Some(endpoint);
            }
        }
    }
    found
}

fn read_log_tail(path: &Path, max_bytes: u64) -> String {
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let Ok(meta) = file.metadata() else {
        return String::new();
    };
    let len = meta.len();
    let start = len.saturating_sub(max_bytes);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    let _ = file.read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

fn stop_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

// Hidden helper mode (--tunnel-helper <spec.json>): sole supervisor of the tunnel client Child handle.
// Survives closing the panel while supervising exact server identity (PID + creation time + executable).
pub fn helper_main(spec_path: &Path) -> Result<()> {
    let raw = fs::read_to_string(spec_path)?;
    let spec: TunnelSpec = serde_json::from_str(&raw)?;
    let result = (|| -> Result<()> {
        if spec.server_pid == 0 {
            return Err(io::Error::other("Sesión de túnel inválida.").into());
        }
        let client_text = spec.client_exe.to_string_lossy().into_owned();
        validate_client_exe_args(&client_text, &spec.client_args, true)?;
        // Verify exact server process identity BEFORE spawning the tunnel client.
        if process::server_started_at(spec.server_pid, &spec.server_exe)
            != Some(spec.server_started_at)
        {
            return Err(io::Error::other(
                "El servidor asociado al túnel ya no coincide con el proceso esperado.",
            )
            .into());
        }
        run_helper_child(&spec)
    })();
    // Clean this session's own spec and stop flag on every exit path after reading them.
    let _ = fs::remove_file(&spec.stop_flag);
    let _ = fs::remove_file(spec_path);
    result
}

fn run_helper_child(spec: &TunnelSpec) -> Result<()> {
    let log = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&spec.log_path)?;
    let mut spawn_note = log.try_clone()?;
    let _ = writeln!(spawn_note, "[vrmanager] iniciando cliente de túnel");
    let _ = spawn_note.flush();

    let client = Command::new(&spec.client_exe)
        .args(&spec.client_args)
        .current_dir(spec.client_exe.parent().unwrap_or_else(|| Path::new(".")))
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    let mut child = match client {
        Ok(child) => child,
        Err(error) => {
            let mut log = OpenOptions::new().append(true).open(&spec.log_path)?;
            let _ = writeln!(
                log,
                "ERROR: no se pudo iniciar el cliente de túnel: {error}"
            );
            let _ = log.flush();
            return Err(error.into());
        }
    };

    loop {
        thread::sleep(Duration::from_millis(400));
        if spec.stop_flag.is_file() {
            stop_child(&mut child);
            return Ok(());
        }
        if process::server_started_at(spec.server_pid, &spec.server_exe)
            != Some(spec.server_started_at)
        {
            stop_child(&mut child);
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => {}
            Err(error) => {
                stop_child(&mut child);
                return Err(error.into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_parser_accepts_explicit_formats_and_rejects_ambiguous() {
        assert_eq!(
            parse_public_endpoint("juego.example.com:25565"),
            Some("juego.example.com:25565".into())
        );
        assert_eq!(
            parse_public_endpoint(" 203.0.113.8:9876 "),
            Some("203.0.113.8:9876".into())
        );
        assert_eq!(
            parse_public_endpoint("[2001:db8::1]:25565"),
            Some("[2001:db8::1]:25565".into())
        );
        for bad in [
            "",
            "example.com:0",
            "example.com:70000",
            "2001:db8::1:25565",
            "example.com:25565 extra",
            "evil.com;rm -rf:123",
            "http://example.com:25565",
        ] {
            assert!(parse_public_endpoint(bad).is_none(), "accepted {bad}");
        }
    }

    #[test]
    fn log_reader_consumes_only_complete_lines_and_tracks_offset() {
        let dir = std::env::temp_dir().join(format!(
            "vrmanager-tunnel-test-{}",
            rcon::password().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("tunnel.log");
        fs::write(&log, b"PUBLIC_UDP_ENDPOINT=first.example.com:1001\nPUBLIC_UDP_ENDPOINT=partial.example.com:2").unwrap();
        let mut offset = 0;
        assert_eq!(
            read_log_endpoint(&log, &mut offset),
            Some("first.example.com:1001".into())
        );
        assert_eq!(
            offset,
            "PUBLIC_UDP_ENDPOINT=first.example.com:1001\n".len() as u64
        );
        // Complete second line with newer endpoint and a stale old format (old STUN-like line must not be guessed).
        let mut file = OpenOptions::new().append(true).open(&log).unwrap();
        writeln!(file, "\nobserved public ip 1.2.3.4:9999").unwrap();
        file.flush().unwrap();
        assert_eq!(
            read_log_endpoint(&log, &mut offset),
            Some("partial.example.com:2".into())
        );
        assert!(read_log_endpoint(&log, &mut offset).is_none());
        // Truncated log resets offset instead of skipping new content.
        fs::write(&log, b"PUBLIC_UDP_ENDPOINT=new.example.com:7777\n").unwrap();
        assert_eq!(
            read_log_endpoint(&log, &mut offset),
            Some("new.example.com:7777".into())
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn config_validation_and_placeholder_safety_without_spawning_processes() {
        let good = TunnelConfig {
            enabled: false,
            executable: r"C:\tools\tunnel.exe".into(),
            args: vec!["--local".into(), "127.0.0.1:{game_port}".into()],
            public_endpoint: "game.example.com:25565".into(),
        };
        assert!(validate_config(&good).is_ok());
        let mut bad = good.clone();
        bad.executable = "cmd.exe /c whoami".into();
        assert!(validate_config(&bad).is_err());
        let mut bad_args = good.clone();
        bad_args.args = vec!["arg\ninjected".into()];
        assert!(validate_config(&bad_args).is_err());
        assert!(validate_client_exe_args("relative.exe", &[], true).is_err());
        assert!(validate_client_exe_args(r"C:\tools\tunnel.bat", &[], true).is_err());

        // Identity matching for self-update guard and safe stop without spawning processes.
        let dir =
            std::env::temp_dir().join(format!("vrmanager-tunnel-id-{}", rcon::password().unwrap()));
        fs::create_dir_all(&dir).unwrap();
        let mut registry = TunnelRegistry::open(&dir);
        let own_exe = std::env::current_exe().unwrap();
        let own_pid = std::process::id();
        let own_started = process::server_started_at(own_pid, &own_exe).unwrap();
        assert_ne!(own_started, 12345);
        let make_record = |started_at: u64| TunnelRecord {
            helper_pid: own_pid,
            helper_started_at: started_at,
            server_pid: 1,
            server_started_at: 1,
            server_exe: PathBuf::from(r"C:\nonexistent\VRisingServer.exe"),
            spec_path: dir.join("s.json"),
            stop_flag: dir.join("s.stop"),
            log_path: dir.join("t.log"),
            log_offset: 0,
            detected_endpoint: None,
        };
        registry.records.insert(1, make_record(own_started));
        assert!(
            registry.has_live_helpers(),
            "live verified helper blocks update"
        );
        registry.records.clear();
        assert!(!registry.has_live_helpers());

        // Mismatched creation time means not our process: removed from registry without touching it.
        registry.records.insert(2, make_record(12345));
        assert!(registry.stop_server(2).unwrap());
        assert!(registry.records.is_empty());
        assert!(own_started == process::server_started_at(own_pid, &own_exe).unwrap());
        fs::remove_dir_all(dir).unwrap();
        let mut bad_endpoint = good.clone();
        bad_endpoint.public_endpoint = "not an endpoint".into();
        assert!(validate_config(&bad_endpoint).is_err());
    }
}
