use crate::{items, players, process, rcon, world_settings};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Seek, SeekFrom},
    net::{TcpListener, UdpSocket},
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const HOST: &str = "ServerHostSettings.json";
const GAME: &str = "ServerGameSettings.json";
const ADMIN_LIST: &str = "adminlist.txt";
const BAN_LIST: &str = "banlist.txt";

#[derive(Clone, Deserialize, Serialize)]
pub struct Server {
    pub id: u64,
    pub root: PathBuf,
    pub data: PathBuf,
    pub label: String,
    pub managed: bool,
}

impl Server {
    fn executable(&self) -> PathBuf {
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
    fn config(&self, name: &str) -> Result<Value> {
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
}

pub struct Manager {
    pub home: PathBuf,
    servers: Vec<Server>,
    pub jobs: HashMap<u64, String>,
    pub messages: HashMap<u64, String>,
    startup_logs: HashMap<u64, StartupLog>,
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
        let servers = if registry.is_file() {
            serde_json::from_value(read_json(&registry)?)?
        } else {
            Vec::new()
        };
        Ok(Self {
            home,
            servers,
            jobs: HashMap::new(),
            messages: HashMap::new(),
            startup_logs: HashMap::new(),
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

    fn pid(&self, server: &Server) -> Option<u32> {
        let pid = self.recorded_pid(server)?;
        process::server_process(pid, &server.executable()).then_some(pid)
    }

    fn register(&mut self, server: Server) -> Result<Value> {
        let mut next = self.servers.clone();
        next.push(server.clone());
        write_json(
            &self.home.join("servers.json"),
            &serde_json::to_value(&next)?,
        )?;
        self.servers = next;
        Ok(json!({"id":server.id}))
    }

    pub fn create(&mut self, input: &Value) -> Result<Value> {
        let label = field(input, "name")?.trim();
        if label.is_empty() || label.chars().count() > 100 {
            return Err(invalid("Ingresá un nombre de hasta 100 caracteres."));
        }
        let id = self
            .servers
            .iter()
            .map(|server| server.id)
            .max()
            .unwrap_or(0)
            + 1;
        let root = self.home.join("servers").join(format!("server-{id}"));
        let server = Server {
            id,
            data: root.join("save-data"),
            root,
            label: label.into(),
            managed: true,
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
                    server
                        .config(HOST)
                        .ok()
                        .and_then(|host| host["Rcon"]["Port"].as_u64())
                        != Some(u64::from(*port))
                }) && TcpListener::bind(("127.0.0.1", *port)).is_ok()
            })
            .ok_or_else(|| invalid("No hay puertos libres para el apagado local."))?;
        write_json(
            &server.settings(HOST),
            &json!({
                "Name": label, "Port": candidate, "QueryPort": candidate + 1, "SaveName":"world1",
                "MaxConnectedUsers": 20, "GameSettingsPreset":"StandardPvE", "ListOnSteam":false, "ListOnEOS":false,
            "Rcon":{"Enabled":true,"BindAddress":"127.0.0.1","Port":rcon_port,"Password":rcon::password()?}
            }),
        )?;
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
        if self
            .servers
            .iter()
            .any(|server| same_path(&server.root, &root) || same_path(&server.data, &data))
        {
            return Err(invalid(
                "Esa instalación o carpeta de datos ya está registrada.",
            ));
        }
        let id = self
            .servers
            .iter()
            .map(|server| server.id)
            .max()
            .unwrap_or(0)
            + 1;
        let mut server = Server {
            id,
            root,
            data,
            label: "Servidor importado".into(),
            managed: false,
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
                server.config(HOST).ok().is_some_and(|config| {
                    ["Port", "QueryPort"].iter().any(|key| {
                        config[key].as_u64().is_some_and(|value| {
                            value == u64::from(port) || value == u64::from(query)
                        })
                    })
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
        let mut result = Vec::with_capacity(self.servers.len());
        for server in &self.servers {
            let host = server.config(HOST).unwrap_or_default();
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
            result.push(json!({
                "id":server.id, "name":host["Name"].as_str().unwrap_or(&server.label),
                "root":display_path(&server.root), "data":display_path(&server.data),
                "port":host["Port"], "query":host["QueryPort"], "running":session.is_some(), "state":state,
                "installed":installed, "managed":server.managed,
                "job":self.jobs.get(&server.id), "message":self.messages.get(&server.id)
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
        let mut presets: Vec<String> = fs::read_dir(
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
        .collect();
        presets.sort();
        let mut host = server.config(HOST)?;
        let difficulty = host["GameDifficultyPreset"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let (game, world_error) = match self
            .world_overlay(&server, &host)
            .and_then(|overlay| self.effective_world(&server, &host, overlay))
        {
            Ok(game) => (game, None),
            Err(error) => (json!({}), Some(error.to_string())),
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
            "host":host, "game":game, "worldError":world_error, "difficulty":difficulty, "worldInstalled":server.defaults(GAME).is_file(),
            "presets":presets
        }))
    }

    fn idle(&self, server: &Server) -> Result<()> {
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
        self.idle(&server)?;
        match field(request, "kind")? {
            "host" => {
                let mut host = server.config(HOST)?;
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
        Ok(json!({"message":"Guardado. Reiniciá el servidor para aplicar la configuración."}))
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

    pub fn action(&self, id: u64, operation: &str, restart_confirmed: bool) -> Result<Job> {
        let server = self.server(id)?;
        self.idle(&server)?;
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
        if operation == "install"
            && self
                .jobs
                .values()
                .any(|value| value == "Instalando / actualizando")
        {
            return Err(invalid(
                "Esperá a que termine la otra operación de SteamCMD.",
            ));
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
        })
    }
}

pub struct Job {
    server: Server,
    home: PathBuf,
    operation: String,
    pid: Option<u32>,
}

impl Job {
    pub fn label(&self) -> &'static str {
        match self.operation.as_str() {
            "install" => "Instalando / actualizando",
            "start" => "Iniciando",
            "stop" => "Deteniendo",
            "restart" => "Reiniciando",
            "enable-items" => "Activando complemento de jugadores",
            _ => "Copiando los datos",
        }
    }

    pub fn run(&self) -> Result<String> {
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
                return Ok("Complemento instalado. Se activará al iniciar el servidor.".into());
            }
        }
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
        }
        match self.operation.as_str() {
            "stop" => Ok("Servidor detenido.".into()),
            "start" | "restart" | "enable-items" => {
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
                Ok(update_warning)
            }
            "install" => {
                self.install()?;
                Ok("Instalación de SteamCMD completada.".into())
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
                Ok(format!(
                    "Copia de la partida y configuración guardada en {}",
                    display_path(&destination)
                ))
            }
            _ => Err(invalid("Operación desconocida.")),
        }
    }

    fn install(&self) -> Result<()> {
        let steam = self.home.join("steamcmd");
        let executable = steam.join("steamcmd.exe");
        fs::create_dir_all(&steam)?;
        fs::create_dir_all(self.server.root.join("logs"))?;
        let log = fs::File::create(self.server.root.join("logs/steamcmd.log"))?;
        if !executable.is_file() {
            let bootstrap = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command",
                    r#"$ErrorActionPreference='Stop'; $zip=Join-Path $env:VR_MANAGER_STEAM 'steamcmd.zip'; Invoke-WebRequest -UseBasicParsing 'https://steamcdn-a.akamaihd.net/client/installer/steamcmd.zip' -OutFile $zip; Expand-Archive -LiteralPath $zip -DestinationPath $env:VR_MANAGER_STEAM -Force; Remove-Item -LiteralPath $zip"#])
                .env("VR_MANAGER_STEAM", display_path(&steam))
                .creation_flags(0x08000000)
                .stdout(log.try_clone()?).stderr(log.try_clone()?).status()?;
            if !bootstrap.success() || !executable.is_file() {
                return Err(invalid(
                    "Falló la descarga de SteamCMD. Revisá su registro.",
                ));
            }
        }
        let status = Command::new(&executable)
            .current_dir(&steam)
            .arg("+force_install_dir")
            .arg(display_path(&self.server.root))
            .args(["+login", "anonymous", "+app_update", "1829350", "+quit"])
            .creation_flags(0x08000000)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .status()?;
        let log =
            fs::read_to_string(self.server.root.join("logs/steamcmd.log")).unwrap_or_default();
        if !status.success()
            || !self.server.executable().is_file()
            || !log.contains("Success! App '1829350'")
        {
            return Err(invalid(
                "SteamCMD no confirmó la instalación. Revisá su registro antes de reintentar.",
            ));
        }
        Ok(())
    }
}

fn backup_folder(home: &Path, id: u64) -> PathBuf {
    home.join("backups").join(id.to_string())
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

fn read_json(path: &Path) -> Result<Value> {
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

fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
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
