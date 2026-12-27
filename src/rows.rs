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
