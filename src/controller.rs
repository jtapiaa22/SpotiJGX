//! Une la interfaz con el motor de audio y la Web API. Todo este módulo corre en el hilo de la interfaz.

use crate::api::{self, Api, Error, Item, Kind, Link, View};
use crate::config::{self, Config};
use crate::engine::{Engine, Entity, Event, LaunchOptions, Options, Position, QueueEntry, Status};
use crate::images::{Failure, Images, Key, Pixels, Style};
use crate::lyrics::{self, Lyrics, Song};
use crate::audio::{self, Output};
use crate::queue::{Queue, Reach};
use crate::rows::{Order, Rows, Sort};
use crate::shell::{self, Action, Shell};
use crate::update::{self, Release};
use crate::window;
use crate::{App, EngineState, MainWindow, Page, Theme};
use serde_json::{Value, json};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DASHBOARD: &str = "https://developer.spotify.com/dashboard";
/// El DJ de Spotify es una playlist especial: el motor la reproduce con sus locuciones.
const DJ: &str = "spotify:playlist:37i9dQZF1EYkqdzj48dyYq";
const CACHE_LIFE: Duration = Duration::from_secs(600);
const CACHE_VIEWS: usize = 12;
/// Temas que se mandan de una vez cuando la lista no es un álbum ni una playlist.
const MAX_URIS: usize = 100;
/// Próximos temas que se muestran; son los mismos que avisa el motor en cada cambio.
const QUEUE_LENGTH: usize = 10;
/// Con muchos invitados, el menú de un tema no entraría en la ventana.
const MENU_ARTISTS: usize = 4;
/// Pausa después de una página fallida, para no insistir con cada movimiento de la lista.
const PAGE_PAUSE: Duration = Duration::from_secs(20);
/// Lo que se espera a que el motor cambie de tema antes de dar por fallido un salto en la cola.
const JUMP_PATIENCE: Duration = Duration::from_secs(4);
/// Lo que se espera a que el motor confirme un tema agregado antes de pasar a él igual.
const HAND_PATIENCE: Duration = Duration::from_millis(1500);
/// Cuánto antes del final se le entrega al motor el próximo de la cola: le da tiempo a
/// cargarlo sin cortes, y hasta entonces se lo puede quitar.
const HAND_LEAD_MS: f64 = 8000.0;
/// Al cambiar de tema, la posición tarda en ponerse al día.
const SETTLE: Duration = Duration::from_secs(3);

thread_local! {
    static CONTROLLER: OnceCell<Rc<Controller>> = const { OnceCell::new() };
}

/// Ejecuta algo en el hilo de la interfaz desde cualquier otro hilo.
fn on_ui(action: impl FnOnce(&Rc<Controller>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        CONTROLLER.with(|cell| {
            if let Some(controller) = cell.get() {
                action(controller);
            }
        });
    });
}

enum Job {
    Load { generation: u64, view: View, offset: u32 },
    Playlists,
    CheckSaved(String),
    SetSaved(String, bool),
    Play { body: Value, fallback: String },
    /// Reproduce temas al azar de una lista que no está cargada entera.
    Shuffle(View),
    ArtistPicture(String),
    Add { playlist: Item, uris: Vec<String> },
    /// Crea una playlist y, si se la pidió desde uno o más temas, los agrega.
    Create { name: String, uris: Vec<String> },
    Remove { playlist: String, items: Vec<Item> },
    Restore(Removed),
}

/// Algo nuevo para reproducir.
enum Start {
    Job(Job),
    /// Un contexto entero lo resuelve el motor local, sin pasar por la Web API.
    Whole(String),
}

/// Lo último que se quitó de una playlist, para poder deshacerlo.
#[derive(Clone)]
struct Removed {
    playlist: String,
    /// Posición original y tema, de menor a mayor.
    places: Vec<(u32, String)>,
}

#[derive(Clone)]
struct Location {
    view: View,
    title: String,
    subtitle: String,
    art: Option<String>,
    /// URI reproducible como contexto (álbum, playlist o artista).
    context: Option<String>,
}

struct Cached {
    items: Vec<Item>,
    next: Option<u32>,
    total: u32,
    stored: Instant,
}

#[derive(Default)]
struct Player {
    uri: String,
    title: String,
    artist: String,
    artists: String,
    album: String,
    album_uri: String,
    creators: Vec<Link>,
    cover: Option<String>,
    hero: Option<String>,
    position: Position,
    duration_ms: f64,
    playing: bool,
    active: bool,
    options: Options,
}

impl Player {
    fn shows(&self, url: &str) -> bool {
        [&self.cover, &self.hero].iter().any(|own| own.as_deref() == Some(url))
    }
}

/// Letra del tema `uri`. Con `starts` vacío no está sincronizada.
#[derive(Default)]
struct Verses {
    uri: String,
    starts: Vec<f64>,
    failed: bool,
}

pub struct Controller {
    ui: slint::Weak<MainWindow>,
    config: RefCell<Config>,
    api: Arc<Api>,
    engine: Engine,
    images: Rc<RefCell<Images>>,
    rows: Rc<Rows>,
    /// Todas las playlists en el orden de Spotify; `playlists` las muestra con las fijadas arriba.
    library: RefCell<Vec<Item>>,
    playlists: Rc<Rows>,
    /// Playlists a las que se les puede agregar temas.
    own_playlists: Rc<Rows>,
    queue: Rc<Rows>,
    upcoming: RefCell<Queue>,
    /// Temas agregados que tiene que confirmar el motor para pasar a ellos; cero si no se espera nada.
    awaited: Cell<usize>,
    /// Lo que va a sonar cuando se termine de pasar lo que quedaba en la cola del motor.
    starting: RefCell<Option<Start>>,
    track_since: Cell<Instant>,
    location: RefCell<Location>,
    history: RefCell<Vec<Location>>,
    next: Cell<Option<u32>>,
    /// Cuántos elementos tiene la lista en Spotify, cargados o no.
    total: Cell<u32>,
    loading: Cell<bool>,
    /// Cuándo falló la última página de esta lista.
    failed: Cell<Option<Instant>>,
    generation: Arc<AtomicU64>,
    cache: RefCell<HashMap<View, Cached>>,
    player: RefCell<Player>,
    /// Temas para los que está abierto el selector de playlists.
    picked: RefCell<Vec<Item>>,
    removed: RefCell<Option<Removed>>,
    outputs: RefCell<Vec<Output>>,
    release: RefCell<Option<Release>>,
    /// Mientras se quita un tema no se piden más páginas: el corte entre ellas está por cambiar.
    editing: Cell<bool>,
    /// Consultas de biblioteca; las de reproducción van aparte para no esperar detrás de una lista larga.
    library_jobs: Sender<Job>,
    control_jobs: Sender<Job>,
    ticker: Timer,
    notice_timer: Timer,
    verses: RefCell<Verses>,
    verse_timer: Timer,
    /// Temas que faltan pasar para llegar al elegido en la cola.
    jump: Cell<usize>,
    /// Último tema que avisó el motor; durante un salto se adelanta al que se muestra.
    engine_uri: RefCell<String>,
    jump_timer: Timer,
    shell: Shell,
    /// La ventana está cerrada y la app sigue junto al reloj.
    hidden: Cell<bool>,
    /// Lugar de la ventana grande mientras se ve el mini reproductor, y si estaba maximizada.
    full_place: Cell<Option<(window::Place, bool)>>,
}

pub fn start(ui: &MainWindow, config: Config, instance: &str) -> Rc<Controller> {
    let api = Arc::new(Api::new(config.client_id.clone()));
    let generation = Arc::new(AtomicU64::new(0));
    let engine = Engine::start(launch_options(&config), |event| on_ui(|c| c.on_engine(event)));
    let images = Rc::new(RefCell::new(Images::new(Some(config::covers_dir()), |key, pixels| on_ui(|c| c.on_image(key, pixels)))));
    let controller = Rc::new(Controller {
        ui: ui.as_weak(),
        rows: Rows::new(images.clone(), true),
        playlists: Rows::new(images.clone(), false),
        library: RefCell::default(),
        own_playlists: Rows::new(images.clone(), false),
        queue: Rows::new(images.clone(), false),
        upcoming: RefCell::default(),
        awaited: Cell::new(0),
        starting: RefCell::default(),
        track_since: Cell::new(Instant::now()),
        images,
        location: RefCell::new(section("liked")),
        history: RefCell::default(),
        next: Cell::new(None),
        total: Cell::new(0),
        loading: Cell::new(false),
        failed: Cell::new(None),
        cache: RefCell::default(),
        player: RefCell::default(),
        picked: RefCell::default(),
        removed: RefCell::default(),
        outputs: RefCell::default(),
        release: RefCell::default(),
        editing: Cell::new(false),
        library_jobs: spawn_worker(&api, &engine, &generation, &config.device_name),
        control_jobs: spawn_worker(&api, &engine, &generation, &config.device_name),
        generation,
        api,
        engine,
        config: RefCell::new(config),
        ticker: Timer::default(),
        notice_timer: Timer::default(),
        verses: RefCell::default(),
        verse_timer: Timer::default(),
        jump: Cell::new(0),
        engine_uri: RefCell::default(),
        jump_timer: Timer::default(),
        shell: Shell::new(instance, |action| on_ui(move |c| c.on_action(action))),
        hidden: Cell::new(false),
        full_place: Cell::default(),
    });
    controller.bind(ui);
    CONTROLLER.with(|cell| cell.set(controller.clone()).ok());
    controller
}

fn launch_options(config: &Config) -> LaunchOptions {
    LaunchOptions {
        device_name: config.device_name.clone(),
        exclusive: config.exclusive,
        normalize: config.normalize,
        output: config.output.clone(),
        volume: config.volume,
    }
}

fn section(name: &str) -> Location {
    let (view, title) = match name {
        "albums" => (View::Albums, "Álbumes"),
        "recent" => (View::Recent, "Recientes"),
        "top" => (View::Top, "Más escuchado"),
        _ => (View::Liked, "Me gusta"),
    };
    Location { view, title: title.into(), subtitle: String::new(), art: None, context: None }
}

fn collection(item: &Item) -> Option<Location> {
    let id = item.id().to_owned();
    let view = match item.kind {
        Kind::Album => View::Album(id),
        Kind::Artist => View::Artist(id),
        Kind::Playlist => View::Playlist(id),
        Kind::Track => return None,
    };
    Some(Location {
        view,
        title: item.title.clone(),
        subtitle: item.subtitle.clone(),
        art: item.cover.clone(),
        context: Some(item.uri.clone()),
    })
}

fn kind_from(name: &str) -> Kind {
    match name {
        "album" => Kind::Album,
        "artist" => Kind::Artist,
        "playlist" => Kind::Playlist,
        _ => Kind::Track,
    }
}

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64() * 1000.0
}

fn spawn_worker(api: &Arc<Api>, engine: &Engine, generation: &Arc<AtomicU64>, device: &str) -> Sender<Job> {
    let (jobs, queue) = channel();
    let (api, engine, generation, device) = (api.clone(), engine.clone(), generation.clone(), device.to_owned());
    std::thread::spawn(move || work(&queue, &api, &engine, &generation, &device));
    jobs
}

fn work(queue: &Receiver<Job>, api: &Api, engine: &Engine, current: &AtomicU64, device: &str) {
    while let Ok(job) = queue.recv() {
        match job {
            Job::Load { generation, view, offset } => {
                // Si ya se navegó a otro lado, no gasta cuota.
                if current.load(Ordering::SeqCst) == generation {
                    let result = api.fetch(&view, offset);
                    on_ui(move |c| c.on_page(generation, result));
                }
            }
            Job::Playlists => {
                let result = api.playlists();
                on_ui(move |c| match result {
                    Ok(items) => c.set_playlists(items),
                    Err(error) => c.on_error(&error),
                });
            }
            Job::CheckSaved(uri) => {
                if let Ok(saved) = api.is_saved(&uri) {
                    on_ui(move |c| c.on_saved(&uri, saved));
                }
            }
            Job::SetSaved(uri, saved) => {
                if let Err(error) = api.set_saved(&uri, saved) {
                    on_ui(move |c| {
                        c.on_saved(&uri, !saved);
                        c.on_error(&error);
                    });
                }
            }
            Job::Play { body, fallback } => play_now(api, engine, device, &body, &fallback),
            Job::Shuffle(view) => match api.sample(&view) {
                Ok(items) => {
                    let uris = draw(items);
                    if let Some(first) = uris.first() {
                        play_now(api, engine, device, &api::play_uris(&uris), first);
                    } else {
                        on_ui(|c| c.notify("Spotify no devolvió temas para mezclar. Probá de nuevo."));
                    }
                }
                Err(error) => on_ui(move |c| c.on_error(&error)),
            },
            Job::ArtistPicture(id) => {
                // Es un adorno: si falla queda el ícono.
                if let Ok(Some(url)) = api.artist_picture(&id) {
                    on_ui(move |c| c.on_artist_picture(&View::Artist(id), url));
                }
            }
            Job::Add { playlist, uris } => {
                let result = api.add_to_playlist(playlist.id(), &uris);
                on_ui(move |c| c.on_added(&playlist, uris.len(), result));
            }
            Job::Create { name, uris } => match api.create_playlist(&name) {
                Ok(playlist) => {
                    let result = api.insert_in_playlist(playlist.id(), &uris, None);
                    on_ui(move |c| c.on_created(playlist, uris.len(), result));
                }
                Err(error) => on_ui(move |c| c.on_error(&error)),
            },
            Job::Remove { playlist, items } => {
                let result = api.remove_from_playlist(&playlist, &unique(&items));
                on_ui(move |c| c.on_removed(playlist, &items, result));
            }
            Job::Restore(removed) => {
                // De menor a mayor, cada posición ya vale en la lista que se va rearmando.
                let result = (runs(&removed.places).into_iter())
                    .try_for_each(|(position, uris)| api.insert_in_playlist(&removed.playlist, &uris, Some(position)));
                on_ui(move |c| {
                    match result {
                        Ok(()) if removed.places.len() == 1 => c.notify("Listo, volvió a su lugar."),
                        Ok(()) => c.notify("Listo, volvieron a su lugar."),
                        Err(error) => c.on_error(&error),
                    }
                    c.reload(&View::Playlist(removed.playlist));
                });
            }
        }
    }
}

fn play_now(api: &Api, engine: &Engine, device: &str, body: &Value, fallback: &str) {
    if let Err(error) = api.play(device, body) {
        // Plan B: el motor local puede con el tema, aunque sin el resto de la lista.
        engine.cmd("activate");
        engine.send("play", json!({ "uri": fallback }));
        on_ui(move |c| c.on_error(&error));
    }
}

/// Mezcla los temas y deja los que entran en un pedido.
fn draw(items: Vec<Item>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut uris: Vec<String> = (items.into_iter())
        .filter(|item| item.kind == Kind::Track && seen.insert(item.uri.clone()))
        .map(|item| item.uri)
        .collect();
    api::shuffle(&mut uris);
    uris.truncate(MAX_URIS);
    uris
}

fn unique(items: &[Item]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    items.iter().filter(|item| seen.insert(&item.uri)).map(|item| item.uri.clone()).collect()
}

/// Junta los temas que estaban seguidos, para reponerlos con un solo pedido.
fn runs(places: &[(u32, String)]) -> Vec<(u32, Vec<String>)> {
    let mut runs: Vec<(u32, Vec<String>)> = Vec::new();
    for (position, uri) in places {
        match runs.last_mut() {
            Some((start, uris)) if *start + uris.len() as u32 == *position => uris.push(uri.clone()),
            _ => runs.push((*position, vec![uri.clone()])),
        }
    }
    runs
}

fn songs(count: usize) -> String {
    if count == 1 { "1 tema".into() } else { format!("{count} temas") }
}

/// Spotify no deja sumarlos a una playlist ni a la cola, y rechaza el pedido entero.
fn is_local(item: &Item) -> bool {
    item.uri.starts_with("spotify:local:")
}

fn names(links: &[Link]) -> ModelRc<SharedString> {
    let names: Vec<SharedString> = links.iter().map(|link| link.name.as_str().into()).collect();
    ModelRc::new(VecModel::from(names))
}

/// Primero las fijadas, en el orden en que se fijaron; después el resto, como las da Spotify.
fn arrange(items: Vec<Item>, pinned: &[String]) -> Vec<Item> {
    let rank = |uri: &str| pinned.iter().position(|pin| pin == uri).unwrap_or(usize::MAX);
    let mut items: Vec<Item> =
        items.into_iter().map(|item| Item { pinned: pinned.contains(&item.uri), ..item }).collect();
    items.sort_by_key(|item| rank(&item.uri));
    items
}

impl Controller {
    fn app(&self, action: impl FnOnce(&MainWindow, &App)) {
        if let Some(ui) = self.ui.upgrade() {
            action(&ui, &ui.global::<App>());
        }
    }

    fn bind(self: &Rc<Self>, ui: &MainWindow) {
        let app = ui.global::<App>();
        app.set_rows(ModelRc::from(self.rows.clone()));
        app.set_playlists(ModelRc::from(self.playlists.clone()));
        app.set_queue(ModelRc::from(self.queue.clone()));
        app.set_own_playlists(ModelRc::from(self.own_playlists.clone()));
        {
            let config = self.config.borrow();
            app.set_device_name(config.device_name.as_str().into());
            app.set_client_id(config.client_id.as_str().into());
            app.set_exclusive(config.exclusive);
            app.set_normalize(config.normalize);
            app.set_light_mode(config.light_mode);
            app.set_background(config.background);
            app.set_lyrics_open(config.lyrics);
            app.set_version(update::VERSION.into());
            app.set_volume(f32::from(config.volume) / 100.0);
        }

        // Cada acción de la interfaz toma una referencia propia al controlador.
        macro_rules! on {
            ($event:ident, |$c:ident $(, $arg:ident)*| $body:expr) => {{
                let $c = self.clone();
                app.$event(move |$($arg),*| { $body; });
            }};
        }
        on!(on_open_nav, |c, name| c.open_nav(&name));
        on!(on_open_playlist, |c, index| c.open_item(c.playlists.get(index as usize), true));
        on!(on_open_row, |c, index| c.open_item(c.rows.get(index as usize), false));
        on!(on_play_row, |c, index| c.play_row(index as usize));
        on!(on_enqueue_row, |c, index| c.enqueue(c.rows.get(index as usize).into_iter().collect()));
        on!(on_toggle_pin, |c, index| c.toggle_pin(index as usize));
        on!(on_play_dj, |c| c.play_dj());
        on!(on_choose_playlist_for_row, |c, index| c.choose_playlist(c.rows.get(index as usize).into_iter().collect()));
        on!(on_choose_playlist_for_current, |c| c.choose_playlist(vec![c.current_track()]));
        on!(on_add_to_playlist, |c, index| c.add_to_playlist(index as usize));
        on!(on_create_playlist, |c, name| c.create_playlist(name.trim()));
        on!(on_new_playlist, |c| c.new_playlist());
        on!(on_organize, |c| c.organize());
        on!(on_refresh_outputs, |c| c.refresh_outputs());
        on!(on_choose_output, |c, index| c.choose_output(index as usize));
        on!(on_remove_row, |c, index| c.remove(c.rows.get(index as usize).into_iter().collect()));
        on!(on_select_row, |c, index, range| c.select_row(index as usize, range));
        on!(on_select_all, |c| c.select_all());
        on!(on_clear_selection, |c| c.clear_selection());
        on!(on_enqueue_selected, |c| c.enqueue_selected());
        on!(on_choose_playlist_for_selected, |c| c.choose_playlist(c.rows.selected()));
        on!(on_remove_selected, |c| c.remove(c.rows.selected()));
        on!(on_show_mini, |c, open| c.show_mini(open));
        on!(on_undo, |c| c.undo());
        on!(on_prepare_menu, |c, index| c.prepare_menu(index as usize));
        on!(on_open_row_artist, |c, index, artist| {
            c.rows.get(index as usize).map(|item| c.open_artist(item.artists.get(artist as usize)))
        });
        on!(on_open_row_album, |c, index| c.rows.get(index as usize).map(|item| c.open_album(&item)));
        on!(on_open_track_artist, |c, artist| {
            let creators = c.player.borrow().creators.clone();
            c.open_artist(creators.get(artist as usize))
        });
        on!(on_open_track_album, |c| c.open_track_album());
        on!(on_play_queued, |c, index| c.jump_to(index as usize));
        on!(on_play_view, |c, shuffle| c.play_view(shuffle));
        on!(on_load_more, |c| c.load_more());
        on!(on_go_back, |c| c.go_back());
        on!(on_search, |c, query, kind| c.search(&query, &kind));
        on!(on_play_pause, |c| c.play_pause());
        on!(on_next, |c| c.skip_next());
        on!(on_unqueue, |c, index| c.unqueue(index as usize));
        on!(on_clear_queue, |c| c.clear_queue());
        on!(on_previous, |c| c.command("skip_prev", Value::Null));
        on!(on_seek, |c, value| c.seek(value));
        on!(on_set_volume, |c, value| c.set_volume(value));
        on!(on_toggle_shuffle, |c| {
            let shuffle = c.player.borrow().options.shuffle;
            c.command("set_shuffle", json!({ "enabled": !shuffle }))
        });
        on!(on_cycle_repeat, |c| c.cycle_repeat());
        on!(on_toggle_saved, |c| c.toggle_saved());
        on!(on_open_dashboard, |c| c.browse(DASHBOARD));
        on!(on_setup_key, |c| c.engine.setup_key());
        on!(on_restart_engine, |c| c.engine.restart(launch_options(&c.config.borrow())));
        on!(on_install_engine, |c| c.install_engine());
        on!(on_check_update, |c| c.check_update(true));
        on!(on_install_update, |c| c.install_update());
        on!(on_login, |c, id| c.login(id.trim()));
        on!(on_audio_changed, |c| c.audio_changed());
        on!(on_expand, |c, open| c.expand(open));
        on!(on_light_mode_changed, |c| {
            c.app(|_, app| c.config.borrow_mut().light_mode = app.get_light_mode());
            c.config.borrow().save();
            c.notify("Se aplica la próxima vez que abras la app.")
        });

        on!(on_background_changed, |c| {
            c.app(|_, app| c.config.borrow_mut().background = app.get_background());
            c.config.borrow().save();
        });
        on!(on_toggle_lyrics, |c| c.toggle_lyrics());
        on!(on_seek_line, |c, line| c.seek_line(line));
        ui.window().on_close_requested(|| {
            CONTROLLER.with(|cell| cell.get().map(|c| c.close_window()));
            slint::CloseRequestResponse::HideWindow
        });

        if self.api.has_session() {
            self.connected(ui);
        }
        self.check_update(false);
    }

    pub fn shutdown(&self) {
        self.config.borrow().save();
    }

    fn connected(&self, ui: &MainWindow) {
        let app = ui.global::<App>();
        app.set_logged_in(true);
        app.set_page(Page::List);
        let _ = self.library_jobs.send(Job::Playlists);
        self.show(section("liked"), true);
    }

    fn login(&self, client_id: &str) {
        if client_id.is_empty() {
            return;
        }
        self.app(|_, app| app.set_logging_in(true));
        let (api, client_id) = (self.api.clone(), client_id.to_owned());
        std::thread::spawn(move || {
            let result = api.login(&client_id);
            on_ui(move |c| {
                c.app(|_, app| app.set_logging_in(false));
                match result {
                    Ok(()) => {
                        c.config.borrow_mut().client_id = client_id;
                        c.config.borrow().save();
                        c.app(|ui, _| c.connected(ui));
                    }
                    Err(error) => c.notify(&error.to_string()),
                }
            });
        });
    }

    fn browse(&self, url: &str) {
        if open::that_detached(url).is_err() {
            self.notify(&format!("No se pudo abrir el navegador. Entrá a {url}"));
        }
    }

    fn notify(&self, text: &str) {
        self.app(|_, app| {
            app.set_notice(text.into());
            app.set_can_undo(false);
        });
        self.notice_timer.start(TimerMode::SingleShot, Duration::from_secs(6), || {
            CONTROLLER.with(|cell| {
                if let Some(c) = cell.get() {
                    c.app(|_, app| app.set_notice("".into()));
                }
            });
        });
    }

    fn on_error(&self, error: &Error) {
        if *error == Error::Login {
            self.app(|_, app| {
                app.set_logged_in(false);
                app.set_page(Page::Setup);
            });
        }
        self.notify(&error.to_string());
    }

    // --- Navegación ---

    fn open_nav(&self, name: &str) {
        self.app(|_, app| app.set_page(Page::List));
        if name != "search" {
            return self.show(section(name), true);
        }
        let mut query = (String::new(), String::new());
        self.app(|_, app| query = (app.get_query().into(), app.get_search_kind().into()));
        self.search(&query.0, &query.1);
        self.app(|ui, _| ui.invoke_focus_search());
    }

    fn search(&self, query: &str, kind: &str) {
        let view = View::Search(query.trim().to_owned(), kind_from(kind));
        let location = Location { view, title: String::new(), subtitle: String::new(), art: None, context: None };
        self.show(location, true);
    }

    fn open_item(&self, item: Option<Item>, from_sidebar: bool) {
        if let Some(location) = item.as_ref().and_then(collection) {
            self.app(|_, app| app.set_page(Page::List));
            if !from_sidebar {
                let current = self.location.borrow().clone();
                self.history.borrow_mut().push(current);
            }
            self.show(location, from_sidebar);
        }
    }

    fn prepare_menu(&self, index: usize) {
        let Some(item) = self.rows.get(index) else { return };
        self.app(|_, app| {
            app.set_menu_artists(names(&item.artists[..item.artists.len().min(MENU_ARTISTS)]));
            app.set_menu_album(!item.album_uri.is_empty());
        });
    }

    /// Va a una página desde un tema. Si ya está abierta, solo la descubre.
    fn go_to(&self, item: Item) {
        self.expand(false);
        if self.location.borrow().context.as_ref() == Some(&item.uri) {
            return self.app(|_, app| app.set_page(Page::List));
        }
        self.open_item(Some(item), false);
    }

    fn open_artist(&self, artist: Option<&Link>) {
        let Some(artist) = artist else { return };
        let page = track_item(artist.uri.clone(), artist.name.clone());
        self.go_to(Item { kind: Kind::Artist, subtitle: "Artista".into(), ..page });
    }

    fn open_album(&self, track: &Item) {
        if !track.album_uri.is_empty() {
            let page = track_item(track.album_uri.clone(), track.album.clone());
            let (subtitle, cover) = (track.subtitle.clone(), track.cover.clone());
            self.go_to(Item { kind: Kind::Album, subtitle, cover, ..page });
        }
    }

    fn open_track_album(&self) {
        let track = {
            let player = self.player.borrow();
            Item {
                subtitle: player.artists.clone(),
                album: player.album.clone(),
                album_uri: player.album_uri.clone(),
                cover: player.cover.clone(),
                ..track_item(player.uri.clone(), player.title.clone())
            }
        };
        self.open_album(&track);
    }

    fn on_artist_picture(&self, view: &View, url: String) {
        if self.location.borrow().view != *view {
            return;
        }
        let art = self.images.borrow_mut().get(&url, Style::Cover);
        self.location.borrow_mut().art = Some(url);
        self.app(|_, app| app.set_header_art(art.unwrap_or_default()));
    }

    fn go_back(&self) {
        let previous = self.history.borrow_mut().pop();
        if let Some(location) = previous {
            self.show(location, false);
        }
    }

    fn show(&self, location: Location, reset_history: bool) {
        self.remember();
        if reset_history {
            self.history.borrow_mut().clear();
        }
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let view = location.view.clone();
        if let (View::Artist(id), None) = (&view, &location.art) {
            let _ = self.library_jobs.send(Job::ArtistPicture(id.clone()));
        }
        *self.location.borrow_mut() = location;

        let cached = self.cache.borrow_mut().remove(&view).filter(|c| c.stored.elapsed() < CACHE_LIFE);
        let idle = matches!(&view, View::Search(query, _) if query.is_empty());
        let pending = cached.is_none() && !idle;
        let (items, next, total) = cached.map(|c| (c.items, c.next, c.total)).unwrap_or_default();
        self.total.set(total);
        self.rows.set(items);
        self.next.set(next);
        self.loading.set(pending);
        self.failed.set(None);
        self.show_header(generation, idle);
        if pending {
            let _ = self.library_jobs.send(Job::Load { generation, view, offset: 0 });
        }
    }

    fn show_header(&self, generation: u64, idle: bool) {
        let location = self.location.borrow();
        let is_search = matches!(location.view, View::Search(..));
        let kind = if is_search {
            "search"
        } else if location.context.is_some() {
            "collection"
        } else {
            "section"
        };
        let nav = match &location.view {
            View::Liked => "liked",
            View::Albums => "albums",
            View::Recent => "recent",
            View::Top => "top",
            View::Search(..) => "search",
            _ => location.context.as_deref().unwrap_or_default(),
        };
        let art = location.art.as_deref().and_then(|url| self.images.borrow_mut().get(url, Style::Cover));
        self.app(|_, app| {
            app.set_selected_count(0);
            app.set_view_id(generation.to_string().as_str().into());
            app.set_filter("".into());
            app.set_sort("original".into());
            app.set_sort_reversed(false);
            app.set_list_status("".into());
            app.set_nav(nav.into());
            app.set_header_kind(kind.into());
            app.set_header_title(location.title.as_str().into());
            app.set_header_subtitle(location.subtitle.as_str().into());
            app.set_header_art(art.unwrap_or_default());
            app.set_header_playable(!is_search && location.view != View::Albums);
            app.set_view_editable(self.is_editable(&location));
            app.set_can_go_back(!self.history.borrow().is_empty());
            app.set_loading(self.loading.get());
            app.set_empty_text(if idle { "Buscá canciones, álbumes, artistas o playlists." } else { "" }.into());
        });
    }

    /// Guarda la lista actual para que volver a ella sea instantáneo y no gaste cuota.
    fn remember(&self) {
        let items = self.rows.all();
        if items.is_empty() {
            return;
        }
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= CACHE_VIEWS {
            let oldest = cache.iter().min_by_key(|(_, c)| c.stored).map(|(view, _)| view.clone());
            oldest.map(|view| cache.remove(&view));
        }
        let view = self.location.borrow().view.clone();
        // "Recientes" cambia con cada tema: no vale la pena guardarla.
        if view != View::Recent {
            cache.insert(view, Cached { items, next: self.next.get(), total: self.total.get(), stored: Instant::now() });
        }
    }

    fn paused(&self) -> bool {
        self.failed.get().is_some_and(|when| when.elapsed() < PAGE_PAUSE)
    }

    fn load_more(&self) {
        if self.loading.get() || self.editing.get() || self.paused() {
            return;
        }
        if let Some(offset) = self.next.get() {
            self.loading.set(true);
            let generation = self.generation.load(Ordering::SeqCst);
            let view = self.location.borrow().view.clone();
            let _ = self.library_jobs.send(Job::Load { generation, view, offset });
        }
    }

    fn on_page(&self, generation: u64, result: api::Result<api::Page>) {
        if generation != self.generation.load(Ordering::SeqCst) {
            return;
        }
        self.loading.set(false);
        self.failed.set(result.is_err().then(Instant::now));
        let empty = match result {
            Ok(page) => {
                self.next.set(page.next);
                self.total.set(page.total);
                if page.total > 0 && self.location.borrow().context.is_none() {
                    let is_search = matches!(self.location.borrow().view, View::Search(..));
                    let noun = if self.location.borrow().view == View::Albums { "álbumes" } else { "canciones" };
                    if !is_search {
                        self.app(|_, app| app.set_header_subtitle(format!("{} {noun}", page.total).as_str().into()));
                    }
                }
                self.rows.append(page.items);
                "No hay nada por acá.".to_owned()
            }
            Err(error) => {
                // Con parte de la lista a la vista, bajar por ella vuelve a intentarlo.
                if self.rows.all().is_empty() {
                    self.next.set(None);
                }
                self.on_error(&error);
                error.to_string()
            }
        };
        self.app(|_, app| {
            app.set_loading(false);
            app.set_empty_text(empty.as_str().into());
        });
        if !self.rows.order().is_default() {
            // Entraron filas en el medio: el menú abierto apuntaría a otro tema.
            self.app(|_, app| app.set_menu_row(-1));
            self.show_order();
            self.load_more();
        }
    }

    /// Filtra y ordena la lista abierta. Para que abarque todo, primero termina de cargarla.
    fn organize(&self) {
        let mut order = Order::default();
        self.app(|_, app| {
            app.set_menu_row(-1);
            order = Order {
                filter: app.get_filter().into(),
                sort: match app.get_sort().as_str() {
                    "title" => Sort::Title,
                    "artist" => Sort::Artist,
                    "duration" => Sort::Duration,
                    _ => Sort::Original,
                },
                reversed: app.get_sort_reversed(),
            };
        });
        let organized = !order.is_default();
        self.rows.organize(order);
        self.show_order();
        if organized {
            self.load_more();
        }
    }

    fn show_order(&self) {
        let failed = self.paused() && self.next.get().is_some();
        let order = self.rows.order();
        let (shown, loaded) = (self.rows.row_count(), self.rows.all().len());
        let filtering = !order.filter.trim().is_empty();
        let status = if order.is_default() {
            String::new()
        } else if failed {
            format!("Solo {loaded} de {}", self.total.get())
        } else if self.next.get().is_some() {
            format!("Cargando {loaded} de {}…", self.total.get())
        } else if filtering {
            format!("{shown} {}", if shown == 1 { "resultado" } else { "resultados" })
        } else {
            String::new()
        };
        self.app(|_, app| {
            app.set_list_status(status.as_str().into());
            if filtering && loaded > 0 {
                let searching = self.next.get().is_some() && !failed;
                app.set_empty_text(if searching { "Buscando en el resto de la lista…" } else { "Nada coincide con el filtro." }.into());
            }
        });
    }

    fn on_image(&self, key: Key, pixels: Result<Pixels, Failure>) {
        match pixels {
            Ok(pixels) => self.images.borrow_mut().finish(key.clone(), pixels),
            Err(failure) => {
                let wait = self.images.borrow_mut().fail(&key, failure);
                if let Some(wait) = wait {
                    Timer::single_shot(wait, move || {
                        CONTROLLER.with(|cell| cell.get().map(|c| c.images.borrow().retry(key)));
                    });
                }
                return;
            }
        }
        for rows in [&self.rows, &self.playlists, &self.own_playlists, &self.queue] {
            rows.image_ready(&key);
        }
        if key.style != Style::Thumb && self.player.borrow().shows(&key.url) {
            self.show_cover();
        }
        if key.style == Style::Cover && self.location.borrow().art.as_deref() == Some(&key.url) {
            let art = self.images.borrow_mut().get(&key.url, Style::Cover);
            self.app(|_, app| app.set_header_art(art.unwrap_or_default()));
        }
    }

    // --- Ventana y Windows ---

    fn on_action(&self, action: Action) {
        let playing = self.player.borrow().playing;
        match action {
            Action::Show => {
                self.hidden.set(false);
                self.show_mini(false);
                self.app(|ui, _| window::bring_to_front(ui));
                self.tick();
                self.refresh_lyrics(false);
            }
            Action::PlayPause => self.play_pause(),
            Action::Play if !playing => self.play_pause(),
            Action::Pause if playing => self.play_pause(),
            Action::Play | Action::Pause => {}
            Action::Next => self.skip_next(),
            Action::Previous => drop(self.command("skip_prev", Value::Null)),
            Action::Seek(ms) => self.seek_to(ms),
            Action::Quit => {
                self.remember_mini();
                let _ = slint::quit_event_loop();
            }
        }
    }

    /// La ventana se está cerrando: la app sigue junto al reloj o termina, según los ajustes.
    fn close_window(&self) {
        self.remember_mini();
        if !self.config.borrow().background {
            let _ = slint::quit_event_loop();
            return;
        }
        self.hidden.set(true);
        self.verse_timer.stop();
        // Al volver se abre la ventana grande. Se cambia recién cuando esta ya no se ve.
        Timer::single_shot(Duration::ZERO, || {
            CONTROLLER.with(|cell| cell.get().map(|c| c.show_mini(false)));
        });
        if !std::mem::replace(&mut self.config.borrow_mut().background_hint, true) {
            self.shell.hint("SpotyJGX sigue abierta", "La música no se corta. Para cerrarla del todo, clic derecho en este ícono y Salir.");
        }
        self.config.borrow().save();
    }

    fn is_mini(&self) -> bool {
        let mut mini = false;
        self.app(|_, app| mini = app.get_mini());
        mini
    }

    /// El mini reproductor es esta misma ventana achicada: otra gastaría memoria de más.
    fn show_mini(&self, open: bool) {
        if open == self.is_mini() {
            return;
        }
        self.remember_mini();
        // Se copia antes: mover la ventana puede disparar otros eventos que usen los ajustes.
        let last = self.config.borrow().mini_position;
        self.app(|ui, app| {
            app.set_menu_row(-1);
            app.set_picker_open(false);
            app.set_expanded(false);
            if open {
                let maximized = ui.window().is_maximized();
                ui.window().set_maximized(false);
                self.full_place.set(window::place(ui).map(|place| (place, maximized)));
                app.set_mini(true);
                window::shrink(ui, last);
            } else {
                app.set_mini(false);
                let (place, maximized) = self.full_place.take().unzip();
                window::enlarge(ui, place, maximized == Some(true));
            }
        });
        self.tick();
        self.refresh_lyrics(true);
    }

    fn remember_mini(&self) {
        if self.is_mini() && !self.hidden.get() {
            let mut place = None;
            self.app(|ui, _| place = window::place(ui));
            if let Some(place) = place {
                self.config.borrow_mut().mini_position = Some((place.x, place.y));
            }
        }
    }

    fn show_in_windows(&self) {
        // Windows puede atender otros mensajes durante estas llamadas: no se deja nada prestado.
        let (track, playing, position, duration) = {
            let player = self.player.borrow();
            let track = shell::Track {
                title: player.title.clone(),
                artist: player.artists.clone(),
                album: player.album.clone(),
                cover: player.cover.clone(),
            };
            (track, player.playing, player.position.at(now_ms()), player.duration_ms)
        };
        self.shell.set_track(track);
        self.shell.set_playback(playing, position, duration);
    }

    // --- Letras ---

    fn toggle_lyrics(&self) {
        let open = {
            let mut config = self.config.borrow_mut();
            config.lyrics = !config.lyrics;
            config.save();
            config.lyrics
        };
        self.app(|ui, app| {
            let before = window::place(ui);
            app.set_lyrics_open(open);
            if app.get_mini() {
                window::regrow(ui, before);
            }
        });
        self.refresh_lyrics(true);
    }

    /// Solo se busca la letra si se está viendo. `retry` repite una búsqueda que falló.
    fn refresh_lyrics(&self, retry: bool) {
        // En medio de un salto el tema es de paso; al llegar se vuelve a llamar.
        if self.jump.get() > 0 {
            return;
        }
        let mut expanded = false;
        self.app(|_, app| expanded = app.get_expanded() || app.get_mini());
        let (uri, song) = {
            let player = self.player.borrow();
            let song = Song {
                title: player.title.clone(),
                artist: player.artist.clone(),
                album: player.album.clone(),
                seconds: player.duration_ms / 1000.0,
            };
            (player.uri.clone(), song)
        };
        if !expanded || self.hidden.get() || !self.config.borrow().lyrics {
            self.verse_timer.stop();
            return;
        }
        {
            let mut verses = self.verses.borrow_mut();
            if verses.uri == uri && !(retry && verses.failed) {
                drop(verses);
                return self.sync_lyrics();
            }
            *verses = Verses { uri: uri.clone(), ..Verses::default() };
        }
        self.verse_timer.stop();
        if !uri.starts_with("spotify:track:") {
            return self.show_lyrics(Vec::new(), "Esto no tiene letra.");
        }
        self.show_lyrics(Vec::new(), "Buscando la letra…");
        std::thread::spawn(move || {
            let result = lyrics::find(&song);
            on_ui(move |c| c.on_lyrics(&uri, result));
        });
    }

    fn on_lyrics(&self, uri: &str, result: Result<Option<Lyrics>, String>) {
        if self.verses.borrow().uri != uri {
            return;
        }
        let (lines, note) = match result {
            Ok(Some(Lyrics::Synced(lines))) => {
                let (starts, lines) = lines.into_iter().unzip();
                self.verses.borrow_mut().starts = starts;
                (lines, "")
            }
            Ok(Some(Lyrics::Plain(lines))) => (lines, ""),
            Ok(Some(Lyrics::Instrumental)) => (Vec::new(), "Es un tema instrumental."),
            Ok(None) => (Vec::new(), "No encontramos la letra de este tema."),
            Err(_) => {
                self.verses.borrow_mut().failed = true;
                (Vec::new(), "No se pudo buscar la letra. Cerrala y volvé a abrirla para reintentar.")
            }
        };
        self.show_lyrics(lines, note);
        self.sync_lyrics();
    }

    fn show_lyrics(&self, lines: Vec<String>, note: &str) {
        let synced = !self.verses.borrow().starts.is_empty();
        let lines: Vec<slint::SharedString> = lines.iter().map(|line| line.as_str().into()).collect();
        self.app(|_, app| {
            app.set_lyric_line(-1);
            app.set_lyrics_synced(synced);
            app.set_lyrics(slint::ModelRc::new(slint::VecModel::from(lines)));
            app.set_lyrics_note(note.into());
        });
    }

    /// Marca la línea que suena y se despierta recién cuando empieza la siguiente.
    fn sync_lyrics(&self) {
        /// La línea se enciende un instante antes, para que la animación termine a tiempo.
        const LEAD: f64 = 180.0;
        let (now, speed) = {
            let player = self.player.borrow();
            (player.position.at(now_ms()) + LEAD, if player.playing { player.position.speed } else { 0.0 })
        };
        let verses = self.verses.borrow();
        if verses.starts.is_empty() || verses.uri != self.player.borrow().uri {
            return;
        }
        let line = lyrics::line_at(&verses.starts, now);
        self.app(|_, app| app.set_lyric_line(line));
        match verses.starts.get((line + 1) as usize) {
            Some(next) if speed > 0.0 => {
                let wait = Duration::from_millis(((next - now) / speed).max(1.0) as u64 + 1);
                self.verse_timer.start(TimerMode::SingleShot, wait, || {
                    CONTROLLER.with(|cell| cell.get().map(|c| c.sync_lyrics()));
                });
            }
            _ => self.verse_timer.stop(),
        }
    }

    fn seek_line(&self, line: i32) {
        let start = usize::try_from(line).ok().and_then(|line| self.verses.borrow().starts.get(line).copied());
        if let Some(start) = start {
            self.seek_to(start);
        }
    }

    // --- Actualizaciones ---

    /// Al abrir la app se busca en silencio; con el botón, avisa también si no hay nada.
    fn check_update(&self, manual: bool) {
        self.app(|_, app| app.set_checking_update(manual));
        std::thread::spawn(move || {
            let result = update::check();
            on_ui(move |c| {
                c.app(|_, app| app.set_checking_update(false));
                match result {
                    Ok(Some(release)) => {
                        c.app(|_, app| app.set_new_version(release.version.as_str().into()));
                        *c.release.borrow_mut() = Some(release);
                    }
                    Ok(None) if manual => c.notify("Ya tenés la última versión."),
                    Err(error) if manual => c.notify(&error),
                    _ => {}
                }
            });
        });
    }

    fn install_update(&self) {
        let Some(release) = self.release.borrow().clone() else { return };
        self.app(|_, app| app.set_update_progress(0.0));
        std::thread::spawn(move || {
            let progress = |done| on_ui(move |c| c.app(|_, app| app.set_update_progress(done)));
            let result = update::download(&release, &progress).and_then(|setup| update::install(&setup));
            on_ui(move |c| match result {
                // El instalador espera a que esta copia se cierre y abre la nueva.
                Ok(()) => drop(slint::quit_event_loop()),
                Err(error) => {
                    c.app(|_, app| app.set_update_progress(-1.0));
                    c.notify(&error);
                }
            });
        });
    }

    fn install_engine(&self) {
        self.app(|_, app| app.set_engine_progress(0.0));
        let engine = self.engine.clone();
        std::thread::spawn(move || {
            let progress = |done| on_ui(move |c| c.app(|_, app| app.set_engine_progress(done)));
            let result = update::download_engine(&progress).and_then(|source| {
                engine
                    .while_stopped(|| update::place_engine(&source))
                    .map_err(|error| format!("No se pudo reemplazar el motor: {error}"))
            });
            on_ui(move |c| {
                c.app(|_, app| app.set_engine_progress(-1.0));
                match result {
                    Ok(()) => c.notify("Motor de audio al día."),
                    Err(error) => c.notify(&error),
                }
            });
        });
    }

    // --- Playlists ---

    fn set_playlists(&self, items: Vec<Item>) {
        *self.library.borrow_mut() = items;
        self.show_playlists();
    }

    fn show_playlists(&self) {
        let items = arrange(self.library.borrow().clone(), &self.config.borrow().pinned);
        self.own_playlists.set(items.iter().filter(|item| item.editable).cloned().collect());
        self.playlists.set(items);
        self.app(|_, app| app.set_view_editable(self.is_editable(&self.location.borrow())));
    }

    fn toggle_pin(&self, index: usize) {
        let Some(item) = self.playlists.get(index) else { return };
        {
            let mut config = self.config.borrow_mut();
            if item.pinned {
                config.pinned.retain(|uri| *uri != item.uri);
            } else {
                config.pinned.push(item.uri);
            }
            config.save();
        }
        self.show_playlists();
    }

    fn is_editable(&self, location: &Location) -> bool {
        matches!(location.view, View::Playlist(_))
            && self.own_playlists.all().iter().any(|own| Some(&own.uri) == location.context.as_ref())
    }

    fn current_track(&self) -> Item {
        let uri = self.player.borrow().uri.clone();
        let mut title = String::new();
        self.app(|_, app| title = app.get_track_title().into());
        track_item(uri, title)
    }

    fn choose_playlist(&self, mut items: Vec<Item>) {
        items.retain(|item| !is_local(item));
        let title = match items.as_slice() {
            [] => return self.notify("Los archivos locales no se pueden agregar a una playlist."),
            [item] => item.title.clone(),
            items => songs(items.len()),
        };
        self.app(|_, app| {
            app.set_picker_title(title.as_str().into());
            app.set_picker_open(true);
        });
        *self.picked.borrow_mut() = items;
    }

    fn add_to_playlist(&self, index: usize) {
        self.app(|_, app| app.set_picker_open(false));
        let uris = unique(&self.picked.take());
        if let Some(playlist) = self.own_playlists.get(index)
            && !uris.is_empty()
        {
            let _ = self.control_jobs.send(Job::Add { playlist, uris });
            self.clear_selection();
        }
    }

    fn new_playlist(&self) {
        self.picked.take();
        self.app(|_, app| {
            app.set_picker_title("".into());
            app.set_picker_open(true);
        });
    }

    fn create_playlist(&self, name: &str) {
        if name.is_empty() {
            return;
        }
        self.app(|_, app| app.set_picker_open(false));
        let uris = unique(&self.picked.take());
        if !uris.is_empty() {
            self.clear_selection();
        }
        let _ = self.control_jobs.send(Job::Create { name: name.to_owned(), uris });
    }

    fn on_created(&self, playlist: Item, asked: usize, result: api::Result<()>) {
        let title = playlist.title.clone();
        let mut all = self.library.borrow().clone();
        all.insert(0, playlist);
        self.set_playlists(all);
        match result {
            Ok(()) if asked == 0 => self.notify(&format!("Creaste {title}")),
            Ok(()) => self.notify(&format!("Creaste {title} con {}", songs(asked))),
            Err(error) => self.notify(&format!("Creaste {title}, pero no se pudo agregar todo: {error}")),
        }
    }

    fn on_added(&self, playlist: &Item, asked: usize, result: api::Result<usize>) {
        let title = &playlist.title;
        // Si falló a mitad de camino, algunos pueden haber entrado.
        if result != Ok(0) {
            self.reload(&View::Playlist(playlist.id().to_owned()));
        }
        match result {
            Ok(0) if asked == 1 => self.notify(&format!("Ya estaba en {title}")),
            Ok(0) => self.notify(&format!("Ya estaban todos en {title}")),
            Ok(1) if asked == 1 => self.notify(&format!("Agregado a {title}")),
            Ok(added) if added == asked => self.notify(&format!("Agregaste {} a {title}", songs(added))),
            Ok(added) => self.notify(&format!("Agregaste {} a {title}. El resto ya estaba.", songs(added))),
            Err(error) => self.on_error(&error),
        }
    }

    fn remove(&self, items: Vec<Item>) {
        let View::Playlist(playlist) = self.location.borrow().view.clone() else { return };
        if !items.is_empty() && !self.editing.replace(true) {
            let _ = self.library_jobs.send(Job::Remove { playlist, items });
        }
    }

    fn on_removed(&self, playlist: String, items: &[Item], result: api::Result<()>) {
        self.editing.set(false);
        let view = View::Playlist(playlist.clone());
        if let Err(error) = result {
            // Van en tandas: la primera pudo haber salido bien.
            if items.len() > 1 {
                self.reload(&view);
            }
            return self.on_error(&error);
        }
        let places = if self.location.borrow().view == view {
            let places = self.rows.remove(&items.iter().map(|item| item.uri.as_str()).collect());
            self.show_selection();
            self.next.set(self.next.get().map(|next| next - places.len() as u32));
            self.total.set(self.total.get().saturating_sub(places.len() as u32));
            if !self.rows.order().is_default() {
                self.show_order();
                self.load_more();
            }
            places
        } else {
            self.cache.borrow_mut().remove(&view);
            let mut places: Vec<_> = items.iter().map(|item| (item.position, item.uri.clone())).collect();
            places.sort();
            places
        };
        *self.removed.borrow_mut() = Some(Removed { playlist, places });
        self.notify(&match items {
            [item] => format!("Quitaste {}", item.title),
            items => format!("Quitaste {}", songs(items.len())),
        });
        self.app(|_, app| app.set_can_undo(true));
    }

    fn undo(&self) {
        let removed = self.removed.borrow_mut().take();
        if let Some(removed) = removed {
            self.app(|_, app| {
                app.set_can_undo(false);
                app.set_notice("".into());
            });
            let _ = self.library_jobs.send(Job::Restore(removed));
        }
    }

    // --- Selección ---

    fn show_selection(&self) {
        self.app(|_, app| app.set_selected_count(self.rows.selected_count() as i32));
    }

    fn select_row(&self, index: usize, range: bool) {
        // Un artista o un álbum se abren; solo se seleccionan temas.
        if self.rows.get(index).is_none_or(|item| item.kind != Kind::Track) {
            return;
        }
        if range {
            self.rows.select_to(index);
        } else {
            self.rows.toggle(index);
        }
        self.show_selection();
    }

    fn select_all(&self) {
        if self.rows.get(0).is_none_or(|item| item.kind != Kind::Track) {
            return;
        }
        self.rows.select_all();
        self.show_selection();
        if self.next.get().is_some() {
            self.notify("Se seleccionó lo que ya está cargado. Bajá por la lista para cargar más.");
        }
    }

    fn clear_selection(&self) {
        if self.rows.selected_count() > 0 {
            self.rows.clear_selection();
            self.show_selection();
        }
    }

    fn enqueue_selected(&self) {
        if self.enqueue(self.rows.selected()) {
            self.clear_selection();
        }
    }

    /// Descarta lo guardado de una vista y, si está en pantalla, la vuelve a pedir.
    fn reload(&self, view: &View) {
        let location = self.location.borrow().clone();
        if location.view == *view {
            self.rows.set(Vec::new());
            self.cache.borrow_mut().remove(view);
            self.show(location, false);
        } else {
            self.cache.borrow_mut().remove(view);
        }
    }

    // --- Reproducción ---

    fn command(&self, name: &str, fields: Value) -> bool {
        self.cancel_jump();
        let sent = self.engine.send(name, fields);
        if !sent {
            self.engine_unavailable();
        }
        sent
    }

    fn engine_unavailable(&self) {
        let mut state = EngineState::Starting;
        // El detalle se ve en Ajustes, que está en la ventana grande.
        self.show_mini(false);
        self.app(|_, app| {
            state = app.get_engine_state();
            app.set_expanded(false);
            app.set_page(Page::Setup);
        });
        self.notify(match state {
            EngineState::WaitingPair => "Falta vincular tu cuenta: abrí Spotify y elegí este dispositivo.",
            EngineState::NeedsKey => "Falta cargar la key de Soloist.",
            EngineState::Starting => "El motor de audio está iniciando. Probá en unos segundos.",
            _ => "El motor de audio no está disponible. Mirá el detalle en Ajustes.",
        });
    }

    fn play_row(&self, index: usize) {
        let Some(item) = self.rows.get(index) else { return };
        let location = self.location.borrow().clone();
        match (&location.view, &location.context) {
            // Spotify solo conoce el orden original.
            (View::Playlist(_) | View::Album(_), Some(context)) if !self.rows.order().is_sorted() => {
                self.play(api::play_context(context, item.position), item.uri);
            }
            _ => self.play_list(self.rows.following(index)),
        }
    }

    /// Reproduce temas sueltos, en el orden en que vienen.
    fn play_list(&self, items: Vec<Item>) {
        let uris: Vec<String> = (items.into_iter())
            // Spotify rechaza el pedido entero si hay un archivo local.
            .filter(|item| item.kind == Kind::Track && !item.uri.starts_with("spotify:local:"))
            .take(MAX_URIS)
            .map(|item| item.uri)
            .collect();
        match uris.first() {
            Some(first) => self.play(api::play_uris(&uris), first.clone()),
            None => self.notify("Acá no hay temas que se puedan reproducir."),
        }
    }

    fn play(&self, body: Value, fallback: String) {
        self.play_job(Job::Play { body, fallback });
    }

    fn play_job(&self, job: Job) {
        self.start(Start::Job(job));
    }

    /// Reproduce algo nuevo y descarta la cola. Lo que ya tiene el motor no se puede sacar y
    /// sonaría después, así que primero se lo pasa de largo.
    fn start(&self, start: Start) -> bool {
        self.cancel_jump();
        let mut ready = false;
        self.app(|_, app| ready = app.get_engine_state() == EngineState::Ready);
        if !ready {
            self.engine_unavailable();
            return false;
        }
        let leftovers = {
            let mut upcoming = self.upcoming.borrow_mut();
            upcoming.clear();
            upcoming.leftovers()
        };
        self.show_queue();
        if leftovers > 0 && self.player.borrow().active {
            self.skip(leftovers);
            *self.starting.borrow_mut() = Some(start);
        } else {
            self.start_now(start);
        }
        true
    }

    fn start_now(&self, start: Start) {
        match start {
            Start::Job(job) => drop(self.control_jobs.send(job)),
            Start::Whole(uri) => {
                if self.player.borrow().active || self.command("activate", Value::Null) {
                    self.command("play", json!({ "uri": uri }));
                }
            }
        }
    }

    fn play_view(&self, shuffle: bool) {
        if shuffle && !self.command("set_shuffle", json!({ "enabled": true })) {
            return;
        }
        let context = self.location.borrow().context.clone();
        let is_artist = matches!(self.location.borrow().view, View::Artist(_));
        let as_shown = !shuffle && !is_artist && self.rows.order().is_sorted();
        if let Some(uri) = context.filter(|_| !as_shown) {
            // El motor local no documenta artistas como reproducibles; la Web API sí.
            if is_artist {
                return self.play(json!({ "context_uri": uri }), uri);
            }
            self.play_whole(&uri);
            return;
        }
        let items = self.rows.all();
        if items.is_empty() {
            return;
        }
        if !shuffle {
            self.play_list(self.rows.ordered());
        } else if self.next.get().is_some() {
            self.notify("Mezclando toda la lista…");
            self.play_job(Job::Shuffle(self.location.borrow().view.clone()));
        } else if let uris @ [first, ..] = draw(items).as_slice() {
            self.play(api::play_uris(uris), first.clone());
        }
    }

    fn play_whole(&self, uri: &str) -> bool {
        self.start(Start::Whole(uri.to_owned()))
    }

    fn play_dj(&self) {
        let mut active = false;
        self.app(|_, app| active = app.get_dj_active());
        if active {
            // Ya está puesto: volver a pedirlo lo reiniciaría.
            if !self.player.borrow().playing {
                self.play_pause();
            }
        } else if !self.play_whole(DJ) {
            return;
        }
        self.expand(true);
    }

    // --- Cola ---

    /// Devuelve `false` si no había nada que el motor pudiera poner en la cola.
    fn enqueue(&self, mut items: Vec<Item>) -> bool {
        let asked = items.len();
        items.retain(|item| item.uri.starts_with("spotify:track:"));
        let text = match items.as_slice() {
            [] => {
                self.notify("Solo se pueden poner canciones de Spotify en la cola.");
                return false;
            }
            [item] if asked == 1 => format!("En la cola: {}", item.title),
            items if items.len() == asked => format!("En la cola: {}", songs(asked)),
            items => format!("En la cola: {}. El resto no son canciones de Spotify.", songs(items.len())),
        };
        self.upcoming.borrow_mut().add(items);
        self.show_queue();
        self.notify(&text);
        true
    }

    fn show_queue(&self) {
        let (rows, (start, count)) = {
            let upcoming = self.upcoming.borrow();
            (upcoming.rows(), upcoming.own_rows())
        };
        self.queue.set(rows);
        self.app(|_, app| {
            app.set_own_start(start as i32);
            app.set_own_count(count as i32);
        });
    }

    fn unqueue(&self, index: usize) {
        self.upcoming.borrow_mut().remove(index);
        self.show_queue();
    }

    fn clear_queue(&self) {
        self.upcoming.borrow_mut().clear();
        self.show_queue();
    }

    /// Le entrega al motor el próximo de la cola cuando el tema está por terminar.
    fn feed_queue(&self) {
        let near_end = {
            let player = self.player.borrow();
            player.playing
                && player.active
                && player.duration_ms > 0.0
                // Repitiendo un tema, la cola espera.
                && player.options.repeat != "track"
                && player.duration_ms - player.position.at(now_ms()) < HAND_LEAD_MS
        };
        if near_end && self.jump.get() == 0 && self.track_since.get().elapsed() > SETTLE {
            self.hand_next();
        }
    }

    fn hand_next(&self) {
        let uri = self.upcoming.borrow_mut().hand_next();
        if let Some(uri) = uri {
            self.engine.send("add_to_queue", json!({ "uri": uri }));
            self.show_queue();
        }
    }

    fn skip_next(&self) {
        if self.awaited.get() > 0 {
            return;
        }
        if self.player.borrow().active {
            self.hand_next();
            let upcoming = self.upcoming.borrow();
            if upcoming.leftovers() > upcoming.in_engine() {
                drop(upcoming);
                self.cancel_jump();
                return self.await_queue(1);
            }
        }
        self.command("skip_next", Value::Null);
    }

    /// Pasa `count` temas en cuanto el motor confirme que tiene esa cantidad en la cola.
    fn await_queue(&self, count: usize) {
        self.awaited.set(count);
        self.jump_timer.start(TimerMode::SingleShot, HAND_PATIENCE, move || {
            CONTROLLER.with(|cell| cell.get().map(|c| c.skip(count)));
        });
    }

    fn on_queue(&self, entries: Vec<QueueEntry>) {
        let entries = entries.into_iter().map(|entry| (entry.source == "queue", queue_item(entry))).collect();
        self.upcoming.borrow_mut().update(entries);
        self.show_queue();
        let awaited = self.awaited.get();
        if awaited > 0 && self.upcoming.borrow().in_engine() >= awaited {
            self.skip(awaited);
        }
    }

    fn jump_to(&self, index: usize) {
        // Un doble clic no tiene que saltar dos veces.
        if self.jump.get() > 0 || self.awaited.get() > 0 {
            return;
        }
        let active = self.player.borrow().active;
        if !active && !self.command("activate", Value::Null) {
            return;
        }
        let reach = self.upcoming.borrow_mut().reach(index);
        let Some((reach, uri)) = reach else { return };
        self.cancel_jump();
        if let Some(uri) = uri {
            self.engine.send("add_to_queue", json!({ "uri": uri }));
            self.show_queue();
        }
        match reach {
            Reach::Skip(count) => self.skip(count),
            Reach::HandThenSkip(count) | Reach::WaitThenSkip(count) => self.await_queue(count),
        }
    }

    /// El motor solo sabe pasar al siguiente, así que avanza de a uno: cada aviso de
    /// cambio de tema dispara el próximo paso (ver `set_track`).
    fn skip(&self, count: usize) {
        if self.command("skip_next", Value::Null) {
            self.wait_jump(count);
        }
    }

    fn wait_jump(&self, left: usize) {
        self.jump.set(left);
        self.jump_timer.start(TimerMode::SingleShot, JUMP_PATIENCE, || {
            CONTROLLER.with(|cell| cell.get().map(|c| c.give_up_jump()));
        });
    }

    /// El motor no avanzó a tiempo. Si era para empezar otra cosa, se la pone igual.
    fn give_up_jump(&self) {
        let start = self.starting.take();
        self.cancel_jump();
        if let Some(start) = start {
            self.start_now(start);
        }
    }

    /// Corta un salto a medio camino y muestra el tema en el que quedó.
    fn cancel_jump(&self) {
        self.jump_timer.stop();
        self.awaited.set(0);
        self.starting.take();
        if self.jump.replace(0) > 0 {
            self.engine.cmd("get_state");
        }
    }

    /// Atiende un aviso del motor durante un salto. Devuelve si todavía no llegó.
    fn advance_jump(&self, moved: bool) -> bool {
        let left = self.jump.get();
        if left == 0 || !moved {
            return left > 0;
        }
        if left > 1 {
            self.wait_jump(left - 1);
            self.engine.cmd("skip_next");
            return true;
        }
        self.jump.set(0);
        self.jump_timer.stop();
        let start = self.starting.take();
        if let Some(start) = start {
            self.start_now(start);
            // El tema en el que quedó también es de paso: el próximo cambio es el definitivo.
            self.wait_jump(1);
            return true;
        }
        if !self.player.borrow().playing {
            self.engine.cmd("play");
        }
        false
    }

    fn play_pause(&self) {
        let (playing, active) = {
            let player = self.player.borrow();
            (player.playing, player.active)
        };
        if !playing && !active {
            self.command("activate", Value::Null);
        }
        self.command(if playing { "pause" } else { "play" }, Value::Null);
    }

    fn seek(&self, value: f32) {
        let duration = self.player.borrow().duration_ms;
        self.seek_to(f64::from(value) * duration);
    }

    fn seek_to(&self, ms: f64) {
        let duration = self.player.borrow().duration_ms;
        let target = ms.clamp(0.0, duration.max(0.0)).round();
        if duration > 0.0 && self.command("seek", json!({ "position_ms": target as u64 })) {
            let mut player = self.player.borrow_mut();
            player.position.position_ms = target;
            player.position.timestamp_ms = now_ms();
            drop(player);
            self.on_position();
        }
    }

    fn set_volume(&self, value: f32) {
        let volume = (value * 100.0).round() as u8;
        self.app(|_, app| app.set_volume(value));
        let previous = std::mem::replace(&mut self.config.borrow_mut().volume, volume);
        if previous != volume {
            self.engine.send("set_volume", json!({ "volume": volume }));
        }
    }

    fn cycle_repeat(&self) {
        let repeat = self.player.borrow().options.repeat.clone();
        // El orden importa: primero se apaga un modo y recién después se prende el otro.
        let (first, second, track, context) = match repeat.as_str() {
            "context" => ("set_repeat_context", "set_repeat_track", true, false),
            "track" => ("set_repeat_track", "set_repeat_context", false, false),
            _ => ("set_repeat_track", "set_repeat_context", false, true),
        };
        for name in [first, second] {
            let enabled = if name == "set_repeat_track" { track } else { context };
            if !self.command(name, json!({ "enabled": enabled })) {
                return;
            }
        }
    }

    fn toggle_saved(&self) {
        let uri = self.player.borrow().uri.clone();
        let mut saved = false;
        self.app(|_, app| {
            saved = !app.get_saved();
            app.set_saved(saved);
        });
        self.cache.borrow_mut().remove(&View::Liked);
        let _ = self.control_jobs.send(Job::SetSaved(uri, saved));
    }

    fn on_saved(&self, uri: &str, saved: bool) {
        if self.player.borrow().uri == uri {
            self.app(|_, app| app.set_saved(saved));
        }
    }

    fn audio_changed(&self) {
        self.app(|_, app| {
            let mut config = self.config.borrow_mut();
            config.exclusive = app.get_exclusive();
            config.normalize = app.get_normalize();
        });
        self.config.borrow().save();
        self.engine.restart(launch_options(&self.config.borrow()));
        self.notify("Reiniciando el motor para aplicar el cambio…");
    }

    fn refresh_outputs(&self) {
        std::thread::spawn(|| {
            let outputs = audio::outputs();
            on_ui(move |c| match outputs {
                Ok(outputs) => {
                    *c.outputs.borrow_mut() = outputs;
                    c.show_outputs();
                }
                Err(error) => c.notify(&format!("No se pudieron ver las salidas de audio: {error}")),
            });
        });
    }

    /// La primera es la predeterminada. Si la elegida está desconectada, va al final.
    fn show_outputs(&self) {
        let config = self.config.borrow();
        let outputs = self.outputs.borrow();
        let mut names: Vec<SharedString> = vec!["Predeterminada de Windows".into()];
        names.extend(outputs.iter().map(|output| SharedString::from(output.name.as_str())));
        let current = if config.output.is_empty() {
            0
        } else if let Some(index) = outputs.iter().position(|output| output.id == config.output) {
            index + 1
        } else {
            names.push(format!("{} (desconectada)", config.output_name).as_str().into());
            names.len() - 1
        };
        self.app(|_, app| {
            app.set_outputs(ModelRc::new(VecModel::from(names)));
            app.set_output(current as i32);
        });
    }

    fn choose_output(&self, index: usize) {
        let chosen = match index.checked_sub(1) {
            None => Output { id: String::new(), name: String::new() },
            Some(index) => match self.outputs.borrow().get(index) {
                Some(output) => output.clone(),
                // La desconectada, que ya era la elegida.
                None => return,
            },
        };
        if self.config.borrow().output == chosen.id {
            return;
        }
        {
            let mut config = self.config.borrow_mut();
            config.output = chosen.id;
            config.output_name = chosen.name;
        }
        self.show_outputs();
        self.audio_changed();
    }

    // --- Eventos del motor ---

    fn on_engine(&self, event: Event) {
        match event {
            Event::Status(status) => self.on_status(status),
            Event::Auth { logged_in, is_active } => {
                self.player.borrow_mut().active = is_active;
                let state = if logged_in { EngineState::Ready } else { EngineState::WaitingPair };
                self.app(|_, app| app.set_engine_state(state));
                if logged_in {
                    self.engine.cmd("get_state");
                    self.engine.send("get_queue", json!({ "limit": QUEUE_LENGTH }));
                }
            }
            Event::Playback(state) => {
                self.set_track(&state.item);
                {
                    let mut player = self.player.borrow_mut();
                    player.active = state.is_active;
                    player.position = state.position;
                }
                self.set_volume_from_engine(state.volume);
                self.set_options(state.options.clone());
                self.set_status(&state.status);
                let quality = state.audio_quality.label();
                self.app(|_, app| {
                    app.set_quality(quality.as_str().into());
                    app.set_dj_active(state.context.uri == DJ);
                });
            }
            Event::Track(item) => self.set_track(&item),
            Event::PlayStatus(status) => self.set_status(&status),
            Event::Volume(volume) => self.set_volume_from_engine(volume),
            Event::Active(active) => self.player.borrow_mut().active = active,
            Event::Options(options) => self.set_options(options),
            Event::Position(position) => {
                self.player.borrow_mut().position = position;
                self.on_position();
            }
            Event::Queue(upcoming) => self.on_queue(upcoming),
            Event::Expires(days) => {
                self.app(|_, app| app.set_engine_days(days as i32));
                if days <= 7 {
                    self.notify(&format!("El motor de audio vence en {days} días. Actualizalo en Ajustes."));
                }
            }
            Event::LoginRejected => {
                let message = "Spotify rechazó la key de Soloist. Generá una nueva con la misma cuenta Premium y cargala con \"Cambiar key\".";
                self.app(|_, app| app.set_engine_message(message.into()));
                self.notify("Spotify rechazó la key de Soloist.");
            }
            Event::OutputMissing => {
                let name = self.config.borrow().output_name.clone();
                self.notify(&format!("{name} no está conectada: se usa la salida predeterminada de Windows."));
            }
            Event::Error(message) => self.notify(&format!("Motor: {message}")),
        }
    }

    fn on_status(&self, status: Status) {
        let (state, message) = match status {
            Status::Missing => (EngineState::Missing, String::new()),
            Status::NeedsKey => (EngineState::NeedsKey, String::new()),
            Status::Starting => (EngineState::Starting, String::new()),
            Status::Ready => (EngineState::WaitingPair, String::new()),
            Status::Expired => (EngineState::Expired, String::new()),
            Status::Failed(reason) => (EngineState::Failed, reason),
        };
        if state != EngineState::WaitingPair {
            self.set_status("idle");
        }
        self.app(|_, app| {
            app.set_engine_state(state);
            app.set_engine_message(message.as_str().into());
            if matches!(state, EngineState::Missing | EngineState::NeedsKey | EngineState::Expired | EngineState::Failed) {
                app.set_page(Page::Setup);
                app.set_expanded(false);
            }
        });
    }

    fn set_track(&self, item: &Entity) {
        let moved = self.engine_uri.replace(item.uri.clone()) != item.uri;
        if moved {
            self.track_since.set(Instant::now());
            self.upcoming.borrow_mut().track_changed();
        }
        // Los temas de paso no se muestran ni gastan consultas.
        if self.advance_jump(moved) {
            return;
        }
        let changed = {
            let mut player = self.player.borrow_mut();
            player.duration_ms = item.decorations.playback.duration_ms;
            player.cover = item.cover(&["default", "large"]).map(str::to_owned);
            player.hero = item.cover(&["large", "xlarge", "default"]).map(str::to_owned);
            std::mem::replace(&mut player.uri, item.uri.clone()) != item.uri
        };
        let creators = item.creators();
        let show = item.decorations.parent.as_ref().map(|p| p.entity.name().to_owned()).unwrap_or_default();
        {
            let mut player = self.player.borrow_mut();
            player.title = track_title(item);
            player.artist = item.decorations.creators.first().map(|c| c.entity.name().to_owned()).unwrap_or_default();
            player.artists = if creators.is_empty() { show.clone() } else { creators.clone() };
            player.album = show.clone();
            let parent = item.decorations.parent.as_ref().map(|p| p.entity.uri.as_str()).unwrap_or_default();
            player.album_uri = if parent.starts_with("spotify:album:") { parent.into() } else { String::new() };
            player.creators = (item.decorations.creators.iter())
                .filter(|c| c.entity.uri.starts_with("spotify:artist:"))
                .map(|c| Link { name: c.entity.name().to_owned(), uri: c.entity.uri.clone() })
                .collect();
        }
        self.app(|_, app| {
            app.set_track_uri(item.uri.as_str().into());
            app.set_track_title(track_title(item).as_str().into());
            let player = self.player.borrow();
            // Si falta el enlace de alguno se muestra el texto común, para no perder nombres.
            let complete = player.creators.len() == item.decorations.creators.len();
            app.set_track_artists(names(if complete { &player.creators } else { &[] }));
            app.set_track_album(!player.album_uri.is_empty());
            app.set_track_artist(if creators.is_empty() { show } else { creators }.as_str().into());
            app.set_duration_ms(item.decorations.playback.duration_ms as f32);
            if changed {
                app.set_saved(false);
            }
        });
        self.show_cover();
        self.show_in_windows();
        self.refresh_lyrics(false);
        let mut logged_in = false;
        self.app(|_, app| logged_in = app.get_logged_in());
        if changed && logged_in && item.uri.starts_with("spotify:track:") {
            let _ = self.control_jobs.send(Job::CheckSaved(item.uri.clone()));
        }
    }

    fn show_cover(&self) {
        let cover = self.player.borrow().cover.clone();
        let (art, backdrop) = match cover {
            Some(url) => {
                let mut images = self.images.borrow_mut();
                (images.get(&url, Style::Cover), images.get(&url, Style::Backdrop))
            }
            None => (None, Some(Image::default())),
        };
        self.app(|ui, app| {
            app.set_track_art(art.unwrap_or_default());
            // El fondo anterior queda hasta que llega el nuevo, para que no parpadee.
            if let Some(backdrop) = backdrop
                && backdrop != app.get_backdrop()
            {
                if let Some(pixels) = backdrop.to_rgb8() {
                    ui.global::<Theme>().set_tint(crate::images::tint(&pixels));
                    window::tint_title_bar(ui, &pixels);
                }
                app.set_backdrop(backdrop);
            }
            // La versión grande solo se baja si se está viendo.
            let hero = if app.get_expanded() { self.player.borrow().hero.clone() } else { None };
            let hero = hero.and_then(|url| self.images.borrow_mut().get(&url, Style::Hero));
            app.set_track_hero(hero.unwrap_or_default());
        });
    }

    fn expand(&self, open: bool) {
        self.app(|_, app| app.set_expanded(open));
        if open {
            self.show_cover();
        }
        self.refresh_lyrics(open);
    }

    fn set_status(&self, status: &str) {
        let buffering = status == "buffering";
        let playing = buffering || status == "playing";
        self.player.borrow_mut().playing = playing;
        self.app(|_, app| {
            app.set_playing(playing);
            app.set_buffering(buffering);
        });
        if playing {
            // Un repintado por segundo alcanza para el tiempo y la barra.
            self.ticker.start(TimerMode::Repeated, Duration::from_secs(1), || {
                CONTROLLER.with(|cell| {
                    if let Some(c) = cell.get() {
                        c.tick();
                        c.feed_queue();
                    }
                });
            });
        } else {
            self.ticker.stop();
        }
        self.on_position();
    }

    /// Cambió algo de la reproducción que no se deduce del reloj.
    fn on_position(&self) {
        self.tick();
        self.show_in_windows();
        self.refresh_lyrics(false);
    }

    fn tick(&self) {
        if self.hidden.get() {
            return;
        }
        let (position, duration) = {
            let player = self.player.borrow();
            (player.position.at(now_ms()), player.duration_ms)
        };
        self.app(|ui, app| {
            if !ui.window().is_minimized() {
                app.set_position_ms(position.min(duration) as f32);
            }
        });
    }

    fn set_volume_from_engine(&self, volume: f64) {
        self.config.borrow_mut().volume = volume.clamp(0.0, 100.0) as u8;
        self.app(|_, app| app.set_volume((volume / 100.0) as f32));
    }

    fn set_options(&self, options: Options) {
        self.app(|_, app| {
            app.set_shuffle(options.shuffle);
            app.set_repeat(if options.repeat.is_empty() { "off" } else { &options.repeat }.into());
        });
        self.player.borrow_mut().options = options;
    }
}

fn queue_item(entry: QueueEntry) -> Item {
    let item = entry.item;
    Item {
        subtitle: if is_speech(&item) { "Locución".into() } else { item.creators() },
        duration_ms: item.decorations.playback.duration_ms as u32,
        thumb: item.cover(&["small"]).map(str::to_owned),
        ..track_item(item.uri.clone(), track_title(&item))
    }
}

pub fn track_item(uri: String, title: String) -> Item {
    Item {
        kind: Kind::Track,
        uri,
        title,
        subtitle: String::new(),
        album: String::new(),
        album_uri: String::new(),
        artists: Vec::new(),
        duration_ms: 0,
        position: 0,
        thumb: None,
        cover: None,
        editable: false,
        pinned: false,
    }
}

/// Las locuciones del DJ no son temas: no se guardan ni se agregan a una playlist.
fn is_speech(item: &Entity) -> bool {
    item.uri.starts_with("spotify:media:") || item.entity_type == "unknown"
}

fn track_title(item: &Entity) -> String {
    if is_speech(item) { "DJ".into() } else { item.name().to_owned() }
}

/// Una por carpeta: la instalada y la de desarrollo pueden convivir.
pub fn instance_name() -> String {
    format!("SpotyJGX-{}", config::home().display()).replace(['\\', '/'], "_")
}

/// Evita dos copias abiertas: compartirían la carpeta del motor y la segunda fallaría.
pub fn only_instance(name: &str) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: el nombre termina en cero; el handle queda abierto a propósito hasta que cierre el proceso.
    unsafe {
        CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repone_juntos_los_que_estaban_seguidos() {
        let places = [(1, "a"), (2, "b"), (5, "c"), (6, "a"), (9, "d")].map(|(p, uri)| (p, uri.to_owned()));
        let list = |uris: &[&str]| uris.iter().map(|uri| uri.to_string()).collect::<Vec<_>>();
        assert_eq!(runs(&places), [(1, list(&["a", "b"])), (5, list(&["c", "a"])), (9, list(&["d"]))]);
        assert!(runs(&[]).is_empty());
    }

    #[test]
    fn las_fijadas_van_primero_y_en_su_orden() {
        let items = ["a", "b", "c", "d"].map(|uri| track_item(uri.into(), String::new())).to_vec();
        let pinned = ["d".to_owned(), "borrada".to_owned(), "b".to_owned()];
        let sorted = arrange(items, &pinned);
        let order: Vec<_> = sorted.iter().map(|item| (item.uri.as_str(), item.pinned)).collect();
        assert_eq!(order, [("d", true), ("b", true), ("a", false), ("c", false)]);
    }
}
