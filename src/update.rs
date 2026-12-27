//! Actualizaciones: la app desde GitHub y el motor desde Spotify.

use crate::config;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/jtapiaa22/SpotiJGX/releases/latest";
const DOWNLOADS: &str = "https://github.com/jtapiaa22/SpotiJGX/releases/download/";
/// Spotify no permite redistribuir el motor, así que cada uno lo baja de su servidor.
const ENGINE: &str = "https://soloist-builds.spotifycdn.com/soloist_release_windows_x86_64.zip";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    url: String,
    sha256: String,
}

#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.trim_start_matches('v').split('.').map(|part| part.parse().ok());
    let parsed = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(parsed)
}

/// La versión publicada, solo si es más nueva y trae un instalador verificable de este repositorio.
fn newer(raw: RawRelease, current: &str) -> Option<Release> {
    if numbers(&raw.tag_name)? <= numbers(current)? {
        return None;
    }
    let asset = raw.assets.into_iter().find(|asset| asset.name.ends_with("-Setup.exe"))?;
    let sha256 = asset.digest?.strip_prefix("sha256:")?.to_lowercase();
    asset.browser_download_url.starts_with(DOWNLOADS).then(|| Release {
        version: raw.tag_name.trim_start_matches('v').to_owned(),
        url: asset.browser_download_url,
        sha256,
    })
}

fn agent(limit: Duration) -> ureq::Agent {
    crate::api::agent_with(limit)
}

fn offline(error: impl std::fmt::Display) -> String {
    format!("No se pudo descargar: {error}")
}

pub fn check() -> Result<Option<Release>> {
    let mut response = agent(Duration::from_secs(20))
        .get(LATEST)
        .header("User-Agent", "SpotyJGX")
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("Sin conexión con GitHub: {e}"))?;
    match response.status().as_u16() {
        200 => {
            let raw = response.body_mut().read_json().map_err(|e| format!("Respuesta inesperada de GitHub: {e}"))?;
            Ok(newer(raw, VERSION))
        }
        404 => Ok(None),
        status => Err(format!("GitHub no respondió bien (HTTP {status}). Probá más tarde.")),
    }
}

/// Baja a un archivo avisando el avance (0 a 1) y devuelve su SHA-256.
fn fetch(url: &str, target: &Path, progress: &dyn Fn(f32)) -> Result<String> {
    let response = agent(Duration::from_secs(900))
        .get(url)
        .header("User-Agent", "SpotyJGX")
        .call()
        .map_err(offline)?;
    if response.status().as_u16() != 200 {
        return Err(offline(format!("HTTP {}", response.status().as_u16())));
    }
    let total: u64 =
        response.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse().ok()).unwrap_or(0);
    let mut reader = response.into_body().into_reader();
    let mut file = std::fs::File::create(target).map_err(offline)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let (mut done, mut shown) = (0u64, 0u64);
    loop {
        let count = reader.read(&mut buffer).map_err(offline)?;
        if count == 0 {
            break;
        }
        file.write_all(&buffer[..count]).map_err(offline)?;
        hash.update(&buffer[..count]);
        done += count as u64;
        // Un aviso por punto porcentual alcanza para la barra.
        if total > 0 && done * 100 / total != shown {
            shown = done * 100 / total;
            progress(done as f32 / total as f32);
        }
    }
    if total > 0 && done != total {
        return Err(offline("la conexión se cortó"));
    }
    Ok(hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Carpeta de trabajo vacía. Solo contiene descargas nuestras.
fn workspace() -> Result<PathBuf> {
    let folder = config::data_dir().join("update");
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).map_err(offline)?;
    Ok(folder)
}

pub fn download(release: &Release, progress: &dyn Fn(f32)) -> Result<PathBuf> {
    let target = workspace()?.join("SpotyJGX-Setup.exe");
    if fetch(&release.url, &target, progress)? != release.sha256 {
        let _ = std::fs::remove_file(&target);
        return Err("La descarga no coincide con la publicada, así que no se instaló.".into());
    }
    Ok(target)
}

/// Lanza el instalador en silencio: espera a que la app se cierre, la reemplaza y la vuelve a abrir.
pub fn install(setup: &Path) -> Result<()> {
    Command::new(setup).args(["/S", "/UPDATE"]).spawn().map(drop).map_err(|e| format!("No se pudo instalar: {e}"))
}

/// Baja el motor, comprueba que esté firmado por Spotify y devuelve la carpeta lista para copiar.
pub fn download_engine(progress: &dyn Fn(f32)) -> Result<PathBuf> {
    let folder = workspace()?;
    let zip = folder.join("soloist.zip");
    fetch(ENGINE, &zip, progress)?;
    let unpacked = folder.join("engine");
    std::fs::create_dir_all(&unpacked).map_err(offline)?;
    let tar = system32().join("tar.exe");
    let extracted = Command::new(tar)
        .arg("-xf")
        .arg(&zip)
        .arg("-C")
        .arg(&unpacked)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|status| status.success());
    let source = find_engine(&unpacked).filter(|_| extracted).ok_or("No se pudo abrir la descarga del motor.")?;
    if !signed_by_spotify(&source.join("soloist.exe")) {
        let _ = std::fs::remove_dir_all(&folder);
        return Err("El motor descargado no tiene la firma de Spotify, así que no se instaló.".into());
    }
    Ok(source)
}

/// Reemplaza el motor. Tiene que estar detenido; Windows tarda un instante en soltar el archivo.
pub fn place_engine(source: &Path) -> std::io::Result<()> {
    let target = config::home().join("engine");
    std::fs::create_dir_all(&target)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let mut tries = 0;
        while let Err(error) = std::fs::copy(entry.path(), target.join(entry.file_name())) {
            tries += 1;
            if tries == 50 {
                return Err(error);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let _ = std::fs::remove_dir_all(config::data_dir().join("update"));
    Ok(())
}

fn find_engine(folder: &Path) -> Option<PathBuf> {
    if folder.join("soloist.exe").is_file() {
        return Some(folder.to_owned());
    }
    let folders = std::fs::read_dir(folder).ok()?.flatten().map(|entry| entry.path());
    folders.into_iter().find(|path| path.join("soloist.exe").is_file())
}

fn system32() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32")
}

fn signed_by_spotify(file: &Path) -> bool {
    const SCRIPT: &str = "$s = Get-AuthenticodeSignature -LiteralPath $env:SPOTYJGX_FILE; \
        if ($s.Status -eq 'Valid' -and $s.SignerCertificate.Subject -match '(^|, )O=Spotify AB(,|$)') { exit 0 }; exit 1";
    Command::new(system32().join("WindowsPowerShell\\v1.0\\powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("SPOTYJGX_FILE", file)
        .env_remove("PSModulePath")
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, url: &str, digest: Option<&str>) -> RawRelease {
        let asset = Asset {
            name: "SpotyJGX-Setup.exe".into(),
            browser_download_url: url.into(),
            digest: digest.map(str::to_owned),
        };
        RawRelease { tag_name: tag.into(), assets: vec![asset] }
    }

    #[test]
    fn solo_ofrece_versiones_mas_nuevas_y_verificables() {
        let good = format!("{DOWNLOADS}v0.10.0/SpotyJGX-Setup.exe");
        let digest = Some("sha256:AB12");
        let found = newer(release("v0.10.0", &good, digest), "0.9.3").unwrap();
        assert_eq!((found.version.as_str(), found.sha256.as_str()), ("0.10.0", "ab12"));
        assert_eq!(newer(release("v0.9.3", &good, digest), "0.9.3"), None);
        assert_eq!(newer(release("v0.9.2", &good, digest), "0.9.3"), None);
        assert_eq!(newer(release("v0.10.0", &good, None), "0.9.3"), None);
        assert_eq!(newer(release("v0.10.0", "https://otro.com/SpotyJGX-Setup.exe", digest), "0.9.3"), None);
        assert_eq!(newer(release("prueba", &good, digest), "0.9.3"), None);
    }

    #[test]
    fn solo_acepta_programas_firmados_por_spotify() {
        assert!(!signed_by_spotify(&std::env::current_exe().unwrap()));
        // Firmado y válido, pero por otra empresa.
        assert!(!signed_by_spotify(&system32().join("WindowsPowerShell\\v1.0\\powershell.exe")));
        // El motor no está en el repositorio, así que solo se comprueba donde ya se descargó.
        let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("engine/soloist.exe");
        assert!(!engine.is_file() || signed_by_spotify(&engine));
    }
}
