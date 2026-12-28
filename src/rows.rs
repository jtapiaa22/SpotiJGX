//! Modelo de listas: pide cada miniatura recién cuando su fila aparece en pantalla.

use crate::Row;
use crate::api::{Item, Kind};
use crate::images::{Images, Key, Style};
use slint::{Image, Model, ModelNotify, ModelTracker};
use std::cell::RefCell;
use std::rc::Rc;

pub struct Rows {
    items: RefCell<Vec<Item>>,
    images: Rc<RefCell<Images>>,
    /// Las colecciones se muestran como tarjetas y necesitan la carátula mediana.
    cards: bool,
    notify: ModelNotify,
}

impl Rows {
    pub fn new(images: Rc<RefCell<Images>>, cards: bool) -> Rc<Self> {
        Rc::new(Self { items: RefCell::default(), images, cards, notify: ModelNotify::default() })
    }

    pub fn set(&self, items: Vec<Item>) {
        *self.items.borrow_mut() = items;
        self.notify.reset();
    }

    pub fn append(&self, items: Vec<Item>) {
        let start = self.items.borrow().len();
        let count = items.len();
        self.items.borrow_mut().extend(items);
        self.notify.row_added(start, count);
    }

    /// Quita todas las apariciones de un tema y corre las posiciones de los que siguen,
    /// porque son las que se usan para reproducir. Devuelve las posiciones que ocupaba.
    pub fn remove(&self, uri: &str) -> Vec<u32> {
        let mut removed = Vec::new();
        let mut index = 0;
        while index < self.items.borrow().len() {
            let mut items = self.items.borrow_mut();
            if items[index].uri == uri {
                removed.push(items.remove(index).position);
                drop(items);
                self.notify.row_removed(index, 1);
            } else {
                items[index].position -= removed.len() as u32;
                index += 1;
            }
        }
        removed
    }

    pub fn get(&self, index: usize) -> Option<Item> {
        self.items.borrow().get(index).cloned()
    }

    pub fn all(&self) -> Vec<Item> {
        self.items.borrow().clone()
    }

    fn art<'a>(&self, item: &'a Item) -> (Option<&'a str>, Style) {
        if self.cards && item.kind != Kind::Track {
            (item.cover.as_deref(), Style::Cover)
        } else {
            (item.thumb.as_deref(), Style::Thumb)
        }
    }

    /// Refresca solo las filas que esperaban esta imagen.
    pub fn image_ready(&self, key: &Key) {
        let waiting: Vec<usize> = (self.items.borrow().iter().enumerate())
            .filter(|(_, item)| self.art(item) == (Some(key.url.as_str()), key.style))
            .map(|(index, _)| index)
            .collect();
        for index in waiting {
            self.notify.row_changed(index);
        }
    }
}

impl Model for Rows {
    type Data = Row;

    fn row_count(&self) -> usize {
        self.items.borrow().len()
    }

    fn row_data(&self, index: usize) -> Option<Row> {
        let items = self.items.borrow();
        let item = items.get(index)?;
        let (url, style) = self.art(item);
        let art = url.and_then(|url| self.images.borrow_mut().get(url, style));
        Some(Row {
            kind: item.kind.name().into(),
            uri: item.uri.as_str().into(),
            title: item.title.as_str().into(),
            subtitle: item.subtitle.as_str().into(),
            album: item.album.as_str().into(),
            duration: clock(item.duration_ms).into(),
            art: art.unwrap_or_else(Image::default),
            pinned: item.pinned,
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

fn clock(ms: u32) -> String {
    let seconds = ms / 1000;
    if seconds == 0 { String::new() } else { format!("{}:{:02}", seconds / 60, seconds % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quitar_corre_las_posiciones() {
        let rows = Rows::new(Rc::new(RefCell::new(Images::new(|_, _| {}))), true);
        // La posición 1 es un hueco que la lista no muestra.
        let item = |uri: &str, position| Item {
            kind: Kind::Track,
            uri: uri.into(),
            title: String::new(),
            subtitle: String::new(),
            album: String::new(),
            album_uri: String::new(),
            artists: Vec::new(),
            duration_ms: 0,
            position,
            thumb: None,
            cover: None,
            editable: false,
            pinned: false,
        };
        rows.set(vec![item("a", 0), item("x", 2), item("b", 3), item("x", 4), item("c", 5)]);
        assert_eq!(rows.remove("x"), [2, 4]);
        let left: Vec<_> = rows.all().into_iter().map(|i| (i.uri, i.position)).collect();
        assert_eq!(left, [("a".into(), 0), ("b".into(), 2), ("c".into(), 3)]);
    }
}
