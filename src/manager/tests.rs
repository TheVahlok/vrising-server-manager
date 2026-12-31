use super::fsutil::{
    clean_canonical, relative_path_inside, verify_tree_identical, write_managed_marker,
};
use super::util::{backup_folder, display_path, invalid, write_json};
use super::*;
use crate::rcon;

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
    let id = manager.create(&json!({"name":"Respaldo"}))?["id"]
        .as_u64()
        .unwrap();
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
    let mut raw: Value = serde_json::from_str(&fs::read_to_string(home.0.join("servers.json"))?)?;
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
    let ext_id = manager
        .import(&json!({"root": display_path(&ext_root), "data": display_path(&ext_data)}))?["id"]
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
