# SpotyJGX

Cliente de Spotify propio para Windows, escrito en Rust. Uso personal; necesita Spotify Premium.

## Cómo funciona

- **Audio:** [Spotify Soloist](https://developer.spotify.com/personal/documentation/soloist), el motor oficial. Corre oculto y se controla por un WebSocket local. Con Premium llega a 24-bit/44.1 kHz sin pérdida.
- **Biblioteca y búsqueda:** Web API de Spotify (tier Personal), con inicio de sesión PKCE.
- **Interfaz:** [Slint](https://slint.dev), nativa, sin navegador embebido. El vidrio se dibuja con la placa de video. **Ajustes > Modo liviano** lo apaga y baja mucho la memoria. También se apaga si desactivás los efectos de transparencia de Windows.

## Puesta en marcha

1. Bajá Soloist para Windows desde [Downloads and updates](https://developer.spotify.com/personal/documentation/soloist/reference/downloads-and-updates) y extraelo en `engine/`.
2. Compilá con `cargo build --release` y abrí `target/release/spotyjgx.exe`.
3. Seguí los pasos de **Ajustes**:
   - Generá la key de Soloist en el [dashboard](https://developer.spotify.com/dashboard) y pegala en la consola que se abre.
   - Elegí "SpotyJGX" como dispositivo desde la app de Spotify, en la misma red.
   - Creá una app de Web API con el Redirect URI `http://127.0.0.1:8898/callback` y pegá su Client ID.

## Mantenimiento

- Cada versión de Soloist vence a los 90 días. La app avisa: hay que reemplazar `engine/soloist.exe`.
- La sesión de la Web API vence a los 180 días. Se renueva con **Reconectar**.
- `engine/` y `data/` quedan fuera de git: el binario no se puede redistribuir y `data/` contiene tu key y tu sesión.

## Atajos

| Tecla | Acción |
| --- | --- |
| Espacio | Reproducir o pausar |
| Ctrl + → / ← | Siguiente / anterior |
| Ctrl + F | Buscar |
| Alt + ← | Volver |
| Esc | Cerrar el reproductor grande |

## Código

| Archivo | Qué hace |
| --- | --- |
| `src/engine.rs` | Ejecuta Soloist y habla con su WebSocket |
| `src/api.rs` | Inicio de sesión y Web API |
| `src/controller.rs` | Une la interfaz con el motor y la API |
| `src/images.rs`, `src/rows.rs` | Carátulas y listas, cargadas según lo visible |
| `src/window.rs` | Barra de título y transparencias de Windows |
| `ui/theme.slint` | Colores, vidrio y curvas de animación |
| `ui/menu.slint` | Menú de cada tema y selector de playlists |
| `ui/player.slint` | Cápsula y reproductor a pantalla completa |

`cargo test` corre las pruebas. `cargo run --features demo -- --demo shots` guarda capturas con datos inventados; con `--light` usa el modo liviano y con `--demo medir` deja un tema simulado para medir consumo.
