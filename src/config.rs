//! Rutas, preferencias y guardado cifrado de la sesión.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Carpeta base: la que contiene `engine/soloist.exe`, subiendo desde el ejecutable.
///
/// No se usa %LOCALAPPDATA% para que motor, key y sesión queden siempre juntos.
pub fn home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        if let Some(dir) = std::env::var_os("SPOTYJGX_HOME") {
            return dir.into();
        }
        let exe = std::env::current_exe().unwrap_or_default();
        exe.ancestors()
            .skip(1)
            .find(|dir| dir.join("engine/soloist.exe").is_file())
            .or(exe.parent())
            .map(Path::to_path_buf)
            .unwrap_or_default()
    })
}

pub fn engine_exe() -> PathBuf {
    home().join("engine").join("soloist.exe")
}

pub fn data_dir() -> PathBuf {
    home().join("data")
}

pub fn engine_data_dir() -> PathBuf {
    data_dir().join("soloist")
}

/// Aparte de `cache`, que administra el motor.
pub fn covers_dir() -> PathBuf {
    data_dir().join("covers")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub client_id: String,
    pub device_name: String,
    /// Salida WASAPI exclusiva: evita el mezclador de Windows, pero silencia otras apps.
    pub exclusive: bool,
    /// Normalización de volumen de Spotify. Apagada deja la señal como viene.
    pub normalize: bool,
    /// Salida elegida; vacía sigue a la predeterminada de Windows.
    pub output: String,
    /// Se guarda para poder nombrarla cuando está desconectada.
    pub output_name: String,
    /// Dibuja por CPU: sin desenfoque, pero con mucha menos memoria.
    pub light_mode: bool,
    /// URI de las playlists fijadas, en el orden en que se muestran.
    pub pinned: Vec<String>,
    pub volume: u8,
    /// Dónde quedó el mini reproductor, en píxeles de pantalla.
    pub mini_position: Option<(i32, i32)>,
    /// Muestra la letra en el reproductor grande.
    pub lyrics: bool,
    /// Al cerrar la ventana la música sigue y la app queda junto al reloj.
    pub background: bool,
    /// Ya se explicó dónde queda la app al cerrar la ventana.
    pub background_hint: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            device_name: "SpotyJGX".into(),
            exclusive: false,
            normalize: false,
            output: String::new(),
            output_name: String::new(),
            light_mode: false,
            pinned: Vec::new(),
            volume: 60,
            mini_position: None,
            lyrics: false,
            background: true,
            background_hint: false,
        }
    }
}

impl Config {
    pub fn load() -> Self {
        std::fs::read(data_dir().join("config.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let _ = std::fs::create_dir_all(data_dir());
        if let Ok(raw) = serde_json::to_vec_pretty(self) {
            let _ = std::fs::write(data_dir().join("config.json"), raw);
        }
    }
}

fn session_file() -> PathBuf {
    data_dir().join("session.bin")
}

/// Guarda el refresh token cifrado con DPAPI: solo lo abre este usuario de Windows.
pub fn save_refresh_token(token: &str) -> std::io::Result<()> {
    let sealed = dpapi(token.as_bytes(), true).ok_or_else(std::io::Error::last_os_error)?;
    std::fs::create_dir_all(data_dir())?;
    std::fs::write(session_file(), sealed)
}

pub fn load_refresh_token() -> Option<String> {
    let sealed = std::fs::read(session_file()).ok()?;
    String::from_utf8(dpapi(&sealed, false)?).ok()
}

pub fn clear_refresh_token() {
    let _ = std::fs::remove_file(session_file());
}

fn dpapi(input: &[u8], protect: bool) -> Option<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    let source = CRYPT_INTEGER_BLOB { cbData: input.len() as u32, pbData: input.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    // SAFETY: ambos blobs viven durante la llamada; la salida la asigna Windows y se libera acá.
    unsafe {
        let ok = if protect {
            CryptProtectData(&source, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&source, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        if ok == 0 || out.pbData.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Some(bytes)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dpapi_ida_y_vuelta() {
        let sealed = super::dpapi(b"secreto", true).unwrap();
        assert_ne!(sealed, b"secreto");
        assert_eq!(super::dpapi(&sealed, false).unwrap(), b"secreto");
    }
}
