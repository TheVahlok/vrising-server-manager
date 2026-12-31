use crate::{auto_shutdown, items, players, process, rcon, steamcmd, tunnel, world_settings};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    net::{TcpListener, UdpSocket},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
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

    fn validate_managed_root(&self, server: &Server) -> Result<()> {
        if !server.managed {
            return Err(invalid(
                "Las carpetas de una instalación importada no se borran desde el gestor.",
            ));
        }
        let folder_name = format!("server-{}", server.id);
        if server.root.file_name().and_then(|name| name.to_str()) != Some(folder_name.as_str())
            || server.data != server.root.join("save-data")
        {
            return Err(invalid(format!(
                "Las rutas de la instancia no tienen la forma esperada ({folder_name} con save-data propio); no se borró ningún archivo."
            )));
        }
        let parent = server
            .root
            .parent()
            .ok_or_else(|| invalid("Carpeta origen sin carpeta padre."))?;
        reparse_free_dir(parent, true)?;
        reparse_free_dir(&server.root, true)?;
        reparse_free_dir(&server.data, false)?;

        let default_root = self.home.join("servers").join(&folder_name);
        if server.root == default_root {
            // Legacy/default layout rule (valid without marker for pre-existing default servers).
            reparse_free_dir(&self.home.join("servers"), true)?;
            let canonical_root = clean_canonical(&server.root)?;
            let canonical_servers = clean_canonical(&self.home.join("servers"))?;
            if canonical_root.parent() != Some(canonical_servers.as_path()) {
                return Err(invalid(
                    "La carpeta de instalación no coincide con la ubicación predeterminada del gestor.",
                ));
            }
        } else {
            // Custom base folder: require our exact ownership marker for this instance id.
            let marker_path = server.root.join(MANAGED_MARKER);
            let meta = fs::symlink_metadata(&marker_path).map_err(|_| {
                invalid(
                    "La subcarpeta personalizada no tiene marcador de instancia del gestor; no se borra automáticamente.",
                )
            })?;
            if !meta.is_file()
                || meta.file_type().is_symlink()
                || meta.file_attributes() & 0x400 != 0
            {
                return Err(invalid(
                    "El marcador de instancia no es un archivo regular.",
                ));
            }
            let marker = read_json(&marker_path)?;
            if marker["format"] != MARKER_FORMAT
                || marker["instanceId"].as_u64() != Some(server.id)
                || marker["version"] != 1
            {
                return Err(invalid(
                    "El marcador de instancia no corresponde a esta instancia; no se borra.",
                ));
            }
        }
        self.ensure_no_other_overlap(
            server.id,
            &server.root,
            &server.data,
            "la carpeta de la instancia",
        )
    }

    fn ensure_no_other_overlap(
        &self,
        except_id: u64,
        root: &Path,
        data: &Path,
        label: &str,
    ) -> Result<()> {
        let target_root = comparable_components(root);
        let target_data = comparable_components(data);
        for other in self.servers.iter().filter(|other| other.id != except_id) {
            let other_root = comparable_components(&other.root);
            let other_data = comparable_components(&other.data);
            if components_overlap(&target_root, &other_root)
                || components_overlap(&target_root, &other_data)
                || components_overlap(&target_data, &other_root)
                || components_overlap(&target_data, &other_data)
            {
                return Err(invalid(format!(
                    "{label} se superpone con instalación o datos de otra instancia registrada."
                )));
            }
        }
        Ok(())
    }

    fn validate_reserved_target(&self, root: &Path, data: &Path) -> Result<()> {
        let root_comps = comparable_components(root);
        let data_comps = comparable_components(data);
        for reserved in [
            self.home.join("backups"),
            self.home.join("steamcmd"),
            self.home.join("WebView2"),
            self.home.join("staging-delete"),
        ] {
            let reserved_comps = comparable_components(&reserved);
            if components_overlap(&root_comps, &reserved_comps)
                || components_overlap(&data_comps, &reserved_comps)
            {
                return Err(invalid(format!(
                    "El destino coincide o se superpone con la carpeta reservada {}.",
                    display_path(&reserved)
                )));
            }
        }
        Ok(())
    }

    fn validate_move_target(
        &self,
        server: &Server,
        new_root: &Path,
        new_data: &Path,
    ) -> Result<()> {
        if has_staging_component(new_root) || has_staging_component(new_data) {
            return Err(invalid(
                "El destino coincide con un patrón de carpeta temporal reservado.",
            ));
        }
        match fs::symlink_metadata(new_root) {
            Ok(_) => {
                let folder_name = format!("server-{}", server.id);
                return Err(invalid(format!(
                    "La carpeta de destino final ({folder_name}) ya existe; no se fusiona ni sobrescribe nada."
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let new_root_comps = comparable_components(new_root);
        for origin in [&server.root, &server.data] {
            if components_overlap(&new_root_comps, &comparable_components(origin)) {
                return Err(invalid(
                    "El destino no puede ser igual, ancestro o subcarpeta de la carpeta de origen.",
                ));
            }
        }
        self.ensure_no_other_overlap(server.id, new_root, new_data, "La carpeta de destino")?;
        self.validate_reserved_target(new_root, new_data)
    }

    fn staging_base(&self) -> PathBuf {
        self.home.join("staging-delete")
    }

    pub fn end_move_reservation(&mut self, id: u64, source: &Path) {
        // Single place that releases move exclusion and source reservation.
        if self.jobs.get(&id).is_some_and(|job| job.move_job) {
            self.jobs.remove(&id);
        }
        self.move_sources.retain(|path| path != source);
    }

    pub fn prepare_delete(&mut self, id: u64, input: &Value) -> Result<DeleteAction> {
        if input["confirmed"] != true {
            return Err(invalid("Confirmá la eliminación del servidor."));
        }
        let delete_files = input["deleteFiles"] == true;
        let server = self.server(id)?;
        // Rejects jobs on this instance, manager/external running processes and unknown process state.
        self.stopped(&server)?;
        if !delete_files {
            self.unregister_server(id, false)?;
            return Ok(DeleteAction::Done(json!({
                "message": "Servidor retirado del gestor. Sus archivos, la partida y los respaldos se conservaron en disco."
            })));
        }
        self.validate_managed_root(&server)?;
        // Sibling staging under the SAME parent guarantees same-volume atomic rename even for custom bases.
        let parent = clean_canonical(
            server
                .root
                .parent()
                .ok_or_else(|| invalid("Sin carpeta padre."))?,
        )?;
        let staging = parent.join(format!(".vrmanager-delete-{id}-{}", rcon::password()?));
        if fs::symlink_metadata(&staging).is_ok() {
            return Err(invalid(
                "Ya existe una carpeta temporal de eliminación en uso.",
            ));
        }
        // Keep exclusion and close/update protection for the whole staged deletion.
        self.jobs.insert(
            id,
            ActiveJob {
                label: "Eliminando servidor".into(),
                steamcmd: false,
                move_job: false,
            },
        );
        Ok(DeleteAction::Staged {
            id,
            home: self.home.clone(),
            staging,
        })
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
                label: job.label().into(),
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

    pub fn create(&mut self, input: &Value) -> Result<Value> {
        let label = field(input, "name")?.trim();
        if label.is_empty() || label.chars().count() > 100 {
            return Err(invalid("Ingresá un nombre de hasta 100 caracteres."));
        }
        let id = self.allocate_id()?;
        let raw_base = input["baseFolder"].as_str().unwrap_or("").trim();
        let root = if raw_base.is_empty() {
            self.home.join("servers").join(format!("server-{id}"))
        } else {
            let base_input = PathBuf::from(raw_base);
            if has_staging_component(&base_input) {
                return Err(invalid(
                    "La carpeta base no puede ser una carpeta temporal reservada del gestor.",
                ));
            }
            if !base_input.is_absolute() {
                return Err(invalid(
                    "La carpeta base de instalación debe ser una ruta absoluta.",
                ));
            }
            reparse_free_dir(&base_input, true)?;
            let base = clean_canonical(&base_input).map_err(|_| {
                invalid("La carpeta base elegida no existe o no se puede abrir como carpeta.")
            })?;
            let root = base.join(format!("server-{id}"));
            if fs::symlink_metadata(&root).is_ok() {
                return Err(invalid(format!(
                    "Ya existe la subcarpeta server-{id} en la carpeta base elegida; no se mezcla con carpetas existentes."
                )));
            }
            root
        };
        let server = Server {
            id,
            data: root.join("save-data"),
            root,
            label: label.into(),
            managed: true,
            setup_pending: true,
        };
        let mut candidate = 9876u16;
        while self.ports_conflict(None, candidate, candidate + 1)
            || UdpSocket::bind(("0.0.0.0", candidate)).is_err()
            || UdpSocket::bind(("0.0.0.0", candidate + 1)).is_err()
        {
            candidate = candidate
                .checked_add(2)
                .filter(|v| *v < 65535)
                .ok_or_else(|| invalid("No se encontraron dos puertos disponibles."))?;
        }
        let rcon_port = (25575..=26075)
            .find(|port| {
                self.servers.iter().all(|server| {
                    let steam_busy = self.jobs.get(&server.id).is_some_and(|job| job.steamcmd);
                    server.host_lenient(steam_busy)["Rcon"]["Port"].as_u64()
                        != Some(u64::from(*port))
                }) && TcpListener::bind(("127.0.0.1", *port)).is_ok()
            })
            .ok_or_else(|| invalid("No hay puertos libres para el apagado local."))?;
        if !raw_base.is_empty() {
            self.ensure_no_other_overlap(
                id,
                &server.root,
                &server.data,
                "La carpeta de instalación",
            )?;
            self.validate_reserved_target(&server.root, &server.data)?;
        }
        write_json(
            &server.settings(HOST),
            &json!({
                "Name": label, "Port": candidate, "QueryPort": candidate + 1, "SaveName":"world1",
                "MaxConnectedUsers": 20, "GameSettingsPreset":"StandardPvE", "ListOnSteam":false, "ListOnEOS":false,
            "Rcon":{"Enabled":true,"BindAddress":"127.0.0.1","Port":rcon_port,"Password":rcon::password()?}
            }),
        )?;
        write_managed_marker(&server.root, id)?;
        self.register(server)
    }

    pub fn import(&mut self, input: &Value) -> Result<Value> {
        let root = fs::canonicalize(field(input, "root")?.trim())
            .map_err(|_| invalid("La carpeta del servidor no existe."))?;
        if !root.join("VRisingServer.exe").is_file() {
            return Err(invalid("La carpeta debe contener VRisingServer.exe."));
        }
        let raw_data = field(input, "data")?.trim();
        let data = fs::canonicalize(if raw_data.is_empty() {
            root.join("save-data")
        } else {
            PathBuf::from(raw_data)
        })
        .map_err(|_| invalid("Indicá la carpeta de datos existente del servidor."))?;
        if has_staging_component(&root) || has_staging_component(&data) {
            return Err(invalid(
                "No se pueden importar carpetas temporales de traslado o eliminación.",
            ));
        }
        for source in &self.move_sources {
            if components_overlap(
                &comparable_components(&root),
                &comparable_components(source),
            ) || components_overlap(
                &comparable_components(&data),
                &comparable_components(source),
            ) {
                return Err(invalid(
                    "La carpeta origen de un traslado está pendiente de limpieza; esperá a que termine.",
                ));
            }
        }
        let staging_base = comparable_components(&self.staging_base());
        if is_component_prefix(&staging_base, &comparable_components(&root))
            || is_component_prefix(&staging_base, &comparable_components(&data))
        {
            return Err(invalid(
                "No se pueden importar carpetas temporales de eliminación del gestor.",
            ));
        }
        if self
            .servers
            .iter()
            .any(|server| same_path(&server.root, &root) || same_path(&server.data, &data))
        {
            return Err(invalid(
                "Esa instalación o carpeta de datos ya está registrada.",
            ));
        }
        let id = self.allocate_id()?;
        let mut server = Server {
            id,
            root,
            data,
            label: "Servidor importado".into(),
            managed: false,
            setup_pending: false,
        };
        if let Some(label) = server.config(HOST)?.get("Name").and_then(Value::as_str) {
            server.label = label.into();
        }
        self.register(server)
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

    fn world_overlay(&self, server: &Server, host: &Value) -> Result<Value> {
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

    fn effective_world(&self, server: &Server, host: &Value, overlay: Value) -> Result<Value> {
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

    fn save_world(&self, server: &Server, request: &Value) -> Result<()> {
        let mut host = server.config(HOST)?;
        let preset = host["GameSettingsPreset"].as_str().unwrap_or("");
        let difficulty = host["GameDifficultyPreset"].as_str().unwrap_or("");
        if request["preset"].as_str() != Some(preset)
            || request["difficulty"].as_str() != Some(difficulty)
        {
            return Err(invalid("El preajuste cambió. Volvé a cargar el servidor."));
        }
        let converting = !preset.is_empty() || !difficulty.is_empty();
        if converting && (!server.defaults(GAME).is_file() || request["customize"] != true) {
            return Err(invalid(
                "Confirmá el cambio a reglas personalizadas antes de guardar.",
            ));
        }
        let overlay = self.world_overlay(server, &host)?;
        let effective = self.effective_world(server, &host, overlay.clone())?;
        let path = server.settings(GAME);
        let previous = if path.is_file() {
            Some(fs::read(&path)?)
        } else {
            None
        };
        let mut rules = if previous.is_some() {
            read_json(&path)?
        } else {
            json!({})
        };
        if converting {
            let mut converted = effective.clone();
            world_settings::preserve_advanced(&mut converted, rules, &overlay);
            rules = converted;
        }
        world_settings::apply_patch(&effective, &mut rules, &request["changes"])?;
        if converting && let Some(previous) = &previous {
            let backup = path.with_extension(format!("antes-de-personalizar-{}.bak", stamp()));
            write_atomic(&backup, previous)?;
        }
        write_json(&path, &rules)?;
        if converting {
            host["GameSettingsPreset"] = json!("");
            host["GameDifficultyPreset"] = json!("");
            if let Err(error) = write_json(&server.settings(HOST), &host) {
                if let Some(previous) = &previous {
                    write_atomic(&path, previous)?;
                } else {
                    fs::remove_file(&path)?;
                }
                return Err(error);
            }
        }
        Ok(())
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
        let delivery = if busy || state == "unknown" || !server.executable().is_file() {
            "unavailable"
        } else if server.setup_pending {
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

    pub fn save(&mut self, id: u64, request: &Value) -> Result<Value> {
        let server = self.server(id)?;
        let kind = field(request, "kind")?;
        let during_install = match self.jobs.get(&id) {
            Some(job) if job.steamcmd => {
                if kind != "host" {
                    return Err(invalid(
                        "Esperá a que termine la instalación para guardar las reglas del mundo.",
                    ));
                }
                true
            }
            Some(_) => return Err(invalid("Ya hay una operación en curso.")),
            None => false,
        };
        match kind {
            "host" => {
                // During SteamCMD runs, only read our atomically written settings file so a
                // partially written default from Steam is never parsed under the manager lock.
                let mut host = if during_install {
                    read_json(&server.settings(HOST)).unwrap_or_default()
                } else {
                    server.config(HOST)?
                };
                let values = request["value"]
                    .as_object()
                    .ok_or_else(|| invalid("Configuración inválida."))?;
                let name = values
                    .get("Name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if name.is_empty() || name.chars().count() > 100 {
                    return Err(invalid("Ingresá un nombre de hasta 100 caracteres."));
                }
                let port = number(values.get("Port"), 1, 65535, "Puerto de juego")?;
                let query = number(values.get("QueryPort"), 1, 65535, "Puerto de consulta")?;
                if port == query || self.ports_conflict(Some(id), port, query) {
                    return Err(invalid(
                        "Los puertos deben ser distintos y quedar libres respecto a las otras instancias.",
                    ));
                }
                let max = number(
                    values.get("MaxConnectedUsers"),
                    1,
                    128,
                    "Máximo de jugadores",
                )?;
                let preset = values
                    .get("GameSettingsPreset")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !preset
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    return Err(invalid("Nombre de preset inválido."));
                }
                for (key, value) in [
                    ("Name", json!(name)),
                    ("Port", json!(port)),
                    ("QueryPort", json!(query)),
                    ("MaxConnectedUsers", json!(max)),
                    ("GameSettingsPreset", json!(preset)),
                    (
                        "Password",
                        json!(values.get("Password").and_then(Value::as_str).unwrap_or("")),
                    ),
                    (
                        "ListOnSteam",
                        json!(
                            values
                                .get("ListOnSteam")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                        ),
                    ),
                    (
                        "ListOnEOS",
                        json!(
                            values
                                .get("ListOnEOS")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                        ),
                    ),
                ] {
                    host[key] = value;
                }
                write_json(&server.settings(HOST), &host)?;
            }
            "game" => self.save_world(&server, request)?,
            _ => return Err(invalid("Configuración desconocida.")),
        }
        let running = self.pid(&server).is_some()
            || process::external_server(&server.executable()).unwrap_or(false);
        Ok(json!({"message": if running {
            "Guardado. Reiniciá el servidor para aplicar la configuración."
        } else {
            "Guardado. Se aplicará en el próximo inicio del servidor."
        }}))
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

    fn commit_move_registry(
        &mut self,
        id: u64,
        new_root: PathBuf,
        new_data: PathBuf,
        updated_tunnel: &Option<tunnel::TunnelConfig>,
    ) -> Result<()> {
        let mut next_servers = self.servers.clone();
        let entry = next_servers
            .iter_mut()
            .find(|server| server.id == id)
            .ok_or_else(|| invalid("No existe ese servidor."))?;
        entry.root = new_root;
        entry.data = new_data;

        let mut tunnels = self
            .tunnels
            .lock()
            .map_err(|_| invalid("Estado de túnel no disponible."))?;
        let old_cfg_map = tunnels.configs_map();
        let mut next_cfg_map = old_cfg_map.clone();
        if let Some(config) = updated_tunnel {
            next_cfg_map.insert(id, config.clone());
        }
        let configs_changed = next_cfg_map != old_cfg_map;
        if configs_changed {
            let old_cfg_bytes = serde_json::to_vec_pretty(&old_cfg_map)?;
            write_atomic(
                &self.home.join("tunnel-config.json"),
                &serde_json::to_vec_pretty(&next_cfg_map)?,
            )?;
            if let Err(registry_error) = self.persist_servers(&next_servers) {
                let restore = write_atomic(&self.home.join("tunnel-config.json"), &old_cfg_bytes);
                return match restore {
                    Ok(()) => Err(invalid(format!(
                        "No se pudo guardar servers.json; se restauró la configuración anterior del túnel. ({registry_error})"
                    ))),
                    Err(restore_error) => Err(invalid(format!(
                        "Falló el registro del traslado y la restauración de tunnel-config.json ({restore_error}); revisá ambos archivos. ({registry_error})"
                    ))),
                };
            }
        } else {
            self.persist_servers(&next_servers)?;
        }
        self.servers = next_servers;
        if configs_changed {
            tunnels.replace_configs_memory(next_cfg_map);
        }
        drop(tunnels);
        Ok(())
    }

    pub fn prepare_move(&mut self, id: u64, input: &Value) -> Result<MoveAction> {
        if input["confirmed"] != true {
            return Err(invalid("Confirmá el traslado de la instalación."));
        }
        let server = self.server(id)?;
        // idle (no jobs) + stopped locally + not running externally + known external state.
        self.stopped(&server)?;
        if server.managed && server.data != server.root.join("save-data") {
            return Err(invalid(
                "Los datos de esta instancia administrada no están en save-data dentro de su carpeta; no se mueve automáticamente.",
            ));
        }
        reparse_free_dir(&server.root, true)?;
        reparse_free_dir(&server.data, false)?;
        if let Some(parent) = server.root.parent() {
            reparse_free_dir(parent, true)?;
        }

        let raw_base = input["baseFolder"].as_str().unwrap_or("").trim();
        let base_input = PathBuf::from(raw_base);
        if raw_base.is_empty() || !base_input.is_absolute() {
            return Err(invalid(format!(
                "Indicá una carpeta base de destino absoluta (se creará dentro la subcarpeta server-{}).",
                server.id
            )));
        }
        if has_staging_component(&base_input) {
            return Err(invalid(
                "No se puede usar una carpeta temporal de traslado o eliminación como destino.",
            ));
        }
        reparse_free_dir(&base_input, true)?;
        let base = clean_canonical(&base_input).map_err(|_| {
            invalid("La carpeta base de destino no existe o no es una carpeta accesible.")
        })?;
        let new_root = base.join(format!("server-{}", server.id));
        let relative_data = relative_path_inside(&server.data, &server.root);
        let new_data = match relative_data {
            Some(relative) if relative.as_os_str().is_empty() => new_root.clone(),
            Some(relative) => new_root.join(relative),
            None => server.data.clone(), // Imported external data stays in place and linked.
        };
        self.validate_move_target(&server, &new_root, &new_data)?;

        let updated_tunnel_config = {
            let tunnels = self
                .tunnels
                .lock()
                .map_err(|_| invalid("Estado de túnel no disponible."))?;
            let cfg = tunnels.config(id);
            if cfg.executable.trim().is_empty() {
                None
            } else {
                relative_path_inside(Path::new(&cfg.executable), &server.root).map(|relative| {
                    let mut next = cfg;
                    next.executable = display_path(&new_root.join(relative));
                    next
                })
            }
        };

        let origin_parent = server
            .root
            .parent()
            .ok_or_else(|| invalid("La carpeta origen no tiene carpeta padre."))?;
        let origin_base = clean_canonical(origin_parent)?;
        let same_drive = base
            .components()
            .next()
            .zip(origin_base.components().next())
            .is_some_and(|(a, b)| {
                a.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
            });

        // Reserve per-instance exclusion and block close/self-update for the whole move.
        if !self.move_sources.contains(&server.root) {
            self.move_sources.push(server.root.clone());
        }
        self.jobs.insert(
            id,
            ActiveJob {
                label: "Moviendo instalación".into(),
                steamcmd: false,
                move_job: true,
            },
        );
        Ok(MoveAction {
            id,
            home: self.home.clone(),
            old_root: server.root,
            old_data: server.data,
            base,
            new_root,
            new_data,
            managed: server.managed,
            updated_tunnel_config,
            same_drive,
        })
    }

    pub fn install_job(&self, id: u64) -> Result<Job> {
        let server = self.server(id)?;
        Ok(Job::for_install(
            server,
            self.home.clone(),
            self.tunnels.clone(),
        ))
    }

    pub fn action(&self, id: u64, operation: &str, restart_confirmed: bool) -> Result<Job> {
        let server = self.server(id)?;
        self.idle(&server)?;
        if server.setup_pending {
            match operation {
                "start" | "restart" => {
                    return Err(invalid(
                        "La preparación inicial todavía no está completa. Esperá su avance o usá Reintentar instalación con SteamCMD.",
                    ));
                }
                "enable-items" => {
                    return Err(invalid(
                        "Completá la instalación con SteamCMD antes de preparar complementos.",
                    ));
                }
                _ => {}
            }
        }
        let managed_pid = self.pid(&server);
        match operation {
            "enable-items" if managed_pid.is_none() => self.stopped(&server)?,
            "enable-items" if !restart_confirmed => {
                return Err(invalid("Confirmá el reinicio antes de continuar."));
            }
            "enable-items" => {}
            "start" | "install" | "backup" => self.stopped(&server)?,
            "stop" | "restart" => {}
            _ => return Err(invalid("Operación desconocida.")),
        }
        if operation == "install" && !server.managed {
            return Err(invalid(
                "Actualizá las instalaciones importadas con la herramienta que las instaló.",
            ));
        }
        let pid = if matches!(operation, "stop" | "restart") {
            Some(
                self.pid(&server)
                    .ok_or_else(|| invalid("Esta instancia no está iniciada desde el panel."))?,
            )
        } else if operation == "enable-items" {
            managed_pid
        } else {
            None
        };
        if matches!(operation, "start" | "restart")
            || (operation == "enable-items" && pid.is_some())
        {
            let host = server.config(HOST)?;
            let port = number(host.get("Port"), 1, 65535, "Puerto de juego")?;
            let query = number(host.get("QueryPort"), 1, 65535, "Puerto de consulta")?;
            if port == query || self.ports_conflict(Some(id), port, query) {
                return Err(invalid(
                    "Hay puertos repetidos. Revisá la configuración de las instancias.",
                ));
            }
        }
        Ok(Job {
            server,
            home: self.home.clone(),
            operation: operation.into(),
            pid,
            tunnels: self.tunnels.clone(),
        })
    }
}

pub struct MoveAction {
    id: u64,
    home: PathBuf,
    old_root: PathBuf,
    old_data: PathBuf,
    base: PathBuf,
    new_root: PathBuf,
    new_data: PathBuf,
    managed: bool,
    updated_tunnel_config: Option<tunnel::TunnelConfig>,
    same_drive: bool,
}

impl MoveAction {
    fn verify_context(
        &self,
        manager: &Manager,
        server: &Server,
        require_new_missing: bool,
    ) -> Result<()> {
        if server.root != self.old_root || server.data != self.old_data {
            return Err(invalid(
                "Las rutas de la instancia cambiaron durante el traslado.",
            ));
        }
        if running_now(&self.home, server) {
            return Err(invalid(
                "La instancia está activa o se inició durante el traslado.",
            ));
        }
        if require_new_missing {
            manager.validate_move_target(server, &self.new_root, &self.new_data)
        } else {
            manager.ensure_no_other_overlap(self.id, &self.new_root, &self.new_data, "El destino")
        }
    }

    // Exclusion (jobs + move_sources) is released ONLY by end_move_reservation at API boundary.
    pub fn run(&self, state: &Arc<Mutex<Manager>>) -> Result<Value> {
        let mut value = self.run_inner(state)?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert(
                "tunnelExeChanged".into(),
                self.updated_tunnel_config.is_some().into(),
            );
            obj.insert(
                "tunnelClientExe".into(),
                self.updated_tunnel_config
                    .as_ref()
                    .map(|cfg| json!(cfg.executable))
                    .unwrap_or(Value::Null),
            );
        }
        Ok(value)
    }

    fn run_inner(&self, state: &Arc<Mutex<Manager>>) -> Result<Value> {
        if self.same_drive {
            if let Some(done) = self.try_same_volume(state)? {
                return Ok(done);
            }
        }
        self.cross_volume_move(state)
    }

    fn try_same_volume(&self, state: &Arc<Mutex<Manager>>) -> Result<Option<Value>> {
        let mut manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
        let outcome = (|| -> Result<bool> {
            let server = manager.server(self.id)?;
            self.verify_context(&manager, &server, true)?;
            match fs::rename(&self.old_root, &self.new_root) {
                Ok(()) => Ok(true),
                Err(error) if error.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE) => Ok(false),
                Err(error) => Err(invalid(format!(
                    "Windows no pudo mover la carpeta de instalación: {error}. No se movió ningún archivo."
                ))),
            }
        })();
        let renamed = match outcome {
            Ok(true) => true,
            Ok(false) => return Ok(None), // Cross-volume mount point: use verified copy path, keep job.
            Err(error) => {
                manager.set_message(self.id, format!("Error: {error}"), "error");
                return Err(error);
            }
        };
        if !renamed {
            return Ok(None);
        }
        let commit = (|| -> Result<()> {
            if self.managed {
                write_managed_marker(&self.new_root, self.id)?;
            }
            manager.commit_move_registry(
                self.id,
                self.new_root.clone(),
                self.new_data.clone(),
                &self.updated_tunnel_config,
            )
        })();
        match commit {
            Ok(()) => {
                let mut message = format!(
                    "Instalación movida a {}. Configuración, partida, ID, complementos, logs y respaldos se conservaron.",
                    display_path(&self.new_root)
                );
                if self.old_data == self.new_data && !self.managed {
                    message.push_str(&format!(
                        " La carpeta de datos externa sigue en {}.",
                        display_path(&self.new_data)
                    ));
                }
                if self.updated_tunnel_config.is_some() {
                    message.push_str(" También se ajustó la ruta del cliente de túnel que estaba dentro de la instalación.");
                }
                Ok(Some(json!({"warning": false, "message": message})))
            }
            Err(error) => {
                let rollback = fs::rename(&self.new_root, &self.old_root);
                match rollback {
                    Ok(()) => {
                        manager.set_message(
                            self.id,
                            format!("Error: el traslado se canceló y la instalación sigue en su lugar original ({error})."),
                            "error",
                        );
                        Err(invalid(format!(
                            "No se pudo guardar el traslado en el registro; se revirtió el movimiento y la instalación sigue intacta en su ubicación original. ({error})"
                        )))
                    }
                    Err(rollback_error) => {
                        let detail = format!(
                            "Error: no se pudo guardar el traslado ni revertir la carpeta. Los archivos quedaron sin borrar en {} (error al revertir: {rollback_error}).",
                            display_path(&self.new_root)
                        );
                        manager.set_message(self.id, detail.clone(), "error");
                        Err(invalid(format!("{detail} ({error})")))
                    }
                }
            }
        }
    }

    fn cross_volume_move(&self, state: &Arc<Mutex<Manager>>) -> Result<Value> {
        {
            let mut manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
            if !manager.jobs.contains_key(&self.id) {
                if !manager.move_sources.contains(&self.old_root) {
                    manager.move_sources.push(self.old_root.clone());
                }
                manager.jobs.insert(
                    self.id,
                    ActiveJob {
                        label: "Moviendo instalación".into(),
                        steamcmd: false,
                        move_job: true,
                    },
                );
            }
            manager.update_job_phase(self.id, "Moviendo instalación: copiando archivos…");
        }

        let staging = self
            .base
            .join(format!(".vrmanager-move-{}-{}", self.id, rcon::password()?));
        let staging_name = staging
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let cleanup_staging = || {
            remove_verified_child_folder(&self.base, &staging, &staging_name, ".vrmanager-move-")
        };
        let abort_copy = |error: String, state: &Arc<Mutex<Manager>>| {
            let cleanup = cleanup_staging(); // Recursive cleanup outside manager lock.
            if let Ok(mut manager) = state.lock() {
                manager.set_message(self.id, format!("Error: {error}"), "error");
            }
            match cleanup {
                Ok(()) => invalid(format!(
                    "No se completó el traslado en otra unidad; la instalación original sigue intacta en {}. ({error})",
                    display_path(&self.old_root)
                )),
                Err(clean_error) => invalid(format!(
                    "No se completó el traslado; el origen sigue intacto en {} pero quedó copia parcial en {} ({clean_error}). ({error})",
                    display_path(&self.old_root),
                    display_path(&staging)
                )),
            }
        };

        if let Err(error) = copy_tree(&self.old_root, &staging) {
            return Err(abort_copy(format!("{error}"), state));
        }
        let verified = (|| -> Result<()> {
            verify_tree_identical(&self.old_root, &staging)?;
            if self.managed {
                write_managed_marker(&staging, self.id)?;
            }
            Ok(())
        })();
        if let Err(error) = verified {
            return Err(abort_copy(format!("{error}"), state));
        }

        // Publish staging -> new_root and commit registry in ONE manager lock so no import can
        // race between publication and commit. Rollback rename also happens inside the lock.
        enum PublishResult {
            Committed,
            RolledBack(String),
            KeptCopy(String),
        }
        let publish = {
            let mut manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
            manager.update_job_phase(self.id, "Moviendo instalación: activando carpeta destino…");
            let step = (|| -> Result<PublishResult> {
                let server = manager.server(self.id)?;
                self.verify_context(&manager, &server, true)?;
                fs::rename(&staging, &self.new_root).map_err(|error| {
                    invalid(format!(
                        "No se pudo publicar la carpeta copiada como destino final ({error}). El origen sigue intacto."
                    ))
                })?;
                match manager.commit_move_registry(
                    self.id,
                    self.new_root.clone(),
                    self.new_data.clone(),
                    &self.updated_tunnel_config,
                ) {
                    Ok(()) => Ok(PublishResult::Committed),
                    Err(error) => match fs::rename(&self.new_root, &staging) {
                        Ok(()) => Ok(PublishResult::RolledBack(error.to_string())),
                        Err(rb) => Ok(PublishResult::KeptCopy(format!(
                            "error de registro: {error}; error al revertir a staging: {rb}"
                        ))),
                    },
                }
            })();
            match step {
                Ok(result) => {
                    if let PublishResult::Committed = result {
                        manager.update_job_phase(
                            self.id,
                            "Moviendo instalación: verificando origen anterior…",
                        );
                    }
                    result
                }
                Err(error) => PublishResult::RolledBack(error.to_string()),
            }
        };
        let failure_message = match publish {
            PublishResult::Committed => None,
            PublishResult::RolledBack(error) => {
                // Only ever clean the verified staging folder, NEVER new_root.
                let clean = remove_verified_child_folder(
                    &self.base,
                    &staging,
                    &staging_name,
                    ".vrmanager-move-",
                );
                if let Ok(mut manager) = state.lock() {
                    manager.set_message(
                        self.id,
                        format!("Error: traslado cancelado; el origen sigue intacto ({error})."),
                        "error",
                    );
                }
                Some(match clean {
                    Ok(()) => invalid(format!(
                        "No se completó el traslado; la instalación original quedó intacta en {}. ({error})",
                        display_path(&self.old_root)
                    )),
                    Err(clean_error) => invalid(format!(
                        "La instalación original quedó intacta en {} y la copia temporal quedó en {} ({clean_error}). ({error})",
                        display_path(&self.old_root),
                        display_path(&staging)
                    )),
                })
            }
            PublishResult::KeptCopy(detail) => {
                if let Ok(mut manager) = state.lock() {
                    manager.set_message(
                        self.id,
                        format!("Error: la instalación original sigue registrada; copia completa en {}.", display_path(&self.new_root)),
                        "error",
                    );
                }
                Some(invalid(format!(
                    "No se pudo confirmar el traslado; la instalación original sigue intacta en {} y una copia completa quedó conservada en {} ({detail}).",
                    display_path(&self.old_root),
                    display_path(&self.new_root)
                )))
            }
        };
        if let Some(error) = failure_message {
            return Err(error);
        }

        // Reserve old_root for cleanup by renaming to sibling staging under lock, ONLY if it is still
        // the expected tree and the server is not running there. Never delete under manager lock.
        let source_reservation = {
            let manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
            let proof = Server {
                id: self.id,
                root: self.old_root.clone(),
                data: self.old_data.clone(),
                label: String::new(),
                managed: self.managed,
                setup_pending: false,
            };
            (|| -> Result<(PathBuf, PathBuf, String)> {
                if self.old_root == self.new_root || running_now(&self.home, &proof) {
                    return Err(invalid("La instancia está activa en la carpeta origen.").into());
                }
                reparse_free_dir(&self.old_root, true)?;
                let parent = self
                    .old_root
                    .parent()
                    .ok_or_else(|| invalid("Origen sin carpeta padre."))?;
                reparse_free_dir(parent, true)?;
                manager.ensure_no_other_overlap(
                    self.id,
                    &self.old_root,
                    &self.old_data,
                    "La carpeta origen",
                )?;
                if self.managed {
                    manager.validate_managed_root(&proof)?;
                }
                let clean_parent = clean_canonical(parent)?;
                let staging_name =
                    format!(".vrmanager-delete-{}-src-{}", self.id, rcon::password()?);
                let source_staging = clean_parent.join(&staging_name);
                match fs::symlink_metadata(&source_staging) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    _ => return Err(invalid("Ya existe la carpeta temporal de origen.").into()),
                }
                fs::rename(&self.old_root, &source_staging)?;
                Ok((source_staging, clean_parent, staging_name))
            })()
        };

        let (source_staging, clean_parent, source_staging_name) = match source_reservation {
            Ok(paths) => paths,
            Err(reason) => {
                return Ok(json!({
                    "warning": true,
                    "message": format!(
                        "La instalación ya está movida a {} y registrada, pero el origen anterior se conservó sin borrar en {} por precaución ({reason}). Revisá esa carpeta antes de borrarla manualmente.",
                        display_path(&self.new_root), display_path(&self.old_root)
                    )
                }));
            }
        };

        // Outside manager lock: verify source tree did not diverge from destination before deleting it.
        if let Err(diverged) = verify_tree_identical(&source_staging, &self.new_root) {
            return Ok(json!({
                "warning": true,
                "message": format!(
                    "La instalación ya está movida a {}, pero el origen cambió o no pudo verificarse durante la copia. Se conservó intacto en {} para que revises o recuperes lo diferente ({diverged}).",
                    display_path(&self.new_root), display_path(&source_staging)
                )
            }));
        }
        match remove_verified_child_folder(
            &clean_parent,
            &source_staging,
            &source_staging_name,
            ".vrmanager-delete-",
        ) {
            Ok(()) => {
                let mut message = format!(
                    "Instalación movida a {}. Configuración, partida, ID, complementos, logs y respaldos se conservaron.",
                    display_path(&self.new_root)
                );
                if !self.managed && self.old_data == self.new_data {
                    message.push_str(&format!(
                        " La carpeta de datos externa sigue en {}.",
                        display_path(&self.new_data)
                    ));
                }
                if self.updated_tunnel_config.is_some() {
                    message.push_str(" También se ajustó la ruta del cliente de túnel que estaba dentro de la instalación.");
                }
                Ok(json!({"warning": false, "message": message}))
            }
            Err(error) => Ok(json!({
                "warning": true,
                "message": format!(
                    "La instalación ya está movida y en uso desde {}, pero el origen quedó sin borrar en {} ({error}). Borrá esa carpeta temporal manualmente cuando Windows la libere.",
                    display_path(&self.new_root), display_path(&source_staging)
                )
            })),
        }
    }
}

pub enum DeleteAction {
    Done(Value),
    Staged {
        id: u64,
        home: PathBuf,
        staging: PathBuf,
    },
}

impl DeleteAction {
    // Rename and registry updates run briefly under the manager mutex; recursive file
    // removal runs outside the mutex while the job entry keeps exclusion and close/update locks.
    pub fn run(self, state: &Arc<Mutex<Manager>>) -> Result<Value> {
        let (id, home, staging) = match self {
            Self::Done(value) => return Ok(value),
            Self::Staged { id, home, staging } => (id, home, staging),
        };
        {
            let mut manager = state.lock().map_err(|_| invalid("Reiniciá el panel."))?;
            let move_result = (|| -> Result<()> {
                let server = manager.server(id)?;
                manager.validate_managed_root(&server)?;
                let running = manager.pid(&server).is_some()
                    || process::external_server(&server.executable()).map_err(|error| {
                        invalid(format!(
                            "No se pudo confirmar que la instancia esté detenida: {error}"
                        ))
                    })?;
                if running {
                    return Err(invalid(
                        "La instancia está activa o abierta fuera del gestor. Detenela antes de eliminarla.",
                    ));
                }
                if staging.exists() {
                    return Err(invalid(
                        "Ya existe una carpeta temporal de eliminación en uso; no se tocó ningún archivo.",
                    ));
                }
                reparse_free_dir(&manager.staging_base(), false)?;
                fs::create_dir_all(manager.staging_base())?;
                reparse_free_dir(&manager.staging_base(), true)?;
                fs::rename(&server.root, &staging).map_err(|error| {
                    invalid(format!(
                        "No se pudieron mover los archivos de la instancia para eliminarlos. Cerrá programas que usen su carpeta y reintentá; no se borró nada. ({error})"
                    ))
                })?;
                if let Err(persist_error) = manager.unregister_server(id, true) {
                    return match fs::rename(&staging, &server.root) {
                        Ok(()) => Err(invalid(format!(
                            "No se pudo guardar el registro del gestor; la eliminación se canceló y la instancia sigue intacta. ({persist_error})"
                        ))),
                        Err(rollback_error) => {
                            manager.set_message(
                                id,
                                format!(
                                    "Error: la eliminación se canceló pero los archivos quedaron a salvo en {}.",
                                    display_path(&staging)
                                ),
                                "error",
                            );
                            Err(invalid(format!(
                                "No se pudo guardar el registro del gestor y los archivos quedaron sin borrar en {}. Restauralos desde allí. (Registro: {persist_error}; error al revertir: {rollback_error})",
                                display_path(&staging)
                            )))
                        }
                    };
                }
                Ok(())
            })();
            if let Err(error) = move_result {
                manager.jobs.remove(&id);
                manager.set_message(id, format!("Error: {error}"), "error");
                return Err(error);
            }
        }

        let cleanup = fs::remove_dir_all(&staging);
        if let Ok(mut manager) = state.lock() {
            manager.jobs.remove(&id);
        }
        match cleanup {
            Ok(()) => {
                let backups = home.join("backups").join(id.to_string());
                let note = if backups.is_dir() {
                    format!(
                        " Los respaldos se conservaron en {}.",
                        display_path(&backups)
                    )
                } else {
                    String::new()
                };
                Ok(json!({
                    "message": format!("Servidor eliminado junto con su instalación y su partida.{note}")
                }))
            }
            Err(error) => Ok(json!({
                "warning": true,
                "message": format!(
                    "El servidor se retiró del gestor, pero quedaron archivos sin borrar en {} ({}). Podés borrar esa carpeta manualmente cuando Windows la libere.",
                    display_path(&staging), error
                )
            })),
        }
    }
}

pub struct Job {
    server: Server,
    home: PathBuf,
    operation: String,
    pid: Option<u32>,
    tunnels: Arc<Mutex<tunnel::TunnelRegistry>>,
}

impl Job {
    fn for_install(
        server: Server,
        home: PathBuf,
        tunnels: Arc<Mutex<tunnel::TunnelRegistry>>,
    ) -> Self {
        Self {
            server,
            home,
            operation: "install".into(),
            pid: None,
            tunnels,
        }
    }

    pub fn id(&self) -> u64 {
        self.server.id
    }

    pub fn is_steamcmd(&self) -> bool {
        self.operation == "install"
    }

    pub fn label(&self) -> String {
        match self.operation.as_str() {
            "install" if self.server.setup_pending => "Preparando servidor…".into(),
            "install" => "Instalando / actualizando".into(),
            "start" => "Iniciando".into(),
            "stop" => "Deteniendo".into(),
            "restart" => "Reiniciando".into(),
            "enable-items" => "Activando complemento de jugadores".into(),
            _ => "Copiando los datos".into(),
        }
    }

    pub fn run(&self, progress: &dyn Fn(&str)) -> Result<(String, bool)> {
        let server = &self.server;
        let path = self.home.join(format!("{}.pid", server.id));
        let enable_items = self.operation == "enable-items";
        let replace_items = enable_items && self.pid.is_some() && items::installed(&server.root);
        if enable_items {
            if !server.executable().is_file() {
                return Err(invalid("Instalá el servidor primero."));
            }
            if replace_items {
                items::check_upgrade(&server.root)?;
            } else {
                items::install(&server.root)?;
            }
            if self.pid.is_none() {
                return Ok((
                    "Complemento instalado. Se activará al iniciar el servidor.".into(),
                    false,
                ));
            }
        }
        let mut pre_warnings: Vec<String> = Vec::new();
        if let Some(pid) = self.pid {
            let host = server.config(HOST)?;
            let config = &host["Rcon"];
            let requested = config["Enabled"] == true
                && config["BindAddress"] == "127.0.0.1"
                && config["Port"]
                    .as_u64()
                    .and_then(|port| u16::try_from(port).ok())
                    .zip(
                        config["Password"]
                            .as_str()
                            .filter(|password| !password.is_empty()),
                    )
                    .is_some_and(|(port, password)| rcon::shutdown(port, password).is_ok());
            if requested {
                for _ in 0..40 {
                    if !process::server_process(pid, &server.executable()) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(250));
                }
            }
            if process::server_process(pid, &server.executable()) {
                process::stop(pid, &server.executable())?;
            }
            if path.exists() {
                fs::remove_file(&path)?;
            }
            // Only close the tunnel once server shutdown succeeded (helper also detects server exit).
            // If shutdown failed above, server is still running and keeps its tunnel access.
            if matches!(self.operation.as_str(), "stop" | "restart" | "enable-items") {
                if let Ok(mut tunnels) = self.tunnels.lock() {
                    if let Err(error) = tunnels.stop_server(server.id) {
                        pre_warnings.push(format!(
                            "Servidor detenido, pero el cierre del túnel no se confirmó a tiempo: {error} Revisá Red y túnel."
                        ));
                    }
                }
            }
        }
        match self.operation.as_str() {
            "stop" => {
                let has_warning = !pre_warnings.is_empty();
                Ok((
                    if has_warning {
                        format!("Servidor detenido. {}", pre_warnings.join(" "))
                    } else {
                        "Servidor detenido.".into()
                    },
                    has_warning,
                ))
            }
            "start" | "restart" | "enable-items" => {
                if matches!(self.operation.as_str(), "start" | "restart") && server.setup_pending {
                    return Err(invalid("La preparación inicial todavía no está completa."));
                }
                if !server.executable().is_file() {
                    return Err(invalid("Instalá el servidor primero."));
                }
                fs::create_dir_all(server.root.join("logs"))?;
                let host = server.config(HOST)?;
                for key in ["Port", "QueryPort"] {
                    let port = number(host.get(key), 1, 65535, key)?;
                    UdpSocket::bind(("0.0.0.0", port))
                        .map_err(|_| invalid(format!("El puerto UDP {port} está ocupado.")))?;
                }
                let update_warning = if items::installed(&server.root)
                    && !items::current(&server.root)
                {
                    items::install(&server.root)
                        .err()
                        .map(|error| {
                            format!("No se pudo actualizar el complemento de jugadores: {error}")
                        })
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let items = items::installed(&server.root)
                    .then(|| items::begin_session(&self.home, server.id))
                    .transpose()?;
                let pid = process::start(
                    &server.executable(),
                    &server.data,
                    &server.log(),
                    items.as_deref(),
                )?;
                if let Err(error) = write_atomic(&path, pid.to_string().as_bytes()) {
                    let _ = process::stop(pid, &server.executable());
                    return Err(error);
                }
                let tunnel_result = match self.tunnels.lock() {
                    Ok(mut tunnels) => tunnels.start_configured(server, pid, &host),
                    Err(_) => Err(invalid("Registro de túnel no disponible.")),
                };
                let mut warnings: Vec<String> = pre_warnings;
                if !update_warning.is_empty() {
                    warnings.push(update_warning);
                }
                if let Err(error) = tunnel_result {
                    warnings.push(format!(
                        "Servidor iniciado, pero el cliente de túnel no pudo iniciarse: {error}. Revisá el registro en Red y túnel."
                    ));
                }
                let has_warning = !warnings.is_empty();
                Ok((warnings.join(" "), has_warning))
            }
            "install" => {
                self.install(progress)?;
                Ok((
                    if server.setup_pending {
                        "Servidor y complementos listos. Configurá tu servidor y pulsá Iniciar."
                            .into()
                    } else {
                        "Instalación de SteamCMD completada.".into()
                    },
                    false,
                ))
            }
            "backup" => {
                let folder = backup_folder(&self.home, server.id);
                fs::create_dir_all(&folder)?;
                if fs::canonicalize(&folder)?.starts_with(fs::canonicalize(&server.data)?) {
                    return Err(invalid(
                        "La carpeta de respaldo debe estar fuera de los datos del servidor.",
                    ));
                }
                let destination = folder.join(stamp());
                let partial = destination.with_extension("partial");
                copy_tree(&server.data, &partial)?;
                fs::rename(partial, &destination)?;
                Ok((
                    format!(
                        "Copia de la partida y configuración guardada en {}",
                        display_path(&destination)
                    ),
                    false,
                ))
            }
            _ => Err(invalid("Operación desconocida.")),
        }
    }

    fn install(&self, progress: &dyn Fn(&str)) -> Result<()> {
        let steam_guard = match STEAMCMD_LOCK.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                progress("Esperando turno de SteamCMD…");
                STEAMCMD_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
            }
        };
        // The job may have queued behind another SteamCMD download; ensure it did not start meanwhile.
        if running_now(&self.home, &self.server) {
            return Err(invalid(
                "La instancia se inició mientras esperaba turno de SteamCMD. Detenela y volvé a intentar la instalación.",
            ));
        }
        let steam = self.home.join("steamcmd");
        let game_result = steamcmd::install(&steam, &self.server.root, progress);
        drop(steam_guard);
        game_result?;

        if self.server.setup_pending {
            if running_now(&self.home, &self.server) {
                return Err(invalid(
                    "La instancia está activa. Detenela antes de instalar los complementos y reintentá la instalación con SteamCMD.",
                ));
            }
            progress("Instalando BepInEx y el complemento de jugadores…");
            if let Err(error) = items::install(&self.server.root) {
                let detail = format!(
                    "El juego se instaló, pero falló el complemento de jugadores: {error}. Usá Reintentar instalación con SteamCMD y revisá los registros."
                );
                append_install_log(&self.server.root, &format!("ERROR: {detail}\n"));
                return Err(invalid(detail));
            }
            append_install_log(
                &self.server.root,
                "Preparación de BepInEx y complemento de jugadores completada.\n",
            );
        }
        Ok(())
    }
}

fn has_staging_component(path: &Path) -> bool {
    // Check resolved existing-ancestor components (case-insensitive) plus missing tail components.
    comparable_components(path).into_iter().any(|part| {
        let lower = part.to_ascii_lowercase();
        lower.starts_with(".vrmanager-delete-")
            || lower.starts_with(".vrmanager-move-")
            || lower == "staging-delete"
    })
}

fn clean_canonical(path: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(display_path(&fs::canonicalize(path)?)))
}

fn write_managed_marker(root: &Path, id: u64) -> Result<()> {
    write_json(
        &root.join(MANAGED_MARKER),
        &json!({
            "format": MARKER_FORMAT,
            "instanceId": id,
            "version": 1,
        }),
    )
}

fn relative_path_inside(child: &Path, parent: &Path) -> Option<PathBuf> {
    let c = fs::canonicalize(child).unwrap_or_else(|_| child.to_path_buf());
    let p = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let pc: Vec<_> = p.components().collect();
    let cc: Vec<_> = c.components().collect();
    if cc.len() < pc.len() {
        return None;
    }
    if !pc.iter().zip(&cc).all(|(a, b)| {
        a.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    }) {
        return None;
    }
    let mut rel = PathBuf::new();
    for part in &cc[pc.len()..] {
        rel.push(part.as_os_str());
    }
    Some(rel)
}

fn tree_entries(root: &Path) -> Result<(BTreeSet<PathBuf>, BTreeSet<PathBuf>)> {
    fn visit(
        root: &Path,
        current: &Path,
        dirs: &mut BTreeSet<PathBuf>,
        files: &mut BTreeSet<PathBuf>,
    ) -> Result<()> {
        for entry in fs::read_dir(current)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0 {
                return Err(invalid(
                    "La instalación contiene un enlace/junction y no se copia automáticamente a otra unidad; usá la misma unidad o quitá el enlace.",
                ));
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|_| invalid("No se pudo calcular ruta relativa para verificación."))?
                .to_path_buf();
            if meta.is_dir() {
                dirs.insert(relative);
                visit(root, &path, dirs, files)?;
            } else if meta.is_file() {
                files.insert(relative);
            } else {
                return Err(invalid("Tipo de archivo no verificable en la copia.").into());
            }
        }
        Ok(())
    }
    let mut dirs = BTreeSet::new();
    let mut files = BTreeSet::new();
    visit(root, root, &mut dirs, &mut files)?;
    Ok((dirs, files))
}

fn files_identical(a: &Path, b: &Path) -> Result<bool> {
    let mut fa = fs::File::open(a)?;
    let mut fb = fs::File::open(b)?;
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let mut ba = vec![0u8; 64 * 1024];
    let mut bb = vec![0u8; 64 * 1024];
    loop {
        let ra = fa.read(&mut ba)?;
        let rb = fb.read(&mut bb)?;
        if ra != rb || ba[..ra] != bb[..rb] {
            return Ok(false);
        }
        if ra == 0 {
            return Ok(true);
        }
    }
}

fn verify_tree_identical(source: &Path, target: &Path) -> Result<()> {
    reparse_free_dir(source, true)?;
    reparse_free_dir(target, true)?;
    let (src_dirs, mut src_files) = tree_entries(source)?;
    let (dst_dirs, mut dst_files) = tree_entries(target)?;
    // Root ownership marker may be written on destination only (legacy origins lack it); its
    // contents and destination placement are written and checked by us separately.
    src_files.remove(Path::new(MANAGED_MARKER));
    dst_files.remove(Path::new(MANAGED_MARKER));
    if src_dirs != dst_dirs || src_files != dst_files {
        return Err(invalid(
            "La copia no contiene exactamente las mismas carpetas y archivos que el origen.",
        )
        .into());
    }
    for relative in &src_files {
        if !files_identical(&source.join(relative), &target.join(relative))? {
            return Err(invalid(format!(
                "El contenido de {} no coincide con la copia; no se toca el origen.",
                relative.display()
            ))
            .into());
        }
    }
    Ok(())
}

fn remove_verified_child_folder(
    base: &Path,
    target: &Path,
    expected_name: &str,
    name_prefix: &str,
) -> Result<()> {
    if target.parent() != Some(base)
        || target.file_name().and_then(|name| name.to_str()) != Some(expected_name)
        || !expected_name.starts_with(name_prefix)
        || !target.starts_with(base)
    {
        return Err(invalid(
            "La ruta de limpieza no coincide exactamente con la carpeta temporal verificada.",
        ));
    }
    reparse_free_dir(target, false)?;
    match fs::remove_dir_all(target) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn comparable_components(path: &Path) -> Vec<String> {
    // Canonicalize the nearest existing ancestor and append missing tail components so a
    // non-existing destination (C:\...) and an existing origin (\\?\C:\...) share one prefix form.
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        if let Ok(canonical) = fs::canonicalize(&current) {
            let mut full = PathBuf::from(display_path(&canonical));
            for part in missing.iter().rev() {
                full.push(part);
            }
            return full
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
        }
        match current.file_name() {
            Some(name) => {
                missing.push(name.to_os_string());
                if !current.pop() {
                    break;
                }
            }
            None => break,
        }
    }
    PathBuf::from(display_path(path))
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect()
}

fn is_component_prefix(small: &[String], large: &[String]) -> bool {
    small.len() <= large.len()
        && small
            .iter()
            .zip(large)
            .all(|(left, right)| left.eq_ignore_ascii_case(right))
}

fn components_overlap(a: &[String], b: &[String]) -> bool {
    is_component_prefix(a, b) || is_component_prefix(b, a)
}

fn reparse_free_dir(path: &Path, required: bool) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0 {
                return Err(invalid(format!(
                    "{} es un vínculo o junction; por seguridad no se opera sobre vínculos.",
                    display_path(path)
                )));
            }
            if required && !meta.is_dir() {
                return Err(invalid(format!(
                    "La ruta {} no es una carpeta válida.",
                    display_path(path)
                )));
            }
            Ok(())
        }
        Err(error) if !required && error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn backup_folder(home: &Path, id: u64) -> PathBuf {
    home.join("backups").join(id.to_string())
}

// Read-only summary of finished backups for the Overview panel. Partial staging folders are ignored.
fn backup_summary(home: &Path, id: u64) -> (Option<u64>, usize) {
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

fn running_now(home: &Path, server: &Server) -> bool {
    let recorded = fs::read_to_string(home.join(format!("{}.pid", server.id)))
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok());
    recorded.is_some_and(|pid| process::server_process(pid, &server.executable()))
        || process::external_server(&server.executable()).unwrap_or(true)
}

fn append_install_log(root: &Path, line: &str) {
    let path = root.join("logs/steamcmd.log");
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
        let _ = file.flush();
    }
}

fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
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

fn number(input: Option<&Value>, min: u16, max: u16, name: &str) -> Result<u16> {
    input
        .and_then(Value::as_u64)
        .filter(|value| *value >= u64::from(min) && *value <= u64::from(max))
        .map(|value| value as u16)
        .ok_or_else(|| invalid(format!("{name} debe estar entre {min} y {max}.")))
}

fn merge(base: &mut Value, extra: Value) {
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            merge(base.entry(key).or_insert(Value::Null), value.clone());
        }
    } else {
        *base = extra;
    }
}

pub fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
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

fn write_json(path: &Path, data: &Value) -> Result<()> {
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

pub fn display_path(path: &Path) -> String {
    path.to_string_lossy().trim_start_matches(r"\\?\").into()
}
fn same_path(a: &Path, b: &Path) -> bool {
    display_path(&fs::canonicalize(a).unwrap_or_else(|_| a.into())).eq_ignore_ascii_case(
        &display_path(&fs::canonicalize(b).unwrap_or_else(|_| b.into())),
    )
}
fn stamp() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        .to_string()
}
fn invalid(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::other(message.into()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempHome(PathBuf);

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_home() -> TempHome {
        let path = std::env::temp_dir().join(format!(
            "vrmanager-manager-test-{}",
            rcon::password().unwrap()
        ));
        TempHome(path)
    }

    fn host_request(port: u16, query: u16) -> Value {
        json!({
            "kind": "host",
            "value": {
                "Name": "Mi servidor", "Port": port, "QueryPort": query,
                "MaxConnectedUsers": 30, "GameSettingsPreset": "StandardPvE",
                "Password": "clave", "ListOnSteam": false, "ListOnEOS": false
            }
        })
    }

    #[test]
    fn list_exposes_backup_summary_without_partial_staging() -> Result<()> {
        let home = temp_home();
        let mut manager = Manager::open(home.0.clone())?;
        let id = manager.create(&json!({"name":"Respaldo"}))?["id"].as_u64().unwrap();
        let first = manager.list();
        assert_eq!(first[0]["backupCount"], 0);
        assert_eq!(first[0]["lastBackupMs"], Value::Null);

        let folder = backup_folder(&home.0, id);
        fs::create_dir_all(folder.join("111.partial"))?;
        fs::write(folder.join("111.partial/file.bin"), b"partial")?;
        assert_eq!(manager.list()[0]["backupCount"], 0);

        fs::create_dir_all(folder.join("222"))?;
        assert_eq!(manager.list()[0]["backupCount"], 1);
        assert!(manager.list()[0]["lastBackupMs"].as_u64().is_some());

        fs::write(folder.join("older.zip"), b"zip")?;
        assert_eq!(manager.list()[0]["backupCount"], 2);
        Ok(())
    }

    #[test]
    fn new_instance_preparation_blocks_first_start_and_persists_completion() -> Result<()> {
        let home = temp_home();
        let mut manager = Manager::open(home.0.clone())?;
        let created = manager.create(&json!({"name":"Uno"}))?;
        let id = created["id"].as_u64().unwrap();
        let server = manager.server(id)?;
        assert!(server.managed && server.setup_pending);
        fs::create_dir_all(server.root.join("save-data/Settings"))?;
        fs::write(server.executable(), b"partial-exe")?;

        let start_error = match manager.action(id, "start", false) {
            Ok(_) => panic!("start should stay blocked until preparation completes"),
            Err(error) => error.to_string(),
        };
        assert!(start_error.contains("preparación inicial"));
        assert!(matches!(manager.action(id, "enable-items", true), Err(_)));

        // A second instance can queue its SteamCMD installation while another one is running.
        manager.create(&json!({"name":"Dos"}))?;
        let first_job = manager.install_job(id)?;
        manager.begin_job(&first_job);
        assert!(manager.jobs.get(&id).is_some_and(|job| job.steamcmd));
        let second_job = manager.install_job(id + 1)?;
        assert!(second_job.is_steamcmd());
        manager.begin_job(&second_job);

        // General settings save during preparation without reading partially written Steam defaults.
        fs::create_dir_all(server.defaults(HOST).parent().unwrap())?;
        fs::write(server.defaults(HOST), b"{partial steam json")?;
        fs::write(server.defaults(GAME), b"{partial steam game json")?;
        let during_details = manager.details(id)?;
        assert_eq!(during_details["worldInstalled"], false);
        assert_eq!(during_details["worldError"], Value::Null);
        assert_eq!(during_details["presets"], json!([]));
        assert_eq!(during_details["host"]["Name"], "Uno");
        let saved = manager.save(id, &host_request(19901, 19902))?;
        assert!(
            saved["message"]
                .as_str()
                .unwrap()
                .contains("próximo inicio")
        );
        let saved_host: Value = serde_json::from_str(&fs::read_to_string(server.settings(HOST))?)?;
        assert_eq!(saved_host["Rcon"]["Enabled"], true);
        assert_eq!(saved_host["SaveName"], "world1");
        assert!(
            manager
                .save(id, &json!({"kind":"game","changes":{}}))
                .is_err()
        );
        let listed = manager.list();
        let entry = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == id)
            .unwrap();
        assert_eq!(entry["port"], 19901);
        assert_eq!(entry["setupPending"], true);

        // A failure leaves the flag pending; completion clears it and persists to disk.
        manager.finish_job(id, Err(invalid("fallo de prueba")));
        assert!(manager.server(id)?.setup_pending);
        assert!(manager.server(id + 1)?.setup_pending);
        assert!(!manager.jobs.contains_key(&id));
        assert!(manager.jobs.contains_key(&(id + 1)));
        assert!(
            manager
                .messages
                .get(&id)
                .unwrap()
                .text
                .contains("fallo de prueba")
        );

        manager.begin_job(&first_job);
        manager.finish_job(id, Ok(("listo".into(), false)));
        manager.finish_job(id + 1, Err(invalid("segundo pendiente")));
        assert!(manager.jobs.is_empty());
        let reopened = Manager::open(home.0.clone())?;
        assert!(!reopened.server(id)?.setup_pending);
        // The other queued server never finished preparation, so it stays blocked.
        assert!(reopened.server(id + 1)?.setup_pending);
        Ok(())
    }

    #[test]
    fn legacy_and_imported_profiles_default_to_not_pending() -> Result<()> {
        let home = temp_home();
        let mut manager = Manager::open(home.0.clone())?;
        manager.create(&json!({"name":"Viejo"}))?;
        let mut raw: Value =
            serde_json::from_str(&fs::read_to_string(home.0.join("servers.json"))?)?;
        for entry in raw.as_array_mut().unwrap() {
            entry.as_object_mut().unwrap().remove("setup_pending");
            entry["managed"] = json!(false);
        }
        fs::write(home.0.join("servers.json"), serde_json::to_vec(&raw)?)?;
        let reopened = Manager::open(home.0.clone())?;
        assert!(!reopened.server(1)?.setup_pending);
        // Executable presence alone makes a legacy profile eligible for the normal start flow.
        let server = reopened.server(1)?;
        fs::create_dir_all(&server.root)?;
        fs::write(server.executable(), b"fake-exe")?;
        assert!(reopened.action(1, "start", false).is_ok());
        Ok(())
    }

    fn write_server_fixture(server: &Server) -> Result<()> {
        fs::create_dir_all(server.data.join("world1"))?;
        fs::write(server.root.join("fixture-install.bin"), b"install-bytes")?;
        fs::write(server.data.join("world1/save.dat"), b"save-bytes")?;
        Ok(())
    }

    fn make_junction(link: &Path, target: &Path) -> Result<()> {
        use std::os::windows::process::CommandExt;
        let output = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .creation_flags(0x08000000)
            .output()?;
        assert!(output.status.success(), "mklink failed: {:?}", output);
        Ok(())
    }

    fn staging_leftovers(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
                if name.starts_with(".vrmanager-delete-") || name.starts_with(".vrmanager-move-") {
                    Some(path)
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn delete_requires_confirmation_and_idle_preserves_files_and_never_reuses_ids() -> Result<()> {
        let home = temp_home();
        let mut manager = Manager::open(home.0.clone())?;
        let first = manager.create(&json!({"name":"Uno"}))?["id"]
            .as_u64()
            .unwrap();
        let second = manager.create(&json!({"name":"Dos"}))?["id"]
            .as_u64()
            .unwrap();
        let s1 = manager.server(first)?;
        let s2 = manager.server(second)?;
        write_server_fixture(&s1)?;
        write_server_fixture(&s2)?;
        fs::create_dir_all(home.0.join("backups/1/keep"))?;
        fs::write(home.0.join("backups/1/keep/a.txt"), b"backup-1")?;
        fs::write(home.0.join(format!("{first}.pid")), b"999999")?;
        manager.set_message(first, "aviso", "info");
        manager.startup_logs.insert(
            first,
            StartupLog {
                session: (1, 1),
                offset: 0,
                ready: false,
            },
        );

        assert!(
            manager
                .prepare_delete(first, &json!({"confirmed": false, "deleteFiles": true}))
                .is_err()
        );
        assert!(
            manager
                .prepare_delete(first, &json!({"confirmed": "true", "deleteFiles": false}))
                .is_err()
        );
        manager.jobs.insert(
            first,
            ActiveJob {
                label: "Copiando los datos".into(),
                steamcmd: false,
                move_job: false,
            },
        );
        assert!(
            manager
                .prepare_delete(first, &json!({"confirmed": true, "deleteFiles": false}))
                .is_err()
        );
        assert!(s1.root.join("fixture-install.bin").is_file());
        manager.jobs.remove(&first);

        let state = Arc::new(Mutex::new(manager));
        assert!(
            crate::api::dispatch(
                &state,
                "POST",
                &format!("/api/servers/{first}/delete"),
                json!({"confirmed": false, "deleteFiles": false}),
            )
            .is_err()
        );
        let removed = crate::api::dispatch(
            &state,
            "POST",
            &format!("/api/servers/{first}/delete"),
            json!({"confirmed": true, "deleteFiles": false}),
        )?;
        assert!(removed["message"].as_str().unwrap().contains("conservaron"));
        assert!(s1.root.join("fixture-install.bin").is_file());
        assert!(s1.data.join("world1/save.dat").is_file());
        assert!(home.0.join("backups/1/keep/a.txt").is_file());
        assert!(!home.0.join(format!("{first}.pid")).exists());
        {
            let manager = state.lock().unwrap();
            assert!(manager.messages.get(&first).is_none());
            assert!(manager.startup_logs.get(&first).is_none());
            assert!(manager.jobs.get(&first).is_none());
        }

        // Retire the highest id while its files stay on disk: reopening must not recycle it.
        crate::api::dispatch(
            &state,
            "POST",
            &format!("/api/servers/{second}/delete"),
            json!({"confirmed": true, "deleteFiles": false}),
        )?;
        assert!(s2.root.join("fixture-install.bin").is_file());
        drop(state);

        let mut reopened = Manager::open(home.0.clone())?;
        let third = reopened.create(&json!({"name":"Tres"}))?["id"]
            .as_u64()
            .unwrap();
        assert_eq!(third, second + 1);
        assert_ne!(reopened.server(third)?.root, s2.root);
        assert!(s2.root.join("fixture-install.bin").is_file());

        // Legacy profile without server-id-seq: unregister persists high-water before removal.
        fs::remove_file(home.0.join("server-id-seq"))?;
        let legacy = Manager::open(home.0.clone())?;
        let legacy_state = Arc::new(Mutex::new(legacy));
        let legacy_delete = legacy_state
            .lock()
            .unwrap()
            .prepare_delete(third, &json!({"confirmed": true, "deleteFiles": false}))?;
        legacy_delete.run(&legacy_state)?;
        assert_eq!(
            fs::read_to_string(home.0.join("server-id-seq"))?.trim(),
            third.to_string()
        );
        let mut after_restart = Manager::open(home.0.clone())?;
        let next_id = after_restart.create(&json!({"name":"Nuevo"}))?["id"]
            .as_u64()
            .unwrap();
        assert_eq!(next_id, third + 1);

        // Simulate an unreadable/corrupt counter file: must not silently reset to zero.
        fs::write(home.0.join("server-id-seq"), b"corrupt")?;
        assert!(Manager::open(home.0.clone()).is_err());
        // Restore valid counter and check counter-write failure aborts creation cleanly.
        fs::write(home.0.join("server-id-seq"), next_id.to_string())?;
        let mut blocked = Manager::open(home.0.clone())?;
        let before_count = blocked.servers.len();
        fs::remove_file(home.0.join("server-id-seq"))?;
        fs::create_dir_all(home.0.join("server-id-seq").join("nonempty"))?;
        assert!(blocked.create(&json!({"name":"Bloqueado"})).is_err());
        assert_eq!(blocked.servers.len(), before_count);
        Ok(())
    }

    #[test]
    fn delete_managed_files_removes_staged_tree_without_following_inner_junctions() -> Result<()> {
        let home = temp_home();
        let outer = home.0.parent().unwrap().join(format!(
            "vrmanager-outer-test-{}",
            rcon::password().unwrap()
        ));
        fs::create_dir_all(&outer)?;
        fs::write(outer.join("precious.txt"), b"outside-server")?;
        let mut manager = Manager::open(home.0.clone())?;
        let one = manager.create(&json!({"name":"Borrar"}))?["id"]
            .as_u64()
            .unwrap();
        let two = manager.create(&json!({"name":"Vecino"}))?["id"]
            .as_u64()
            .unwrap();
        let s1 = manager.server(one)?;
        let s2 = manager.server(two)?;
        write_server_fixture(&s1)?;
        write_server_fixture(&s2)?;
        make_junction(&s1.root.join("linked-external"), &outer)?;
        let backup_file = home.0.join(format!("backups/{one}/backup.zip"));
        fs::create_dir_all(backup_file.parent().unwrap())?;
        fs::write(&backup_file, b"backup-data")?;

        let state = Arc::new(Mutex::new(manager));
        let result = crate::api::dispatch(
            &state,
            "POST",
            &format!("/api/servers/{one}/delete"),
            json!({"confirmed": true, "deleteFiles": true}),
        )?;
        assert_eq!(result.get("warning"), None);
        assert!(!s1.root.exists());
        assert!(outer.join("precious.txt").is_file());
        assert!(backup_file.is_file());
        assert!(s2.root.join("fixture-install.bin").is_file());
        assert!(staging_leftovers(&home.0).is_empty());
        assert!(state.lock().unwrap().jobs.is_empty());
        assert_eq!(
            fs::read_to_string(home.0.join("servers.json"))?
                .matches(&format!("\"id\": {two}"))
                .count(),
            1
        );
        fs::remove_dir_all(outer)?;
        Ok(())
    }

    #[test]
    fn delete_rejects_imported_external_paths_reparse_and_overlapping_data() -> Result<()> {
        let home = temp_home();
        let workspace = home
            .0
            .parent()
            .unwrap()
            .join(format!("vrmanager-del-work-{}", rcon::password().unwrap()));
        fs::create_dir_all(&workspace)?;
        let result = (|| -> Result<()> {
            // Imported server: files can never be deleted by the manager, only unregistered.
            let import_root = workspace.join("import-root");
            let import_data = workspace.join("import-data");
            fs::create_dir_all(&import_root)?;
            fs::create_dir_all(&import_data)?;
            fs::write(import_root.join("VRisingServer.exe"), b"fixture")?;
            fs::write(import_data.join("data.txt"), b"keep")?;
            let mut manager = Manager::open(home.0.clone())?;
            let imported = manager.import(&json!({
                "root": display_path(&import_root), "data": display_path(&import_data)
            }))?["id"]
                .as_u64()
                .unwrap();
            assert!(
                manager
                    .prepare_delete(imported, &json!({"confirmed": true, "deleteFiles": true}))
                    .is_err()
            );
            crate::api::dispatch(
                &Arc::new(Mutex::new(manager)),
                "POST",
                &format!("/api/servers/{imported}/delete"),
                json!({"confirmed": true, "deleteFiles": false}),
            )?;
            assert!(import_root.join("VRisingServer.exe").is_file());
            assert!(import_data.join("data.txt").is_file());

            // Folders inside the deletion staging area are never importable (root or data).
            let leftover = home.0.join("staging-delete/9-leftover");
            fs::create_dir_all(leftover.join("save-data"))?;
            fs::write(leftover.join("VRisingServer.exe"), b"partial")?;
            let mut importer = Manager::open(home.0.clone())?;
            assert!(
                importer
                    .import(&json!({
                        "root": display_path(&leftover), "data": ""
                    }))
                    .is_err()
            );
            assert!(importer.import(&json!({
                "root": display_path(&import_root), "data": display_path(&leftover.join("save-data"))
            })).is_err());
            assert!(leftover.join("VRisingServer.exe").is_file());

            // Managed server whose root is a junction must never be deleted.
            let mut manager = Manager::open(home.0.clone())?;
            let id = manager.create(&json!({"name":"Junction"}))?["id"]
                .as_u64()
                .unwrap();
            let server = manager.server(id)?;
            write_server_fixture(&server)?;
            let real_dir = workspace.join("real-managed");
            fs::rename(&server.root, &real_dir)?;
            make_junction(&server.root, &real_dir)?;
            assert!(
                manager
                    .prepare_delete(id, &json!({"confirmed": true, "deleteFiles": true}))
                    .is_err()
            );
            assert!(real_dir.join("fixture-install.bin").is_file());
            fs::remove_dir(&server.root)?; // removes the junction itself

            // Overlap with another instance's data path (import stores \\?\ canonical paths).
            let other_root = workspace.join("other-root");
            fs::create_dir_all(&other_root)?;
            fs::write(other_root.join("VRisingServer.exe"), b"fixture")?;
            let nested_data = server.data.join("NestedData");
            fs::create_dir_all(&nested_data)?;
            let other_id = manager.import(&json!({
                "root": display_path(&other_root), "data": display_path(&nested_data)
            }))?["id"]
                .as_u64()
                .unwrap();
            assert_ne!(other_id, id);
            assert!(
                manager
                    .prepare_delete(id, &json!({"confirmed": true, "deleteFiles": true}))
                    .is_err()
            );
            assert!(nested_data.join("..").is_dir());

            // Expected-data path check rejects tampered data locations.
            let mut raw: Value =
                serde_json::from_str(&fs::read_to_string(home.0.join("servers.json"))?)?;
            for entry in raw.as_array_mut().unwrap() {
                if entry["id"].as_u64() == Some(id) {
                    entry["data"] = json!(display_path(&workspace));
                }
            }
            fs::write(home.0.join("servers.json"), serde_json::to_vec(&raw)?)?;
            let mut reloaded = Manager::open(home.0.clone())?;
            assert!(
                reloaded
                    .prepare_delete(id, &json!({"confirmed": true, "deleteFiles": true}))
                    .is_err()
            );
            assert!(real_dir.join("fixture-install.bin").is_file());
            Ok(())
        })();
        fs::remove_dir_all(workspace)?;
        result
    }

    #[test]
    fn delete_staged_rolls_back_and_keeps_registry_when_persist_fails() -> Result<()> {
        let home = temp_home();
        let mut manager = Manager::open(home.0.clone())?;
        let id = manager.create(&json!({"name":"Rollback"}))?["id"]
            .as_u64()
            .unwrap();
        let server = manager.server(id)?;
        write_server_fixture(&server)?;
        let state = Arc::new(Mutex::new(manager));
        let action = {
            state
                .lock()
                .unwrap()
                .prepare_delete(id, &json!({"confirmed": true, "deleteFiles": true}))?
        };
        assert!(state.lock().unwrap().jobs.contains_key(&id));

        // Make servers.json replacement fail by turning it into a non-empty directory.
        fs::rename(
            home.0.join("servers.json"),
            home.0.join("servers.json.saved"),
        )?;
        fs::create_dir_all(home.0.join("servers.json/inner"))?;
        let error = action.run(&state).unwrap_err().to_string();
        assert!(error.contains("sigue intacta"), "unexpected error: {error}");
        assert!(server.root.join("fixture-install.bin").is_file());
        assert!(server.data.join("world1/save.dat").is_file());
        assert!(staging_leftovers(&home.0).is_empty());
        {
            let manager = state.lock().unwrap();
            assert!(manager.server(id).is_ok());
            assert!(manager.jobs.is_empty());
        }
        assert!(staging_leftovers(&home.0.join("servers")).is_empty());
        Ok(())
    }

    struct TempWs(PathBuf);
    impl Drop for TempWs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn temp_ws() -> TempWs {
        let path =
            std::env::temp_dir().join(format!("vrmanager-move-test-{}", rcon::password().unwrap()));
        fs::create_dir_all(&path).unwrap();
        // The Windows runner's TEMP can use an 8.3 alias. The manager stores canonical paths.
        TempWs(clean_canonical(&path).unwrap())
    }

    fn home_backup(home: &Path, id: u64) -> PathBuf {
        home.join("backups").join(id.to_string())
    }

    fn seed_managed_fixture(manager: &Manager, id: u64) -> Result<Server> {
        let server = manager.server(id)?;
        fs::create_dir_all(server.root.join("BepInEx/plugins"))?;
        fs::create_dir_all(server.root.join("logs"))?;
        fs::create_dir_all(server.data.join("world1"))?;
        fs::create_dir_all(server.data.join("Settings"))?;
        fs::write(server.executable(), b"fixture-exe")?;
        fs::write(
            server.root.join("BepInEx/plugins/plugin.bin"),
            b"plugin-config-bytes",
        )?;
        fs::write(server.root.join("BepInEx/doorstop.cfg"), b"doorstop")?;
        fs::write(
            server.root.join("logs/VRisingServer.log"),
            b"server-log-line",
        )?;
        fs::write(server.data.join("world1/map.bin"), b"world-bytes")?;
        fs::write(
            server.data.join("Settings/adminlist.txt"),
            b"76561198000000000",
        )?;
        fs::write(server.root.join("tunnel-client.exe"), b"fixture-tunnel-exe")?;
        fs::create_dir_all(home_backup(&manager.home, id))?;
        fs::write(
            home_backup(&manager.home, id).join("b1.zip"),
            b"backup-bytes",
        )?;
        Ok(server)
    }

    #[test]
    fn custom_base_marker_controls_safe_delete_and_legacy_default_still_works() -> Result<()> {
        let ws = temp_ws();
        let home = ws.0.join("home");
        let custom_base = ws.0.join("custom-base");
        fs::create_dir_all(&custom_base)?;
        fs::write(custom_base.join("unrelated.txt"), b"keep-me")?;
        let mut manager = Manager::open(home.clone())?;
        let custom_id = manager
            .create(&json!({"name":"Custom", "baseFolder": display_path(&custom_base)}))?["id"]
            .as_u64()
            .unwrap();
        let custom = manager.server(custom_id)?;
        assert_eq!(custom.root, custom_base.join(format!("server-{custom_id}")));
        assert_eq!(custom.data, custom.root.join("save-data"));
        assert!(custom.root.join(MANAGED_MARKER).is_file());

        let def_id = manager.create(&json!({"name":"Default"}))?["id"]
            .as_u64()
            .unwrap();
        let def_server = manager.server(def_id)?;
        assert_eq!(
            def_server.root,
            home.join("servers").join(format!("server-{def_id}"))
        );
        // Legacy default rule allows deleting default-root server even without marker file.
        fs::remove_file(def_server.root.join(MANAGED_MARKER))?;

        assert!(
            manager
                .create(&json!({"name":"Rel", "baseFolder": "relative/path"}))
                .is_err()
        );
        assert!(
            manager
                .create(&json!({"name":"Res", "baseFolder": display_path(&home.join("backups"))}))
                .is_err()
        );

        // Tampered marker on custom server blocks file deletion and preserves files.
        write_json(
            &custom.root.join(MANAGED_MARKER),
            &json!({"format": MARKER_FORMAT, "instanceId": 999, "version": 1}),
        )?;
        assert!(
            manager
                .prepare_delete(custom_id, &json!({"confirmed": true, "deleteFiles": true}))
                .is_err()
        );
        assert!(custom.root.is_dir());
        write_managed_marker(&custom.root, custom_id)?;

        let state = Arc::new(Mutex::new(manager));
        crate::api::dispatch(
            &state,
            "POST",
            &format!("/api/servers/{def_id}/delete"),
            json!({"confirmed": true, "deleteFiles": true}),
        )?;
        assert!(!def_server.root.exists());

        crate::api::dispatch(
            &state,
            "POST",
            &format!("/api/servers/{custom_id}/delete"),
            json!({"confirmed": true, "deleteFiles": true}),
        )?;
        assert!(!custom.root.exists());
        assert_eq!(
            fs::read_to_string(custom_base.join("unrelated.txt"))?,
            "keep-me"
        );
        assert!(staging_leftovers(&custom_base).is_empty());
        Ok(())
    }

    #[test]
    fn move_managed_preserves_all_and_rejects_overlap_and_reserved_targets() -> Result<()> {
        let ws = temp_ws();
        let home = ws.0.join("home");
        let dest_base = ws.0.join("dest-base");
        fs::create_dir_all(&dest_base)?;
        let mut manager = Manager::open(home.clone())?;
        let id = manager.create(&json!({"name":"Mover"}))?["id"]
            .as_u64()
            .unwrap();
        let server = seed_managed_fixture(&manager, id)?;
        let second_id = manager.create(&json!({"name":"Otro"}))?["id"]
            .as_u64()
            .unwrap();
        let second = manager.server(second_id)?;

        let exe_in_root = server.root.join("tunnel-client.exe");
        manager.save_tunnel_config(
            id,
            &json!({
                "enabled": false, "executable": display_path(&exe_in_root),
                "args": ["--port", "{game_port}"], "publicEndpoint": "tun.example.com:25565"
            }),
        )?;

        assert!(
            manager
                .prepare_move(
                    id,
                    &json!({"confirmed": false, "baseFolder": display_path(&dest_base)})
                )
                .is_err()
        );
        manager.jobs.insert(
            id,
            ActiveJob {
                label: "Copiando los datos".into(),
                steamcmd: false,
                move_job: false,
            },
        );
        assert!(
            manager
                .prepare_move(
                    id,
                    &json!({"confirmed": true, "baseFolder": display_path(&dest_base)})
                )
                .is_err()
        );
        manager.jobs.remove(&id);

        // Ancestor / descendant overlaps (including missing intermediate dirs), pre-existing target, other data, reserved, reparse.
        let nested_missing = server.root.join("not-yet-created-subdir");
        let data_nested_missing = server.data.join("not-yet-dir");
        for bad_base in [
            nested_missing.clone(),
            data_nested_missing.clone(),
            home.join("servers"), // resolves to exact current root (exists)
        ] {
            assert!(
                manager
                    .prepare_move(
                        id,
                        &json!({"confirmed": true, "baseFolder": display_path(&bad_base)})
                    )
                    .is_err(),
                "accepted bad base {}",
                bad_base.display()
            );
        }
        let other_data_base = second.data.join("target-zone");
        assert!(
            manager
                .prepare_move(
                    id,
                    &json!({"confirmed": true, "baseFolder": display_path(&other_data_base)})
                )
                .is_err()
        );

        let occupied_base = ws.0.join("occupied");
        fs::create_dir_all(occupied_base.join(format!("server-{id}")))?;
        fs::write(
            occupied_base.join(format!("server-{id}/sentinel.txt")),
            b"keep",
        )?;
        assert!(
            manager
                .prepare_move(
                    id,
                    &json!({"confirmed": true, "baseFolder": display_path(&occupied_base)})
                )
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(occupied_base.join(format!("server-{id}/sentinel.txt")))?,
            "keep"
        );

        let real_base = ws.0.join("real-base");
        fs::create_dir_all(&real_base)?;
        let junction_base = ws.0.join("junction-base");
        make_junction(&junction_base, &real_base)?;
        assert!(
            manager
                .prepare_move(
                    id,
                    &json!({"confirmed": true, "baseFolder": display_path(&junction_base)})
                )
                .is_err()
        );
        fs::remove_dir(&junction_base)?;

        // Staging patterns blocked (case-insensitive) on create/import/move; upper-case variant too.
        let reserved_staging = ws.0.join(".VRMANAGER-DELETE-1-test");
        fs::create_dir_all(&reserved_staging)?;
        assert!(
            manager
                .create(&json!({"name":"Bad", "baseFolder": display_path(&reserved_staging)}))
                .is_err()
        );
        assert!(
            manager
                .prepare_move(
                    id,
                    &json!({"confirmed": true, "baseFolder": display_path(&reserved_staging)})
                )
                .is_err()
        );
        fs::write(reserved_staging.join("VRisingServer.exe"), b"partial")?;
        assert!(
            manager
                .import(&json!({"root": display_path(&reserved_staging), "data": ""}))
                .is_err()
        );

        // save_tunnel_config is blocked while move holds the job.
        let state = Arc::new(Mutex::new(manager));
        let action = {
            state.lock().unwrap().prepare_move(
                id,
                &json!({"confirmed": true, "baseFolder": display_path(&dest_base)}),
            )?
        };
        assert!(
            state
                .lock()
                .unwrap()
                .save_tunnel_config(
                    id,
                    &json!({"enabled": false, "executable": display_path(&exe_in_root), "args": [], "publicEndpoint": "changed.example.com:1"})
                )
                .is_err(),
            "tunnel config changes blocked during move job"
        );
        drop(action);
        state.lock().unwrap().end_move_reservation(id, &server.root);

        let moved = crate::api::dispatch(
            &state,
            "POST",
            &format!("/api/servers/{id}/move"),
            json!({"confirmed": true, "baseFolder": display_path(&dest_base)}),
        )?;
        assert_eq!(moved["warning"], false, "unexpected warning: {moved}");

        let new_root = dest_base.join(format!("server-{id}"));
        assert!(!server.root.exists());
        assert_eq!(
            fs::read_to_string(new_root.join("BepInEx/plugins/plugin.bin"))?,
            "plugin-config-bytes"
        );
        assert_eq!(
            fs::read_to_string(new_root.join("logs/VRisingServer.log"))?,
            "server-log-line"
        );
        assert_eq!(
            fs::read_to_string(new_root.join("save-data/world1/map.bin"))?,
            "world-bytes"
        );
        assert_eq!(
            fs::read_to_string(new_root.join("save-data/Settings/adminlist.txt"))?,
            "76561198000000000"
        );
        assert!(home_backup(&home, id).join("b1.zip").is_file());
        assert!(second.root.join("save-data").exists());
        assert!(staging_leftovers(&dest_base).is_empty());

        let manager = state.lock().unwrap();
        let updated = manager.server(id)?;
        assert_eq!(updated.root, new_root);
        assert_eq!(updated.data, new_root.join("save-data"));
        assert!(updated.managed);
        assert!(manager.jobs.is_empty() && manager.move_sources.is_empty());
        let tunnel = manager.tunnel_status(id)?;
        assert_eq!(
            tunnel["config"]["executable"],
            display_path(&new_root.join("tunnel-client.exe"))
        );
        assert_eq!(tunnel["config"]["public_endpoint"], "tun.example.com:25565");
        Ok(())
    }

    #[test]
    fn move_rollback_and_cross_volume_commit_failure_preserve_original() -> Result<()> {
        let ws = temp_ws();
        let home = ws.0.join("home");
        let dest_base = ws.0.join("dest");
        fs::create_dir_all(&dest_base)?;
        let mut manager = Manager::open(home.clone())?;
        let id = manager.create(&json!({"name":"RollbackMove"}))?["id"]
            .as_u64()
            .unwrap();
        let server = seed_managed_fixture(&manager, id)?;

        // Same-volume rename + registry persist failure -> rollback rename restores exact origin.
        let state = Arc::new(Mutex::new(manager));
        let action = {
            state.lock().unwrap().prepare_move(
                id,
                &json!({"confirmed": true, "baseFolder": display_path(&dest_base)}),
            )?
        };
        fs::rename(home.join("servers.json"), home.join("servers.json.bak"))?;
        fs::create_dir_all(home.join("servers.json/nonempty"))?;
        assert!(action.run(&state).is_err());
        assert_eq!(
            state.lock().unwrap().jobs.len(),
            1,
            "job held until end_move_reservation"
        );
        state.lock().unwrap().end_move_reservation(id, &server.root);
        assert!(server.root.join("BepInEx/plugins/plugin.bin").is_file());
        assert!(!dest_base.join(format!("server-{id}")).exists());
        assert_eq!(state.lock().unwrap().server(id)?.root, server.root);

        // Restore servers.json and test cross-volume verified copy commit failure.
        fs::remove_dir_all(home.join("servers.json"))?;
        fs::rename(home.join("servers.json.bak"), home.join("servers.json"))?;
        let cross_action = {
            state.lock().unwrap().prepare_move(
                id,
                &json!({"confirmed": true, "baseFolder": display_path(&dest_base)}),
            )?
        };
        fs::remove_file(home.join("servers.json"))?;
        fs::create_dir_all(home.join("servers.json/nonempty"))?;
        let cross_err = cross_action
            .cross_volume_move(&state)
            .unwrap_err()
            .to_string();
        assert!(
            cross_err.contains("intacta"),
            "expected original intact message, got: {cross_err}"
        );
        assert!(server.root.join("BepInEx/plugins/plugin.bin").is_file());
        assert!(server.data.join("world1/map.bin").is_file());
        assert!(
            !dest_base.join(format!("server-{id}")).exists(),
            "uncommitted copy cleaned"
        );
        assert_eq!(staging_leftovers(&dest_base).len(), 0, "staging cleaned");
        state.lock().unwrap().end_move_reservation(id, &server.root);
        assert!(state.lock().unwrap().jobs.is_empty());
        Ok(())
    }

    #[test]
    fn move_imported_internal_and_external_data_and_cross_volume_success() -> Result<()> {
        let ws = temp_ws();
        let home = ws.0.join("home");
        let dest = ws.0.join("dest-imported");
        fs::create_dir_all(&dest)?;

        // Imported with internal data (inside root).
        let imp_root = ws.0.join("imp-internal");
        fs::create_dir_all(imp_root.join("save-data/world1"))?;
        fs::write(imp_root.join("VRisingServer.exe"), b"exe")?;
        fs::write(
            imp_root.join("save-data/world1/internal.bin"),
            b"internal-data",
        )?;
        let mut manager = Manager::open(home.clone())?;
        let int_id = manager.import(&json!({"root": display_path(&imp_root), "data": ""}))?["id"]
            .as_u64()
            .unwrap();

        // Imported with external data outside root.
        let ext_root = ws.0.join("imp-ext-root");
        let ext_data = ws.0.join("imp-ext-data");
        fs::create_dir_all(&ext_root)?;
        fs::create_dir_all(&ext_data)?;
        fs::write(ext_root.join("VRisingServer.exe"), b"exe-ext")?;
        fs::write(ext_data.join("external.bin"), b"external-data")?;
        let ext_id =
            manager.import(
                &json!({"root": display_path(&ext_root), "data": display_path(&ext_data)}),
            )?["id"]
                .as_u64()
                .unwrap();
        let ext_before = manager.server(ext_id)?;

        let state = Arc::new(Mutex::new(manager));
        let r1 = crate::api::dispatch(
            &state,
            "POST",
            &format!("/api/servers/{int_id}/move"),
            json!({"confirmed": true, "baseFolder": display_path(&dest)}),
        )?;
        assert_eq!(r1["warning"], false);
        assert!(!imp_root.exists());
        let int_new = dest.join(format!("server-{int_id}"));
        assert_eq!(
            fs::read_to_string(int_new.join("save-data/world1/internal.bin"))?,
            "internal-data"
        );
        assert!(
            !state.lock().unwrap().server(int_id)?.managed,
            "moved imported keeps imported character"
        );
        assert_eq!(
            state.lock().unwrap().server(int_id)?.data,
            int_new.join("save-data")
        );
        assert!(
            state
                .lock()
                .unwrap()
                .prepare_delete(int_id, &json!({"confirmed": true, "deleteFiles": true}))
                .is_err(),
            "moved imported instance never file-deleted by managed rule"
        );

        // External data stays untouched and linked.
        let r2 = crate::api::dispatch(
            &state,
            "POST",
            &format!("/api/servers/{ext_id}/move"),
            json!({"confirmed": true, "baseFolder": display_path(&dest)}),
        )?;
        assert_eq!(r2["warning"], false);
        let ext_new = dest.join(format!("server-{ext_id}"));
        let ext_after = state.lock().unwrap().server(ext_id)?;
        assert_eq!(ext_after.root, ext_new);
        assert_eq!(ext_after.data, ext_before.data);
        assert_eq!(
            fs::read_to_string(ext_data.join("external.bin"))?,
            "external-data"
        );
        assert_eq!(
            fs::read_to_string(ext_new.join("VRisingServer.exe"))?,
            "exe-ext"
        );

        // Direct cross-volume verified copy path success on fixture (without needing second drive).
        let dest2 = ws.0.join("dest-cross");
        fs::create_dir_all(&dest2)?;
        let cross_act = {
            state.lock().unwrap().prepare_move(
                int_id,
                &json!({"confirmed": true, "baseFolder": display_path(&dest2)}),
            )?
        };
        let cross_res = cross_act.cross_volume_move(&state).unwrap();
        assert_eq!(cross_res["warning"], false);
        state.lock().unwrap().end_move_reservation(int_id, &int_new);
        assert!(!int_new.exists());
        let cross_target = dest2.join(format!("server-{int_id}"));
        assert_eq!(
            fs::read_to_string(cross_target.join("save-data/world1/internal.bin"))?,
            "internal-data"
        );
        assert_eq!(staging_leftovers(&dest2).len(), 0);
        Ok(())
    }

    #[test]
    fn content_verification_rejects_divergent_bytes_with_same_size() -> Result<()> {
        let ws = temp_ws();
        let a = ws.0.join("a");
        let b = ws.0.join("b");
        fs::create_dir_all(&a)?;
        fs::create_dir_all(&b)?;
        fs::write(a.join("f.bin"), b"aaaa")?;
        fs::write(b.join("f.bin"), b"bbbb")?; // same byte count, different content
        assert!(verify_tree_identical(&a, &b).is_err());
        fs::write(b.join("f.bin"), b"aaaa")?;
        assert!(verify_tree_identical(&a, &b).is_ok());
        fs::write(b.join("extra.bin"), b"x")?;
        assert!(
            verify_tree_identical(&a, &b).is_err(),
            "extra paths rejected"
        );
        Ok(())
    }

    #[test]
    fn move_imported_data_equal_to_root_treats_data_as_internal() -> Result<()> {
        let ws = temp_ws();
        let home = ws.0.join("home");
        let same_root = ws.0.join("same-root");
        let dest = ws.0.join("dest-eq");
        fs::create_dir_all(&same_root)?;
        fs::create_dir_all(&dest)?;
        fs::write(same_root.join("VRisingServer.exe"), b"exe-eq")?;
        fs::write(same_root.join("combined-data.txt"), b"combined")?;

        let mut manager = Manager::open(home.clone())?;
        let id = manager.import(&json!({
            "root": display_path(&same_root),
            "data": display_path(&same_root)
        }))?["id"]
            .as_u64()
            .unwrap();
        let imported = manager.server(id)?;
        assert_eq!(imported.root, imported.data, "fixture has data == root");
        assert_eq!(
            relative_path_inside(&imported.data, &imported.root),
            Some(PathBuf::new()),
            "equal canonical path is relative empty (internal), not external"
        );

        let state = Arc::new(Mutex::new(manager));
        let moved = crate::api::dispatch(
            &state,
            "POST",
            &format!("/api/servers/{id}/move"),
            json!({"confirmed": true, "baseFolder": display_path(&dest)}),
        )?;
        assert_eq!(moved["warning"], false);
        let new_root = dest.join(format!("server-{id}"));
        let after = state.lock().unwrap().server(id)?;
        assert_eq!(after.root, new_root);
        assert_eq!(
            after.data, new_root,
            "data follows new_root, never left at deleted old root"
        );
        assert!(!after.managed);
        assert!(!same_root.exists());
        assert_eq!(
            fs::read_to_string(new_root.join("combined-data.txt"))?,
            "combined"
        );
        Ok(())
    }
}
