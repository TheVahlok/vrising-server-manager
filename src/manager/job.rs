use super::util::{
    append_install_log, backup_folder, copy_tree, display_path, invalid, number, running_now,
    stamp, write_atomic,
};
use super::*;
use crate::{items, process, rcon, steamcmd, tunnel};
use std::{
    fs,
    net::UdpSocket,
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::Duration,
};

impl Manager {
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
