//! Ajustes propios de Windows 11: barra de título a tono y preferencia de transparencias.

use crate::images::Pixels;
use crate::{App, MainWindow};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, PhysicalPosition, PhysicalSize, Timer};
use std::time::Duration;
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect};

/// Respeta Configuración > Personalización > Colores > Efectos de transparencia.
pub fn transparency_enabled() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let name = wide("EnableTransparency");
    let mut value = 1u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: las cadenas terminan en cero y el tamaño corresponde a `value`.
    let found = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    found != 0 || value != 0
}

const DARK_MODE: u32 = 20;
const CAPTION_COLOR: u32 = 35;
const CORNERS: u32 = 33;
const ROUND: u32 = 2;

/// Barra de título oscura y con el color del fondo. El identificador de la ventana existe
/// recién al mostrarse, y cambia cada vez que se oculta y vuelve.
pub fn dress(ui: &MainWindow) {
    let weak = ui.as_weak();
    Timer::single_shot(Duration::ZERO, move || {
        let Some(ui) = weak.upgrade() else { return };
        set_attribute(&ui, DARK_MODE, 1);
        // Las ventanas con marco ya son redondeadas; el mini reproductor, que no tiene, lo necesita.
        set_attribute(&ui, CORNERS, ROUND);
        match ui.global::<App>().get_backdrop().to_rgb8() {
            Some(backdrop) => tint_title_bar(&ui, &backdrop),
            None => set_attribute(&ui, CAPTION_COLOR, colorref(BASE)),
        }
    });
}

/// Muestra la ventana si estaba oculta o minimizada y la pone adelante.
pub fn bring_to_front(ui: &MainWindow) {
    if ui.show().is_err() {
        return;
    }
    ui.window().set_minimized(false);
    dress(ui);
    let weak = ui.as_weak();
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(hwnd) = weak.upgrade().and_then(|ui| handle(&ui)) {
            // SAFETY: el HWND es de una ventana viva.
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd) };
        }
    });
}

/// Lugar de la ventana en píxeles de pantalla. El tamaño no cuenta el marco.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub fn place(ui: &MainWindow) -> Option<Place> {
    let hwnd = handle(ui)?;
    let (mut outer, mut inner) = (RECT::default(), RECT::default());
    // SAFETY: el HWND es de una ventana viva y Windows solo escribe en los rectángulos.
    let found = unsafe { GetWindowRect(hwnd, &mut outer) != 0 && GetClientRect(hwnd, &mut inner) != 0 };
    found.then_some(Place { x: outer.left, y: outer.top, width: inner.right, height: inner.bottom })
}

/// Parte usable del monitor que contiene el punto, o del más cercano.
fn work_area(x: i32, y: i32) -> Option<RECT> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: `info` declara su tamaño y Windows siempre devuelve algún monitor con este modo.
    let found = unsafe { GetMonitorInfoW(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), &mut info) };
    (found != 0).then_some(info.rcWork)
}

/// Corre lo necesario para que entre entero en el monitor.
fn fit(place: Place, area: RECT) -> Place {
    Place {
        x: place.x.min(area.right - place.width).max(area.left),
        y: place.y.min(area.bottom - place.height).max(area.top),
        ..place
    }
}

/// Cambia el alto dejando quieto el borde más cercano al del monitor.
fn grow(place: Place, height: i32, area: RECT) -> Place {
    let below = place.y + place.height / 2 > (area.top + area.bottom) / 2;
    let y = if below { place.y + place.height - height } else { place.y };
    fit(Place { y, height, ..place }, area)
}

/// Aplica ya mismo el marco y los límites de tamaño que declara la interfaz, sin esperar al
/// próximo cuadro. Con ancho y alto fijos, Slint además ajusta la ventana a esa medida.
fn apply(ui: &MainWindow) {
    ui.window().set_maximized(false);
}

fn move_to(ui: &MainWindow, place: Place) {
    ui.window().set_position(PhysicalPosition::new(place.x, place.y));
}

fn mini_size(ui: &MainWindow) -> (i32, i32) {
    let (app, scale) = (ui.global::<App>(), ui.window().scale_factor());
    ((app.get_mini_width() * scale).round() as i32, (app.get_mini_height() * scale).round() as i32)
}

/// Pasa a mini reproductor, donde estuvo la última vez o abajo a la derecha.
pub fn shrink(ui: &MainWindow, last: Option<(i32, i32)>) {
    const MARGIN: i32 = 16;
    let before = place(ui);
    apply(ui);
    dress(ui);
    let (width, height) = mini_size(ui);
    let (x, y) = last.or(before.map(|place| (place.x + place.width / 2, place.y + place.height / 2))).unwrap_or_default();
    let Some(area) = work_area(x, y) else { return };
    let corner = (area.right - width - MARGIN, area.bottom - height - MARGIN);
    let (x, y) = last.unwrap_or(corner);
    move_to(ui, fit(Place { x, y, width, height }, area));
}

/// Acomoda el mini reproductor después de mostrar u ocultar la letra.
pub fn regrow(ui: &MainWindow, before: Option<Place>) {
    apply(ui);
    let height = mini_size(ui).1;
    if let Some(before) = before
        && let Some(area) = work_area(before.x, before.y)
    {
        move_to(ui, grow(before, height, area));
    }
}

/// Vuelve a la ventana grande, como estaba.
pub fn enlarge(ui: &MainWindow, before: Option<Place>, maximized: bool) {
    apply(ui);
    if let Some(place) = before {
        ui.window().set_size(PhysicalSize::new(place.width as u32, place.height as u32));
        move_to(ui, place);
    }
    ui.window().set_maximized(maximized);
    dress(ui);
}

/// Continúa el fondo de la ventana en la barra de título, para que no se vea el corte.
pub fn tint_title_bar(ui: &MainWindow, backdrop: &Pixels) {
    set_attribute(ui, CAPTION_COLOR, colorref(top_color(backdrop)));
}

/// `Theme.base`.
const BASE: [u8; 3] = [0x08, 0x08, 0x0b];

/// Promedio del borde superior, con la misma mezcla que hace `Ambient`: 80 % de imagen
/// y encima un velo del color base al 25 %.
fn top_color(backdrop: &Pixels) -> [u8; 3] {
    let row = &backdrop.as_slice()[..backdrop.width() as usize];
    let mean = |channel: fn(&slint::Rgb8Pixel) -> u8| {
        row.iter().map(|pixel| f32::from(channel(pixel))).sum::<f32>() / row.len().max(1) as f32
    };
    let mean = [mean(|p| p.r), mean(|p| p.g), mean(|p| p.b)];
    std::array::from_fn(|i| (mean[i] * 0.6 + f32::from(BASE[i]) * 0.4) as u8)
}

/// COLORREF va en orden azul-verde-rojo.
fn colorref([r, g, b]: [u8; 3]) -> u32 {
    u32::from_be_bytes([0, b, g, r])
}

fn handle(ui: &MainWindow) -> Option<windows_sys::Win32::Foundation::HWND> {
    let owner = ui.window().window_handle();
    match owner.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as _),
        _ => None,
    }
}

fn set_attribute(ui: &MainWindow, attribute: u32, value: u32) {
    let Some(hwnd) = handle(ui) else { return };
    // SAFETY: el HWND es de una ventana viva y el tamaño corresponde a `value`.
    unsafe {
        windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            attribute,
            (&raw const value).cast(),
            size_of::<u32>() as u32,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_barra_toma_el_borde_superior() {
        let red_over_blue = [[255, 0, 0], [255, 0, 0], [0, 0, 255], [0, 0, 255]].concat();
        let [r, g, b] = top_color(&Pixels::clone_from_slice(&red_over_blue, 2, 2));
        assert!(r > 150 && g < 10 && b < 10);
        assert_eq!(colorref([1, 2, 3]), 0x0003_0201);
    }

    #[test]
    fn el_mini_reproductor_no_se_sale_del_monitor() {
        let area = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let mini = |x, y, height| Place { x, y, width: 340, height };
        assert_eq!(fit(mini(5000, -80, 130), area), mini(1580, 0, 130));
        // Abajo crece hacia arriba y al cerrarse vuelve al mismo lugar.
        let low = mini(1500, 890, 130);
        let open = grow(low, 400, area);
        assert_eq!(open, mini(1500, 620, 400));
        assert_eq!(grow(open, 130, area), low);
        assert_eq!(grow(mini(10, 10, 130), 400, area), mini(10, 10, 400));
    }
}
