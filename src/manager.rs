use crate::{auto_shutdown, process, tunnel};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::{self, Read, Seek, SeekFrom},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

mod config;
mod delete;
mod error;
mod fsutil;
mod info;
mod job;
mod lifecycle;
mod move_action;
mod player_ops;
#[cfg(test)]
mod tests;
mod util;

pub use delete::DeleteAction;
pub use error::ManagerError;
pub use job::Job;
pub use move_action::MoveAction;
pub(crate) use util::{display_path, field, invalid, merge, read_json, write_atomic, write_json};

pub type Result<T> = std::result::Result<T, ManagerError>;
pub(crate) const HOST: &str = "ServerHostSettings.json";
const GAME: &str = "ServerGameSettings.json";
const ADMIN_LIST: &str = "adminlist.txt";
const BAN_LIST: &str = "banlist.txt";
const MANAGED_MARKER: &str = ".vrmanager-instance";
const MARKER_FORMAT: &str = "vrmanager-managed-folder";
const ERROR_NOT_SAME_DEVICE: i32 = 17;
static STEAMCMD_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Deserialize, Serialize)]
pub struct Server {
    pub id: u64,
    pub root: PathBuf,
    pub data: PathBuf,
    pub label: String,
    pub managed: bool,
    #[serde(default)]
    pub setup_pending: bool,
}

pub struct ActiveJob {
    pub label: String,
    pub steamcmd: bool,
    pub move_job: bool,
}

impl Server {
    pub(crate) fn executable(&self) -> PathBuf {
        self.root.join("VRisingServer.exe")
    }
    fn settings(&self, name: &str) -> PathBuf {
        self.data.join("Settings").join(name)
    }
    fn defaults(&self, name: &str) -> PathBuf {
        self.root
            .join("VRisingServer_Data/StreamingAssets/Settings")
            .join(name)
    }
    fn log(&self) -> PathBuf {
        self.root.join("logs/VRisingServer.log")
    }
    pub(crate) fn config(&self, name: &str) -> Result<Value> {
        let mut base = if self.defaults(name).is_file() {
            read_json(&self.defaults(name))?
        } else {
            json!({})
        };
        if self.settings(name).is_file() {
            merge(&mut base, read_json(&self.settings(name))?);
        }
        Ok(base)
    }

    fn host_lenient(&self, steam_busy: bool) -> Value {
        if steam_busy {
            read_json(&self.settings(HOST)).unwrap_or_default()
        } else {
            self.config(HOST)
                .or_else(|_| read_json(&self.settings(HOST)))
                .unwrap_or_default()
        }
    }
}

pub struct ServerMessage {
    pub text: String,
    pub kind: &'static str,
    pub seq: u64,
}

pub struct Manager {
    pub home: PathBuf,
    pub(crate) servers: Vec<Server>,
    last_id: u64,
    message_seq: u64,
    pub jobs: HashMap<u64, ActiveJob>,
    pub messages: HashMap<u64, ServerMessage>,
    startup_logs: HashMap<u64, StartupLog>,
    pub tunnels: Arc<Mutex<tunnel::TunnelRegistry>>,
    move_sources: Vec<PathBuf>,
    pub(crate) auto_shutdowns: BTreeMap<u64, auto_shutdown::Entry>,
    pub(crate) auto_shutdown_inflight: BTreeSet<u64>,
    pub(crate) rcon_health: HashMap<u64, auto_shutdown::RconHealth>,
    pub(crate) rcon_check_inflight: BTreeSet<u64>,
}

struct StartupLog {
    session: (u32, u64),
    offset: u64,
    ready: bool,
}

impl StartupLog {
    fn check(&mut self, path: &Path) -> io::Result<bool> {
        if self.ready {
            return Ok(true);
        }
        let mut file = fs::File::open(path)?;
        let metadata = file.metadata()?;
        if metadata.last_write_time().max(metadata.creation_time()) < self.session.1 {
            return Ok(false);
        }
        if metadata.len() < self.offset {
            self.offset = 0;
        }
        file.seek(SeekFrom::Start(self.offset))?;
        const CHUNK: u64 = 2 * 1024 * 1024;
        let mut bytes = Vec::new();
        file.take(CHUNK).read_to_end(&mut bytes)?;
        let complete = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1);
        self.ready = bytes[..complete].split(|byte| *byte == b'\n').any(|line| {
            let marker = b"[Server] Startup Completed";
            let line = line.trim_ascii_start();
            line.strip_prefix(marker).is_some_and(|rest| {
                rest.is_empty() || rest.first().is_some_and(u8::is_ascii_whitespace)
            })
        });
        // Re-read an unfinished line next time, unless it is larger than the whole chunk.
        self.offset += if complete == 0 && bytes.len() as u64 == CHUNK {
            CHUNK
        } else {
            complete as u64
        };
        Ok(self.ready)
    }
}

fn startup_status(log: &mut StartupLog, path: &Path) -> &'static str {
    if log.check(path).unwrap_or(false) {
        return "ready";
    }
    if startup_timed_out(log.session.1) {
        "unconfirmed"
    } else {
        "loading"
    }
}

fn startup_timed_out(started_at: u64) -> bool {
    // Win32 timestamps count 100 ns intervals from 1601, whereas SystemTime uses Unix time.
    const UNIX_EPOCH_FILETIME: u128 = 116_444_736_000_000_000;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        / 100
        + UNIX_EPOCH_FILETIME;
    now.saturating_sub(u128::from(started_at)) > 180 * 10_000_000
}

impl Manager {
    pub fn open(home: PathBuf) -> Result<Self> {
        fs::create_dir_all(&home)?;
        let registry = home.join("servers.json");
        let servers: Vec<Server> = if registry.is_file() {
            serde_json::from_value(read_json(&registry)?)?
        } else {
            Vec::new()
        };
        let seq_file = home.join("server-id-seq");
        let seq_value = match fs::read_to_string(&seq_file) {
            Ok(raw) => raw.trim().parse::<u64>().map_err(|_| {
                invalid(format!(
                    "El contador de identificadores {} tiene contenido inválido. Corregilo antes de abrir el gestor.",
                    display_path(&seq_file)
                ))
            })?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            Err(error) => {
                return Err(invalid(format!(
                    "No se pudo leer el contador de identificadores {}: {error}",
                    display_path(&seq_file)
                )));
            }
        };
        let last_id = seq_value.max(servers.iter().map(|server| server.id).max().unwrap_or(0));
        let mut tunnel_registry = tunnel::TunnelRegistry::open(&home);
        let _ = tunnel_registry.reconcile();
        let mut auto_shutdowns = auto_shutdown::load_entries(&home);
        let before_prune = auto_shutdowns.len();
        auto_shutdowns.retain(|id, _| servers.iter().any(|server| server.id == *id));
        if auto_shutdowns.len() != before_prune {
            let _ = auto_shutdown::persist_entries(&home, &auto_shutdowns);
        }
        Ok(Self {
            home,
            servers,
            last_id,
            message_seq: 0,
            jobs: HashMap::new(),
            messages: HashMap::new(),
            startup_logs: HashMap::new(),
            tunnels: Arc::new(Mutex::new(tunnel_registry)),
            move_sources: Vec::new(),
            auto_shutdowns,
            auto_shutdown_inflight: BTreeSet::new(),
            rcon_health: HashMap::new(),
            rcon_check_inflight: BTreeSet::new(),
        })
    }

    fn pid_path(&self, id: u64) -> PathBuf {
        self.home.join(format!("{id}.pid"))
    }
    fn recorded_pid(&self, server: &Server) -> Option<u32> {
        fs::read_to_string(self.pid_path(server.id))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    pub(crate) fn pid(&self, server: &Server) -> Option<u32> {
        let pid = self.recorded_pid(server)?;
        process::server_process(pid, &server.executable()).then_some(pid)
    }

    fn persist_servers(&self, servers: &[Server]) -> Result<()> {
        write_json(
            &self.home.join("servers.json"),
            &serde_json::to_value(servers)?,
        )
    }

    fn register(&mut self, server: Server) -> Result<Value> {
        let mut next = self.servers.clone();
        next.push(server.clone());
        self.persist_servers(&next)?;
        self.servers = next;
        Ok(json!({"id":server.id}))
    }

    pub fn mark_prepared(&mut self, id: u64) -> Result<()> {
        if !self
            .servers
            .iter()
            .any(|server| server.id == id && server.setup_pending)
        {
            return Ok(());
        }
        let mut next = self.servers.clone();
        if let Some(entry) = next.iter_mut().find(|server| server.id == id) {
            entry.setup_pending = false;
        }
        self.persist_servers(&next)?;
        self.servers = next;
        Ok(())
    }

    fn allocate_id(&mut self) -> Result<u64> {
        let current = self.last_id.max(
            self.servers
                .iter()
                .map(|server| server.id)
                .max()
                .unwrap_or(0),
        );
        let next = current
            .checked_add(1)
            .ok_or_else(|| invalid("No se pudo reservar un identificador para el servidor."))?;
        // Persist the high-water mark before the registry: a later failure may skip an id,
        // but an id is never reused for another server.
        write_atomic(
            &self.home.join("server-id-seq"),
            next.to_string().as_bytes(),
        )?;
        self.last_id = next;
        Ok(next)
    }

    fn clean_volatile(&mut self, id: u64, keep_job: bool) {
        if let Ok(mut tunnels) = self.tunnels.lock() {
            tunnels.remove_config_for_retired(id);
        }
        if !keep_job {
            self.jobs.remove(&id);
        }
        self.messages.remove(&id);
        self.startup_logs.remove(&id);
        self.auto_shutdown_inflight.remove(&id);
        self.rcon_health.remove(&id);
        self.rcon_check_inflight.remove(&id);
        if self.auto_shutdowns.remove(&id).is_some() {
            let _ = auto_shutdown::persist_entries(&self.home, &self.auto_shutdowns);
        }
        let _ = fs::remove_file(self.home.join(format!("{id}.pid")));
        let _ = fs::remove_file(self.home.join(format!("{id}.items-session")));
    }

    fn unregister_server(&mut self, id: u64, keep_job: bool) -> Result<()> {
        let mut next = self.servers.clone();
        let before = next.len();
        next.retain(|server| server.id != id);
        if next.len() == before {
            return Err(invalid("No existe ese servidor."));
        }
        // Persist the high-water mark first even for legacy profiles that lacked server-id-seq,
        // so retiring the highest id and restarting never recycles an id.
        let high_water = self
            .last_id
            .max(next.iter().map(|server| server.id).max().unwrap_or(0));
        write_atomic(
            &self.home.join("server-id-seq"),
            high_water.to_string().as_bytes(),
        )?;
        self.last_id = high_water;
        self.persist_servers(&next)?;
        self.servers = next;
        self.clean_volatile(id, keep_job);
        Ok(())
    }

    pub fn begin_job(&mut self, job: &Job) {
        // A manual job (stop, restart, install, etc.) supersedes any pending auto-shutdown.
        if self.auto_shutdowns.remove(&job.id()).is_some() {
            let _ = auto_shutdown::persist_entries(&self.home, &self.auto_shutdowns);
        }
        self.rcon_health.remove(&job.id());
        self.jobs.insert(
            job.id(),
            ActiveJob {
                label: job.label(),
                steamcmd: job.is_steamcmd(),
                move_job: false,
            },
        );
        self.messages.remove(&job.id());
    }

    pub fn update_job_phase(&mut self, id: u64, phase: &str) {
        if let Some(job) = self.jobs.get_mut(&id) {
            job.label.clear();
            job.label.push_str(phase);
        }
    }

    pub fn set_message(&mut self, id: u64, text: impl Into<String>, kind: &'static str) {
        self.message_seq = self.message_seq.wrapping_add(1);
        self.messages.insert(
            id,
            ServerMessage {
                text: text.into(),
                kind,
                seq: self.message_seq,
            },
        );
    }

    pub fn finish_job(&mut self, id: u64, result: Result<(String, bool)>) {
        let steamcmd = self.jobs.get(&id).is_some_and(|job| job.steamcmd);
        let (message, kind) = match result {
            Ok((text, warning)) => {
                if steamcmd {
                    match self.mark_prepared(id) {
                        Ok(()) => (text, if warning { "warning" } else { "success" }),
                        Err(error) => (
                            format!(
                                "Error: la preparación terminó pero no se pudo guardar su estado: {error}"
                            ),
                            "error",
                        ),
                    }
                } else {
                    (text, if warning { "warning" } else { "success" })
                }
            }
            Err(error) => (format!("Error: {error}"), "error"),
        };
        if message.is_empty() {
            self.messages.remove(&id);
        } else {
            self.set_message(id, message, kind);
        }
        self.jobs.remove(&id);
    }

    pub fn fail_job_spawn(&mut self, id: u64, error: &io::Error) {
        self.jobs.remove(&id);
        self.set_message(
            id,
            format!(
                "Error: no se pudo iniciar la preparación en segundo plano ({error}). Usá Reintentar instalación con SteamCMD."
            ),
            "error",
        );
    }

    fn ports_conflict(&self, except: Option<u64>, port: u16, query: u16) -> bool {
        self.servers
            .iter()
            .filter(|server| Some(server.id) != except)
            .any(|server| {
                let steam_busy = self.jobs.get(&server.id).is_some_and(|job| job.steamcmd);
                let config = server.host_lenient(steam_busy);
                ["Port", "QueryPort"].iter().any(|key| {
                    config[key]
                        .as_u64()
                        .is_some_and(|value| value == u64::from(port) || value == u64::from(query))
                })
            })
    }

    pub fn server(&self, id: u64) -> Result<Server> {
        self.servers
            .iter()
            .find(|server| server.id == id)
            .cloned()
            .ok_or_else(|| invalid("No existe ese servidor."))
    }

    pub(crate) fn idle(&self, server: &Server) -> Result<()> {
        if self.jobs.contains_key(&server.id) {
            return Err(invalid("Ya hay una operación en curso."));
        }
        Ok(())
    }

    fn stopped(&self, server: &Server) -> Result<()> {
        self.idle(server)?;
        if self.pid(server).is_some() || process::external_server(&server.executable())? {
            return Err(invalid("Detené esta instancia antes de continuar."));
        }
        Ok(())
    }
}
