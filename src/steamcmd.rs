use crate::{manager::Result, updates};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const APP: &str = "1829350";
const MAX_ATTEMPTS: u32 = 3;
const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

type Downloader<'a> = &'a dyn Fn(&Path, &File) -> Result<()>;
type Runner<'a> = &'a mut dyn FnMut(&Path, &[OsString], &File, Duration) -> io::Result<bool>;

pub fn install(steam_dir: &Path, server_root: &Path, progress: &dyn Fn(&str)) -> Result<()> {
    install_with(
        steam_dir,
        server_root,
        progress,
        &download_steamcmd,
        &mut run_process,
        Duration::from_secs(2),
    )
}

fn install_with(
    steam_dir: &Path,
    server_root: &Path,
    progress: &dyn Fn(&str),
    download: Downloader<'_>,
    run: Runner<'_>,
    retry_pause: Duration,
) -> Result<()> {
    fs::create_dir_all(steam_dir)?;
    let log_path = server_root.join("logs/steamcmd.log");
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    note(
        &mut log,
        &format!("\n=== Preparación SteamCMD ({started}) ===\n"),
    )?;

    let executable = steam_dir.join("steamcmd.exe");
    let fresh = !executable.is_file();
    if fresh {
        progress("Descargando SteamCMD…");
        if let Err(error) = download(steam_dir, &log) {
            note(
                &mut log,
                &format!("\nError descargando SteamCMD: {error}\n"),
            )?;
            return Err(error);
        }
        if !executable.is_file() {
            return Err(failure(
                &mut log,
                "SteamCMD no quedó disponible tras descargarlo.",
            ));
        }
    }

    if fresh || !steam_dir.join("package").is_dir() {
        progress("Inicializando SteamCMD…");
        note(&mut log, "\nInicializando y actualizando SteamCMD…\n")?;
        let args = vec![OsString::from("+quit")];
        for attempt in 1..=2 {
            match run(&executable, &args, &log, BOOTSTRAP_TIMEOUT) {
                Ok(true) => {
                    note(&mut log, "\nSteamCMD inicializado.\n")?;
                    break;
                }
                Ok(false) if attempt < 2 => {
                    note(
                        &mut log,
                        "\nSteamCMD está completando su autoupdate; se reintenta la inicialización.\n",
                    )?;
                    if !retry_pause.is_zero() {
                        thread::sleep(retry_pause);
                    }
                }
                Ok(false) => note(
                    &mut log,
                    "\nSteamCMD terminó la inicialización con avisos; se continúa con la instalación.\n",
                )?,
                Err(error) => note(
                    &mut log,
                    &format!("\nNo se pudo ejecutar la inicialización de SteamCMD: {error}\n"),
                )?,
            }
            if !executable.is_file() {
                return Err(failure(
                    &mut log,
                    "SteamCMD no está disponible después de la inicialización.",
                ));
            }
        }
    }

    let defaults = server_root.join("VRisingServer_Data/StreamingAssets/Settings");
    let executable_target = server_root.join("VRisingServer.exe");
    let host_defaults = defaults.join("ServerHostSettings.json");
    let game_defaults = defaults.join("ServerGameSettings.json");
    let args: Vec<OsString> = [
        "+force_install_dir".into(),
        crate::manager::display_path(server_root).into(),
        "+login".into(),
        "anonymous".into(),
        "+app_update".into(),
        APP.into(),
        "+quit".into(),
    ]
    .into_iter()
    .collect();

    for attempt in 1..=MAX_ATTEMPTS {
        progress(&if attempt == 1 {
            "Instalando el juego con SteamCMD…".to_owned()
        } else {
            format!("Reintentando instalación con SteamCMD ({attempt}/{MAX_ATTEMPTS})…")
        });
        note(
            &mut log,
            &format!("\n--- SteamCMD app_update intento {attempt}/{MAX_ATTEMPTS} ---\n"),
        )?;
        let offset = log.seek(SeekFrom::End(0))?;
        let succeeded = match run(&executable, &args, &log, UPDATE_TIMEOUT) {
            Ok(ok) => ok,
            Err(error) => {
                note(&mut log, &format!("\nError ejecutando SteamCMD: {error}\n"))?;
                false
            }
        };
        log.flush()?;
        let output = read_from(&log_path, offset);
        let files_ready = fs::metadata(&executable_target)
            .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
            && json_defaults_ready(&host_defaults)
            && json_defaults_ready(&game_defaults);
        let confirmed = output.contains(&format!("Success! App '{APP}'"));
        if succeeded && confirmed && files_ready {
            note(
                &mut log,
                "\nSteamCMD confirmó la instalación y sus archivos.\n",
            )?;
            return Ok(());
        }
        let reason = if !succeeded {
            "SteamCMD terminó con error o se agotó el tiempo de espera."
        } else if !confirmed {
            "SteamCMD no confirmó la instalación en esta ejecución."
        } else {
            "La instalación quedó incompleta (faltan archivos o configuraciones base)."
        };
        note(&mut log, &format!("\n{reason}\n"))?;
        if attempt < MAX_ATTEMPTS && !retry_pause.is_zero() {
            thread::sleep(retry_pause);
        }
    }
    Err(failure(
        &mut log,
        "SteamCMD no confirmó la instalación del juego tras varios intentos. Revisá Registros → SteamCMD y reintentá la instalación.",
    ))
}

fn download_steamcmd(steam_dir: &Path, log: &File) -> Result<()> {
    let status = updates::powershell()?
        .args(["-NoProfile", "-NonInteractive", "-Command",
            r#"$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'; $zip=Join-Path $env:VR_MANAGER_STEAM 'steamcmd.zip'; if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }; Invoke-WebRequest -UseBasicParsing 'https://steamcdn-a.akamaihd.net/client/installer/steamcmd.zip' -OutFile $zip; Expand-Archive -LiteralPath $zip -DestinationPath $env:VR_MANAGER_STEAM -Force; Remove-Item -LiteralPath $zip"#])
        .env("VR_MANAGER_STEAM", crate::manager::display_path(steam_dir))
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .status()?;
    if !status.success() || !steam_dir.join("steamcmd.exe").is_file() {
        return Err(io::Error::other(
            "Falló la descarga de SteamCMD. Revisá Registros → SteamCMD y reintentá la instalación.",
        )
        .into());
    }
    Ok(())
}

fn run_process(
    executable: &Path,
    args: &[OsString],
    log: &File,
    timeout: Duration,
) -> io::Result<bool> {
    let mut child = Command::new(executable)
        .current_dir(executable.parent().unwrap_or_else(|| Path::new(".")))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .spawn()?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(200));
    }
}

fn json_defaults_ready(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    fs::read_to_string(path).is_ok_and(|raw| {
        serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}'))
            .is_ok_and(|value| value.is_object())
    })
}

fn read_from(path: &Path, offset: u64) -> String {
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    let _ = file.take(16 * 1024 * 1024).read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

fn note(log: &mut File, text: &str) -> io::Result<()> {
    log.write_all(text.as_bytes())?;
    log.flush()
}

fn failure(log: &mut File, message: &str) -> crate::manager::ManagerError {
    let _ = note(log, &format!("\nERROR: {message}\n"));
    crate::manager::ManagerError::Failure(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::PathBuf, sync::Mutex};

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn workspace() -> TempDir {
        let path = std::env::temp_dir().join(format!(
            "vrmanager-steamcmd-test-{}",
            crate::rcon::password().unwrap()
        ));
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    fn write_fake_server(root: &Path) {
        fs::create_dir_all(root.join("VRisingServer_Data/StreamingAssets/Settings")).unwrap();
        fs::write(root.join("VRisingServer.exe"), b"fake-exe").unwrap();
        fs::write(
            root.join("VRisingServer_Data/StreamingAssets/Settings/ServerHostSettings.json"),
            b"{}",
        )
        .unwrap();
        fs::write(
            root.join("VRisingServer_Data/StreamingAssets/Settings/ServerGameSettings.json"),
            b"{}",
        )
        .unwrap();
    }

    fn no_download(steam: &Path, _log: &File) -> Result<()> {
        fs::create_dir_all(steam)?;
        fs::write(steam.join("steamcmd.exe"), b"fake-steamcmd")?;
        Ok(())
    }

    #[test]
    fn recovers_bootstrap_and_ignores_stale_success_messages() {
        let temp = workspace();
        let steam = temp.0.join("steamcmd");
        let root = temp.0.join("server");
        fs::create_dir_all(&steam).unwrap();
        fs::write(steam.join("steamcmd.exe"), b"old").unwrap();
        // An old run left Success in the log and even the executable behind, without defaults.
        fs::create_dir_all(root.join("logs")).unwrap();
        fs::write(
            root.join("logs/steamcmd.log"),
            b"Success! App '1829350' fully installed.\n",
        )
        .unwrap();

        let calls = Mutex::new(Vec::<String>::new());
        let mut run = |exe: &Path, args: &[OsString], log: &File, _timeout: Duration| {
            assert_eq!(exe, steam.join("steamcmd.exe"));
            let label = args
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ");
            calls.lock().unwrap().push(label.clone());
            let mut out = log;
            if label == "+quit" {
                out.write_all(b"bootstrapped\n")?;
                fs::create_dir_all(steam.join("package")).unwrap();
                return Ok(true);
            }
            let attempt = calls
                .lock()
                .unwrap()
                .iter()
                .filter(|entry| entry.as_str() != "+quit")
                .count();
            if attempt == 1 {
                // First run self-updates / exits transiently without app success.
                out.write_all(b"Updating SteamCMD... exiting\n")?;
                return Ok(false);
            }
            write_fake_server(&root);
            out.write_all(b"Success! App '1829350' fully installed.\n")?;
            Ok(true)
        };
        let phases = Mutex::new(Vec::new());
        let progress = |phase: &str| phases.lock().unwrap().push(phase.to_owned());
        install_with(
            &steam,
            &root,
            &progress,
            &no_download,
            &mut run,
            Duration::ZERO,
        )
        .unwrap();

        let calls = calls.lock().unwrap();
        assert_eq!(calls.first().map(String::as_str), Some("+quit"));
        assert_eq!(
            calls
                .iter()
                .filter(|entry| entry.as_str() != "+quit")
                .count(),
            2
        );
        let log = fs::read_to_string(root.join("logs/steamcmd.log")).unwrap();
        assert!(log.contains("Updating SteamCMD... exiting"));
        assert!(log.contains("SteamCMD confirmó la instalación y sus archivos."));
        assert!(phases.lock().unwrap().len() >= 2);
    }

    #[test]
    fn fresh_download_bootstraps_and_retries_until_bounded_limit() {
        let temp = workspace();
        let steam = temp.0.join("steamcmd");
        let root = temp.0.join("server");
        let app_attempts = Mutex::new(0);
        let mut run = |_exe: &Path, args: &[OsString], log: &File, _timeout: Duration| {
            let mut out = log;
            out.write_all(b"run output\n")?;
            if args.first().map(OsString::as_os_str) == Some("+quit".as_ref()) {
                fs::create_dir_all(steam.join("package")).unwrap();
                return Ok(true);
            }
            let mut count = app_attempts.lock().unwrap();
            *count += 1;
            // Simulate Steam claiming success without writing the defaults files.
            out.write_all(b"Success! App '1829350' fully installed.\n")?;
            if *count == 3 {
                write_fake_server(&root);
            }
            Ok(true)
        };
        install_with(
            &steam,
            &root,
            &|_| {},
            &no_download,
            &mut run,
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(*app_attempts.lock().unwrap(), 3);

        // Exhausted attempts fail with an actionable error and preserve every attempt's log.
        let steam2 = temp.0.join("steamcmd2");
        let root2 = temp.0.join("server2");
        fs::create_dir_all(&steam2).unwrap();
        fs::write(steam2.join("steamcmd.exe"), b"fake").unwrap();
        fs::create_dir_all(steam2.join("package")).unwrap();
        let runs = Mutex::new(0);
        let mut run_fail = |_exe: &Path, _args: &[OsString], log: &File, _timeout: Duration| {
            let mut count = runs.lock().unwrap();
            *count += 1;
            let mut out = log;
            out.write_all(format!("attempt {}\n", *count).as_bytes())?;
            Ok(true)
        };
        let error = install_with(
            &steam2,
            &root2,
            &|_| {},
            &no_download,
            &mut run_fail,
            Duration::ZERO,
        )
        .unwrap_err();
        assert_eq!(*runs.lock().unwrap(), 3);
        assert!(error.to_string().contains("Registros → SteamCMD"));
        let log = fs::read_to_string(root2.join("logs/steamcmd.log")).unwrap();
        for attempt in 1..=3 {
            assert!(log.contains(&format!("attempt {attempt}")));
        }
    }

    #[test]
    fn rejects_directories_or_invalid_json_as_defaults() {
        let temp = workspace();
        let steam = temp.0.join("steamcmd");
        let root = temp.0.join("server");
        fs::create_dir_all(steam.join("package")).unwrap();
        fs::create_dir_all(&steam).unwrap();
        fs::write(steam.join("steamcmd.exe"), b"fake").unwrap();

        let mut run = |_exe: &Path, _args: &[OsString], log: &File, _timeout: Duration| {
            let mut out = log;
            out.write_all(b"Success! App '1829350' fully installed.\n")?;
            let host_path =
                root.join("VRisingServer_Data/StreamingAssets/Settings/ServerHostSettings.json");
            if host_path.is_dir() {
                fs::remove_dir_all(&host_path).unwrap();
            }
            write_fake_server(&root);
            // A directory has a non-zero metadata length on Windows, and broken JSON is not valid defaults.
            fs::remove_file(&host_path).unwrap();
            fs::create_dir_all(
                root.join("VRisingServer_Data/StreamingAssets/Settings/ServerHostSettings.json"),
            )
            .unwrap();
            fs::write(
                root.join("VRisingServer_Data/StreamingAssets/Settings/ServerGameSettings.json"),
                b"{partial",
            )
            .unwrap();
            Ok(true)
        };
        assert!(
            install_with(
                &steam,
                &root,
                &|_| {},
                &no_download,
                &mut run,
                Duration::ZERO
            )
            .is_err()
        );
    }
}
