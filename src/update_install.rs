use crate::{
    manager::Result,
    updates::{self, Update},
};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{self, Child, Command},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
    System::Threading::{CREATE_NO_WINDOW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
};

const PREFIX: &str = ".vrmanager-update-";
const HELPER: &str = "update-helper.exe";
const NEXT: &str = "next.exe";
const BACKUP: &str = "previous.exe";
const READY: &str = "ready";

pub struct Prepared {
    target: PathBuf,
    staging: PathBuf,
    handed_off: bool,
}

impl Prepared {
    pub fn download(update: Update, verifying: impl FnOnce()) -> Result<Self> {
        let target = env::current_exe()?;
        let staging = target
            .parent()
            .ok_or_else(|| io::Error::other("No se encontró la carpeta del gestor."))?
            .join(format!("{PREFIX}{}", crate::rcon::password()?));
        fs::create_dir(&staging).map_err(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied {
                io::Error::other("La carpeta del gestor no permite escribir. Mové el gestor a una carpeta de tu usuario y volvé a intentar.")
            } else {
                error
            }
        })?;
        let prepared = Self {
            target,
            staging,
            handed_off: false,
        };
        let zip = prepared.staging.join("package.zip");
        update.download_verified(&zip, verifying)?;
        extract(&zip, &prepared.staging.join(NEXT))?;
        fs::remove_file(zip)?;
        fs::copy(&prepared.target, prepared.staging.join(HELPER))?;
        Ok(prepared)
    }

    pub fn launch(mut self, data: Option<&Path>) -> Result<()> {
        let mut helper = Command::new(self.staging.join(HELPER));
        helper
            .creation_flags(CREATE_NO_WINDOW)
            .arg("--apply-update")
            .arg(process::id().to_string())
            .arg(&self.target);
        append_data(&mut helper, data);
        helper.spawn()?;
        self.handed_off = true;
        Ok(())
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if !self.handed_off {
            let _ = fs::remove_dir_all(&self.staging);
        }
    }
}

fn extract(zip: &Path, executable: &Path) -> Result<()> {
    // Use the fixed entry at the archive root. No archive-provided paths are written to disk.
    let script = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::OpenRead($env:VR_MANAGER_UPDATE_FILE)
try {
    $matches = @($zip.Entries | Where-Object { $_.FullName -ceq 'VRising Server Manager.exe' })
    if ($matches.Count -ne 1 -or $matches[0].Length -lt 64 -or $matches[0].Length -gt 67108864) { exit 1 }
    [IO.Compression.ZipFileExtensions]::ExtractToFile($matches[0], $env:VR_MANAGER_UPDATE_EXE, $false)
    if ((Get-Item -LiteralPath $env:VR_MANAGER_UPDATE_EXE).Length -ne $matches[0].Length) { exit 1 }
} finally { $zip.Dispose() }
"#;
    let result = updates::powershell()?
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("VR_MANAGER_UPDATE_FILE", zip)
        .env("VR_MANAGER_UPDATE_EXE", executable)
        .output()?;
    if !result.status.success() {
        return Err(
            io::Error::other("El paquete no contiene un ejecutable válido del gestor.").into(),
        );
    }
    Ok(())
}

pub fn apply(args: &[OsString], data: Option<&Path>) -> Result<()> {
    let parent = args
        .first()
        .and_then(|id| id.to_str())
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| io::Error::other("Falta el proceso del gestor."))?;
    let target = args
        .get(1)
        .map(Path::new)
        .ok_or_else(|| io::Error::other("Falta el ejecutable del gestor."))?;
    let helper = env::current_exe()?;
    let staging = helper
        .parent()
        .filter(|path| valid_staging(path, target))
        .filter(|_| helper.file_name() == Some(OsStr::new(HELPER)))
        .ok_or_else(|| io::Error::other("La carpeta temporal de actualización no es válida."))?;
    wait_for_exit(parent)?;

    let backup = staging.join(BACKUP);
    let replace = fs::copy(target, &backup).and_then(|_| fs::rename(staging.join(NEXT), target));
    if replace.is_ok() {
        if let Ok(mut child) = start_app(target, data, "--update-ready", staging)
            && wait_for_ready(&mut child, &staging.join(READY))?
        {
            remove_files(staging);
            return Ok(());
        }
        fs::rename(&backup, target).map_err(|error| {
            io::Error::other(format!(
                "Windows no pudo restaurar el gestor. La copia anterior está en {}. {error}",
                crate::manager::display_path(&backup)
            ))
        })?;
    }
    start_app(target, data, "--update-recovered", staging)?;
    remove_files(staging);
    Ok(())
}

fn start_app(target: &Path, data: Option<&Path>, flag: &str, staging: &Path) -> io::Result<Child> {
    let mut command = Command::new(target);
    command
        .creation_flags(CREATE_NO_WINDOW)
        .arg(flag)
        .arg(staging);
    append_data(&mut command, data);
    command.spawn()
}

fn append_data(command: &mut Command, data: Option<&Path>) {
    if let Some(data) = data {
        command.arg("--data").arg(data);
    }
}

fn wait_for_exit(pid: u32) -> Result<()> {
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            return Ok(());
        }
        return Err(error.into());
    }
    let wait = unsafe { WaitForSingleObject(handle, 30_000) };
    unsafe { CloseHandle(handle) };
    if wait != WAIT_OBJECT_0 {
        return Err(io::Error::other(
            "El gestor anterior sigue abierto. Cerralo e intentá actualizar de nuevo.",
        )
        .into());
    }
    Ok(())
}

fn wait_for_ready(child: &mut Child, marker: &Path) -> Result<bool> {
    let deadline = Instant::now() + Duration::from_secs(35);
    while Instant::now() < deadline {
        if child.try_wait()?.is_some() {
            return Ok(false);
        }
        if marker.is_file() {
            return Ok(true);
        }
        thread::sleep(Duration::from_millis(100));
    }
    if child.try_wait()?.is_none() {
        child.kill()?;
        child.wait()?;
    }
    Ok(false)
}

fn valid_staging(staging: &Path, target: &Path) -> bool {
    target.is_absolute()
        && staging.parent() == target.parent()
        && staging
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|name| name.strip_prefix(PREFIX))
            .is_some_and(|token| {
                token.len() == 48 && token.bytes().all(|ch| ch.is_ascii_hexdigit())
            })
}

#[derive(Clone, Default)]
pub enum Startup {
    #[default]
    Normal,
    Updated(PathBuf),
    Recovered(PathBuf),
}

impl Startup {
    pub fn read(args: &[OsString]) -> Self {
        let [flag, staging, ..] = args else {
            return Self::Normal;
        };
        let staging = PathBuf::from(staging);
        if !env::current_exe().is_ok_and(|target| valid_staging(&staging, &target)) {
            return Self::Normal;
        }
        match flag.to_str() {
            Some("--update-ready") => Self::Updated(staging),
            Some("--update-recovered") => Self::Recovered(staging),
            _ => Self::Normal,
        }
    }

    pub fn started(&self) -> Result<Option<&'static str>> {
        let (staging, status) = match self {
            Self::Normal => return Ok(None),
            Self::Updated(staging) => {
                fs::write(staging.join(READY), [])?;
                (staging, "updated")
            }
            Self::Recovered(staging) => (staging, "recovered"),
        };
        let staging = staging.clone();
        thread::spawn(move || {
            // Windows holds the temporary helper executable open until the helper exits.
            for _ in 0..150 {
                if fs::remove_dir(&staging).is_ok() || !staging.exists() {
                    break;
                }
                let _ = fs::remove_file(staging.join(HELPER));
                thread::sleep(Duration::from_millis(200));
            }
        });
        Ok(Some(status))
    }

    pub fn awaiting_confirmation(&self) -> bool {
        matches!(self, Self::Updated(_))
    }
}

fn remove_files(staging: &Path) {
    for file in [NEXT, BACKUP, READY] {
        let _ = fs::remove_file(staging.join(file));
    }
}
