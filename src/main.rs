#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod audio;
mod config;
mod controller;
#[cfg(feature = "demo")]
mod demo;
mod engine;
mod images;
mod lyrics;
mod queue;
mod rows;
mod shell;
mod update;
mod window;

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    let config = config::Config::load();
    #[cfg(feature = "demo")]
    if let Some(folder) = std::env::args().skip_while(|arg| arg != "--demo").nth(1) {
        let ui = create_window(std::env::args().any(|arg| arg == "--light"))?;
        return demo::run(&ui, &folder);
    }
    let instance = controller::instance_name();
    if !controller::only_instance(&instance) {
        shell::wake(&instance);
        return Ok(());
    }
    let ui = create_window(config.light_mode)?;
    let controller = controller::start(&ui, config, &instance);
    slint::ComponentHandle::show(&ui)?;
    // Sin ventana visible la app sigue viva: solo termina con "Salir".
    slint::run_event_loop_until_quit()?;
    controller.shutdown();
    Ok(())
}

/// El vidrio necesita la placa de video. El modo liviano dibuja por CPU y gasta mucha menos memoria.
fn create_window(light: bool) -> Result<MainWindow, slint::PlatformError> {
    let renderer = if light { "software" } else { "femtovg" };
    slint::BackendSelector::new().renderer_name(renderer.into()).select()?;
    let ui = MainWindow::new()?;
    slint::ComponentHandle::global::<Theme>(&ui).set_glass(!light && window::transparency_enabled());
    window::dress(&ui);
    Ok(ui)
}
