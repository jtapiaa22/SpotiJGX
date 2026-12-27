//! Actualizaciones: la app desde GitHub y el motor desde Spotify.

use crate::config;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// No se usa la API de GitHub: sin cuenta admite 60 consultas por hora por conexión.
const RELEASES: &str = "https://github.com/jtapiaa22/SpotiJGX/releases";
/// Nombre fijo en todas las versiones; al lado va su SHA-256, los dos los sube `release.ps1`.
const SETUP: &str = "SpotyJGX-Setup.exe";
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

fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.trim_start_matches('v').split('.').map(|part| part.parse().ok());
    let parsed = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(parsed)
}

/// La versión a la que redirige `/releases/latest`; `None` si todavía no hay ninguna.
fn latest_tag(location: &str) -> Option<&str> {
    location.split_once("/releases/tag/").map(|(_, tag)| tag)
}

/// Lee el formato de `sha256sum`: la suma y después el nombre.
fn checksum(text: &str) -> Option<String> {
    let sum = text.split_whitespace().next()?.to_lowercase();
    (sum.len() == 64 && sum.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(sum)
}

fn agent(limit: Duration) -> ureq::Agent {
    crate::api::agent_with(limit)
}

fn offline(error: impl std::fmt::Display) -> String {
    format!("No se pudo descargar: {error}")
}

pub fn check() -> Result<Option<Release>> {
    check_at(RELEASES, VERSION)
}

fn check_at(base: &str, current: &str) -> Result<Option<Release>> {
    let http = agent(Duration::from_secs(20));
    let failed = |status: u16| format!("GitHub no respondió bien (HTTP {status}). Probá más tarde.");
    let unreachable = |error: ureq::Error| format!("Sin conexión con GitHub: {error}");
    let response = http
        .get(format!("{base}/latest"))
        .config()
        .max_redirects(0)
        .max_redirects_will_error(false)
        .build()
        .header("User-Agent", "SpotyJGX")
        .call()
        .map_err(unreachable)?;
    if !response.status().is_redirection() {
        return Err(failed(response.status().as_u16()));
    }
    let location = response.headers().get("location").and_then(|value| value.to_str().ok()).unwrap_or_default();
    let Some(tag) = latest_tag(location) else { return Ok(None) };
    // Rearmar el número descarta cualquier etiqueta que no sea exactamente vX.Y.Z.
    let Some([major, minor, patch]) = numbers(tag).filter(|found| Some(*found) > numbers(current)) else {
        return Ok(None);
    };
    let version = format!("{major}.{minor}.{patch}");
    let url = format!("{base}/download/v{version}/{SETUP}");
    let mut response =
        http.get(format!("{url}.sha256")).header("User-Agent", "SpotyJGX").call().map_err(unreachable)?;
    if !response.status().is_success() {
        return Err(failed(response.status().as_u16()));
    }
    let text = response.body_mut().read_to_string().map_err(unreachable)?;
    let sha256 = checksum(&text).ok_or("La versión nueva no se puede verificar, así que no se ofrece.")?;
    Ok(Some(Release { version, url, sha256 }))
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

    /// Responde como GitHub: `/latest` redirige a la etiqueta y la suma está junto al instalador.
    fn serve(tag: &'static str, sum: &'static str, requests: usize) -> String {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/releases", listener.local_addr().unwrap());
        let target = base.clone();
        std::thread::spawn(move || {
            for _ in 0..requests {
                let (mut stream, _) = listener.accept().unwrap();
                let lines = BufReader::new(stream.try_clone().unwrap()).lines().map(|line| line.unwrap());
                let request = lines.take_while(|line| !line.is_empty()).collect::<Vec<_>>();
                let reply = if request[0].contains("/releases/latest ") {
                    format!("HTTP/1.1 302 Found\r\nLocation: {target}{tag}\r\nContent-Length: 0")
                } else if request[0].contains("/download/v0.10.0/SpotyJGX-Setup.exe.sha256 ") {
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}", sum.len())
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0".into()
                };
                let body = if reply.contains("200 OK") { sum } else { "" };
                write!(stream, "{reply}\r\nConnection: close\r\n\r\n{body}").unwrap();
            }
        });
        base
    }

    const SUM: &str = "46E5E30123A5212C1D1929A42E2BADD68DAD0E543867EE6E9A1B6A938DC8B94B  SpotyJGX-Setup.exe\n";

    #[test]
    fn solo_ofrece_versiones_mas_nuevas_y_verificables() {
        let base = serve("/tag/v0.10.0", SUM, 2);
        let found = check_at(&base, "0.9.3").unwrap().unwrap();
        assert_eq!(found.version, "0.10.0");
        assert_eq!(found.url, format!("{base}/download/v0.10.0/SpotyJGX-Setup.exe"));
        assert_eq!(found.sha256, SUM[..64].to_lowercase());
        assert_eq!(check_at(&serve("/tag/v0.9.3", SUM, 1), "0.9.3"), Ok(None));
        assert_eq!(check_at(&serve("/tag/v0.9.2", SUM, 1), "0.9.3"), Ok(None));
        assert_eq!(check_at(&serve("/tag/prueba", SUM, 1), "0.9.3"), Ok(None));
        // Repositorio sin versiones publicadas.
        assert_eq!(check_at(&serve("", SUM, 1), "0.9.3"), Ok(None));
        assert!(check_at(&serve("/tag/v0.10.0", "cualquier cosa", 2), "0.9.3").is_err());
        assert!(check_at(&serve("/tag/v0.11.0", SUM, 2), "0.9.3").is_err());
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
