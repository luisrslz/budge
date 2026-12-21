#![windows_subsystem = "windows"]

mod app;
mod canvas;
mod config;
mod cursor;
mod drag;
mod geometry;
mod hook;
mod image;
mod native;
mod settings;
mod setup;
mod shake;
mod system;
mod tray;
mod window;

fn main() {
    if let Err(error) = run() {
        system::show_error(&error.message());
        std::process::exit(1);
    }
}

fn run() -> windows::core::Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--quit") => app::quit_running(),
        Some("--uninstall") => setup::uninstall(),
        Some("--installed") => app::run(true),
        // Skips the setup dialog, useful during development.
        Some("--run") => app::run(false),
        _ if setup::runs_from_install_directory() || app::runs_hidden() => app::run(false),
        _ => match setup::ask()? {
            setup::Choice::RunOnce => app::run(false),
            setup::Choice::Done => Ok(()),
        },
    }
}
