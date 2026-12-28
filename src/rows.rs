//! Modelo de listas: pide cada miniatura recién cuando su fila aparece en pantalla.

use crate::Row;
use crate::api::{Item, Kind};
use crate::images::{Images, Key, Style};
use slint::{Image, Model, ModelNotify, ModelTracker};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Sort {
    #[default]
    Original,
    Title,
    Artist,
    Duration,
}

/// Cómo se muestra una lista. No cambia lo que hay en Spotify.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Order {
    pub filter: String,
    pub sort: Sort,
    pub reversed: bool,
}

impl Order {
    pub fn is_sorted(&self) -> bool {
        self.sort != Sort::Original || self.reversed
    }

    pub fn is_default(&self) -> bool {
        !self.is_sorted() && self.filter.trim().is_empty()
    }
}

/// Minúsculas y sin acentos, para comparar como uno escribe.
fn fold(text: &str) -> String {
    let plain = |c| match c {
        'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' | 'ø' => 'o',
        'ú' | 'ù' | 'ü' | 'û' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        other => other,
    };
    text.chars().flat_map(char::to_lowercase).map(plain).collect()
}

/// Índices de los elementos en el orden pedido. El filtro pide que estén todas las palabras.
fn arrange(items: &[Item], order: &Order) -> Vec<usize> {
    let filter = fold(&order.filter);
    let words: Vec<&str> = filter.split_whitespace().collect();
    let matches = |item: &Item| {
        let text = fold(&format!("{} {} {}", item.title, item.subtitle, item.album));
        words.iter().all(|word| text.contains(word))
    };
    let mut shown: Vec<usize> =
        (0..items.len()).filter(|index| words.is_empty() || matches(&items[*index])).collect();
    match order.sort {
        Sort::Original => {}
        Sort::Title => shown.sort_by_cached_key(|index| fold(&items[*index].title)),
        Sort::Artist => shown.sort_by_cached_key(|index| (fold(&items[*index].subtitle), fold(&items[*index].title))),
        Sort::Duration => shown.sort_by_key(|index| items[*index].duration_ms),
    }
    if order.reversed {
        shown.reverse();
    }
    shown
}

pub struct Rows {
    items: RefCell<Vec<Item>>,
    order: RefCell<Order>,
    /// Qué elemento va en cada fila; `None` si se muestran todos y en su orden.
    shown: RefCell<Option<Vec<usize>>>,
    images: Rc<RefCell<Images>>,
    /// Las colecciones se muestran como tarjetas y necesitan la carátula mediana.
    cards: bool,
    notify: ModelNotify,
}

impl Rows {
    pub fn new(images: Rc<RefCell<Images>>, cards: bool) -> Rc<Self> {
        Rc::new(Self { items: RefCell::default(), order: RefCell::default(), shown: RefCell::default(), images, cards, notify: ModelNotify::default() })
    }

    pub fn set(&self, items: Vec<Item>) {
        *self.items.borrow_mut() = items;
        *self.order.borrow_mut() = Order::default();
        self.rebuild();
    }

    /// Filtra y ordena lo cargado; lo que se agregue después entra con el mismo criterio.
    pub fn organize(&self, order: Order) {
        if *self.order.borrow() != order {
            *self.order.borrow_mut() = order;
            self.rebuild();
        }
    }

    pub fn order(&self) -> Order {
        self.order.borrow().clone()
    }

    fn rebuild(&self) {
        let order = self.order.borrow();
        *self.shown.borrow_mut() = (!order.is_default()).then(|| arrange(&self.items.borrow(), &order));
        drop(order);
        self.notify.reset();
    }

    fn source(&self, row: usize) -> Option<usize> {
        match &*self.shown.borrow() {
            Some(shown) => shown.get(row).copied(),
            None => Some(row),
        }
    }

    /// Todo lo cargado, ordenado y sin filtrar, desde la fila `row`: es lo que sigue al reproducirla.
    pub fn following(&self, row: usize) -> Vec<Item> {
        self.source(row).map(|source| self.ordered_from(Some(source))).unwrap_or_default()
    }

    pub fn ordered(&self) -> Vec<Item> {
        self.ordered_from(None)
    }

    fn ordered_from(&self, source: Option<usize>) -> Vec<Item> {
        let items = self.items.borrow();
        let order = arrange(&items, &Order { filter: String::new(), ..self.order() });
        let start = source.and_then(|source| order.iter().position(|index| *index == source)).unwrap_or(0);
        order[start..].iter().filter_map(|index| items.get(*index).cloned()).collect()
    }

    pub fn append(&self, items: Vec<Item>) {
        let start = self.items.borrow().len();
        let count = items.len();
        self.items.borrow_mut().extend(items);
        if self.shown.borrow().is_some() {
            self.rebuild();
        } else {
            self.notify.row_added(start, count);
        }
    }

    /// Quita todas las apariciones de un tema y corre las posiciones de los que siguen,
    /// porque son las que se usan para reproducir. Devuelve las posiciones que ocupaba.
    pub fn remove(&self, uri: &str) -> Vec<u32> {
        let organized = self.shown.borrow().is_some();
        let mut removed = Vec::new();
        let mut index = 0;
        while index < self.items.borrow().len() {
            let mut items = self.items.borrow_mut();
            if items[index].uri == uri {
                removed.push(items.remove(index).position);
                drop(items);
                if !organized {
                    self.notify.row_removed(index, 1);
                }
            } else {
                items[index].position -= removed.len() as u32;
                index += 1;
            }
        }
        if organized {
            self.rebuild();
        }
        removed
    }

    pub fn get(&self, row: usize) -> Option<Item> {
        self.items.borrow().get(self.source(row)?).cloned()
    }

    /// Todo lo cargado, en su orden original.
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
        let waiting: Vec<usize> = {
            let items = self.items.borrow();
            let waits = |item: &Item| self.art(item) == (Some(key.url.as_str()), key.style);
            (0..self.row_count())
                .filter(|row| self.source(*row).and_then(|index| items.get(index)).is_some_and(waits))
                .collect()
        };
        for index in waiting {
            self.notify.row_changed(index);
        }
    }
}

impl Model for Rows {
    type Data = Row;

    fn row_count(&self) -> usize {
        self.shown.borrow().as_ref().map_or_else(|| self.items.borrow().len(), Vec::len)
    }

    fn row_data(&self, row: usize) -> Option<Row> {
        let items = self.items.borrow();
        let item = items.get(self.source(row)?)?;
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

    fn item(uri: &str, position: u32) -> Item {
        Item {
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
        }
    }

    fn list() -> Rc<Rows> {
        Rows::new(Rc::new(RefCell::new(Images::new(|_, _| {}))), true)
    }

    fn uris(items: Vec<Item>) -> String {
        items.into_iter().map(|item| item.uri).collect()
    }

    #[test]
    fn filtra_y_ordena_sin_perder_el_original() {
        let song = |uri: &str, position, title: &str, artist: &str, duration_ms| {
            Item { title: title.into(), subtitle: artist.into(), duration_ms, ..item(uri, position) }
        };
        let rows = list();
        let seen = || uris((0..rows.row_count()).filter_map(|row| rows.get(row)).collect());
        let organize = |filter: &str, sort, reversed| rows.organize(Order { filter: filter.into(), sort, reversed });
        rows.set(vec![song("a", 0, "Canción", "Zoe", 3), song("b", 1, "Árbol", "Ana", 1), song("c", 2, "Barro", "Zoe", 2)]);

        organize("", Sort::Title, false);
        assert_eq!(seen(), "bca");
        organize("", Sort::Artist, false);
        assert_eq!(seen(), "bca");
        organize("", Sort::Duration, true);
        assert_eq!(seen(), "acb");
        // Sin acentos, en cualquier campo y con las palabras en cualquier orden.
        organize("zoe CANCION", Sort::Original, false);
        assert_eq!(seen(), "a");

        // Al reproducir sigue la lista entera, no solo lo filtrado.
        organize("zoe", Sort::Title, false);
        assert_eq!(seen(), "ca");
        assert_eq!((uris(rows.following(0)), uris(rows.ordered())), ("ca".into(), "bca".into()));
        // Lo que llega después entra ordenado, y quitar una fila no toca a las otras.
        rows.append(vec![song("d", 3, "Aire", "Zoe", 9)]);
        assert_eq!(seen(), "dca");
        assert_eq!(rows.remove("c"), [2]);
        assert_eq!(seen(), "da");
        organize("", Sort::Original, false);
        assert_eq!(seen(), "abd");
        assert_eq!(rows.get(2).unwrap().position, 2);
    }

    #[test]
    fn quitar_corre_las_posiciones() {
        let rows = list();
        // La posición 1 es un hueco que la lista no muestra.
        rows.set(vec![item("a", 0), item("x", 2), item("b", 3), item("x", 4), item("c", 5)]);
        assert_eq!(rows.remove("x"), [2, 4]);
        let left: Vec<_> = rows.all().into_iter().map(|i| (i.uri, i.position)).collect();
        assert_eq!(left, [("a".into(), 0), ("b".into(), 2), ("c".into(), 3)]);
    }
}
