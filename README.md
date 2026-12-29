# SpotyJGX

Cliente de Spotify propio para Windows, escrito en Rust. Uso personal; necesita Spotify Premium.

## Cómo funciona

- **Audio:** [Spotify Soloist](https://developer.spotify.com/personal/documentation/soloist), el motor oficial. Corre oculto y se controla por un WebSocket local. Con Premium llega a 24-bit/44.1 kHz sin pérdida.
- **Biblioteca y búsqueda:** Web API de Spotify (tier Personal), con inicio de sesión PKCE.
- **Letras:** vienen de [LRCLIB](https://lrclib.net), un servicio libre. Solo se consultan con la letra abierta, y reciben el título, el artista, el álbum y la duración del tema.
- **Interfaz:** [Slint](https://slint.dev), nativa, sin navegador embebido. El vidrio se dibuja con la placa de video. **Ajustes > Modo liviano** lo apaga y baja mucho la memoria. También se apaga si desactivás los efectos de transparencia de Windows.

## Instalar

1. Bajá `SpotyJGX-Setup.exe` de la [última versión](https://github.com/jtapiaa22/SpotiJGX/releases/latest) y abrilo. No pide permisos de administrador. El instalador no está firmado, así que Windows puede mostrar un aviso: **Más información > Ejecutar de todas formas**.
2. Seguí los pasos de **Ajustes**:
   - Descargá el motor de audio. Se baja directo de Spotify, porque no se puede redistribuir.
   - Generá la key de Soloist en el [dashboard](https://developer.spotify.com/dashboard) y pegala en la consola que se abre.
   - Elegí "SpotyJGX" como dispositivo desde la app de Spotify, en la misma red.
   - Creá una app de Web API con el Redirect URI `http://127.0.0.1:8898/callback` y pegá su Client ID.

Se instala en `%LOCALAPPDATA%\Programs\SpotyJGX`, junto con el motor y tus datos.

## Ventana

Al cerrarla, la música sigue y la app queda junto al reloj. Para terminarla: clic derecho en el ícono, **Salir**. Se cambia en **Ajustes > Ventana**. Las teclas multimedia y el panel de reproducción de Windows funcionan aunque la ventana esté cerrada.

## Uso

- **Ir al artista o al álbum:** desde el menú de cada tema (clic derecho o los tres puntos), o tocando el título y los artistas en el reproductor grande.
- **Cola:** un clic en un tema salta hasta él. Los que agregaste se quitan con la cruz, o todos juntos con **Vaciar**. Al poner otra lista u otro tema, la cola se descarta. El motor no permite sacar temas, así que la app los guarda y le entrega uno solo, unos segundos antes de que termine el que suena: ese ya no se puede quitar.
- **Filtrar y ordenar:** arriba de cada lista. Primero termina de cargarla, así abarca todo. Tocar de nuevo el mismo orden lo invierte. Es solo para verla: no cambia nada en Spotify. Una lista ordenada se reproduce en ese orden, hasta 100 temas.
- **Seleccionar varios temas:** Ctrl + clic suma o saca uno, Mayús + clic suma todo el tramo y Ctrl + A lo que esté cargado. También desde **Seleccionar** en el menú de cada tema. Abajo aparecen las acciones: ponerlos en la cola, agregarlos a una playlist sin duplicarlos o quitarlos de la que está abierta, con opción de deshacer. La selección se mantiene al filtrar y ordenar.
- **Mini reproductor:** con el botón de la cápsula o Ctrl + M. Queda siempre visible, se mueve arrastrándolo, recuerda su lugar y puede mostrar la letra. Es la misma ventana achicada, para no gastar más memoria. Si lo cerrás, desde el ícono junto al reloj se abre la ventana grande.
- **Crear playlists:** con el **+** de la barra lateral, o desde **Agregar a una playlist**. Se crean privadas.
- **Salida de audio:** en **Ajustes > Audio**. Si la elegida no está conectada al iniciar el motor, se usa la predeterminada de Windows.
- **Aleatorio:** en "Me gusta" y "Más escuchado" sortea hasta 100 temas de toda la lista, no solo de lo que está a la vista.

## Mantenimiento

- **App:** al abrirse busca una versión nueva en GitHub. Si hay, aparece **Actualizar** en la barra lateral: la descarga, comprueba su SHA-256, la instala y se vuelve a abrir.
- **Motor:** cada versión vence a los 90 días. La app avisa una semana antes y lo reemplaza desde **Ajustes > Actualizar motor**, si trae la firma de Spotify.
- **Sesión de la Web API:** vence a los 180 días. Se renueva con **Reconectar**.
- **Carátulas:** se guardan en `data/covers` para no bajarlas de nuevo. Al abrirse, la app borra las menos usadas si pasan de 150 MB.
- `engine/` y `data/` quedan fuera de git: el motor no se puede redistribuir y `data/` contiene tu key y tu sesión.

## Compilar y publicar

`cargo build --release` deja la app en `target/release/`. Para el instalador hace falta [NSIS](https://nsis.sourceforge.io).

Para sacar una versión: subí el número en `Cargo.toml`, hacé commit y push a `main`, y corré:

```powershell
.\installer\release.ps1 -Publish -Notes "Qué cambió"
```

Prueba, compila, arma `dist/SpotyJGX-Setup.exe` y lo publica usando la variable de entorno `GH_TK_SPOTYJGX`. Sin `-Publish` solo arma el instalador.

## Atajos

| Tecla | Acción |
| --- | --- |
| Espacio | Reproducir o pausar |
| Ctrl + → / ← | Siguiente / anterior |
| Ctrl + F | Buscar |
| Alt + ← | Volver |
| Ctrl + A | Seleccionar los temas cargados |
| Ctrl + M | Mini reproductor, ida y vuelta |
| Esc | Cerrar el reproductor grande, salir del mini o soltar la selección |

## Código

| Archivo | Qué hace |
| --- | --- |
| `src/engine.rs` | Ejecuta Soloist y habla con su WebSocket |
| `src/api.rs` | Inicio de sesión y Web API |
| `src/controller.rs` | Une la interfaz con el motor y la API |
| `src/audio.rs` | Salidas de audio conectadas |
| `src/images.rs`, `src/rows.rs` | Carátulas y listas, cargadas según lo visible |
| `src/queue.rs` | Cola propia, que le pasa los temas al motor de a uno |
| `src/lyrics.rs` | Búsqueda y tiempos de las letras |
| `src/shell.rs` | Ícono junto al reloj, teclas multimedia y panel de Windows |
| `src/update.rs` | Actualizaciones de la app y del motor |
| `src/window.rs` | Barra de título, transparencias y medidas del mini reproductor |
| `ui/theme.slint` | Colores, vidrio y curvas de animación |
| `ui/lyrics.slint` | Letra que avanza con el tema |
| `ui/menu.slint` | Menú de cada tema y selector de playlists |
| `installer/` | Instalador, ícono y script para publicar |
| `ui/player.slint` | Cápsula, reproductor a pantalla completa y mini reproductor |

`cargo test` corre las pruebas. `cargo run --features demo -- --demo shots` guarda capturas con datos inventados; con `--light` usa el modo liviano y con `--demo medir` deja un tema simulado para medir consumo.
