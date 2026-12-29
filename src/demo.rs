//! Llena la interfaz con datos inventados y guarda capturas. No toca la red ni el motor.

use crate::images::{Pixels, Style, process, tint};
use crate::{App, EngineState, MainWindow, Page, Row, Theme};
use slint::{ComponentHandle, Image, Model, ModelRc, Timer, TimerMode, VecModel};
use std::cell::Cell;
use std::time::Duration;

/// Carátula inventada: degradado con un par de círculos.
fn picture(seed: u32, style: Style) -> Pixels {
    let base = slint::Color::from_hsva((seed * 67 % 360) as f32, 0.75, 0.95, 1.0).to_argb_u8();
    let other = slint::Color::from_hsva((seed * 67 % 360 + 70) as f32, 0.8, 0.45, 1.0).to_argb_u8();
    let picture = image::RgbImage::from_fn(560, 560, |x, y| {
        let (fx, fy) = (x as f32 / 560.0, y as f32 / 560.0);
        let near = |cx: f32, cy: f32, r: f32| (fx - cx).hypot(fy - cy) < r;
        let mut mix = (fx * 0.4 + fy * 0.6).clamp(0.0, 1.0);
        if near(0.35 + (seed % 3) as f32 * 0.12, 0.42, 0.24) {
            mix = 1.0 - mix;
        }
        let blend = |a: u8, b: u8| (f32::from(a) * (1.0 - mix) + f32::from(b) * mix) as u8;
        image::Rgb([blend(base.red, other.red), blend(base.green, other.green), blend(base.blue, other.blue)])
    });
    process(&picture.into(), style)
}

fn art(seed: u32, style: Style) -> Image {
    Image::from_rgb8(picture(seed, style))
}

fn rows(kind: &str, count: u32) -> ModelRc<Row> {
    let titles = ["Marea baja", "Un nombre de canción bastante largo para comprobar cómo se recorta", "Neón", "Ruta 40"];
    let style = if kind == "track" { Style::Thumb } else { Style::Cover };
    let rows: Vec<Row> = (0..count)
        .map(|i| Row {
            kind: kind.into(),
            uri: format!("spotify:track:{i}").as_str().into(),
            title: titles[i as usize % 4].into(),
            subtitle: "Artista de prueba, Otra Voz".into(),
            album: "Disco inventado".into(),
            duration: "3:42".into(),
            art: art(i, style),
            pinned: kind == "playlist" && i < 2,
            selected: false,
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

fn track(ui: &MainWindow, seed: u32) {
    let app = ui.global::<App>();
    app.set_track_art(art(seed, Style::Cover));
    app.set_track_hero(art(seed, Style::Hero));
    app.set_backdrop(art(seed, Style::Backdrop));
    let backdrop = picture(seed, Style::Backdrop);
    ui.global::<Theme>().set_tint(tint(&backdrop));
    crate::window::tint_title_bar(ui, &backdrop);
}

/// Una playlist abierta con un tema sonando.
fn playing(ui: &MainWindow) {
    let app = ui.global::<App>();
    app.set_page(Page::List);
    app.set_logged_in(true);
    app.set_engine_state(EngineState::Ready);
    app.set_nav("spotify:track:2".into());
    app.set_header_kind("collection".into());
    app.set_header_title("Para manejar de noche".into());
    app.set_header_subtitle("Playlist inventada".into());
    app.set_header_art(art(2, Style::Cover));
    app.set_header_playable(true);
    app.set_rows(rows("track", 60));
    app.set_queue(rows("track", 12));
    app.set_own_start(1);
    app.set_own_count(4);
    app.set_track_uri("spotify:track:2".into());
    app.set_track_title("Neón".into());
    app.set_track_artist("Artista de prueba, Otra Voz".into());
    let artists: Vec<slint::SharedString> = vec!["Artista de prueba".into(), "Otra Voz".into()];
    app.set_track_artists(ModelRc::new(VecModel::from(artists.clone())));
    app.set_menu_artists(ModelRc::new(VecModel::from(artists)));
    app.set_track_album(true);
    app.set_menu_album(true);
    track(ui, 4);
    app.set_playing(true);
    app.set_saved(true);
    app.set_shuffle(true);
    app.set_duration_ms(222_000.0);
    app.set_position_ms(81_000.0);
    app.set_volume(0.6);
    app.set_quality("LOSSLESS 24-BIT".into());
}

pub fn run(ui: &MainWindow, folder: &str) -> Result<(), slint::PlatformError> {
    let folder = std::path::PathBuf::from(folder);
    let app = ui.global::<App>();
    app.set_playlists(rows("playlist", 16));
    app.set_own_playlists(rows("playlist", 6));
    app.set_device_name("SpotyJGX".into());
    app.set_version(crate::update::VERSION.into());
    app.set_engine_state(EngineState::NeedsKey);
    let timer = Timer::default();
    // `--demo medir`: deja un tema "sonando" para medir consumo, con el mismo avance de 1 s que la app.
    if folder.ends_with("medir") {
        playing(ui);
        let weak = ui.as_weak();
        timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            let ui = weak.unwrap();
            let app = ui.global::<App>();
            app.set_position_ms(app.get_position_ms() + 1000.0);
        });
        return ui.run();
    }
    std::fs::create_dir_all(&folder).expect("no se pudo crear la carpeta");
    let step = Cell::new(0);
    let full = Cell::new(None);
    let weak = ui.as_weak();
    // Cada paso espera a que terminen las animaciones del anterior.
    timer.start(TimerMode::Repeated, Duration::from_millis(1100), move || {
        let ui = weak.unwrap();
        let app = ui.global::<App>();
        let names = ["1-ajustes", "2-playlist", "3-grilla", "4-reproductor", "5-pausa", "6-chica", "7-menu", "8-selector", "9-letra-chica", "10-letra", "11-filtro", "12-nueva", "13-audio", "14-seleccion", "15-mini", "16-mini-letra", "17-vuelta"];
        let current = step.get();
        let started = std::time::Instant::now();
        let shot = ui.window().take_snapshot().expect("sin captura");
        eprintln!("{}: cuadro completo en {:?}", names[current], started.elapsed());
        let file = folder.join(format!("{}.png", names[current]));
        image::save_buffer(file, shot.as_bytes(), shot.width(), shot.height(), image::ColorType::Rgba8).expect("sin PNG");
        match current {
            0 => playing(&ui),
            1 => {
                app.set_nav("search".into());
                app.set_header_kind("search".into());
                app.set_header_playable(false);
                app.set_query("noche".into());
                app.set_search_kind("album".into());
                app.set_rows(rows("album", 23));
                app.set_queue_open(true);
                app.set_new_version("0.3.0".into());
                app.set_notice("En la cola: Marea baja".into());
                track(&ui, 9);
            }
            2 => app.set_expanded(true),
            3 => {
                app.set_playing(false);
                app.set_track_title("Un nombre de canción bastante largo para comprobar cómo se recorta".into());
                let artists = ["Una Orquesta Larguísima", "Otra Voz", "Los Invitados de Siempre", "Coro Municipal", "DJ Inventado"];
                let artists: Vec<slint::SharedString> = artists.map(Into::into).into();
                app.set_track_artists(ModelRc::new(VecModel::from(artists)));
            }
            4 => {
                app.set_expanded(false);
                app.set_notice("".into());
                app.set_queue_open(false);
                ui.window().set_size(slint::LogicalSize::new(900.0, 580.0));
                app.set_header_kind("section".into());
                app.set_header_title("Me gusta".into());
                app.set_header_subtitle("1284 canciones".into());
                app.set_header_playable(true);
                app.set_rows(rows("track", 60));
            }
            5 => {
                app.set_view_editable(true);
                app.set_menu_x(560.0);
                app.set_menu_y(300.0);
                app.set_menu_row(3);
                app.set_notice("Quitaste Marea baja".into());
                app.set_can_undo(true);
            }
            6 => {
                app.set_menu_row(-1);
                app.set_picker_title("Ruta 40".into());
                app.set_picker_open(true);
            }
            7 => {
                let lines = [
                    "Se apagó la última luz del bar", "y la calle quedó para los dos", "",
                    "Una línea bastante más larga que las demás, para ver cómo se acomoda al ancho",
                    "Vamos despacio, no hay adónde llegar", "que la noche recién empezó", "Neón, neón",
                    "pintame la cara de color", "Neón, neón", "que mañana sale el sol",
                ];
                let lines: Vec<slint::SharedString> = lines.map(Into::into).into();
                app.set_picker_open(false);
                app.set_playing(true);
                app.set_expanded(true);
                app.set_lyrics(ModelRc::new(VecModel::from(lines)));
                app.set_lyrics_synced(true);
                app.set_lyrics_open(true);
                app.set_lyric_line(4);
            }
            8 => ui.window().set_size(slint::LogicalSize::new(1240.0, 780.0)),
            9 => {
                app.set_expanded(false);
                app.set_header_kind("collection".into());
                app.set_filter("neón".into());
                app.set_sort("title".into());
                app.set_list_status("Cargando 350 de 1284…".into());
            }
            10 => {
                app.set_picker_title("".into());
                app.set_picker_open(true);
            }
            11 => {
                app.set_picker_open(false);
                app.set_page(Page::Setup);
                let outputs = ["Predeterminada de Windows", "Parlantes (Realtek Audio)", "Auriculares (DAC USB)"];
                let outputs: Vec<slint::SharedString> = outputs.map(Into::into).into();
                app.set_outputs(ModelRc::new(VecModel::from(outputs)));
                app.set_output(2);
                ui.window().set_size(slint::LogicalSize::new(1000.0, 1400.0));
            }
            12 => {
                ui.window().set_size(slint::LogicalSize::new(900.0, 580.0));
                app.set_page(Page::List);
                app.set_filter("".into());
                app.set_list_status("".into());
                let rows = app.get_rows();
                for index in [1, 2, 4] {
                    let mut row = rows.row_data(index).unwrap();
                    row.selected = true;
                    rows.set_row_data(index, row);
                }
                app.set_selected_count(3);
                app.set_notice("Agregaste 3 temas a Neón. El resto ya estaba.".into());
                app.set_can_undo(false);
            }
            13 => {
                app.set_notice("".into());
                app.set_selected_count(0);
                app.set_lyrics_open(false);
                full.set(crate::window::place(&ui));
                app.set_mini(true);
                crate::window::shrink(&ui, None);
            }
            14 => {
                eprintln!("mini: {:?}", crate::window::place(&ui));
                let before = crate::window::place(&ui);
                app.set_lyrics_open(true);
                crate::window::regrow(&ui, before);
            }
            15 => {
                eprintln!("mini con letra: {:?}", crate::window::place(&ui));
                app.set_mini(false);
                crate::window::enlarge(&ui, full.get(), false);
            }
            16 => {
                assert_eq!(crate::window::place(&ui), full.get(), "la ventana grande vuelve a su lugar");
                slint::quit_event_loop().expect("sin bucle de eventos");
            }
            _ => slint::quit_event_loop().expect("sin bucle de eventos"),
        }
        step.set(current + 1);
    });
    ui.run()
}
