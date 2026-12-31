use crate::{manager::Result, rcon, updates};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

const PLUGIN: &str = "BepInEx/plugins/VRisingManager.Items.dll";
const PROVENANCE: &str = "BepInEx/plugins/VRisingManager.Items.provenance.json";
const PROVENANCE_FORMAT: &str = "vrmanager-plugin-provenance";
// Known plugin builds produced by the manager's build pipeline (CI builds and deterministic
// local builds of Plugin.cs). Unlisted local builds from this manager are recognized through
// the provenance receipt written whenever this manager installs the plugin.
const PREVIOUS_PLUGIN_HASHES: [&str; 4] = [
    "d8d7780f403ffe52ef60b5a6b1bbd3e6844baa28ca7d8fd6ed894c1193ade996",
    "b4492a033cdf059c96b0bcdb14aad287da8b94da8b93147c2ed0d863a7ad0895",
    "022e06a113a5815f89361f10d28c6e85fdc8891be2a30967c44c43b02ae14553",
    "ee3c86dcdef48c883168d4b64dec1a98e5508224b7e6f1327344d96be64d653d",
];
const HEARTBEAT_MAX_AGE: Duration = Duration::from_secs(5);
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(12);
const LOADER: &str =
    "https://thunderstore.io/package/download/BepInEx/BepInExPack_V_Rising/1.733.2/";
const LOADER_HASH: &str = "eabfb53d80bed427ddbd1ecf8af4dcd6e82e152809d44ab3218d0a09984f491c";
const PLUGIN_BYTES: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/items/bin/Items/release/VRisingManager.Items.dll"
));

#[derive(Deserialize, Serialize)]
pub struct Item {
    pub id: i32,
    pub name: String,
    prefab: String,
}

pub fn catalog() -> &'static [Item] {
    static ITEMS: OnceLock<Vec<Item>> = OnceLock::new();
    ITEMS.get_or_init(|| {
        serde_json::from_str(include_str!("../ui/items-latam.json")).expect("valid item catalog")
    })
}

pub fn installed(root: &Path) -> bool {
    root.join(PLUGIN).is_file()
}

pub fn current(root: &Path) -> bool {
    fs::read(root.join(PLUGIN)).is_ok_and(|bytes| bytes == PLUGIN_BYTES)
}

fn sha256_hex(bytes: &[u8]) -> io::Result<String> {
    let mut digest = [0u8; 32];
    let len = u32::try_from(bytes.len())
        .map_err(|_| io::Error::other("El archivo del complemento es demasiado grande."))?;
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            bytes.as_ptr(),
            len,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    if status != 0 {
        return Err(io::Error::other(
            "Windows no pudo calcular la huella SHA-256 del complemento.",
        ));
    }
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn provenance_path(root: &Path) -> PathBuf {
    root.join(PROVENANCE)
}

fn write_provenance_for_hash(root: &Path, hash: &str) -> Result<()> {
    let target = provenance_path(root);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let staged = target.with_extension(format!("json.{}.tmp", rcon::password()?));
    let payload = json!({"format": PROVENANCE_FORMAT, "sha256": hash});
    fs::write(&staged, serde_json::to_vec(&payload)?)?;
    if let Err(error) = fs::rename(&staged, &target) {
        let _ = fs::remove_file(staged);
        return Err(error.into());
    }
    Ok(())
}

fn record_provenance(root: &Path) -> Result<()> {
    let hash = sha256_hex(PLUGIN_BYTES)?;
    write_provenance_for_hash(root, &hash)
}

fn matches_recorded_provenance(root: &Path, installed_hash: &str) -> bool {
    let Ok(raw) = fs::read_to_string(provenance_path(root)) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    value["format"] == PROVENANCE_FORMAT
        && value["sha256"]
            .as_str()
            .is_some_and(|hash| hash.eq_ignore_ascii_case(installed_hash))
}

pub fn check_upgrade(root: &Path) -> Result<()> {
    if !installed(root) || current(root) {
        return Ok(());
    }
    // Native in-memory SHA-256: instant and never depends on spawning PowerShell.
    let installed_hash = sha256_hex(&fs::read(root.join(PLUGIN))?)?;
    let known_build = PREVIOUS_PLUGIN_HASHES
        .iter()
        .any(|hash| hash.eq_ignore_ascii_case(&installed_hash));
    // Provenance also covers local builds compiled with another SDK version: they are allowed
    // only if the file on disk still matches byte-for-byte what a previous manager installed.
    if known_build || matches_recorded_provenance(root, &installed_hash) {
        return Ok(());
    }
    Err(io::Error::other(
        "El archivo del complemento no coincide con una versión instalada por el gestor.",
    )
    .into())
}

fn loader_installed(root: &Path) -> bool {
    root.join("winhttp.dll").is_file()
        && root.join("doorstop_config.ini").is_file()
        && root.join("BepInEx/core/BepInEx.Unity.IL2CPP.dll").is_file()
}

pub fn install(root: &Path) -> Result<()> {
    if !loader_installed(root) {
        install_loader(root)?;
    }
    let config = fs::read_to_string(root.join("doorstop_config.ini"))?;
    let enabled = config.lines().any(|line| {
        line.split_once('=').is_some_and(|(key, value)| {
            key.trim().eq_ignore_ascii_case("enabled") && value.trim().eq_ignore_ascii_case("true")
        })
    });
    if !enabled {
        return Err(io::Error::other("BepInEx está desactivado en esta instalación.").into());
    }
    if current(root) {
        // Heal provenance receipt on already-current installs (best-effort).
        let _ = record_provenance(root);
        return Ok(());
    }
    check_upgrade(root)?;
    let target = root.join(PLUGIN);
    let folder = target.parent().unwrap();
    fs::create_dir_all(folder)?;
    let staged = folder.join(format!("{}.tmp", rcon::password()?));
    fs::write(&staged, PLUGIN_BYTES)?;
    let installed = fs::rename(&staged, &target);
    if installed.is_err() {
        let _ = fs::remove_file(staged);
    }
    installed?;
    let _ = record_provenance(root);
    Ok(())
}

fn install_loader(root: &Path) -> Result<()> {
    const FILES: [&str; 5] = [
        "BepInEx",
        "dotnet",
        ".doorstop_version",
        "doorstop_config.ini",
        "winhttp.dll",
    ];
    if FILES.iter().any(|file| root.join(file).exists()) {
        return Err(io::Error::other(
            "Hay una instalación parcial o incompatible de BepInEx. Revisá los archivos del servidor.",
        ).into());
    }

    let staging = root.join(format!(".vrmanager-items-{}", rcon::password()?));
    fs::create_dir(&staging)?;
    let result = (|| -> Result<()> {
        let archive = staging.join("loader.zip");
        let download = updates::curl()?
            .args([
                "--fail",
                "--location",
                "--max-redirs",
                "5",
                "--connect-timeout",
                "15",
                "--max-time",
                "120",
                "--max-filesize",
                "40000000",
                "--output",
            ])
            .arg(&archive)
            .arg(LOADER)
            .output()?;
        if !download.status.success() {
            return Err(io::Error::other(format!(
                "No se pudo descargar BepInEx. Revisá la conexión y volvé a intentar. ({})",
                download.status,
            ))
            .into());
        }
        let output = updates::powershell()?
            .env_remove("PSModulePath")
            .args(["-NoProfile", "-NonInteractive", "-Command", "
                $ErrorActionPreference = 'Stop'
                $zip = Join-Path $env:VRMANAGER_ITEMS_STAGING 'loader.zip'
                $ProgressPreference = 'SilentlyContinue'
                if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -ne $env:VRMANAGER_ITEMS_HASH) { exit 2 }
                Expand-Archive -LiteralPath $zip -DestinationPath $env:VRMANAGER_ITEMS_STAGING
                $config = Join-Path $env:VRMANAGER_ITEMS_STAGING 'BepInExPack_V_Rising/BepInEx/config/BepInEx.cfg'
                $settings = [IO.File]::ReadAllText($config).Replace('http://unity.bepinex.dev/', 'https://unity.bepinex.dev/')
                [IO.File]::WriteAllText($config, $settings)
            "])
            .env("VRMANAGER_ITEMS_STAGING", &staging)
            .env("VRMANAGER_ITEMS_HASH", LOADER_HASH)
            .output()?;
        if !output.status.success() {
            if output.status.code() == Some(2) {
                return Err(io::Error::other(
                    "La descarga de BepInEx no coincide con la versión verificada.",
                )
                .into());
            }
            let location = root.join("logs");
            let _ = fs::create_dir_all(&location)
                .and_then(|()| fs::write(location.join("items-setup.log"), &output.stderr));
            return Err(io::Error::other(
                "No se pudo preparar BepInEx. Revisá logs/items-setup.log de esta instancia.",
            )
            .into());
        }

        let package = staging.join("BepInExPack_V_Rising");
        let mut moved = Vec::new();
        for file in FILES {
            // Renaming new entries keeps any existing mod setup in place.
            if let Err(error) = fs::rename(package.join(file), root.join(file)) {
                for previous in moved.into_iter().rev() {
                    let _ = fs::rename(root.join(previous), package.join(previous));
                }
                return Err(error.into());
            }
            moved.push(file);
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(staging);
    result
}

fn session_pointer(home: &Path, id: u64) -> PathBuf {
    home.join(format!("{id}.items-session"))
}

fn session_path(home: &Path, id: u64, key: &str) -> PathBuf {
    home.join(format!("items-{id}-{key}"))
}

fn valid_key(key: &str) -> bool {
    key.len() == 48 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn begin_session(home: &Path, id: u64) -> Result<PathBuf> {
    let pointer = session_pointer(home, id);
    let key = rcon::password()?;
    let folder = session_path(home, id, &key);
    fs::create_dir(&folder)?;
    let previous = fs::read_to_string(&pointer).unwrap_or_default();
    if let Err(error) = fs::write(pointer, &key) {
        let _ = fs::remove_dir(&folder);
        return Err(error.into());
    }
    if valid_key(&previous) {
        let _ = fs::remove_dir_all(session_path(home, id, &previous));
    }
    Ok(folder)
}

pub fn running_session(home: &Path, id: u64, pid: u32) -> Option<PathBuf> {
    let key = fs::read_to_string(session_pointer(home, id)).ok()?;
    if !valid_key(&key) {
        return None;
    }
    let path = session_path(home, id, &key);
    let marker = path.join("ready-v3");
    let age = fs::metadata(&marker)
        .ok()?
        .modified()
        .ok()?
        .elapsed()
        .ok()?;
    let process = fs::read_to_string(marker).ok()?.parse::<u32>().ok()?;
    (process == pid && age <= HEARTBEAT_MAX_AGE).then_some(path)
}

pub struct Gift {
    path: PathBuf,
    item: &'static Item,
    steam_id: String,
    amount: u64,
}

impl Gift {
    pub fn new(path: PathBuf, steam_id: &str, item: i32, amount: u64) -> Result<Self> {
        let item = catalog()
            .iter()
            .find(|entry| entry.id == item)
            .ok_or_else(|| io::Error::other("Seleccioná un objeto del catálogo."))?;
        if !(1..=1000).contains(&amount) {
            return Err(io::Error::other("Ingresá una cantidad entre 1 y 1000.").into());
        }
        Ok(Self {
            path,
            item,
            steam_id: steam_id.into(),
            amount,
        })
    }

    pub fn deliver(&self) -> Result<Value> {
        let data = json!({
            "SteamId": self.steam_id, "Item": self.item.id, "Amount": self.amount,
        });
        self.confirm(&send_request(
            &self.path,
            data,
            "El servidor no confirmó la entrega. Revisá el inventario antes de volver a intentar.",
        )?)
    }

    fn confirm(&self, response: &Value) -> Result<Value> {
        let added = response["Added"].as_u64().unwrap_or(0);
        let message = match response["Status"].as_str() {
            Some("ok") if added == self.amount => {
                return Ok(json!({
                    "message": format!("Entregaste {added} × {}.", self.item.name)
                }));
            }
            Some("ok") if (1..self.amount).contains(&added) => {
                return Ok(json!({
                    "message": format!("Entregaste {added} de {} × {}. El resto no entró en el inventario.", self.amount, self.item.name)
                }));
            }
            Some("offline") => "El jugador debe estar conectado y tener un personaje activo.",
            Some("item") => "Este objeto no está disponible en la versión del servidor.",
            Some("inventory") => "No hay espacio para este objeto en el inventario.",
            Some("invalid") => "La solicitud venció. Podés volver a intentar.",
            _ => {
                "El servidor no confirmó la entrega. Revisá el inventario antes de volver a intentar."
            }
        };
        Err(io::Error::other(message).into())
    }
}

pub enum Destination {
    Player(String),
    Map { x: f64, z: f64 },
}

pub struct Teleport {
    pub path: PathBuf,
    pub steam_id: String,
    pub destination: Destination,
}

impl Teleport {
    pub fn execute(&self) -> Result<Value> {
        let mut data = json!({"Action": "teleport", "SteamId": self.steam_id});
        match &self.destination {
            Destination::Player(target) => data["TargetSteamId"] = json!(target),
            Destination::Map { x, z } => {
                data["X"] = json!(x);
                data["Z"] = json!(z);
            }
        }
        let response = send_request(
            &self.path,
            data,
            "El servidor no confirmó el teletransporte. Verificá la posición antes de volver a intentar.",
        )?;
        let message = match response["Status"].as_str() {
            Some("moved") => return Ok(json!({"message": "Teletransporte completado."})),
            Some("offline") => {
                "El jugador que querés mover debe estar conectado y tener un personaje activo."
            }
            Some("destination-offline") => {
                "El jugador de destino ya no está conectado o no tiene un personaje activo."
            }
            Some("ground") => "No hay terreno seguro en ese punto. Elegí otro lugar del mapa.",
            Some("invalid") => "El destino no es válido o la solicitud venció.",
            _ => "El servidor no pudo confirmar el teletransporte.",
        };
        Err(io::Error::other(message).into())
    }
}

fn send_request(path: &Path, mut data: Value, no_confirmation: &str) -> Result<Value> {
    let base = path.join(rcon::password()?);
    data["Expires"] = json!(
        (SystemTime::now() + DELIVERY_TIMEOUT)
            .duration_since(UNIX_EPOCH)?
            .as_secs()
    );
    let staged = base.with_extension("tmp");
    let request = base.with_extension("request");
    let reply = base.with_extension("reply");
    fs::write(&staged, serde_json::to_vec(&data)?)?;
    if let Err(error) = fs::rename(&staged, &request) {
        let _ = fs::remove_file(staged);
        return Err(error.into());
    }
    let deadline = Instant::now() + DELIVERY_TIMEOUT;
    loop {
        match fs::read(&reply) {
            Ok(response) => {
                let _ = fs::remove_file(&reply);
                return Ok(serde_json::from_slice(&response)?);
            }
            Err(_) if Instant::now() >= deadline => {
                let message = if fs::remove_file(&request).is_ok() {
                    "El complemento dejó de responder. La solicitud se canceló y podés volver a intentar."
                } else {
                    no_confirmation
                };
                return Err(io::Error::other(message).into());
            }
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_requires_a_fresh_heartbeat_from_this_process() -> Result<()> {
        let home = std::env::temp_dir().join(format!("vrmanager-test-{}", rcon::password()?));
        fs::create_dir(&home)?;
        let result = (|| -> Result<()> {
            let path = begin_session(&home, 1)?;
            fs::write(path.join("ready"), "123")?;
            assert!(running_session(&home, 1, 123).is_none());

            let marker = path.join("ready-v3");
            fs::write(&marker, "123")?;
            assert_eq!(running_session(&home, 1, 123), Some(path));
            assert!(running_session(&home, 1, 456).is_none());
            let stale = SystemTime::now() - HEARTBEAT_MAX_AGE - Duration::from_secs(1);
            fs::OpenOptions::new()
                .write(true)
                .open(marker)?
                .set_times(fs::FileTimes::new().set_modified(stale))?;
            assert!(running_session(&home, 1, 123).is_none());
            Ok(())
        })();
        fs::remove_dir_all(home)?;
        result
    }

    #[test]
    fn installs_into_existing_loader_without_overwriting_foreign_plugins() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vrmanager-items-test-{}", rcon::password()?));
        fs::create_dir_all(root.join("BepInEx/core"))?;
        fs::write(root.join("winhttp.dll"), b"foreign-loader")?;
        fs::write(root.join("doorstop_config.ini"), b"enabled=true")?;
        fs::write(root.join("BepInEx/core/BepInEx.Unity.IL2CPP.dll"), b"core")?;

        let result = (|| -> Result<()> {
            install(&root)?;
            assert!(current(&root));

            // A plugin file the manager does not recognize is never replaced.
            fs::write(root.join(PLUGIN), b"other-plugin")?;
            assert!(install(&root).is_err());
            assert_eq!(fs::read(root.join(PLUGIN))?, b"other-plugin");
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn sha256_native_matches_reference_vector() {
        assert_eq!(
            sha256_hex(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"").unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn manager_installed_local_build_upgrades_without_loop_and_tampering_is_blocked() -> Result<()>
    {
        let root = std::env::temp_dir().join(format!("vrmanager-items-prov-{}", rcon::password()?));
        fs::create_dir_all(root.join("BepInEx/core"))?;
        fs::create_dir_all(root.join("BepInEx/plugins"))?;
        fs::write(root.join("winhttp.dll"), b"loader")?;
        fs::write(root.join("doorstop_config.ini"), b"enabled=true")?;
        fs::write(root.join("BepInEx/core/BepInEx.Unity.IL2CPP.dll"), b"core")?;

        let result = (|| -> Result<()> {
            // A local build with different metadata bytes and NO receipt is not blindly trusted.
            let mut local_build = PLUGIN_BYTES.to_vec();
            local_build[100] ^= 0x5A;
            let target = root.join(PLUGIN);
            fs::write(&target, &local_build)?;
            assert!(install(&root).is_err());
            assert_eq!(fs::read(&target)?, local_build);

            // Once recorded as installed by the manager (matching its exact hash), it updates cleanly.
            let local_hash = sha256_hex(&local_build)?;
            write_provenance_for_hash(&root, &local_hash)?;
            install(&root)?;
            assert!(current(&root));
            assert!(provenance_path(&root).is_file());
            // Second install is a no-op (no repeated upgrade attempts).
            install(&root)?;
            assert!(current(&root));

            // If someone replaces or tampers the file on disk afterwards, receipt no longer matches.
            let mut tampered = PLUGIN_BYTES.to_vec();
            tampered[200] ^= 0x11;
            fs::write(&target, &tampered)?;
            assert!(install(&root).is_err());
            assert_eq!(fs::read(&target)?, tampered);
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn refuses_partial_foreign_bepinex_without_touching_files() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vrmanager-items-test-{}", rcon::password()?));
        fs::create_dir_all(&root)?;
        let result = (|| -> Result<()> {
            fs::write(root.join("doorstop_config.ini"), b"foreign-config")?;
            assert!(install(&root).is_err());
            assert_eq!(
                fs::read_to_string(root.join("doorstop_config.ini"))?,
                "foreign-config"
            );
            assert!(!installed(&root));
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
}
