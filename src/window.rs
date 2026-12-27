//! Ajustes propios de Windows 11: barra de título a tono y preferencia de transparencias.

use crate::images::Pixels;
use crate::{App, MainWindow};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, Timer};
use std::time::Duration;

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

/// Barra de título oscura. El identificador de la ventana existe recién al mostrarse.
pub fn dark_title_bar(ui: &MainWindow) {
    let weak = ui.as_weak();
    Timer::single_shot(Duration::ZERO, move || {
        let Some(ui) = weak.upgrade() else { return };
        set_attribute(&ui, DARK_MODE, 1);
        // Si ya hay carátula, su color manda.
        if ui.global::<App>().get_backdrop().size().width == 0 {
            set_attribute(&ui, CAPTION_COLOR, colorref(BASE));
        }
    });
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

fn set_attribute(ui: &MainWindow, attribute: u32, value: u32) {
    let owner = ui.window().window_handle();
    let Ok(handle) = owner.window_handle() else { return };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return };
    // SAFETY: el HWND es de una ventana viva y el tamaño corresponde a `value`.
    unsafe {
        windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            handle.hwnd.get() as _,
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
}
