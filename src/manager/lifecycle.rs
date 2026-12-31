use super::fsutil::{
    clean_canonical, comparable_components, components_overlap, has_staging_component,
    is_component_prefix, relative_path_inside, reparse_free_dir, write_managed_marker,
};
use super::util::{display_path, field, invalid, read_json, same_path, write_atomic, write_json};
use super::*;
use crate::{rcon, tunnel};
use serde_json::{Value, json};
use std::{
    fs, io,
    net::{TcpListener, UdpSocket},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};

impl Manager {
    pub(super) fn validate_managed_root(&self, server: &Server) -> Result<()> {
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

    pub(super) fn ensure_no_other_overlap(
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

    pub(super) fn validate_reserved_target(&self, root: &Path, data: &Path) -> Result<()> {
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

    pub(super) fn validate_move_target(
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

    pub(super) fn staging_base(&self) -> PathBuf {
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

    pub(super) fn commit_move_registry(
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
}
