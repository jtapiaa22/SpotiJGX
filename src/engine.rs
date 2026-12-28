//! Motor de audio: ejecuta Spotify Soloist y habla con su WebSocket local.

use crate::config;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::net::TcpStream;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tungstenite::protocol::Role;
use tungstenite::{Message, WebSocket};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const EXIT_EXPIRED: i32 = 10;

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Missing,
    NeedsKey,
    Starting,
    Ready,
    Expired,
    Failed(String),
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Entity {
    pub uri: String,
    pub entity_type: String,
    pub decorations: Decorations,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Decorations {
    pub identity: Identity,
    pub visual_identity: VisualIdentity,
    pub parent: Option<Related>,
    pub creators: Vec<Related>,
    pub playback: PlaybackInfo,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Identity {
    pub name: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct VisualIdentity {
    pub cover: Vec<Cover>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Cover {
    pub url: String,
    pub size: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Related {
    pub entity: Box<Entity>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct PlaybackInfo {
    pub duration_ms: f64,
}

impl Entity {
    pub fn name(&self) -> &str {
        &self.decorations.identity.name
    }

    pub fn creators(&self) -> String {
        let names: Vec<&str> = self.decorations.creators.iter().map(|c| c.entity.name()).collect();
        names.join(", ")
    }

    /// Devuelve la primera carátula disponible según el orden de tamaños pedido.
    pub fn cover(&self, sizes: &[&str]) -> Option<&str> {
        let covers = &self.decorations.visual_identity.cover;
        sizes
            .iter()
            .find_map(|size| covers.iter().find(|c| c.size == *size))
            .or(covers.first())
            .map(|c| c.url.as_str())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Playback {
    pub status: String,
    pub audio_quality: AudioQuality,
    pub item: Entity,
    pub context: Entity,
    pub position: Position,
    pub volume: f64,
    pub is_active: bool,
    pub options: Options,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct AudioQuality {
    pub tier: String,
    pub source_bit_depth: Option<u32>,
}

impl AudioQuality {
    pub fn label(&self) -> String {
        match (self.tier.as_str(), self.source_bit_depth) {
            ("lossless", Some(bits)) => format!("LOSSLESS {bits}-BIT"),
            ("lossless", None) => "LOSSLESS".into(),
            ("very_high", _) => "MUY ALTA".into(),
            ("high", _) => "ALTA".into(),
            ("normal", _) => "NORMAL".into(),
            ("low", _) => "BAJA".into(),
            _ => String::new(),
        }
    }
}

/// Ancla de posición: entre eventos se calcula localmente, sin consultar a nadie.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Position {
    pub position_ms: f64,
    pub timestamp_ms: f64,
    pub speed: f64,
}

impl Position {
    pub fn at(&self, now_ms: f64) -> f64 {
        (self.position_ms + (now_ms - self.timestamp_ms).max(0.0) * self.speed).max(0.0)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Options {
    pub shuffle: bool,
    pub repeat: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QueueEntry {
    pub source: String,
    pub item: Entity,
}

#[derive(Clone, Debug)]
pub enum Event {
    Status(Status),
    Auth { logged_in: bool, is_active: bool },
    Playback(Box<Playback>),
    Track(Box<Entity>),
    PlayStatus(String),
    Volume(f64),
    Active(bool),
    Options(Options),
    Position(Position),
    Queue(Vec<QueueEntry>),
    Error(String),
    /// Spotify no aceptó la vinculación; solo se sabe por el registro del motor.
    LoginRejected,
    /// La salida elegida no está: se usa la predeterminada.
    OutputMissing,
    /// Días que le quedan a esta versión del motor.
    Expires(u32),
}

/// Traduce un mensaje del WebSocket. Los tipos desconocidos se ignoran.
pub fn parse_event(text: &str) -> Option<Event> {
    let mut msg: Value = serde_json::from_str(text).ok()?;
    let kind = msg.get("type")?.as_str()?.to_owned();
    fn field<T: serde::de::DeserializeOwned>(msg: &mut Value, name: &str) -> Option<T> {
        serde_json::from_value(msg.get_mut(name)?.take()).ok()
    }
    Some(match kind.as_str() {
        "auth_state" => Event::Auth {
            logged_in: field(&mut msg, "logged_in")?,
            is_active: field(&mut msg, "is_active").unwrap_or(false),
        },
        "playback_state" => Event::Playback(serde_json::from_value(msg).ok()?),
        "track_changed" => Event::Track(field(&mut msg, "item")?),
        "playback_changed" => Event::PlayStatus(field(&mut msg, "status")?),
        "volume_changed" => Event::Volume(field(&mut msg, "volume")?),
        "device_changed" => Event::Active(field(&mut msg, "is_active")?),
        "options_changed" => Event::Options(field(&mut msg, "options")?),
        "position_sync" => Event::Position(field(&mut msg, "position")?),
        "queue_changed" => Event::Queue(field(&mut msg, "upcoming")?),
        "error" => Event::Error(field(&mut msg, "message")?),
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub struct LaunchOptions {
    pub device_name: String,
    pub exclusive: bool,
    pub normalize: bool,
    /// Identificador de la salida; vacío sigue a la predeterminada de Windows.
    pub output: String,
    pub volume: u8,
}

struct Shared {
    writer: Mutex<Option<WebSocket<TcpStream>>>,
    child: Mutex<Option<Child>>,
    options: Mutex<LaunchOptions>,
    restart: AtomicBool,
    hold: AtomicBool,
    log: Mutex<VecDeque<String>>,
    emit: Box<dyn Fn(Event) + Send + Sync>,
}

#[derive(Clone)]
pub struct Engine {
    shared: Arc<Shared>,
    wake: Sender<()>,
}

impl Engine {
    pub fn start(options: LaunchOptions, emit: impl Fn(Event) + Send + Sync + 'static) -> Self {
        let (wake, woken) = channel();
        let shared = Arc::new(Shared {
            writer: Mutex::new(None),
            child: Mutex::new(None),
            options: Mutex::new(options),
            restart: AtomicBool::new(false),
            hold: AtomicBool::new(false),
            log: Mutex::new(VecDeque::new()),
            emit: Box::new(emit),
        });
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("engine".into())
            .spawn(move || supervise(&worker, &woken))
            .expect("no se pudo crear el hilo del motor");
        Self { shared, wake }
    }

    /// Envía un comando. Devuelve `false` si el motor no está conectado.
    pub fn send(&self, command: &str, fields: Value) -> bool {
        let mut msg = json!({ "type": "command", "command": command });
        if let (Some(msg), Value::Object(fields)) = (msg.as_object_mut(), fields) {
            msg.extend(fields);
        }
        let mut writer = self.shared.writer.lock().unwrap();
        writer.as_mut().is_some_and(|ws| ws.send(Message::text(msg.to_string())).is_ok())
    }

    pub fn cmd(&self, command: &str) -> bool {
        self.send(command, Value::Null)
    }

    pub fn restart(&self, options: LaunchOptions) {
        *self.shared.options.lock().unwrap() = options;
        self.resume();
    }

    fn resume(&self) {
        self.shared.hold.store(false, Ordering::SeqCst);
        self.shared.restart.store(true, Ordering::SeqCst);
        kill(&self.shared);
        let _ = self.wake.send(());
    }

    /// Detiene el motor, corre `action` y lo vuelve a arrancar. Bloquea: no usar en el hilo de la interfaz.
    pub fn while_stopped<T>(&self, action: impl FnOnce() -> T) -> T {
        self.shared.hold.store(true, Ordering::SeqCst);
        kill(&self.shared);
        let result = action();
        self.resume();
        result
    }

    /// Abre una consola de Soloist para que el usuario pegue su key.
    /// La key va directo al motor: esta aplicación nunca la ve.
    pub fn setup_key(&self) {
        let engine = self.clone();
        std::thread::spawn(move || {
            engine.shared.hold.store(true, Ordering::SeqCst);
            kill(&engine.shared);
            let _ = std::fs::create_dir_all(config::engine_data_dir());
            let command = format!(
                "\"{}\" setup-api-key --data-dir \"{}\"",
                config::engine_exe().display(),
                config::engine_data_dir().display()
            );
            let result = run_in_new_console(&command);
            if let Err(error) = result {
                (engine.shared.emit)(Event::Error(format!("No se pudo abrir la consola: {error}")));
            }
            engine.resume();
        });
    }
}

/// Ejecuta un comando en una consola nueva y devuelve su código de salida.
///
/// `std::process` le pasaría la entrada de esta aplicación, y lo que se pegue en la
/// consola no llegaría. Sin heredar nada, el programa lee de su propia ventana.
fn run_in_new_console(command: &str) -> std::io::Result<u32> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::*;
    let mut line: Vec<u16> = command.encode_utf16().chain([0]).collect();
    // SAFETY: `line` es mutable y termina en cero; los handles devueltos se cierran una sola vez.
    unsafe {
        let mut startup: STARTUPINFOW = std::mem::zeroed();
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        let mut process: PROCESS_INFORMATION = std::mem::zeroed();
        let created = CreateProcessW(
            std::ptr::null(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_CONSOLE,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut process,
        );
        if created == 0 {
            return Err(std::io::Error::last_os_error());
        }
        WaitForSingleObject(process.hProcess, INFINITE);
        let mut code = 0;
        GetExitCodeProcess(process.hProcess, &mut code);
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
        Ok(code)
    }
}

fn kill(shared: &Shared) {
    if let Some(child) = shared.child.lock().unwrap().as_mut() {
        let _ = child.kill();
    }
}

fn supervise(shared: &Arc<Shared>, woken: &Receiver<()>) {
    let job = Job::new();
    let mut crashes = 0;
    loop {
        while woken.try_recv().is_ok() {}
        shared.restart.store(false, Ordering::SeqCst);
        let started = Instant::now();
        let status = if shared.hold.load(Ordering::SeqCst) {
            Status::NeedsKey
        } else {
            (shared.emit)(Event::Status(Status::Starting));
            run_once(shared, &job)
        };
        *shared.writer.lock().unwrap() = None;
        if shared.restart.load(Ordering::SeqCst) {
            continue;
        }
        // Si venía andando y se cayó, reintenta unas pocas veces antes de avisar.
        if started.elapsed() > Duration::from_secs(60) {
            crashes = 0;
        }
        if matches!(status, Status::Failed(_)) && crashes < 2 {
            crashes += 1;
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        crashes = 0;
        (shared.emit)(Event::Status(status));
        if woken.recv().is_err() {
            return;
        }
    }
}

fn run_once(shared: &Arc<Shared>, job: &Job) -> Status {
    let exe = config::engine_exe();
    if !exe.is_file() {
        return Status::Missing;
    }
    let data = config::engine_data_dir();
    let cache = config::data_dir().join("cache");
    if let Err(error) = std::fs::create_dir_all(&data).and_then(|()| std::fs::create_dir_all(&cache)) {
        return Status::Failed(format!("No se pudo crear la carpeta de datos: {error}"));
    }
    let port_file = data.join("ws.port");
    let _ = std::fs::remove_file(&port_file);
    shared.log.lock().unwrap().clear();

    let options = shared.options.lock().unwrap().clone();
    let mut command = Command::new(exe);
    command
        .args(["--device-name", &options.device_name, "--integrator-name", "SpotyJGX"])
        .arg("--data-dir")
        .arg(&data)
        .arg("--cache-dir")
        .arg(&cache)
        // Con `-v` el registro incluye el motivo cuando falla la vinculación.
        .args(["--cache-size", "1024", "--ws", "127.0.0.1:0", "-v"])
        .args(["--initial-volume", &options.volume.min(100).to_string()])
        .args(["--volume-normalization", if options.normalize { "normal" } else { "off" }])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    if options.exclusive {
        command.arg("--exclusive");
    }
    if !options.output.is_empty() {
        // No está documentado qué hace el motor con una salida desconectada, así que no se la pasa.
        if crate::audio::outputs().is_ok_and(|all| all.iter().any(|output| output.id == options.output)) {
            command.args(["--audio-device", &options.output]);
        } else {
            (shared.emit)(Event::OutputMissing);
        }
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return Status::Failed(format!("No se pudo iniciar el motor: {error}")),
    };
    job.assign(&child);
    let readers = [
        child.stdout.take().map(|pipe| collect_log(shared, pipe)),
        child.stderr.take().map(|pipe| collect_log(shared, pipe)),
    ];
    *shared.child.lock().unwrap() = Some(child);

    let connected = wait_for_port(shared, &port_file).and_then(connect);
    if let Some((reader, writer)) = connected {
        *shared.writer.lock().unwrap() = Some(writer);
        (shared.emit)(Event::Status(Status::Ready));
        read_events(reader, &*shared.emit);
    }

    // Sin WebSocket no hay control posible: se cierra el proceso si seguía vivo.
    let child = shared.child.lock().unwrap().take();
    let code = child.and_then(|mut child| {
        let exited = child.try_wait().ok().flatten();
        if exited.is_none() {
            let _ = child.kill();
        }
        exited.or_else(|| child.wait().ok())?.code()
    });
    for reader in readers.into_iter().flatten() {
        let _ = reader.join();
    }
    let log = shared.log.lock().unwrap();
    if code == Some(EXIT_EXPIRED) {
        return Status::Expired;
    }
    if log.iter().any(|line| line.contains("API key setup is incomplete")) {
        return Status::NeedsKey;
    }
    let reason = log.iter().rev().find(|line| line.contains("rror")).or(log.back());
    Status::Failed(reason.cloned().unwrap_or_else(|| "El motor se cerró sin explicar por qué.".into()))
}

fn collect_log(shared: &Arc<Shared>, pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<()> {
    let shared = shared.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            if line.contains("login failed: make sure the API key is valid") {
                (shared.emit)(Event::LoginRejected);
            }
            if let Some(days) = days_left(&line) {
                (shared.emit)(Event::Expires(days));
            }
            let mut log = shared.log.lock().unwrap();
            if log.len() == 40 {
                log.pop_front();
            }
            log.push_back(line);
        }
    })
}

/// El motor anuncia su vencimiento al arrancar: "client expires in 87 days".
fn days_left(line: &str) -> Option<u32> {
    line.split_once("client expires in ")?.1.split(' ').next()?.parse().ok()
}

fn wait_for_port(shared: &Shared, file: &std::path::Path) -> Option<u16> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Some(port) = std::fs::read_to_string(file).ok().and_then(|text| text.trim().parse().ok()) {
            return Some(port);
        }
        let exited = shared.child.lock().unwrap().as_mut().is_none_or(|c| !matches!(c.try_wait(), Ok(None)));
        if exited {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

type Socket = WebSocket<TcpStream>;

/// Un mismo socket con dos extremos: uno bloquea leyendo y el otro solo escribe.
/// Así no hay que despertarse cada tantos milisegundos para mirar si hay algo.
fn connect(port: u16) -> Option<(Socket, Socket)> {
    let stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    let _ = stream.set_nodelay(true);
    let writer = stream.try_clone().ok()?;
    let (reader, _) = tungstenite::client(format!("ws://127.0.0.1:{port}/"), stream).ok()?;
    Some((reader, WebSocket::from_raw_socket(writer, Role::Client, None)))
}

fn read_events(mut reader: Socket, emit: &dyn Fn(Event)) {
    while let Ok(message) = reader.read() {
        if let Message::Text(text) = message
            && let Some(event) = parse_event(&text)
        {
            emit(event);
        }
    }
}

/// Job de Windows que mata al motor si la aplicación se cierra, incluso si se cuelga.
/// Un motor huérfano bloquearía la carpeta de datos en el próximo arranque.
struct Job(windows_sys::Win32::Foundation::HANDLE);

impl Job {
    fn new() -> Self {
        use windows_sys::Win32::System::JobObjects::*;
        // SAFETY: estructura inicializada en cero, como pide la API; el handle vive lo que el proceso.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            );
            Self(job)
        }
    }

    fn assign(&self, child: &Child) {
        // SAFETY: ambos handles son válidos mientras existan `self` y `child`.
        unsafe {
            windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(self.0, child.as_raw_handle());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATE: &str = r#"{"type":"playback_state","status":"playing",
        "audio_quality":{"tier":"lossless","source_bit_depth":24},
        "item":{"uri":"spotify:track:1","entity_type":"track","decorations":{
            "identity":{"name":"My Song"},
            "visual_identity":{"cover":[{"url":"s","size":"small"},{"url":"d","size":"default"}]},
            "parent":{"entity":{"uri":"spotify:album:9","entity_type":"album","decorations":{"identity":{"name":"Album"}}}},
            "creators":[{"entity":{"uri":"spotify:artist:1","entity_type":"artist","decorations":{"identity":{"name":"A"}}}},
                        {"entity":{"entity_type":"artist","decorations":{"identity":{"name":"B"}}}}],
            "playback":{"duration_ms":210000,"content_ratings":[]}}},
        "context":{"uri":"","entity_type":"","decorations":{}},
        "position":{"position_ms":45000,"timestamp_ms":1000,"speed":1.0},
        "volume":65,"is_active":true,
        "options":{"shuffle":false,"repeat":"off","playback_speed":1.0,"modes":{}},"available_actions":{"pause":{}}}"#;

    #[test]
    fn interpreta_estado_completo() {
        let Some(Event::Playback(state)) = parse_event(STATE) else { panic!("no se interpretó") };
        assert_eq!(state.audio_quality.label(), "LOSSLESS 24-BIT");
        assert_eq!(state.item.name(), "My Song");
        assert_eq!(state.item.creators(), "A, B");
        assert_eq!(state.item.cover(&["default"]), Some("d"));
        assert_eq!(state.position.at(3000.0), 47000.0);
    }

    #[test]
    fn calidad_sin_profundidad_y_eventos_raros() {
        let quality: AudioQuality = serde_json::from_str(r#"{"tier":"very_high","source_bit_depth":null}"#).unwrap();
        assert_eq!(quality.label(), "MUY ALTA");
        assert!(parse_event(r#"{"type":"command_result","command":"pause"}"#).is_none());
        assert!(parse_event("basura").is_none());
        assert_eq!(days_left("19:57 I [/f:128 ] client expires in 87 days"), Some(87));
    }

    /// La consola para pegar la key tiene que leer de su ventana, no de nuestra entrada.
    #[test]
    fn consola_nueva_tiene_entrada_propia() {
        let command = "powershell -NoProfile -Command \"exit [int][Console]::IsInputRedirected\"";
        assert_eq!(run_in_new_console(command).unwrap(), 0);
    }

    /// Servidor falso: comprueba que leer y escribir por el mismo socket funcione de verdad.
    #[test]
    fn lee_y_escribe_a_la_vez() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
            ws.send(Message::text(STATE)).unwrap();
            let command = ws.read().unwrap().into_text().unwrap().to_string();
            ws.send(Message::text(r#"{"type":"volume_changed","volume":42}"#)).unwrap();
            command
        });
        let (reader, mut writer) = connect(port).unwrap();
        let (tx, rx) = channel();
        let events = std::thread::spawn(move || read_events(reader, &move |event| tx.send(event).unwrap()));
        assert!(matches!(rx.recv().unwrap(), Event::Playback(_)));
        writer.send(Message::text("hola")).unwrap();
        assert!(matches!(rx.recv().unwrap(), Event::Volume(v) if v == 42.0));
        assert_eq!(server.join().unwrap(), "hola");
        events.join().unwrap();
    }
}
