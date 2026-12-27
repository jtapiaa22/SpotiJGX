//! Presencia en Windows: ícono junto al reloj, teclas multimedia y panel de reproducción.
//!
//! Todo cuelga de una ventana propia que nunca se ve, porque la principal se destruye al ocultarse.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows::Foundation::{TimeSpan, TypedEventHandler, Uri};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs, SystemMediaTransportControls,
    SystemMediaTransportControlsButton as Button, SystemMediaTransportControlsButtonPressedEventArgs,
    SystemMediaTransportControlsTimelineProperties,
};
use windows::Storage::Streams::RandomAccessStreamReference;
use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
use windows::core::HSTRING;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_NONE, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Show,
    PlayPause,
    Play,
    Pause,
    Next,
    Previous,
    /// Milisegundos desde el comienzo.
    Seek(f64),
    Quit,
}

/// Lo que muestra el panel de Windows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover: Option<String>,
}

const TRAY_EVENT: u32 = WM_APP + 1;
const WAKE: u32 = WM_APP + 2;
/// Id del ícono dentro del ejecutable, el que asigna `winresource`.
const APP_ICON: usize = 1;

static HANDLER: OnceLock<fn(Action)> = OnceLock::new();
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static PLAYING: AtomicBool = AtomicBool::new(false);

fn send(action: Action) {
    if let Some(handler) = HANDLER.get() {
        handler(action);
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn class() -> Vec<u16> {
    wide("SpotyJGXShell")
}

pub struct Shell {
    window: HWND,
    media: Option<SystemMediaTransportControls>,
    shown: RefCell<Track>,
}

impl Shell {
    /// Hay que llamarla desde el hilo de la interfaz, que es el que atiende los mensajes.
    pub fn new(instance: &str, handler: fn(Action)) -> Self {
        let _ = HANDLER.set(handler);
        let (class, title) = (class(), wide(instance));
        // SAFETY: las cadenas terminan en cero y viven durante las llamadas; `procedure` es estática.
        let window = unsafe {
            TASKBAR_CREATED.store(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()), Ordering::Relaxed);
            let module = GetModuleHandleW(std::ptr::null());
            let mut definition: WNDCLASSW = std::mem::zeroed();
            definition.lpfnWndProc = Some(procedure);
            definition.hInstance = module;
            definition.lpszClassName = class.as_ptr();
            RegisterClassW(&definition);
            let none = std::ptr::null_mut();
            CreateWindowExW(0, class.as_ptr(), title.as_ptr(), 0, 0, 0, 0, 0, none, none, module, std::ptr::null())
        };
        add_icon(window);
        Self { window, media: media_controls(window).ok(), shown: RefCell::default() }
    }

    pub fn set_track(&self, track: Track) {
        if *self.shown.borrow() == track {
            return;
        }
        *self.shown.borrow_mut() = track.clone();
        let tip = if track.title.is_empty() { "SpotyJGX".into() } else { format!("{} · {}", track.title, track.artist) };
        let mut data = icon_data(self.window);
        data.uFlags = NIF_TIP;
        copy(&tip, &mut data.szTip);
        // SAFETY: `data` está completa para los campos que declara `uFlags`.
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        if let Some(media) = &self.media {
            let _ = describe(media, &track);
        }
    }

    /// Windows calcula el avance solo: alcanza con avisar los cambios.
    pub fn set_playback(&self, playing: bool, position_ms: f64, duration_ms: f64) {
        PLAYING.store(playing, Ordering::Relaxed);
        let Some(media) = &self.media else { return };
        let update = || -> windows::core::Result<()> {
            media.SetPlaybackStatus(if playing { MediaPlaybackStatus::Playing } else { MediaPlaybackStatus::Paused })?;
            let ticks = |ms: f64| TimeSpan { Duration: (ms * 10_000.0) as i64 };
            let timeline = SystemMediaTransportControlsTimelineProperties::new()?;
            timeline.SetStartTime(ticks(0.0))?;
            timeline.SetMinSeekTime(ticks(0.0))?;
            timeline.SetEndTime(ticks(duration_ms))?;
            timeline.SetMaxSeekTime(ticks(duration_ms))?;
            timeline.SetPosition(ticks(position_ms.min(duration_ms)))?;
            media.UpdateTimelineProperties(&timeline)
        };
        let _ = update();
    }

    /// Globo de Windows junto al reloj.
    pub fn hint(&self, title: &str, text: &str) {
        let mut data = icon_data(self.window);
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_NONE;
        copy(title, &mut data.szInfoTitle);
        copy(text, &mut data.szInfo);
        // SAFETY: igual que en `set_track`.
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        // SAFETY: la ventana la creó este mismo hilo.
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &icon_data(self.window));
            DestroyWindow(self.window);
        }
    }
}

/// Le pide a la copia que ya está abierta que se muestre.
pub fn wake(instance: &str) {
    // SAFETY: las cadenas terminan en cero; si la ventana no existe no se hace nada.
    unsafe {
        let window = FindWindowW(class().as_ptr(), wide(instance).as_ptr());
        if !window.is_null() {
            // Quien abre la app por segunda vez tiene el foco, y se lo cede a la primera.
            AllowSetForegroundWindow(ASFW_ANY);
            PostMessageW(window, WAKE, 0, 0);
        }
    }
}

fn media_controls(window: HWND) -> windows::core::Result<SystemMediaTransportControls> {
    let interop = windows::core::factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
    // SAFETY: la ventana es de este proceso y vive tanto como `Shell`.
    let media: SystemMediaTransportControls =
        unsafe { interop.GetForWindow(windows::Win32::Foundation::HWND(window.cast()))? };
    media.SetIsPlayEnabled(true)?;
    media.SetIsPauseEnabled(true)?;
    media.SetIsNextEnabled(true)?;
    media.SetIsPreviousEnabled(true)?;
    // Hasta que haya un tema no aparece en el panel.
    media.SetIsEnabled(false)?;
    media.ButtonPressed(&TypedEventHandler::new(
        |_, args: windows::core::Ref<SystemMediaTransportControlsButtonPressedEventArgs>| {
            match args.ok()?.Button()? {
                Button::Play => send(Action::Play),
                Button::Pause => send(Action::Pause),
                Button::Next => send(Action::Next),
                Button::Previous => send(Action::Previous),
                _ => {}
            }
            Ok(())
        },
    ))?;
    media.PlaybackPositionChangeRequested(&TypedEventHandler::new(
        |_, args: windows::core::Ref<PlaybackPositionChangeRequestedEventArgs>| {
            send(Action::Seek(args.ok()?.RequestedPlaybackPosition()?.Duration as f64 / 10_000.0));
            Ok(())
        },
    ))?;
    Ok(media)
}

fn describe(media: &SystemMediaTransportControls, track: &Track) -> windows::core::Result<()> {
    media.SetIsEnabled(!track.title.is_empty())?;
    let display = media.DisplayUpdater()?;
    display.ClearAll()?;
    display.SetType(MediaPlaybackType::Music)?;
    let music = display.MusicProperties()?;
    music.SetTitle(&HSTRING::from(&track.title))?;
    music.SetArtist(&HSTRING::from(&track.artist))?;
    music.SetAlbumTitle(&HSTRING::from(&track.album))?;
    if let Some(url) = track.cover.as_deref().filter(|url| url.starts_with("https://")) {
        display.SetThumbnail(&RandomAccessStreamReference::CreateFromUri(&Uri::CreateUri(&HSTRING::from(url))?)?)?;
    }
    display.Update()
}

/// Copia dejando siempre el cero final.
fn copy(text: &str, target: &mut [u16]) {
    let end = target.len() - 1;
    for (slot, unit) in target[..end].iter_mut().zip(text.encode_utf16()) {
        *slot = unit;
    }
}

fn icon_data(window: HWND) -> NOTIFYICONDATAW {
    // SAFETY: es una estructura de C sin campos que prohíban el cero.
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = window;
    data.uID = 1;
    data
}

fn add_icon(window: HWND) {
    let mut data = icon_data(window);
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    data.uCallbackMessage = TRAY_EVENT;
    copy("SpotyJGX", &mut data.szTip);
    // SAFETY: el ícono es un recurso del propio ejecutable, compartido por Windows.
    unsafe {
        let (width, height) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        let module = GetModuleHandleW(std::ptr::null());
        data.hIcon = LoadImageW(module, APP_ICON as *const u16, IMAGE_ICON, width, height, LR_SHARED);
        Shell_NotifyIconW(NIM_ADD, &data);
    }
}

fn menu(window: HWND) {
    let playing = PLAYING.load(Ordering::Relaxed);
    let entries = [
        ("Abrir SpotyJGX", Action::Show),
        (if playing { "Pausar" } else { "Reproducir" }, Action::PlayPause),
        ("Siguiente", Action::Next),
        ("Anterior", Action::Previous),
        ("Salir", Action::Quit),
    ];
    // SAFETY: el menú se crea y destruye acá; las cadenas viven durante cada llamada.
    let chosen = unsafe {
        let menu = CreatePopupMenu();
        for (index, (text, action)) in entries.iter().enumerate() {
            if index == 1 || *action == Action::Quit {
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            }
            AppendMenuW(menu, MF_STRING, index + 1, wide(text).as_ptr());
        }
        SetMenuDefaultItem(menu, 1, 0);
        let mut point = POINT { x: 0, y: 0 };
        GetCursorPos(&mut point);
        // Sin el foco, el menú no se cierra al hacer clic afuera.
        SetForegroundWindow(window);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        let chosen = TrackPopupMenu(menu, flags, point.x, point.y, 0, window, std::ptr::null());
        DestroyMenu(menu);
        chosen
    };
    if let Some((_, action)) = usize::try_from(chosen).ok().and_then(|id| entries.get(id.wrapping_sub(1))) {
        send(*action);
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        TRAY_EVENT => {
            match lparam as u32 {
                WM_LBUTTONUP => send(Action::Show),
                WM_RBUTTONUP => menu(window),
                _ => {}
            }
            0
        }
        WAKE => {
            send(Action::Show);
            0
        }
        // El Explorador se reinició y perdió los íconos.
        _ if message != 0 && message == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            add_icon(window);
            0
        }
        // SAFETY: son los mismos argumentos que mandó Windows.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}
