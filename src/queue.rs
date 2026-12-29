//! La cola. El motor sabe recibir temas pero no sacarlos, así que los elegidos esperan acá
//! y se le entrega uno solo, cuando está por hacer falta.

use crate::api::Item;

/// Qué hacer para que suene un tema de la lista.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Ya está en el motor: alcanza con pasar esta cantidad de temas.
    Skip(usize),
    /// Entregar el próximo propio, esperar a que el motor tenga esta cantidad y recién ahí pasarlos.
    HandThenSkip(usize),
    /// Ya se entregó y el motor todavía no lo confirmó.
    WaitThenSkip(usize),
}

#[derive(Default)]
pub struct Queue {
    /// En el motor, agregados a mano: suenan antes que el resto y no se pueden sacar.
    engine: Vec<Item>,
    /// Entregado al motor, que todavía no lo confirmó.
    handed: Option<Item>,
    /// Los que se pueden quitar.
    own: Vec<Item>,
    /// Lo que sigue de la lista que está sonando.
    context: Vec<Item>,
}

impl Queue {
    /// Lo próximo según el motor; el booleano dice si se agregó a mano.
    pub fn update(&mut self, upcoming: Vec<(bool, Item)>) {
        let (engine, context): (Vec<_>, Vec<_>) = upcoming.into_iter().partition(|(queued, _)| *queued);
        self.engine = engine.into_iter().map(|(_, item)| item).collect();
        self.context = context.into_iter().map(|(_, item)| item).collect();
        if self.handed.as_ref().is_some_and(|handed| self.engine.iter().any(|item| item.uri == handed.uri)) {
            self.handed = None;
        }
    }

    /// Empezó otro tema: si el entregado no se confirmó, ya no hay que esperarlo.
    pub fn track_changed(&mut self) {
        self.handed = None;
    }

    pub fn add(&mut self, items: Vec<Item>) {
        self.own.extend(items);
    }

    pub fn clear(&mut self) {
        self.own.clear();
    }

    /// Quita la fila `row` de lo que se muestra, si es de las propias.
    pub fn remove(&mut self, row: usize) -> Option<Item> {
        let index = row.checked_sub(self.own_start())?;
        (index < self.own.len()).then(|| self.own.remove(index))
    }

    /// Todo en el orden en que va a sonar.
    pub fn rows(&self) -> Vec<Item> {
        self.engine.iter().chain(&self.handed).chain(&self.own).chain(&self.context).cloned().collect()
    }

    /// Primera fila propia y cuántas hay.
    pub fn own_rows(&self) -> (usize, usize) {
        (self.own_start(), self.own.len())
    }

    fn own_start(&self) -> usize {
        self.engine.len() + usize::from(self.handed.is_some())
    }

    /// Temas agregados a mano que el motor ya tiene confirmados.
    pub fn in_engine(&self) -> usize {
        self.engine.len()
    }

    /// Los que habría que pasar para que el motor no arrastre nada de antes.
    pub fn leftovers(&self) -> usize {
        self.own_start()
    }

    /// Entrega el próximo, si el motor no tiene ya otro esperando.
    pub fn hand_next(&mut self) -> Option<String> {
        if self.leftovers() > 0 { None } else { self.hand() }
    }

    fn hand(&mut self) -> Option<String> {
        if self.own.is_empty() {
            return None;
        }
        let item = self.own.remove(0);
        let uri = item.uri.clone();
        self.handed = Some(item);
        Some(uri)
    }

    /// Cómo llegar a la fila `row`. Los propios que estaban antes se descartan, y los de
    /// después esperan. Si hay que entregar uno, devuelve también cuál.
    pub fn reach(&mut self, row: usize) -> Option<(Reach, Option<String>)> {
        let (start, own) = self.own_rows();
        if row < self.engine.len() {
            Some((Reach::Skip(row + 1), None))
        } else if row < start {
            Some((Reach::WaitThenSkip(start), None))
        } else if row < start + own {
            self.own.drain(..row - start);
            let uri = self.hand();
            Some((Reach::HandThenSkip(start + 1), uri))
        } else {
            (row - start - own < self.context.len()).then_some((Reach::Skip(row - own + 1), None))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::track_item;

    fn items(uris: &str) -> Vec<Item> {
        uris.chars().map(|uri| track_item(uri.into(), String::new())).collect()
    }

    /// Mayúsculas: agregados a mano.
    fn upcoming(uris: &str) -> Vec<(bool, Item)> {
        items(uris).into_iter().map(|item| (item.uri.chars().all(char::is_uppercase), item)).collect()
    }

    fn seen(queue: &Queue) -> String {
        queue.rows().into_iter().map(|item| item.uri).collect()
    }

    #[test]
    fn entrega_de_a_uno_y_el_resto_se_puede_quitar() {
        let mut queue = Queue::default();
        queue.update(upcoming("xyz"));
        queue.add(items("ABCD"));
        assert_eq!((seen(&queue).as_str(), queue.own_rows()), ("ABCDxyz", (0, 4)));
        assert_eq!(queue.remove(1).unwrap().uri, "B");
        assert!(queue.remove(3).is_none(), "lo de la lista no se quita");

        assert_eq!(queue.hand_next().as_deref(), Some("A"));
        // Sin confirmar o confirmado, no entrega otro, y las filas no saltan.
        assert_eq!((queue.hand_next(), seen(&queue).as_str()), (None, "ACDxyz"));
        queue.update(upcoming("Axyz"));
        assert_eq!((queue.hand_next(), seen(&queue).as_str()), (None, "ACDxyz"));
        assert!(queue.remove(0).is_none(), "ya lo tiene el motor");
        // Empezó a sonar.
        queue.track_changed();
        queue.update(upcoming("xyz"));
        assert_eq!(queue.hand_next().as_deref(), Some("C"));
        queue.clear();
        assert_eq!((seen(&queue).as_str(), queue.leftovers()), ("Cxyz", 1));
    }

    #[test]
    fn llega_a_cualquier_fila() {
        let build = || {
            let mut queue = Queue::default();
            queue.update(upcoming("Exyz"));
            queue.add(items("ABC"));
            queue
        };
        assert_eq!(build().reach(0), Some((Reach::Skip(1), None)));
        // Lista: E A B C x y z.
        let mut queue = build();
        assert_eq!(queue.reach(2), Some((Reach::HandThenSkip(2), Some("B".into()))));
        assert_eq!(seen(&queue), "EBCxyz");
        assert_eq!(queue.reach(1), Some((Reach::WaitThenSkip(2), None)));
        // Un tema de la lista deja la cola esperando.
        let mut queue = build();
        assert_eq!(queue.reach(5), Some((Reach::Skip(3), None)));
        assert_eq!(queue.own_rows(), (1, 3));
        assert_eq!(queue.reach(7), None);
    }
}
