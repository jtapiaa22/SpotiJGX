//! Carátulas: descarga en segundo plano, reducción al tamaño justo y caché acotada en memoria.

use slint::{Color, Image, Rgb8Pixel, SharedPixelBuffer};
use std::collections::HashMap;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Imágenes que se conservan. Alcanza para varias pantallas y ocupa pocos MB.
const CAPACITY: usize = 120;
/// Reintentos de una descarga cortada, cada uno con el doble de espera: unos 8 minutos en total.
const RETRIES: u32 = 8;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub url: String,
    pub style: Style,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Style {
    Thumb,
    Cover,
    /// Tamaño grande para el reproductor a pantalla completa. Solo se guarda una.
    Hero,
    /// Versión difuminada para el fondo de la ventana.
    Backdrop,
}

pub type Pixels = SharedPixelBuffer<Rgb8Pixel>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Sin conexión o el servidor está con problemas: vale la pena reintentar.
    Temporary,
    /// La imagen no existe o no se entiende.
    Permanent,
}

pub struct Images {
    ready: HashMap<Key, (Image, u64)>,
    /// Pedidas y todavía sin llegar, con los intentos que ya fallaron.
    pending: HashMap<Key, u32>,
    clock: u64,
    jobs: Sender<Key>,
}

impl Images {
    pub fn new(done: impl Fn(Key, Result<Pixels, Failure>) + Send + Sync + 'static) -> Self {
        let (jobs, queue) = channel::<Key>();
        let queue = Arc::new(Mutex::new(queue));
        let done = Arc::new(done);
        let http = crate::api::agent();
        for _ in 0..2 {
            let (queue, done, http) = (queue.clone(), done.clone(), http.clone());
            std::thread::spawn(move || {
                loop {
                    let Ok(key) = queue.lock().unwrap().recv() else { return };
                    let pixels = load(&http, &key);
                    done(key, pixels);
                }
            });
        }
        Self { ready: HashMap::new(), pending: HashMap::new(), clock: 0, jobs }
    }

    /// Devuelve la imagen si ya está; si no, la pide y avisa por `done` cuando llegue.
    pub fn get(&mut self, url: &str, style: Style) -> Option<Image> {
        // Solo el CDN de imágenes de Spotify, siempre cifrado.
        if !url.starts_with("https://") {
            return None;
        }
        let key = Key { url: url.to_owned(), style };
        self.clock += 1;
        if let Some((image, used)) = self.ready.get_mut(&key) {
            *used = self.clock;
            return Some(image.clone());
        }
        if !self.pending.contains_key(&key) {
            self.pending.insert(key.clone(), 0);
            let _ = self.jobs.send(key);
        }
        None
    }

    /// Anota una descarga fallida y dice cuánto esperar antes de `retry`. Mientras tanto queda
    /// pendiente, para no volver a pedirla en cada repintado.
    pub fn fail(&mut self, key: &Key, failure: Failure) -> Option<Duration> {
        if failure == Failure::Permanent {
            return None;
        }
        let failed = self.pending.get_mut(key)?;
        *failed += 1;
        if *failed > RETRIES {
            // Se pedirá de nuevo la próxima vez que aparezca en pantalla.
            self.pending.remove(key);
            return None;
        }
        Some(Duration::from_secs(1 << *failed))
    }

    pub fn retry(&self, key: Key) {
        let _ = self.jobs.send(key);
    }

    pub fn finish(&mut self, key: Key, pixels: Pixels) {
        self.pending.remove(&key);
        if key.style == Style::Hero {
            self.ready.retain(|key, _| key.style != Style::Hero);
        }
        if self.ready.len() >= CAPACITY {
            let oldest = self.ready.iter().min_by_key(|(_, (_, used))| *used).map(|(key, _)| key.clone());
            oldest.map(|key| self.ready.remove(&key));
        }
        self.ready.insert(key, (Image::from_rgb8(pixels), self.clock));
    }
}

fn load(http: &ureq::Agent, key: &Key) -> Result<Pixels, Failure> {
    let mut response = http.get(&key.url).call().map_err(|_| Failure::Temporary)?;
    let status = response.status();
    if !status.is_success() {
        let temporary = status.is_server_error() || matches!(status.as_u16(), 408 | 429);
        return Err(if temporary { Failure::Temporary } else { Failure::Permanent });
    }
    let body = response.body_mut().with_config().limit(8 * 1024 * 1024).read_to_vec();
    let bytes = body.map_err(|_| Failure::Temporary)?;
    let picture = image::load_from_memory(&bytes).map_err(|_| Failure::Permanent)?;
    Ok(process(&picture, key.style))
}

pub fn process(source: &image::DynamicImage, style: Style) -> Pixels {
    let size = match style {
        Style::Thumb => 72,
        Style::Cover => 220,
        Style::Hero => 560,
        Style::Backdrop => 64,
    };
    let mut rgb = source.thumbnail_exact(size, size).into_rgb8();
    if style == Style::Backdrop {
        rgb = image::imageops::fast_blur(&rgb, 9.0);
        // Al difuminar los colores se apagan; se recupera algo de saturación, como hace iOS.
        for pixel in rgb.pixels_mut() {
            let [r, g, b] = pixel.0.map(f32::from);
            let grey = 0.299 * r + 0.587 * g + 0.114 * b;
            pixel.0 = [r, g, b].map(|c| (grey + (c - grey) * 1.45).clamp(0.0, 255.0) as u8);
        }
    }
    SharedPixelBuffer::clone_from_slice(rgb.as_raw(), size, size)
}

/// Color de acento sacado de la carátula: su tono dominante, siempre claro para leerse sobre oscuro.
pub fn tint(pixels: &Pixels) -> Color {
    // Pesan más los píxeles con color; los grises y negros casi no opinan.
    let (mut sum, mut total) = ([0.0f32; 3], 0.0f32);
    for pixel in pixels.as_slice() {
        let rgb = [pixel.r, pixel.g, pixel.b].map(f32::from);
        let max = rgb.iter().copied().fold(0.0, f32::max);
        let min = rgb.iter().copied().fold(255.0, f32::min);
        let weight = (max - min).powi(2) + 1.0;
        for (sum, value) in sum.iter_mut().zip(rgb) {
            *sum += value * weight;
        }
        total += weight;
    }
    let color = sum.map(|s| (s / total.max(1.0)) as u8);
    let hsv = Color::from_rgb_u8(color[0], color[1], color[2]).to_hsva();
    // Los azules se ven más oscuros a igual valor: menos saturación los aclara.
    let limit = if (200.0..290.0).contains(&hsv.hue) { 0.42 } else { 0.55 };
    Color::from_hsva(hsv.hue, hsv.saturation.min(limit), 1.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(r: u8, g: u8, b: u8) -> Pixels {
        SharedPixelBuffer::clone_from_slice(&[r, g, b].repeat(4), 2, 2)
    }

    #[test]
    fn reintenta_cortes_pero_no_imagenes_rotas() {
        let mut images = Images::new(|_, _| {});
        let key = |url: &str| Key { url: url.into(), style: Style::Thumb };
        let (cut, broken) = (key("a"), key("b"));
        images.pending.insert(cut.clone(), 0);
        images.pending.insert(broken.clone(), 0);
        let waits: Vec<u64> =
            std::iter::from_fn(|| images.fail(&cut, Failure::Temporary)).map(|wait| wait.as_secs()).collect();
        assert_eq!(waits, [2, 4, 8, 16, 32, 64, 128, 256]);
        assert!(!images.pending.contains_key(&cut), "tiene que poder pedirse otra vez");
        assert_eq!(images.fail(&broken, Failure::Permanent), None);
        assert!(images.pending.contains_key(&broken), "no se vuelve a pedir");
    }

    #[test]
    fn el_acento_siempre_es_claro() {
        for (r, g, b) in [(0, 0, 0), (20, 0, 60), (200, 30, 30), (128, 128, 128)] {
            let color = tint(&flat(r, g, b)).to_argb_u8();
            let light = 0.299 * f32::from(color.red) + 0.587 * f32::from(color.green) + 0.114 * f32::from(color.blue);
            assert!(light > 130.0, "{r},{g},{b} dio {color:?}");
        }
        let red = tint(&flat(200, 30, 30)).to_argb_u8();
        assert!(red.red > red.green && red.red > red.blue);
    }
}
