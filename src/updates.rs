use crate::manager::Result;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs, io,
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const RELEASES: &str =
    "https://api.github.com/repos/TheVahlok/vrising-server-manager/releases/latest";
const DOWNLOADS: &str = "https://github.com/TheVahlok/vrising-server-manager/releases/download";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const MAX_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    digest: Option<String>,
    size: u64,
}

#[derive(Clone)]
pub struct Update {
    tag: String,
    filename: String,
    sha256: String,
    size: u64,
}

pub fn check() -> Result<Option<Update>> {
    let output = curl()
        .args([
            "--max-time",
            "12",
            "--max-filesize",
            "1048576",
            "--header",
            "Accept: application/vnd.github+json",
            "--write-out",
            "\n%{http_code}",
            RELEASES,
        ])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            "No se pudo consultar GitHub. Revisá tu conexión y volvé a intentar.",
        )
        .into());
    }
    let response = String::from_utf8(output.stdout)?;
    let (body, status) = response
        .rsplit_once('\n')
        .ok_or_else(|| io::Error::other("GitHub devolvió una respuesta inválida."))?;
    match status {
        "200" => parse_release(body),
        "404" => Err(io::Error::other(
            "El canal de GitHub todavía no tiene una versión publicada.",
        )
        .into()),
        "403" | "429" => {
            Err(io::Error::other("GitHub limitó las consultas. Probá de nuevo más tarde.").into())
        }
        _ => Err(io::Error::other(format!("GitHub devolvió HTTP {status}.")).into()),
    }
}

fn parse_release(body: &str) -> Result<Option<Update>> {
    let release: GitHubRelease = serde_json::from_str(body)?;
    let Some(latest) = release.tag_name.strip_prefix('v').and_then(version) else {
        return Err(io::Error::other("La versión publicada tiene un formato inválido.").into());
    };
    if release.draft
        || release.prerelease
        || latest <= version(CURRENT).expect("stable package version")
    {
        return Ok(None);
    }
    let filename = format!(
        "vrising-server-manager-{}-windows-x64.zip",
        release.tag_name
    );
    let asset = release
        .assets
        .into_iter()
        .find(|asset| asset.name == filename && asset.size > 0 && asset.size <= MAX_PACKAGE_BYTES)
        .ok_or_else(|| {
            io::Error::other("La versión publicada todavía no tiene un paquete de Windows.")
        })?;
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| io::Error::other("GitHub todavía no muestra el SHA-256 del paquete."))?
        .to_owned();
    Ok(Some(Update {
        tag: release.tag_name,
        filename,
        sha256,
        size: asset.size,
    }))
}

fn version(value: &str) -> Option<(u32, u32, u32)> {
    let mut parts = value.split('.');
    let mut component = || {
        let part = parts.next()?;
        if part.is_empty()
            || !part.bytes().all(|byte| byte.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
        part.parse().ok()
    };
    let parsed = (component()?, component()?, component()?);
    parts.next().is_none().then_some(parsed)
}

impl Update {
    pub fn filename(&self) -> &str {
        &self.filename
    }

    pub fn info(&self) -> Value {
        json!({"tag":self.tag, "bytes":self.size})
    }

    pub fn download(self, destination: &Path) -> Result<Value> {
        let temporary = destination.with_extension(format!("{}.part", crate::rcon::password()?));
        let result = self.download_verified(&temporary, destination);
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map(|()| json!({"path":crate::manager::display_path(destination)}))
    }

    fn download_verified(&self, temporary: &Path, destination: &Path) -> Result<()> {
        let url = format!("{DOWNLOADS}/{}/{}", self.tag, self.filename);
        let status = curl()
            .args([
                "--fail",
                "--location",
                "--max-redirs",
                "4",
                "--max-time",
                "90",
                "--max-filesize",
            ])
            .arg(self.size.to_string())
            .arg("--output")
            .arg(temporary)
            .arg(url)
            .stderr(Stdio::null())
            .status()?;
        if !status.success() || fs::metadata(temporary)?.len() != self.size {
            return Err(io::Error::other("No se pudo descargar el paquete completo.").into());
        }
        let checksum = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command",
                "(Get-FileHash -LiteralPath $env:VR_MANAGER_UPDATE_FILE -Algorithm SHA256 -ErrorAction Stop).Hash"])
            .env("VR_MANAGER_UPDATE_FILE", temporary).creation_flags(CREATE_NO_WINDOW).output()?;
        if !checksum.status.success()
            || !String::from_utf8_lossy(&checksum.stdout)
                .trim()
                .eq_ignore_ascii_case(&self.sha256)
        {
            return Err(io::Error::other(
                "El SHA-256 de la descarga no coincide con el publicado por GitHub.",
            )
            .into());
        }
        fs::rename(temporary, destination)?;
        Ok(())
    }
}

fn curl() -> Command {
    let mut command = Command::new("curl.exe");
    command.creation_flags(CREATE_NO_WINDOW).args([
        "--disable",
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--user-agent",
        "TheVahlok-VRisingServerManager",
    ]);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_new_stable_windows_packages() {
        let mut release = json!({"tag_name":"v99.0.0", "draft":false, "prerelease":false, "assets":[
            {"name":"vrising-server-manager-v99.0.0-windows-x64.zip","digest":format!("sha256:{}", "a".repeat(64)),"size":3200}
        ]});
        assert!(parse_release(&release.to_string()).unwrap().is_some());
        release["prerelease"] = true.into();
        assert!(parse_release(&release.to_string()).unwrap().is_none());
        release["prerelease"] = false.into();
        release["assets"][0]["digest"] = "sha256:wrong".into();
        assert!(parse_release(&release.to_string()).is_err());
        release["tag_name"] = format!("v{CURRENT}").into();
        assert!(parse_release(&release.to_string()).unwrap().is_none());
        assert!(version("1.02.3").is_none());
    }
}
