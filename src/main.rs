// Release builds are GUI-only: no console window behind the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod config;
mod keymap;
mod keys;
mod logging;
mod os_events;
mod runtime;
mod terminal;
mod transfer;
mod transport;
mod ui;
mod update;
mod vault;
mod version;
mod workspace;

use eframe::egui;

use crate::config::{Paths, settings::Settings};

/// When the process started (as near as Rust code can tell): start-up timings count from here.
pub static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// The folder of `-d/--dir`. Explorer's `"%V"` for a drive root is `"C:\"`, which Windows'
/// argument rules turn into `C:"` (with a space after it when the caller adds one): a stray
/// quote at the end means a trailing backslash.
fn start_folder(arg: &str) -> std::path::PathBuf {
    match arg.trim_end().strip_suffix('"') {
        Some(dir) => std::path::PathBuf::from(format!("{dir}\\")),
        None => std::path::PathBuf::from(arg),
    }
}

fn main() -> eframe::Result {
    STARTED.get_or_init(std::time::Instant::now);
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Everything after -e/--exec is the command line to run, not climinal options.
    let exec = args
        .iter()
        .position(|a| a == "-e" || a == "--exec")
        .map(|i| args.split_off(i)[1..].to_vec());
    if exec.as_ref().is_some_and(|argv| argv.is_empty()) {
        version::print_to_parent_console("error: -e/--exec needs a program to run");
        std::process::exit(2);
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        version::print_to_parent_console(&version::long());
        return Ok(());
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        version::print_to_parent_console(&format!("{}\n\n{}", version::long(), version::HELP));
        return Ok(());
    }

    // Startup must never fail because of config/logging problems: fall back and keep going.
    let paths = Paths::resolve();
    let _log_guard = match &paths {
        Ok(p) => logging::init(&p.logs_dir)
            .inspect_err(|e| eprintln!("logging disabled: {e:#}"))
            .ok(),
        Err(e) => {
            eprintln!("cannot resolve config paths: {e:#}");
            None
        }
    };
    let settings = match &paths {
        Ok(p) => match Settings::load_or_create(&p.settings_file()) {
            Ok((s, outcome)) => {
                tracing::info!(?outcome, portable = p.portable, packaged = p.packaged, dir = %p.config_dir.display(), "settings loaded");
                s
            }
            Err(e) => {
                tracing::error!("cannot load settings, using defaults: {e:#}");
                Settings::default()
            }
        },
        Err(_) => Settings::default(),
    };
    tracing::info!(version = %version::long(), "climinal starting");
    // Network work runs here; started now so a failure shows at once, not on the first connect.
    runtime::handle();

    let launch = app::LaunchOptions {
        gallery: args.iter().any(|a| a == "--gallery"),
        about: args.iter().any(|a| a == "--about"),
        import: args.iter().any(|a| a == "--import"),
        file_op: args
            .iter()
            .position(|a| a == "--file-op")
            .and_then(|i| args.get(i + 1))
            .cloned(),
        ssh: args.iter().find(|a| a.starts_with("ssh://")).cloned(),
        telnet: args.iter().find(|a| a.starts_with("telnet://")).cloned(),
        edit: args
            .iter()
            .position(|a| a == "--edit")
            .and_then(|i| args.get(i + 1))
            .cloned(),
        bookmark: args
            .iter()
            .position(|a| a == "-b" || a == "--bookmark")
            .and_then(|i| args.get(i + 1))
            .cloned(),
        identity: args
            .iter()
            .position(|a| a == "-i" || a == "--identity")
            .and_then(|i| args.get(i + 1))
            .map(std::path::PathBuf::from),
        upload: args
            .windows(2)
            .filter(|w| w[0] == "--upload")
            .map(|w| std::path::PathBuf::from(&w[1]))
            .collect(),
        exec,
        dir: args
            .iter()
            .position(|a| a == "-d" || a == "--dir")
            .and_then(|i| args.get(i + 1))
            .map(|d| start_folder(d)),
        settings: args.iter().position(|a| a == "--settings").map(|i| {
            args.get(i + 1)
                .filter(|p| !p.starts_with('-'))
                .cloned()
                .unwrap_or_default()
        }),
    };
    let themes =
        ui::theme::ThemeRegistry::load(paths.as_ref().ok().map(|p| p.themes_dir()).as_deref());

    // Glass needs a transparent window, so the backdrop is decided before the window exists.
    // The window is transparent whenever the system can show glass, so a theme or backdrop
    // changed in the settings can bring glass later without a restart.
    let theme_is_glass = themes.get(&settings.theme).is_none_or(|t| t.glass);
    let wanted_backdrop = app::wanted_backdrop(theme_is_glass, &settings.backdrop);
    let transparent = ui::backdrop::decide("auto").is_glass();
    let mut viewport = egui::ViewportBuilder::default().with_title("climinal");
    if let Some(icon) = ui::icon::window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport: viewport
            .with_inner_size([1100.0, 700.0])
            .with_min_inner_size([480.0, 320.0])
            .with_decorations(false)
            .with_transparent(transparent),
        ..Default::default()
    };

    let result = eframe::run_native(
        "climinal",
        options,
        Box::new(move |cc| {
            Ok(Box::new(app::App::new(
                cc,
                settings,
                paths.ok(),
                themes,
                wanted_backdrop,
                transparent,
                launch,
            )))
        }),
    );
    tracing::info!("climinal exiting");
    result
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    #[test]
    fn start_folder_repairs_a_drive_root_from_explorer() {
        assert_eq!(super::start_folder("C:\""), PathBuf::from("C:\\"));
        assert_eq!(super::start_folder("C:\" "), PathBuf::from("C:\\"));
        assert_eq!(
            super::start_folder(r"D:\Work\x"),
            PathBuf::from(r"D:\Work\x")
        );
    }
}
