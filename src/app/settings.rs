//! Settings at run time (T9.1): the settings window, applying a change live, saving it, and
//! taking in a `settings.toml` edited by hand while the app runs.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime};

use alacritty_terminal::vte::ansi::{CursorShape, CursorStyle};
use eframe::egui;
use raw_window_handle::HasWindowHandle;

use super::App;
use crate::config::settings::Settings;
use crate::keymap::{Action, Keymap};
use crate::terminal::colors::{ColorScheme, SchemeRegistry};
use crate::terminal::emulator::TermConfig;
use crate::terminal::widget;
use crate::ui::backdrop::{self, Backdrop};
use crate::ui::fonts;
use crate::ui::settings_window::{self, Outcome, Page, SettingsWindow, VaultRequest};
use crate::ui::theme::Theme;

/// A change is saved once the settings stay put this long (a slider drag writes once).
const SAVE_AFTER: f64 = 0.5;
/// How often `settings.toml` is checked for changes made outside the app.
const WATCH_EVERY: Duration = Duration::from_secs(1);

type FontFaces = (egui::FontData, Option<egui::FontData>);

/// The app's settings machinery, besides the settings themselves.
pub(super) struct Prefs {
    pub(super) window: Option<SettingsWindow>,
    /// When the settings last changed without being saved yet (egui time).
    dirty_since: Option<f64>,
    /// The text of `settings.toml` as the app last wrote or read it: the watcher skips that.
    written: Arc<Mutex<String>>,
    /// Settings read back from a hand-edited file (or why they couldn't be).
    reloaded: Option<mpsc::Receiver<Result<Settings, String>>>,
    /// The last reload failed: shown in the window until a good one.
    file_error: Option<String>,
    /// Bumped whenever the terminal settings change; sessions catch up in `poll_sessions`.
    pub(super) term_version: u64,
    pub(super) keymap_problems: Vec<String>,
    /// The installed monospaced fonts, once found.
    font_list: Arc<Mutex<Option<Vec<String>>>>,
    font_list_started: bool,
    font_job: Option<(String, mpsc::Receiver<Result<FontFaces, String>>)>,
    font_error: Option<String>,
    /// The window was created see-through, so glass can come and go.
    transparent: bool,
    /// Why the window can't be glass at all, if so.
    no_glass: Option<&'static str>,
    /// The backdrop must be looked at again (needs the window handle, which `ui` has).
    pub(super) backdrop_due: bool,
    /// `schemes/*.toml` read again (when the window opens).
    schemes_read: Option<mpsc::Receiver<SchemeRegistry>>,
}

impl Prefs {
    pub(super) fn new(transparent: bool, keymap_problems: Vec<String>) -> Self {
        let no_glass = match backdrop::decide("auto") {
            Backdrop::Solid(reason) => Some(reason.label()),
            _ if !transparent => Some("the window was created without it"),
            _ => None,
        };
        Self {
            window: None,
            dirty_since: None,
            written: Arc::default(),
            reloaded: None,
            file_error: None,
            term_version: 1,
            keymap_problems,
            font_list: Arc::default(),
            font_list_started: false,
            font_job: None,
            font_error: None,
            transparent,
            no_glass,
            backdrop_due: false,
            schemes_read: None,
        }
    }
}

/// The backdrop the settings ask for: glass themes get the `backdrop` setting, solid ones none.
pub fn wanted_backdrop(theme_is_glass: bool, preference: &str) -> Backdrop {
    if theme_is_glass {
        backdrop::decide(preference)
    } else {
        backdrop::decide("none")
    }
}

/// The terminal colours for the `color_scheme` setting. `auto` (or a scheme that isn't there)
/// is the default dark or light one with the theme's own terminal colours, so a custom theme's
/// `terminal_bg`/`terminal_fg` show; a named scheme brings its own.
pub(super) fn terminal_scheme(schemes: &SchemeRegistry, name: &str, theme: &Theme) -> ColorScheme {
    if let Some(s) = schemes.get(name) {
        return s.clone();
    }
    let mut s = schemes.resolve(name, theme.dark);
    s.background = theme.terminal_bg.color().to_opaque();
    s.foreground = theme.terminal_fg.color();
    s.cursor = theme.accent.color();
    if let Some(g) = theme.terminal_green {
        s.ansi[2] = g.color();
        s.ansi[10] = g.color();
    }
    if let Some(y) = theme.terminal_yellow {
        s.ansi[3] = y.color();
        s.ansi[11] = y.color();
    }
    s
}

pub(super) fn terminal_config(s: &Settings) -> TermConfig {
    let shape = match s.cursor_style.trim().to_ascii_lowercase().as_str() {
        "beam" | "bar" => CursorShape::Beam,
        "underline" => CursorShape::Underline,
        _ => CursorShape::Block,
    };
    TermConfig {
        scrollback: s.scrollback_lines.min(settings_window::MAX_SCROLLBACK),
        cursor: CursorStyle {
            shape,
            blinking: s.cursor_blink,
        },
        osc52_clipboard: s.osc52_clipboard,
    }
}

pub(super) fn terminal_options(s: &Settings) -> widget::TerminalOptions {
    widget::TerminalOptions {
        copy_on_select: s.copy_on_select,
        right_click_paste: s.right_click_paste,
        confirm_multiline_paste: s.confirm_multiline_paste,
    }
}

/// The fonts: Windows' UI font ahead of egui's, the icons, the bundled terminal font and, ahead
/// of it, the user's.
pub(super) fn install_fonts(ctx: &egui::Context, user: Option<FontFaces>) {
    let mut fonts = egui::FontDefinitions::default();
    fonts::install_ui_font(&mut fonts);
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    widget::install_fonts(&mut fonts);
    if let Some((regular, bold)) = user {
        widget::install_mono_font(&mut fonts, regular, bold);
    }
    ctx.set_fonts(fonts);
}

/// Writes `s` to `path` unless the file already holds it as last written (`written`, which it
/// updates). Ok(true): written.
fn write_settings(
    path: &std::path::Path,
    written: &Mutex<String>,
    s: &Settings,
) -> anyhow::Result<bool> {
    let text = toml::to_string_pretty(s)?;
    let mut known = written.lock().unwrap_or_else(|e| e.into_inner());
    if *known == text {
        return Ok(false);
    }
    crate::config::write_atomic(path, text.as_bytes())?;
    *known = text;
    Ok(true)
}

/// Checks `path` every [`WATCH_EVERY`] and sends what a changed file holds, unless it is what the
/// app itself wrote (`written`). Stops when the receiver goes.
fn watch(
    path: PathBuf,
    written: Arc<Mutex<String>>,
    ctx: egui::Context,
) -> mpsc::Receiver<Result<Settings, String>> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("settings-watch".into())
        .spawn(move || {
            let stamp = |p: &PathBuf| -> Option<SystemTime> { p.metadata().ok()?.modified().ok() };
            let mut last = stamp(&path);
            if let Ok(text) = std::fs::read_to_string(&path) {
                *written.lock().unwrap_or_else(|e| e.into_inner()) = text;
            }
            loop {
                std::thread::sleep(WATCH_EVERY);
                let now = stamp(&path);
                if now == last {
                    continue;
                }
                last = now;
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                {
                    let mut known = written.lock().unwrap_or_else(|e| e.into_inner());
                    if *known == text {
                        continue;
                    }
                    known.clone_from(&text);
                }
                let read = toml::from_str::<Settings>(&text).map_err(|e| e.message().to_owned());
                tracing::info!(ok = read.is_ok(), "settings.toml changed outside the app");
                if tx.send(read).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
    if let Err(e) = spawned {
        tracing::warn!("cannot watch settings.toml: {e}");
    }
    rx
}

impl App {
    /// Start-up: watch the file, load the font, size the transfer queue.
    pub(super) fn settings_start(&mut self, ctx: &egui::Context) {
        if let Some(p) = &self.paths {
            self.prefs.reloaded = Some(watch(
                p.settings_file(),
                Arc::clone(&self.prefs.written),
                ctx.clone(),
            ));
        }
        if !fonts::is_bundled(&self.settings.font_family) {
            self.load_font(ctx);
        }
        self.files.set_parallel(self.settings.parallel_transfers);
    }

    pub(super) fn open_settings(&mut self, page: Option<Page>) {
        let page = page
            .or_else(|| self.prefs.window.as_ref().map(|w| w.page))
            .unwrap_or(Page::Appearance);
        if self.prefs.window.is_none() {
            self.read_schemes();
        }
        self.prefs.window = Some(SettingsWindow::new(page));
    }

    /// Reads the user's colour schemes again on a thread (a file may have been added or fixed).
    fn read_schemes(&mut self) {
        let Some(dir) = self.paths.as_ref().map(crate::config::Paths::schemes_dir) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("schemes".into())
            .spawn(move || {
                let _ = tx.send(SchemeRegistry::load(Some(&dir)));
            });
        if spawned.is_ok() {
            self.prefs.schemes_read = Some(rx);
        }
    }

    /// Writes a change not saved yet.
    pub(super) fn flush_settings(&mut self) {
        if self.prefs.dirty_since.is_some() {
            self.save_settings();
        }
    }

    /// Writes `settings.toml` now (unless it already holds this).
    pub(super) fn save_settings(&mut self) {
        self.prefs.dirty_since = None;
        if let Some(p) = &self.paths
            && let Err(e) = write_settings(&p.settings_file(), &self.prefs.written, &self.settings)
        {
            tracing::warn!("cannot save settings: {e:#}");
        }
    }

    /// Takes `new` as the settings and makes everything follow at once. `save`: write it to
    /// `settings.toml` shortly (not when it was just read from there).
    pub(super) fn apply_settings(&mut self, ctx: &egui::Context, new: Settings, save: bool) {
        if new == self.settings {
            return;
        }
        let old = std::mem::replace(&mut self.settings, new);
        let s = &self.settings;
        let theme_changed = old.theme != s.theme;
        if theme_changed || old.backdrop != s.backdrop {
            self.prefs.backdrop_due = true;
        }
        let retheme = theme_changed
            || old.glass_intensity != s.glass_intensity
            || old.terminal_opacity != s.terminal_opacity
            || old.color_scheme != s.color_scheme;
        let font = old.font_family != s.font_family;
        if old.font_size != s.font_size {
            self.term_view.font_size = s.font_size.clamp(6.0, 48.0);
        }
        self.term_view.options = terminal_options(s);
        if terminal_config(&old) != terminal_config(s) {
            self.prefs.term_version += 1;
        }
        let keys = old.keybindings != s.keybindings;
        let lock = old.vault_auto_lock_minutes != s.vault_auto_lock_minutes;
        let parallel = old.parallel_transfers != s.parallel_transfers;
        let shells = old.default_shell != s.default_shell
            || old.start_directory != s.start_directory
            || old.busybox_in_path != s.busybox_in_path;
        if retheme {
            self.retheme(ctx);
        }
        if font {
            self.load_font(ctx);
        }
        if keys {
            self.rebuild_keymap();
        }
        if lock && let Some(v) = &mut self.vault {
            v.set_idle_timeout(super::idle_timeout(&self.settings));
        }
        if parallel {
            self.files.set_parallel(self.settings.parallel_transfers);
        }
        if shells {
            if old.busybox_in_path != self.settings.busybox_in_path {
                self.prepare_applets();
            }
            self.scan_shells(ctx);
        }
        if save {
            self.prefs.dirty_since = Some(ctx.input(|i| i.time));
        }
        tracing::info!("settings changed");
    }

    /// The theme again from the settings (name, glass tint, terminal opacity, scheme).
    pub(super) fn retheme(&mut self, ctx: &egui::Context) {
        let s = &self.settings;
        self.theme = self
            .themes
            .resolve(&s.theme, self.backdrop.is_glass())
            .adjusted(s.glass_intensity, s.terminal_opacity);
        self.theme.apply(ctx);
        self.scheme = terminal_scheme(&self.schemes, &s.color_scheme, &self.theme);
    }

    fn rebuild_keymap(&mut self) {
        let (keymap, problems) = Keymap::from_settings(&self.settings.keybindings);
        for p in &problems {
            tracing::warn!("settings.toml [keybindings]: {p}");
        }
        self.keymap = keymap;
        self.prefs.keymap_problems = problems;
        self.term_view.copy_shortcut = self.keymap.label(Action::Copy).unwrap_or_default();
        self.term_view.paste_shortcut = self.keymap.label(Action::Paste).unwrap_or_default();
        self.term_view.multi_paste_shortcut =
            self.keymap.label(Action::MultiPaste).unwrap_or_default();
    }

    /// Loads the `font_family` font off the UI thread (the bundled one at once).
    fn load_font(&mut self, ctx: &egui::Context) {
        let family = self.settings.font_family.trim().to_owned();
        self.prefs.font_error = None;
        if fonts::is_bundled(&family) {
            self.prefs.font_job = None;
            install_fonts(ctx, None);
            return;
        }
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        let name = family.clone();
        let spawned = std::thread::Builder::new()
            .name("font-load".into())
            .spawn(move || {
                let _ = tx.send(fonts::load_family(&name));
                repaint.request_repaint();
            });
        match spawned {
            Ok(_) => self.prefs.font_job = Some((family, rx)),
            Err(e) => tracing::warn!("cannot start the font thread: {e}"),
        }
    }

    /// Once a frame: font loads, reloaded files, the delayed save.
    pub(super) fn settings_tick(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.prefs.schemes_read
            && let Ok(schemes) = rx.try_recv()
        {
            self.prefs.schemes_read = None;
            self.schemes = schemes;
            self.retheme(ctx);
        }
        if let Some((family, rx)) = &self.prefs.font_job
            && let Ok(result) = rx.try_recv()
        {
            let family = family.clone();
            self.prefs.font_job = None;
            match result {
                Ok(faces) => {
                    tracing::info!(%family, bold = faces.1.is_some(), "terminal font loaded");
                    install_fonts(ctx, Some(faces));
                }
                Err(e) => {
                    tracing::warn!(%family, "cannot load the terminal font: {e}");
                    install_fonts(ctx, None);
                    self.notify(ctx, format!("{e} Using {} instead.", fonts::BUNDLED));
                    self.prefs.font_error = Some(e);
                }
            }
        }
        let reloaded: Vec<_> = self
            .prefs
            .reloaded
            .as_ref()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default();
        for read in reloaded {
            match read {
                Ok(s) => {
                    self.prefs.file_error = None;
                    self.apply_settings(ctx, s, false);
                    self.inform(ctx, "Settings reloaded from settings.toml.");
                }
                Err(e) => {
                    let msg = format!("settings.toml has a mistake, so it wasn't reloaded: {e}");
                    self.notify(ctx, msg.clone());
                    self.prefs.file_error = Some(msg);
                }
            }
        }
        if let Some(since) = self.prefs.dirty_since {
            let wait = since + SAVE_AFTER - ctx.input(|i| i.time);
            if wait <= 0.0 {
                self.save_settings();
            } else {
                ctx.request_repaint_after(Duration::from_secs_f64(wait));
            }
        }
    }

    /// Switches the window's glass when the settings ask for another.
    pub(super) fn backdrop_tick(&mut self, ctx: &egui::Context, window: &impl HasWindowHandle) {
        if !std::mem::take(&mut self.prefs.backdrop_due) {
            return;
        }
        let glass_theme = self
            .themes
            .get(&self.settings.theme)
            .is_none_or(|t| t.glass);
        let wanted = wanted_backdrop(glass_theme, &self.settings.backdrop);
        let same = wanted.is_glass() == self.backdrop.is_glass()
            && (!wanted.is_glass() || wanted == self.backdrop);
        if same || (wanted.is_glass() && !self.prefs.transparent) {
            return;
        }
        self.backdrop = backdrop::switch(window, self.backdrop, wanted, self.theme.dark);
        tracing::info!(?wanted, now = ?self.backdrop, "window backdrop changed");
        self.window_dark = None;
        self.retheme(ctx);
    }

    /// The settings window, while open.
    pub(super) fn settings_window(&mut self, ctx: &egui::Context, theme: &Theme) {
        let Some(mut win) = self.prefs.window.take() else {
            return;
        };
        if !self.prefs.font_list_started {
            self.prefs.font_list_started = true;
            let (list, repaint) = (Arc::clone(&self.prefs.font_list), ctx.clone());
            let _ = std::thread::Builder::new()
                .name("font-list".into())
                .spawn(move || {
                    let found = fonts::monospace_families();
                    *list.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);
                    repaint.request_repaint();
                });
        }
        let themes: Vec<String> = self.themes.names().map(str::to_owned).collect();
        let schemes = self.schemes.names();
        let shells: Vec<(String, String)> = self
            .shells
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list
            .as_ref()
            .map(|l| l.iter().map(|p| (p.name.clone(), p.id.clone())).collect())
            .unwrap_or_default();
        let font_list = self
            .prefs
            .font_list
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut s = self.settings.clone();
        let outcome = {
            let c = settings_window::Context {
                themes: &themes,
                schemes: &schemes,
                scheme: &self.scheme,
                scheme_problems: &self.schemes.problems,
                shells: &shells,
                fonts: font_list.as_deref(),
                vault: self
                    .vault
                    .as_ref()
                    .map(crate::vault::manager::VaultManager::status),
                hello: self.hello_state(),
                packaged: self.paths.as_ref().is_some_and(|p| p.packaged),
                keymap_problems: &self.prefs.keymap_problems,
                no_glass: self.prefs.no_glass,
                font_error: self.prefs.font_error.as_deref(),
                file_error: self.prefs.file_error.as_deref(),
                have_file: self.paths.is_some(),
            };
            settings_window::show(ctx, &mut win, &mut s, &c, theme)
        };
        self.apply_settings(ctx, s, true);
        match outcome {
            Outcome::Open => self.prefs.window = Some(win),
            Outcome::Close => {
                self.flush_settings();
                self.refocus_terminal(ctx);
            }
            Outcome::Vault(request) => {
                self.prefs.window = Some(win);
                self.vault_action(ctx, vault_action(request));
            }
            Outcome::OpenFile => {
                self.prefs.window = Some(win);
                self.flush_settings();
                if let Some(p) = &self.paths {
                    let (file, editor) = (p.settings_file(), self.settings.editor.clone());
                    let _ = std::thread::Builder::new()
                        .name("open-settings".into())
                        .spawn(move || {
                            if let Err(e) = super::edit::open_in_editor(&editor, &file) {
                                tracing::warn!("cannot open settings.toml: {e}");
                            }
                        });
                }
            }
        }
    }

    /// Gives the keyboard back to the active pane's terminal.
    fn refocus_terminal(&self, ctx: &egui::Context) {
        if let Some(tab) = self.workspace.active() {
            widget::TerminalView::refocus(ctx, tab.pane().session.id);
        }
    }
}

fn vault_action(request: VaultRequest) -> super::VaultAction {
    use super::VaultAction as A;
    match request {
        VaultRequest::Setup => A::Setup,
        VaultRequest::Unlock => A::Unlock,
        VaultRequest::Lock => A::Lock,
        VaultRequest::ChangePassword => A::ChangePassword,
        VaultRequest::Export => A::Export,
        VaultRequest::Import => A::Import,
        VaultRequest::Reset => A::Reset,
        VaultRequest::EnableHello => A::EnableHello,
        VaultRequest::DisableHello => A::DisableHello,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cursor_setting_is_read_leniently() {
        let mut s = Settings::default();
        assert_eq!(terminal_config(&s).cursor.shape, CursorShape::Block);
        s.cursor_style = "Bar".into();
        s.cursor_blink = true;
        let c = terminal_config(&s);
        assert_eq!(c.cursor.shape, CursorShape::Beam);
        assert!(c.cursor.blinking);
        s.cursor_style = "underline".into();
        s.scrollback_lines = 10_000_000;
        let c = terminal_config(&s);
        assert_eq!(c.cursor.shape, CursorShape::Underline);
        assert_eq!(c.scrollback, settings_window::MAX_SCROLLBACK);
    }

    /// What the window changes is written once, and reads back the same at the next start.
    #[test]
    fn changed_settings_are_saved_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let written = Mutex::new(String::new());
        let s = Settings {
            theme: "solid-light".into(),
            font_family: "Consolas".into(),
            font_size: 16.5,
            glass_intensity: 0.4,
            terminal_opacity: Some(0.6),
            cursor_style: "beam".into(),
            cursor_blink: true,
            file_transfer: crate::config::bookmarks::Transfer::Scp,
            parallel_transfers: 4,
            ..Settings::default()
        };
        assert!(write_settings(&path, &written, &s).unwrap());
        assert!(!write_settings(&path, &written, &s).unwrap(), "nothing new");
        let (back, _) = Settings::load_or_create(&path).unwrap();
        assert_eq!(back, s);
        // Unset opacity is left out of the file, and still reads back as unset.
        let s = Settings::default();
        assert!(write_settings(&path, &written, &s).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("terminal_opacity"));
        assert!(text.contains("file_transfer = \"auto\""), "{text}");
        assert_eq!(Settings::load_or_create(&path).unwrap().0, s);
    }

    #[test]
    fn auto_colours_come_from_the_theme() {
        let schemes = SchemeRegistry::load(None);
        let mut theme = Theme::glass_dark();
        theme.terminal_bg = crate::ui::theme::Hex::rgb(1, 2, 3);
        let auto = terminal_scheme(&schemes, "auto", &theme);
        assert_eq!(auto.background, eframe::egui::Color32::from_rgb(1, 2, 3));
        assert_eq!(auto.ansi, ColorScheme::DEFAULT_DARK.ansi);
        let nord = terminal_scheme(&schemes, "nord", &theme);
        assert_eq!(
            nord.background,
            eframe::egui::Color32::from_rgb(0x2e, 0x34, 0x40)
        );
        // The built-in themes' terminal background, text and cursor are their own; the colour
        // themes also set the green and yellow (the prompt and the path).
        for t in Theme::builtin() {
            let auto = terminal_scheme(&schemes, "auto", &t);
            assert_eq!(
                (auto.background, auto.foreground, auto.cursor),
                (
                    t.terminal_bg.color().to_opaque(),
                    t.terminal_fg.color(),
                    t.accent.color()
                ),
                "{}",
                t.name
            );
            let default = if t.dark {
                ColorScheme::DEFAULT_DARK
            } else {
                ColorScheme::DEFAULT_LIGHT
            };
            // A colour the theme sets takes the normal and the bright slot; one it leaves
            // alone keeps both of the default scheme's.
            let own = |set: Option<crate::ui::theme::Hex>, i: usize| {
                let normal = set.map_or(default.ansi[i], |h| h.color());
                let bright = set.map_or(default.ansi[i + 8], |h| h.color());
                (normal, bright)
            };
            assert_eq!(
                (auto.ansi[2], auto.ansi[10]),
                own(t.terminal_green, 2),
                "{}",
                t.name
            );
            assert_eq!(
                (auto.ansi[3], auto.ansi[11]),
                own(t.terminal_yellow, 3),
                "{}",
                t.name
            );
        }
    }

    #[test]
    fn solid_themes_never_ask_for_glass() {
        assert!(!wanted_backdrop(false, "acrylic").is_glass());
        assert!(!wanted_backdrop(true, "none").is_glass());
    }

    /// A file changed behind the app's back arrives; one the app wrote itself doesn't, and a
    /// broken one arrives as its error.
    #[test]
    fn the_watcher_reports_hand_edits_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        std::fs::write(&path, "font_size = 14.0\n").unwrap();
        let written = Arc::new(Mutex::new(String::new()));
        let rx = watch(path.clone(), Arc::clone(&written), egui::Context::default());
        std::thread::sleep(Duration::from_millis(200));
        // Written by the app: known text, so no report.
        let own = "font_size = 15.0\n";
        *written.lock().unwrap() = own.to_owned();
        std::fs::write(&path, own).unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(2500)).is_err());
        // By hand.
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(&path, "font_size = 19.0\ntheme = \"solid-light\"\n").unwrap();
        let s = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert_eq!((s.font_size, s.theme.as_str()), (19.0, "solid-light"));
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(&path, "font_size = = 3").unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().is_err());
    }
}
