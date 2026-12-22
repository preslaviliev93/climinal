mod bookmarks;
mod edit;
mod files;
mod icons;
mod import;
mod keys;
mod multi_paste;
mod palette;
mod panes;
mod restore;
mod settings;
mod snippets;
mod updates;
pub use settings::wanted_backdrop;

use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use eframe::egui::{self, Pos2, Rect, Vec2};

use crate::config::bookmarks::BookmarkKind;
use crate::config::recent::RecentEntry;
use crate::config::{Paths, settings::Settings};
use crate::keymap::{Action, Keymap};
use crate::keys::catalog::{KeyCatalog, KeySource};
use crate::os_events::{self, OsEvent};
use crate::terminal::colors::{ColorScheme, SchemeRegistry};
use crate::terminal::widget::{self, TerminalView};
use crate::terminal::{Session, SessionId, SessionOptions, SessionState};
use crate::transport::TermSize;
use crate::transport::local::ShellCommand;
use crate::transport::shells::{self, ShellPrefs, ShellProfile};
use crate::transport::ssh::{self, SshTarget};
use crate::transport::ssh_auth::{AuthMethod, AuthOptions, KeySpec};
use crate::transport::telnet::{self, TelnetTarget};
use crate::transport::{AuthPrompt, HostKeyDecision, HostKeyPrompt, Prompt};
use crate::ui::backdrop::{self, Backdrop};
use crate::ui::dialog::{self, Dialog, Kind, Part};
use crate::ui::key_manager::KeyManager;
use crate::ui::sidebar::Sidebar;
use crate::ui::tabs::{self, ShellEntry, TabAction, TabView};
use crate::ui::theme::{Theme, ThemeRegistry};
use crate::ui::vault_dialog::{self, VaultDialog};
use crate::ui::{gallery, glass, icon_set, titlebar};
use crate::vault::hello::HelloError;
use crate::vault::manager::{Done, Job, Status as VaultStatus, VaultManager};
use crate::vault::{Seal, VaultError};
use crate::version;
use crate::workspace::{self, Origin, Pane, PaneId, TabId, Workspace};
use panes::Place;
use zeroize::Zeroizing;

/// Options from the command line.
#[derive(Debug, Default, Clone)]
pub struct LaunchOptions {
    /// Open the theme gallery (developer tool).
    pub gallery: bool,
    /// Open the About dialog at startup (used for screenshots and tests).
    pub about: bool,
    /// `-e/--exec <program> [args...]`: run this instead of the default shell.
    pub exec: Option<Vec<String>>,
    /// `-d/--dir <folder>`: start the first shell in this folder ("Open climinal here").
    pub dir: Option<std::path::PathBuf>,
    /// `ssh://user@host[:port]`: open an SSH session instead of the default shell.
    pub ssh: Option<String>,
    /// `telnet://host[:port]`: open a Telnet session instead of the default shell.
    pub telnet: Option<String>,
    /// `--edit <name or id | new>`: open the bookmark editor at start-up (screenshots, tests).
    pub edit: Option<String>,
    /// `--import`: open "Import bookmarks…" at start-up (screenshots, tests).
    pub import: bool,
    /// `--file-op new-folder | new-file | rename:<path> | delete:<path>`: open that file panel
    /// dialog once the SSH session's folder is listed (screenshots, tests).
    pub file_op: Option<String>,
    /// `-b/--bookmark <name or id>`: open this bookmark instead of the default shell.
    pub bookmark: Option<String>,
    /// `-i <file>`: the private key to try first for that SSH session.
    pub identity: Option<std::path::PathBuf>,
    /// `--upload <path>` (repeatable): upload these into the first folder the SSH session's
    /// file panel lists.
    pub upload: Vec<std::path::PathBuf>,
    /// `--settings [page]`: open the settings window at start-up (screenshots, tests).
    pub settings: Option<String>,
}

/// Top-level application state. Grows into tabs, panes, sidebar, etc. (see docs/ARCHITECTURE.md).
pub struct App {
    settings: Settings,
    /// The settings window, saving, reloading (see `app/settings.rs`).
    prefs: settings::Prefs,
    paths: Option<Paths>,
    backdrop: Backdrop,
    /// The light/dark mode last given to the window (it tints the OS glass).
    window_dark: Option<bool>,
    themes: ThemeRegistry,
    theme: Theme,
    show_gallery: bool,
    show_about: bool,
    app_icon: Option<egui::TextureHandle>,
    workspace: Workspace,
    /// A message shown at the bottom of the terminal area until the given time (e.g. a shell
    /// that couldn't start).
    /// The message, until when it shows, and whether it is an error.
    notice: Option<(String, f64, bool)>,
    /// Waiting for the user to confirm closing tabs (or the window) with programs running.
    close_request: Option<CloseRequest>,
    /// The window may close without asking (the user just confirmed).
    allow_close: bool,
    /// The OS window title last sent (taskbar, Alt+Tab).
    os_title: String,
    /// Installed shells for the "+" menu, found in the background.
    shells: std::sync::Arc<std::sync::Mutex<ShellScan>>,
    term_view: TerminalView,
    scheme: ColorScheme,
    /// Every colour scheme (built in and `schemes/*.toml`).
    schemes: SchemeRegistry,
    keymap: Keymap,
    /// Why the last quick connect failed, and for what was typed then (shown while the field
    /// still holds that).
    quick_connect_error: Option<(String, String)>,
    /// When Windows' "Animation effects" setting was last read (`ui::motion`).
    motion_checked: Instant,
    /// The start page (shown while no tab is open) and its quick connect field.
    start_page: crate::ui::start_page::StartPage,
    /// The recent connections (`recent.toml`), newest first.
    recent: crate::config::recent::Recent,
    /// The key picked for quick connect (`None` = automatic).
    quick_key: Option<KeySource>,
    /// Keys in `~/.ssh` and the vault.
    keys: KeyCatalog,
    key_manager: Option<KeyManager>,
    /// "Tunnels…" (the port forwards of every SSH session), while open.
    tunnel_manager: Option<crate::ui::tunnels::TunnelManager>,
    /// Command snippets (`snippets.toml`, T11.3) and their dialog while open.
    snippets: crate::config::snippets::Snippets,
    snippet_dialog: Option<crate::ui::snippets::SnippetsDialog>,
    /// The update check (T11.6): its cache, the running request, the first-start question.
    updates: updates::Updates,
    /// The command palette while open (T11.5).
    palette: Option<crate::ui::palette::Palette>,
    /// Key generation or import running in the background.
    key_job: Option<mpsc::Receiver<keys::KeyJob>>,
    /// Questions from sessions (host keys, logins), shown one at a time.
    questions: std::collections::VecDeque<Question>,
    show_sidebar: bool,
    sidebar: Sidebar,
    /// Saved connections, kept in step with `bookmarks.toml` in the background (`None` without a
    /// config folder).
    bookmarks: Option<crate::config::bookmark_sync::BookmarkSync>,
    /// The bookmark editor, while open.
    bookmark_editor: Option<bookmarks::EditorState>,
    /// Custom bookmark icons (`icons/`), loaded as they are first drawn.
    icons: crate::ui::icon_set::IconCache,
    /// The icon chooser, while open.
    icon_dialog: Option<icons::IconState>,
    /// "Import bookmarks…", while open.
    import: Option<import::ImportState>,
    /// Bookmark work waiting for the vault to be unlocked.
    bookmark_pending: bookmarks::Pending,
    /// `--edit`: the editor opened once the bookmarks are loaded.
    pending_edit: Option<String>,
    /// `--import`: the import dialog opened once the bookmarks are loaded.
    pending_import: bool,
    /// `--bookmark`: opened once the bookmarks are loaded.
    pending_bookmark: Option<String>,
    /// The remote file panel is on (it shows next to SSH panes).
    show_file_panel: bool,
    /// Its per-session state, remembered folders and width.
    files: files::Files,
    /// Remote files open in an editor (T8.7).
    edits: edit::Edits,
    frame_stats: FrameStats,
    /// The password vault (`None` when there is no config folder to keep it in).
    vault: Option<VaultManager>,
    vault_dialog: Option<VaultDialog>,
    /// Windows lock and sleep notifications (they lock the vault).
    os_events: mpsc::Receiver<OsEvent>,
    /// The notification area icon (T11.8) and the menu last given to it.
    tray: os_events::Tray,
    tray_sent: Option<os_events::TrayMenu>,
    /// A file dialog running on its own thread, and what it is for.
    file_pick: Option<(FilePick, mpsc::Receiver<Option<PathBuf>>)>,
    /// Where `place` last put a pane.
    placed: Option<(TabId, PaneId)>,
    /// Saving the workspace for the next start (`None`: this run doesn't, e.g. `-e`).
    persist: Option<restore::Persist>,
    /// Restored SSH and Telnet panes to connect once the bookmarks are loaded.
    restoring: Vec<(TabId, PaneId)>,
    /// The pane last given the keyboard (see `sync_pane_focus`).
    synced_focus: Option<PaneId>,
    /// Typing into several panes at once.
    multi_exec: workspace::broadcast::MultiExec,
    /// The MultiPaste dialog, the paste it is sending, and its last options.
    multi_paste: Option<crate::ui::multi_paste::MultiPaste>,
    paste_run: Option<multi_paste::PasteRun>,
    paste_options: crate::ui::multi_paste::PasteOptions,
    /// The main window, as the owner of file dialogs.
    hwnd: Option<std::num::NonZeroIsize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FilePick {
    ExportVault,
    ImportVault,
    /// A private key to copy into the vault.
    ImportKey,
    /// A key file for the quick-connect key picker.
    BrowseKey,
    /// A key file for the bookmark editor.
    BookmarkKey,
    /// An image for a custom bookmark or folder icon.
    IconImage,
    /// A MobaXterm sessions export to import.
    MobaXterm,
    /// A snippets file (`snippets.toml`) to merge in, or where to save ours.
    ImportSnippets,
    ExportSnippets,
    /// Where to save a public key.
    ExportPublicKey {
        name: String,
        text: String,
    },
}

/// A question from a session, waiting for the user.
struct Question {
    session: SessionId,
    ask: Ask,
}

enum Ask {
    /// Login fields, and what the user typed so far (wiped when dropped).
    Login {
        prompt: Arc<AuthPrompt>,
        answers: Vec<Zeroizing<String>>,
        /// The first field gets the keyboard when the dialog opens.
        focused: bool,
    },
    HostKey(Arc<HostKeyPrompt>),
}

/// What a pending close confirmation is about.
enum CloseRequest {
    Tabs {
        tabs: Vec<TabId>,
        programs: Vec<String>,
        dont_ask: bool,
    },
    Window {
        programs: Vec<String>,
        dont_ask: bool,
    },
    Pane {
        tab: TabId,
        pane: PaneId,
        programs: Vec<String>,
        dont_ask: bool,
    },
}

/// Result of the background shell detection.
#[derive(Default)]
struct ShellScan {
    /// `None` until the first scan finishes.
    list: Option<Vec<ShellProfile>>,
    /// Id of the shell "+" opens (the `default_shell` setting, or its fallback).
    default_id: String,
    running: bool,
}

/// Side panel widths and the gap between panels, in points.
const SIDEBAR_W: f32 = 280.0;
const PANEL_GAP: f32 = 10.0;
/// How long a new SSH shell must be quiet before the folder-report hook is typed into it.
const HOOK_QUIET: Duration = Duration::from_millis(600);

/// Terminal font zoom limits, in points.
const MIN_FONT: f32 = 6.0;
const MAX_FONT: f32 = 48.0;

/// How long a notice stays up, in seconds.
const NOTICE_SECS: f64 = 8.0;

/// Per-second frame statistics, logged at debug level under `climinal::perf`
/// (`RUST_LOG=climinal::perf=debug`): frames drawn and the UI-thread time they took.
/// Seconds without frames log nothing, so an idle window stays silent.
struct FrameStats {
    /// Start-up milestones logged so far: the first frame, the first shell output.
    first_frame: bool,
    first_output: bool,
    since: std::time::Instant,
    frames: u32,
    busy: std::time::Duration,
    worst: std::time::Duration,
}

impl FrameStats {
    fn new() -> Self {
        Self {
            first_frame: true,
            first_output: true,
            since: std::time::Instant::now(),
            frames: 0,
            busy: std::time::Duration::ZERO,
            worst: std::time::Duration::ZERO,
        }
    }

    /// Logs how long after the process started something first happened.
    fn milestone(what: &str) {
        if let Some(start) = crate::STARTED.get() {
            tracing::info!(
                target: "climinal::perf",
                ms = start.elapsed().as_millis() as u64,
                "start-up: {what}"
            );
        }
    }

    fn record(&mut self, took: std::time::Duration) {
        if std::mem::take(&mut self.first_frame) {
            Self::milestone("first frame done");
        }
        self.frames += 1;
        self.busy += took;
        self.worst = self.worst.max(took);
        let elapsed = self.since.elapsed();
        if elapsed.as_secs_f64() >= 1.0 {
            tracing::debug!(
                target: "climinal::perf",
                fps = format!("{:.1}", f64::from(self.frames) / elapsed.as_secs_f64()),
                avg_ms = format!("{:.2}", self.busy.as_secs_f64() * 1000.0 / f64::from(self.frames)),
                worst_ms = format!("{:.2}", self.worst.as_secs_f64() * 1000.0),
                "frames"
            );
            *self = Self {
                first_frame: false,
                first_output: self.first_output,
                ..Self::new()
            };
        }
    }
}

impl App {
    /// Called once before the first frame. `wanted` was decided before the window was created
    /// (the window must be created transparent for glass to work).
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        settings: Settings,
        paths: Option<Paths>,
        themes: ThemeRegistry,
        wanted: Backdrop,
        transparent: bool,
        launch: LaunchOptions,
    ) -> Self {
        // A glass theme and its solid twin are equally dark, so this is known before the backdrop.
        let dark = themes.resolve(&settings.theme, true).dark;
        let backdrop = backdrop::apply(cc, wanted, dark);
        backdrop::round_corners(cc);
        crate::ui::icon::use_exe_icon(cc);
        tracing::info!(?wanted, applied = ?backdrop, "window backdrop");

        // The user's terminal font follows once loaded (`settings_start`).
        settings::install_fonts(&cc.egui_ctx, None);

        let theme = themes
            .resolve(&settings.theme, backdrop.is_glass())
            .adjusted(settings.glass_intensity, settings.terminal_opacity);
        theme.apply(&cc.egui_ctx);
        // Ctrl+Plus/Minus/0 zoom the terminal font (keymap), not egui's whole UI.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let (keymap, keymap_problems) = Keymap::from_settings(&settings.keybindings);
        for p in &keymap_problems {
            tracing::warn!("settings.toml [keybindings]: {p}");
        }
        let schemes = SchemeRegistry::load(paths.as_ref().map(Paths::schemes_dir).as_deref());
        let scheme = settings::terminal_scheme(&schemes, &settings.color_scheme, &theme);
        let mut start = shell_prefs(&settings, paths.as_ref());
        if let Some(dir) = &launch.dir {
            start.start_dir = Some(dir.clone());
        }
        let first = match &launch.exec {
            Some(argv) => {
                // `-e` runs in the directory climinal was started from, unless -d names one.
                let mut cmd = ShellCommand::new(&argv[0]);
                cmd.args = argv[1..].to_vec();
                cmd.cwd = launch.dir.clone().or_else(|| std::env::current_dir().ok());
                shells::custom(cmd, &start)
            }
            None => shells::for_setting(&settings.default_shell, &start),
        };
        let mut term_view = TerminalView::new(settings.font_size.clamp(6.0, 48.0));
        term_view.options = settings::terminal_options(&settings);
        term_view.copy_shortcut = keymap.label(Action::Copy).unwrap_or_default();
        term_view.paste_shortcut = keymap.label(Action::Paste).unwrap_or_default();
        term_view.multi_paste_shortcut = keymap.label(Action::MultiPaste).unwrap_or_default();
        let vault = paths.as_ref().map(|p| {
            let mut v = VaultManager::new(p.vault_file(), Seal::for_mode(p.portable));
            v.set_repaint(cc.egui_ctx.clone());
            v.set_idle_timeout(idle_timeout(&settings));
            v
        });
        let bookmark_sync = bookmarks::start(paths.as_ref(), &cc.egui_ctx);
        let icons_dir = paths.as_ref().map(crate::config::Paths::icons_dir);
        let recent = paths
            .as_ref()
            .map(|p| crate::config::recent::Recent::load(&p.recent_file()))
            .unwrap_or_default();
        let snippets = paths
            .as_ref()
            .map(|p| crate::config::snippets::Snippets::load(&p.snippets_file()))
            .unwrap_or_default();
        let prefs = settings::Prefs::new(transparent, keymap_problems.clone());
        let update_cache = paths
            .as_ref()
            .map(|p| crate::update::Cache::load(&p.update_file()))
            .unwrap_or_default();
        // Asked once, at a normal start of an installed or portable copy (the Store updates its
        // own); screenshot and test launches (--about, --settings, …) are not the moment.
        let ask_updates = settings.update_check.is_none()
            && paths.as_ref().is_some_and(|p| !p.packaged)
            && !(launch.about
                || launch.gallery
                || launch.import
                || launch.edit.is_some()
                || launch.file_op.is_some()
                || launch.settings.is_some());
        let (os_events, tray) = os_events::watch(cc.egui_ctx.clone());
        let mut app = Self {
            settings,
            prefs,
            paths,
            backdrop,
            window_dark: backdrop.is_glass().then_some(dark),
            themes,
            theme,
            show_gallery: launch.gallery,
            show_about: launch.about,
            app_icon: crate::ui::icon::titlebar_texture(&cc.egui_ctx),
            workspace: Workspace::default(),
            notice: None,
            close_request: None,
            allow_close: false,
            os_title: String::new(),
            shells: Default::default(),
            term_view,
            scheme,
            schemes,
            keymap,
            quick_connect_error: None,
            motion_checked: Instant::now(),
            start_page: Default::default(),
            recent,
            quick_key: None,
            keys: KeyCatalog::default(),
            key_manager: None,
            tunnel_manager: None,
            snippets,
            snippet_dialog: None,
            updates: updates::Updates::new(update_cache, ask_updates),
            palette: None,
            key_job: None,
            questions: Default::default(),
            show_sidebar: true,
            sidebar: Sidebar::default(),
            bookmarks: bookmark_sync,
            pending_bookmark: None,
            pending_edit: launch.edit.clone(),
            bookmark_editor: None,
            icons: crate::ui::icon_set::IconCache::new(icons_dir),
            icon_dialog: None,
            import: None,
            pending_import: launch.import,
            bookmark_pending: Default::default(),
            show_file_panel: true,
            files: files::Files::new(),
            edits: edit::Edits::new(),
            frame_stats: FrameStats::new(),
            vault,
            vault_dialog: None,
            os_events,
            tray,
            tray_sent: None,
            file_pick: None,
            placed: None,
            persist: None,
            restoring: Vec::new(),
            synced_focus: None,
            multi_exec: Default::default(),
            multi_paste: None,
            paste_run: None,
            paste_options: Default::default(),
            hwnd: main_hwnd(cc),
        };
        app.settings_start(&cc.egui_ctx);
        if let Some(page) = &launch.settings {
            app.open_settings(crate::ui::settings_window::Page::from_name(page));
        }
        app.files.launch_uploads.clone_from(&launch.upload);
        app.files.launch_op.clone_from(&launch.file_op);
        app.edits.sweep_stale();
        let ssh = launch
            .ssh
            .as_deref()
            .map(|url| SshTarget::parse(url, &ssh::default_user()));
        let bookmark = launch
            .bookmark
            .filter(|_| ssh.is_none() && launch.telnet.is_none());
        match ssh {
            Some(Ok(target)) => {
                let mut auth = auth_options(&app.settings);
                if let Some(key) = launch.identity {
                    let key = KeySpec::File(key);
                    auth.keys.retain(|k| !k.same(&key));
                    auth.keys.insert(0, key);
                }
                app.open_ssh(
                    &cc.egui_ctx,
                    target,
                    auth,
                    Place::NEW_TAB,
                    None,
                    None,
                    Vec::new(),
                    Vec::new(),
                );
            }
            Some(Err(e)) => {
                app.open_local(&cc.egui_ctx, first, Place::NEW_TAB);
                app.notify(&cc.egui_ctx, format!("Cannot open the SSH address: {e}"));
            }
            None => match launch.telnet.as_deref().map(TelnetTarget::parse) {
                Some(Ok(target)) => app.open_telnet(
                    &cc.egui_ctx,
                    target,
                    Place::NEW_TAB,
                    None,
                    Default::default(),
                ),
                Some(Err(e)) => {
                    app.open_local(&cc.egui_ctx, first, Place::NEW_TAB);
                    app.notify(&cc.egui_ctx, format!("Cannot open the Telnet address: {e}"));
                }
                None => match bookmark {
                    // Opened when the list is loaded (in the background).
                    Some(name) if app.bookmarks.is_some() => app.pending_bookmark = Some(name),
                    Some(_) => {
                        app.open_local(&cc.egui_ctx, first, Place::NEW_TAB);
                        app.notify(&cc.egui_ctx, "Bookmarks need a config folder.".into());
                    }
                    None if launch.exec.is_some() || launch.dir.is_some() => {
                        app.open_local(&cc.egui_ctx, first, Place::NEW_TAB);
                    }
                    // A plain start keeps the workspace (T7.1); one started with a target
                    // neither reopens nor overwrites it.
                    None => {
                        app.start_persisting();
                        if !app.restore_workspace(&cc.egui_ctx) && !app.settings.start_page {
                            app.open_local(&cc.egui_ctx, first, Place::NEW_TAB);
                        }
                    }
                },
            },
        }
        if let Some(first) = app.schemes.problems.first() {
            let msg = format!("Colour scheme not loaded: {first}");
            app.notify(&cc.egui_ctx, msg);
        }
        if let Some(first) = keymap_problems.first() {
            let more = keymap_problems.len() - 1;
            let more = if more > 0 {
                format!(" (+{more} more in the log)")
            } else {
                String::new()
            };
            app.notify(&cc.egui_ctx, format!("Shortcuts: {first}{more}"));
        }
        app.scan_shells(&cc.egui_ctx);
        app.keys.ensure_scanned(&cc.egui_ctx);
        app.prepare_applets();
        app
    }

    fn start_dir(&self) -> ShellPrefs {
        shell_prefs(&self.settings, self.paths.as_ref())
    }

    /// With `busybox_in_path`, makes sure the applets folder exists (in the background: it copies
    /// busybox and creates ~180 links the first time).
    fn prepare_applets(&self) {
        let Some(dir) = self.start_dir().extra_path else {
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("busybox-applets".into())
            .spawn(move || match shells::install_applets(&dir) {
                Ok(()) => tracing::info!(dir = %dir.display(), "busybox applets ready"),
                Err(e) => tracing::warn!("cannot install busybox applets: {e:#}"),
            });
        if let Err(e) = spawned {
            tracing::warn!("cannot start the applets thread: {e}");
        }
    }

    /// Detects the installed shells in the background (`wsl.exe -l` can be slow).
    fn scan_shells(&self, ctx: &egui::Context) {
        {
            let mut scan = self.shells.lock().unwrap_or_else(|e| e.into_inner());
            if scan.running {
                return;
            }
            scan.running = true;
        }
        let (shared, ctx) = (std::sync::Arc::clone(&self.shells), ctx.clone());
        let (setting, start) = (self.settings.default_shell.clone(), self.start_dir());
        let spawned = std::thread::Builder::new()
            .name("shell-scan".into())
            .spawn(move || {
                let list = shells::detect(&start);
                let default_id = shells::for_setting(&setting, &start).id;
                tracing::info!(found = ?list.iter().map(|p| &p.id).collect::<Vec<_>>(), "shells detected");
                let mut scan = shared.lock().unwrap_or_else(|e| e.into_inner());
                *scan = ShellScan {
                    list: Some(list),
                    default_id,
                    running: false,
                };
                ctx.request_repaint();
            });
        if spawned.is_err() {
            self.shells
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .running = false;
        }
    }

    /// Starts a local shell where `at` says and focuses it.
    fn open_local(&mut self, ctx: &egui::Context, profile: ShellProfile, at: Place) {
        let cmd = &profile.cmd;
        let opts = SessionOptions {
            // The first frame resizes it to the real panel.
            size: TermSize::new(80, 24),
            scrollback: self.settings.scrollback_lines,
            osc52_clipboard: self.settings.osc52_clipboard,
            repaint: Some(ctx.clone()),
        };
        match Session::spawn_local(cmd, &profile.title, opts) {
            Ok(session) => {
                let icon = workspace::shell_icon(profile.kind);
                self.place(Pane::new(session, Origin::Local(profile), icon), at);
            }
            Err(e) => {
                tracing::error!(program = %cmd.program.display(), "cannot start shell: {e:#}");
                self.notify(
                    ctx,
                    format!("Cannot start {}: {e:#}", cmd.program.display()),
                );
            }
        }
    }

    fn open_default_shell(&mut self, ctx: &egui::Context) {
        let profile = shells::for_setting(&self.settings.default_shell, &self.start_dir());
        self.open_local(ctx, profile, Place::NEW_TAB);
    }

    /// Opens an SSH session where `at` says, its shell in tmux/screen session
    /// `remote_session` if given (persistent shell, T7.2).
    #[allow(clippy::too_many_arguments)] // the bookmark's parts; a struct would only rename them
    fn open_ssh(
        &mut self,
        ctx: &egui::Context,
        target: SshTarget,
        auth: AuthOptions,
        at: Place,
        auto_reconnect: Option<bool>,
        remote_session: Option<String>,
        forwards: Vec<crate::transport::forward::Forward>,
        jumps: Vec<ssh::Hop>,
    ) {
        let opts = SessionOptions {
            size: TermSize::new(80, 24),
            scrollback: self.settings.scrollback_lines,
            osc52_clipboard: self.settings.osc52_clipboard,
            repaint: Some(ctx.clone()),
        };
        tracing::info!(target = %target.label(), "opening ssh session");
        let ssh = ssh::SshOptions {
            known_hosts: known_hosts_file(&self.settings, self.paths.as_ref()),
            auth,
            keepalive: (self.settings.ssh_keepalive_secs > 0)
                .then(|| std::time::Duration::from_secs(self.settings.ssh_keepalive_secs)),
            auto_reconnect: auto_reconnect.unwrap_or(self.settings.ssh_auto_reconnect),
            remote_session: remote_session.clone(),
            forwards,
            jumps,
        };
        let session = Session::spawn_ssh(&target, ssh, opts);
        let mut pane = Pane::new(session, Origin::Ssh(target), workspace::SSH_ICON);
        pane.remote_session = remote_session;
        self.place(pane, at);
    }

    /// Opens a Telnet session where `at` says.
    fn open_telnet(
        &mut self,
        ctx: &egui::Context,
        target: TelnetTarget,
        at: Place,
        auto_reconnect: Option<bool>,
        login: telnet::TelnetLogin,
    ) {
        let opts = SessionOptions {
            size: TermSize::new(80, 24),
            scrollback: self.settings.scrollback_lines,
            osc52_clipboard: self.settings.osc52_clipboard,
            repaint: Some(ctx.clone()),
        };
        tracing::info!(target = %target.label(), "opening telnet session");
        let options = telnet::TelnetOptions {
            auto_reconnect: auto_reconnect.unwrap_or(self.settings.ssh_auto_reconnect),
            login,
        };
        let session = Session::spawn_telnet(&target, options, opts);
        self.place(
            Pane::new(session, Origin::Telnet(target), workspace::TELNET_ICON),
            at,
        );
    }

    /// Quick connect, from the sidebar's field: `[ssh://]user@host[:port]` opens SSH with the
    /// chosen key, `telnet://host[:port]` Telnet. On a mistake the text stays, with the reason.
    /// The start page in the terminal area (T10.7), and what was clicked on it.
    fn start_page(&mut self, ui: &mut egui::Ui, rect: Rect, theme: &Theme) {
        use crate::ui::start_page::{self, StartAction, StartInputs};
        let actions = {
            let scan = self.shells.lock().unwrap_or_else(|e| e.into_inner());
            let favourites = self
                .bookmarks
                .as_ref()
                .map(|b| {
                    b.contents()
                        .bookmarks
                        .iter()
                        .filter(|b| b.favourite)
                        .collect()
                })
                .unwrap_or_default();
            let update = self.update_notice();
            start_page::show(
                ui,
                rect,
                theme,
                &mut self.start_page,
                StartInputs {
                    shells: scan.list.as_deref(),
                    favourites,
                    recent: &self.recent.entries,
                    error: self.quick_connect_error.as_ref(),
                    icons: &self.icons,
                    update: update.as_ref(),
                },
            )
        };
        let ctx = ui.ctx().clone();
        for action in actions {
            match action {
                StartAction::QuickConnect(typed) => {
                    self.quick_connect_error = None;
                    self.quick_connect(&ctx, typed);
                    if self.quick_connect_error.is_some() {
                        self.start_page.focus_query();
                    } else {
                        self.start_page.query.clear();
                    }
                }
                StartAction::Shell(id) => self.open_shell_by_id(&ctx, &id),
                StartAction::OpenUrl(url) => ctx.open_url(egui::OpenUrl::new_tab(url)),
                StartAction::Bookmark(id) => {
                    if let Some(b) = self.bookmark(&id) {
                        self.connect_bookmark(&ctx, &b, Place::NEW_TAB);
                    }
                }
                StartAction::Recent(i) => {
                    let Some(e) = self.recent.entries.get(i).cloned() else {
                        continue;
                    };
                    if let Some(b) = e.bookmark.as_deref().and_then(|id| self.bookmark(id)) {
                        self.connect_bookmark(&ctx, &b, Place::NEW_TAB);
                        continue;
                    }
                    match e.kind {
                        BookmarkKind::Local => {
                            self.open_shell_by_id(&ctx, e.shell.as_deref().unwrap_or_default());
                        }
                        BookmarkKind::Ssh => {
                            let port = e.port.unwrap_or(22);
                            self.quick_connect(&ctx, format!("{}@{}:{}", e.user, e.host, port));
                        }
                        BookmarkKind::Telnet => {
                            let port = e.port.unwrap_or(23);
                            self.quick_connect(&ctx, format!("telnet://{}:{}", e.host, port));
                        }
                    }
                }
            }
        }
    }

    /// Opens the local shell whose `ShellProfile::id` is `id` (the default shell if it is
    /// unknown), noting it as recent.
    fn open_shell_by_id(&mut self, ctx: &egui::Context, id: &str) {
        let profile = self
            .shells
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list
            .as_ref()
            .and_then(|l| l.iter().find(|p| p.id == id).cloned());
        match profile {
            Some(profile) => {
                self.record_recent(RecentEntry::shell(&profile.id, &profile.name));
                self.open_local(ctx, profile, Place::NEW_TAB);
            }
            None => self.open_default_shell(ctx),
        }
    }

    /// Notes a connection on the start page's recent list and saves it (off the UI thread).
    pub(crate) fn record_recent(&mut self, entry: RecentEntry) {
        self.recent.push(entry);
        self.save_recent();
    }

    /// Writes `recent.toml` on a background thread.
    pub(crate) fn save_recent(&self) {
        if let Some(path) = self.paths.as_ref().map(Paths::recent_file) {
            let snapshot = self.recent.clone();
            std::thread::spawn(move || {
                if let Err(e) = snapshot.save(&path) {
                    tracing::warn!("cannot save the recent list: {e:#}");
                }
            });
        }
    }

    fn quick_connect(&mut self, ctx: &egui::Context, typed: String) {
        let failed = |app: &mut Self, e: String| {
            app.quick_connect_error = Some((typed.clone(), e));
            app.sidebar.focus_query();
        };
        if typed
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("telnet://")
        {
            match TelnetTarget::parse(&typed) {
                Ok(target) => {
                    self.sidebar.clear_query();
                    self.record_recent(RecentEntry::telnet(&target.host, target.port));
                    self.open_telnet(ctx, target, Place::NEW_TAB, None, Default::default());
                }
                Err(e) => failed(self, e),
            }
            return;
        }
        match SshTarget::parse(&typed, &ssh::default_user()) {
            Ok(target) => match self.auth_for(self.quick_key.as_ref()) {
                Ok(auth) => {
                    self.sidebar.clear_query();
                    self.record_recent(RecentEntry::ssh(&target.user, &target.host, target.port));
                    self.open_ssh(
                        ctx,
                        target,
                        auth,
                        Place::NEW_TAB,
                        None,
                        None,
                        Vec::new(),
                        Vec::new(),
                    );
                }
                Err(e) => {
                    self.quick_connect_error = Some((typed.clone(), e));
                    if self.vault.as_ref().map(VaultManager::status) == Some(VaultStatus::Locked) {
                        self.vault_action(ctx, VaultAction::Unlock);
                    }
                }
            },
            Err(e) => failed(self, e),
        }
    }
    /// Shows the oldest question from a session (host key, login) as a modal.
    fn question_dialog(&mut self, ctx: &egui::Context) {
        // Questions from panes that were closed meanwhile are dropped (that cancels them).
        let tabs = self.workspace.tabs();
        self.questions
            .retain(|q| tabs.iter().any(|t| t.has_session(q.session)));
        let Some(question) = self.questions.front_mut() else {
            return;
        };
        let theme = self.theme.clone();
        let done = match &mut question.ask {
            Ask::Login {
                prompt,
                answers,
                focused,
            } => login_dialog(ctx, prompt, answers, focused, &theme),
            Ask::HostKey(prompt) => host_key_dialog(ctx, prompt, &theme),
        };
        if done {
            self.questions.pop_front();
            // egui keeps a text field's undo history: forget the password fields' state.
            ctx.memory_mut(|m| m.data.remove_by_type::<egui::text_edit::TextEditState>());
        }
    }

    /// Shows an error at the bottom of the terminal for a while.
    fn notify(&mut self, ctx: &egui::Context, msg: String) {
        self.show_message(ctx, msg, true);
    }

    /// Shows a confirmation (not an error) at the bottom of the terminal for a while.
    fn inform(&mut self, ctx: &egui::Context, msg: impl Into<String>) {
        self.show_message(ctx, msg.into(), false);
    }

    fn show_message(&mut self, ctx: &egui::Context, msg: String, error: bool) {
        let until = ctx.input(|i| i.time) + NOTICE_SECS;
        self.notice = Some((msg, until, error));
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(NOTICE_SECS));
    }

    fn set_theme(&mut self, ctx: &egui::Context, name: &str) {
        let mut s = self.settings.clone();
        s.theme = name.to_owned();
        self.apply_settings(ctx, s, true);
        tracing::info!(requested = name, active = %self.theme.name, "theme changed");
    }
}

impl App {
    /// The "⋯" menu at the right end of the title bar.
    fn app_menu(&mut self, ui: &mut egui::Ui, bar_middle: Rect, theme: &Theme) {
        let slot = Rect::from_min_max(
            Pos2::new(bar_middle.right() - 36.0, bar_middle.top() + 6.0),
            Pos2::new(bar_middle.right() - 8.0, bar_middle.bottom() - 6.0),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(slot), |ui| {
            let resp = glass::icon_button(ui, egui_phosphor::regular::DOTS_THREE, "Menu", theme);
            let mut vault_action = None;
            let mut open_keys = false;
            let mut open_import = false;
            let mut open_settings = false;
            egui::Popup::menu(&resp).show(|ui| {
                vault_action = vault_menu(
                    ui,
                    self.vault.as_ref().map(VaultManager::status),
                    self.hello_state(),
                    &self.keymap,
                );
                if ui.button("SSH keys…").clicked() {
                    open_keys = true;
                }
                if let Some(logging) = self.focused_pane_logging() {
                    let label = if logging {
                        "Stop logging this session"
                    } else {
                        "Log this session to a file"
                    };
                    if ui.button(label).clicked()
                        && let Some((tab, pane)) = self.focused_pane()
                    {
                        self.toggle_log(ui.ctx(), tab, pane);
                    }
                }
                let snippets = egui::Button::new("Snippets…")
                    .shortcut_text(self.keymap.label(Action::Snippets).unwrap_or_default());
                if ui.add(snippets).clicked() {
                    self.open_snippets();
                }
                if ui.button("Tunnels…").clicked() {
                    self.tunnel_manager = Some(Default::default());
                }
                let settings = egui::Button::new("Settings…")
                    .shortcut_text(self.keymap.label(Action::OpenSettings).unwrap_or_default());
                if ui.add(settings).clicked() {
                    open_settings = true;
                }
                if ui
                    .add_enabled(
                        self.bookmarks.is_some(),
                        egui::Button::new("Import bookmarks…"),
                    )
                    .clicked()
                {
                    open_import = true;
                }
                ui.separator();
                if ui.button("About climinal").clicked() {
                    self.show_about = true;
                }
                if cfg!(debug_assertions) && ui.button("Theme gallery (F12)").clicked() {
                    self.show_gallery = !self.show_gallery;
                }
            });
            if let Some(action) = vault_action {
                self.vault_action(ui.ctx(), action);
            }
            if open_import {
                self.open_import();
            }
            if open_settings {
                self.open_settings(None);
            }
            if open_keys {
                self.open_key_manager(ui.ctx());
            }
        });
    }

    fn about_dialog(&mut self, ctx: &egui::Context, theme: &Theme) {
        if !self.show_about {
            return;
        }
        let backdrop = self.backdrop.label();
        let packaged = self.packaged();
        let update = self.update_status();
        let checking = matches!(update, Some(updates::UpdateStatus::Checking));
        let mut check = false;
        let mut clicked = dialog::Actions::default();
        let shown = Dialog::new("about", format!("climinal {}", version::VERSION), theme)
            .width(380.0)
            .subtitle("Lightweight terminal, SSH and Telnet client.")
            .icon(dialog::glyph(
                egui_phosphor::regular::TERMINAL_WINDOW,
                theme.accent_fg(),
                theme,
            ))
            .show(ctx, |ui, part| match part {
                Part::Body => {
                    egui::Grid::new("about_grid")
                        .num_columns(2)
                        .spacing([16.0, 6.0])
                        .show(ui, |ui| {
                            for (name, value) in [
                                ("Version", version::VERSION),
                                ("Commit", version::COMMIT),
                                ("Built", version::BUILD_DATE),
                                ("Window", backdrop),
                            ] {
                                ui.label(
                                    egui::RichText::new(name).color(theme.dialog_text_dim.color()),
                                );
                                ui.monospace(value);
                                ui.end_row();
                            }
                        });
                    if let Some(status) = &update {
                        ui.add_space(10.0);
                        match status {
                            updates::UpdateStatus::Checking => {
                                dialog::note(ui, "Checking for updates…", theme);
                            }
                            updates::UpdateStatus::UpToDate => {
                                dialog::note(ui, "This is the latest version.", theme);
                            }
                            updates::UpdateStatus::Newer(r) => {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(format!("Version {} is available.", r.version));
                                    ui.hyperlink_to("Open the release page", &r.url);
                                });
                            }
                            updates::UpdateStatus::Failed(e) => {
                                dialog::warning(ui, &format!("Could not check: {e}"), theme);
                            }
                        }
                    }
                }
                Part::Footer => {
                    if dialog::button(
                        ui,
                        Some(egui_phosphor::regular::COPY),
                        "Copy version info",
                        Kind::Normal,
                        true,
                        theme,
                    )
                    .clicked()
                    {
                        ui.ctx().copy_text(version::long());
                    }
                    if !packaged
                        && dialog::button(
                            ui,
                            Some(egui_phosphor::regular::ARROW_CIRCLE_UP),
                            "Check for updates",
                            Kind::Normal,
                            !checking,
                            theme,
                        )
                        .clicked()
                    {
                        check = true;
                    }
                    clicked = dialog::actions(ui, None, "Close", Kind::Primary, true, theme);
                }
            });
        if check {
            self.check_updates_now(ctx);
        }
        if clicked.primary || shown.close || shown.enter {
            self.show_about = false;
        }
    }
}

impl App {
    /// Polls every session (titles, bells, exit, OSC 52) and marks background bells on their tabs.
    fn poll_sessions(&mut self, ctx: &egui::Context) {
        let active = self.workspace.active_index();
        let mut to_sleep = Vec::new();
        let term_config = settings::terminal_config(&self.settings);
        let term_version = self.prefs.term_version;
        for (i, tab) in self.workspace.tabs_mut().iter_mut().enumerate() {
            let tab_id = tab.id;
            for (pane_id, pane) in tab.panes.iter_mut() {
                let session = &mut pane.session;
                if session.configured != term_version {
                    session.configure(&term_config, term_version);
                }
                session.poll_events();
                if pane.unattended {
                    if session.state == SessionState::Running {
                        pane.unattended = false;
                    } else if let Some(prompt) = session.prompt.take() {
                        // Nobody asked for this connection: wait for a click rather than pop
                        // up a question (dropping it cancels the login).
                        let why = match prompt {
                            Prompt::Login(_) => "It needs a password or passphrase.",
                            Prompt::HostKey(_) => "Its host key needs checking.",
                        };
                        to_sleep.push((tab_id, pane_id, why));
                        continue;
                    }
                }
                if pane.follow_cwd
                    && session.state == SessionState::Running
                    && session.connects > pane.hooked
                {
                    if session.cwd.is_some() {
                        // The shell reports its folder by itself.
                        pane.hooked = session.connects;
                    } else if session.quiet_for().is_some_and(|q| q >= HOOK_QUIET) {
                        // The login banner is done and the prompt is waiting.
                        tracing::info!("sending the shell the folder-report hook");
                        session.send_input(crate::terminal::osc7::SHELL_HOOK.as_bytes());
                        pane.hooked = session.connects;
                    } else {
                        ctx.request_repaint_after(HOOK_QUIET);
                    }
                }
                if std::mem::take(&mut session.bell) && Some(i) != active {
                    tab.bell = true;
                }
                let seq = session.output_seq();
                if seq != pane.seen_output {
                    pane.seen_output = seq;
                    if Some(i) != active {
                        tab.activity = true;
                    }
                }
                if let Some(text) = session.clipboard_request.take() {
                    ctx.copy_text(text);
                }
                let ask = match session.prompt.take() {
                    Some(Prompt::Login(prompt)) => Ask::Login {
                        answers: prompt.fields.iter().map(|_| Zeroizing::default()).collect(),
                        prompt,
                        focused: false,
                    },
                    Some(Prompt::HostKey(prompt)) => Ask::HostKey(prompt),
                    None => continue,
                };
                self.questions.push_back(Question {
                    session: session.id,
                    ask,
                });
            }
        }
        if let Some(tab) = self.workspace.active_mut() {
            tab.bell = false;
            tab.activity = false;
        }
        for (tab, pane, why) in to_sleep {
            self.put_to_sleep(tab, pane, why);
        }
        if self.settings.remote_exit_to_shell {
            self.remote_sessions_to_shell();
        }
    }

    /// SSH and Telnet panes whose session has ended carry on in the default shell.
    fn remote_sessions_to_shell(&mut self) {
        let ended: Vec<(usize, PaneId)> = self
            .workspace
            .tabs()
            .iter()
            .enumerate()
            .flat_map(|(i, t)| {
                t.panes
                    .iter()
                    .filter(|(_, p)| {
                        !matches!(p.origin, Origin::Local(_))
                            && matches!(p.session.state, SessionState::Exited(_))
                    })
                    .map(move |(id, _)| (i, id))
            })
            .collect();
        if ended.is_empty() {
            return;
        }
        let profile = shells::for_setting(&self.settings.default_shell, &self.start_dir());
        for (i, id) in ended {
            let Some(pane) = self
                .workspace
                .tabs_mut()
                .get_mut(i)
                .and_then(|t| t.panes.get_mut(id))
            else {
                continue;
            };
            match pane.session.continue_local(&profile.cmd, &profile.title) {
                Ok(()) => {
                    tracing::info!(shell = %profile.title, "remote session ended, back to the local shell");
                    pane.icon = workspace::shell_icon(profile.kind);
                    pane.origin = Origin::Local(profile.clone());
                    // Named after the bookmark it was: now it is just the shell.
                    if pane.bookmark.take().is_some() {
                        pane.name = None;
                    }
                    // Its tmux session ended with it.
                    pane.remote_session = None;
                    pane.follow_cwd = false;
                }
                Err(e) => {
                    tracing::warn!(
                        "cannot start {} after the session ended: {e:#}",
                        profile.title
                    );
                }
            }
        }
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui, rect: Rect, theme: &Theme) {
        let actions = {
            let contents = self.bookmarks.as_ref().map(|s| s.contents());
            let views: Vec<TabView<'_>> = self
                .workspace
                .tabs()
                .iter()
                .map(|t| {
                    let p = t.pane();
                    // A bookmark's tab shows the bookmark's icon as it is now.
                    let bookmark = p
                        .bookmark
                        .as_deref()
                        .zip(contents)
                        .and_then(|(id, c)| c.get(id));
                    let drawn =
                        bookmark.map(|b| self.icons.resolve(ui.ctx(), b.icon.as_deref(), p.icon));
                    let (icon, image) = match drawn {
                        Some(icon_set::Drawn::Glyph(g)) => (g, None),
                        Some(icon_set::Drawn::Image(tex)) => (p.icon, Some(tex)),
                        None => (p.icon, None),
                    };
                    TabView {
                        id: t.id.0,
                        icon,
                        icon_color: bookmark
                            .and_then(|b| b.icon_color.as_deref())
                            .and_then(icon_set::parse_color)
                            .map(|c| theme.readable_icon(c)),
                        image,
                        color: bookmark
                            .and_then(|b| b.tab_color.as_deref())
                            .and_then(icon_set::parse_color),
                        title: t.title(),
                        unencrypted: matches!(p.origin, Origin::Telnet(_)),
                        bell: t.bell,
                        activity: t.activity,
                        state: t.state(),
                    }
                })
                .collect();
            let scan = self.shells.lock().unwrap_or_else(|e| e.into_inner());
            let entries: Option<Vec<ShellEntry<'_>>> = scan.list.as_ref().map(|list| {
                list.iter()
                    .map(|p| ShellEntry {
                        icon: workspace::shell_icon(p.kind),
                        name: &p.name,
                        default: p.id == scan.default_id,
                    })
                    .collect()
            });
            tabs::show(
                ui,
                rect,
                &views,
                self.workspace.active_index(),
                entries.as_deref(),
                theme,
            )
        };
        let ctx = ui.ctx().clone();
        for action in actions {
            match action {
                TabAction::Select(i) => self.workspace.select(i),
                TabAction::Close(i) => {
                    let ids: Vec<TabId> = self
                        .workspace
                        .tabs()
                        .get(i)
                        .map(|t| t.id)
                        .into_iter()
                        .collect();
                    self.request_close(ids);
                }
                TabAction::CloseOthers(i) => {
                    let ids = self
                        .workspace
                        .tabs()
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .map(|(_, t)| t.id)
                        .collect();
                    self.request_close(ids);
                }
                TabAction::Duplicate(i) => {
                    if let Some(t) = self.workspace.tabs().get(i) {
                        let (tab, pane) = (t.id, t.panes.focus());
                        self.open_like(&ctx, tab, pane, Place::Tab(Some(i + 1)));
                    }
                }
                TabAction::NewShell(i) => {
                    let profile = self
                        .shells
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .list
                        .as_ref()
                        .and_then(|l| l.get(i).cloned());
                    if let Some(profile) = profile {
                        self.record_recent(RecentEntry::shell(&profile.id, &profile.name));
                        self.open_local(&ctx, profile, Place::NEW_TAB);
                    }
                }
                TabAction::ShellMenuOpened => self.scan_shells(&ctx),
                TabAction::SaveAsBookmark(i) => self.save_tab_as_bookmark(&ctx, i),
                TabAction::Split(i, side) => {
                    if let Some(t) = self.workspace.tabs().get(i) {
                        let (tab, pane) = (t.id, t.panes.focus());
                        self.workspace.select(i);
                        self.open_like(&ctx, tab, pane, Place::Split { tab, pane, side });
                    }
                }
                TabAction::Rename(i, name) => {
                    if let Some(tab) = self.workspace.tabs_mut().get_mut(i) {
                        tab.custom_title = (!name.is_empty()).then_some(name);
                    }
                }
                TabAction::Move { from, to } => self.workspace.move_tab(from, to),
                TabAction::New => self.open_default_shell(&ctx),
            }
        }
    }

    /// Runs the shortcuts pressed this frame, taking their key events out of the input so the
    /// terminal never sees them. Only while the keyboard is on a terminal (or nowhere) and no
    /// dialog is open: text fields and dialogs keep their keys.
    fn shortcuts(&mut self, ctx: &egui::Context) {
        let dialog = self.close_request.is_some()
            || !self.questions.is_empty()
            || ctx.memory(|m| m.top_modal_layer().is_some());
        let focus = ctx.memory(|m| m.focused());
        let on_terminal = focus.is_none_or(|f| {
            self.workspace
                .tabs()
                .iter()
                .flat_map(|t| t.panes.iter())
                .any(|(_, p)| TerminalView::id_for(p.session.id) == f)
        });
        if dialog || !on_terminal {
            return;
        }
        let panes = self.workspace.active().is_some_and(|t| t.panes.len() > 1);
        for action in self.keymap.take_if(ctx, |a| panes || !a.needs_panes()) {
            self.run_action(ctx, action);
        }
    }

    fn run_action(&mut self, ctx: &egui::Context, action: Action) {
        let before = self.workspace.active().map(|t| t.id);
        match action {
            Action::NewTab => self.open_default_shell(ctx),
            Action::CloseTab => {
                if let Some(id) = before {
                    self.request_close(vec![id]);
                }
            }
            Action::NextTab => self.workspace.cycle(1),
            Action::PrevTab => self.workspace.cycle(-1),
            Action::GoToTab(n) => {
                let count = self.workspace.tabs().len();
                let index = if n == 9 {
                    count.checked_sub(1)
                } else {
                    Some(usize::from(n) - 1).filter(|i| *i < count)
                };
                if let Some(i) = index {
                    self.workspace.select(i);
                }
            }
            Action::Copy => {
                if let Some(tab) = self.workspace.active() {
                    widget::copy_selection(ctx, &tab.pane().session, false);
                }
            }
            Action::Paste => {
                if self.workspace.active().is_some() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                }
            }
            Action::ZoomIn => self.zoom(1.0),
            Action::ZoomOut => self.zoom(-1.0),
            Action::ZoomReset => self.term_view.font_size = self.settings.font_size,
            Action::ToggleSidebar => self.show_sidebar = !self.show_sidebar,
            Action::ToggleFilePanel => {
                self.show_file_panel = !self.show_file_panel;
                if self.show_file_panel && !self.file_panel_shown() {
                    self.inform(ctx, "The file panel shows next to SSH sessions.");
                }
            }
            Action::LockVault => self.lock_vault(ctx, ""),
            Action::SplitRight => self.split_focused(ctx, workspace::Side::Right),
            Action::SplitDown => self.split_focused(ctx, workspace::Side::Down),
            Action::ClosePane => {
                if let Some((tab, pane)) = self.focused_pane() {
                    self.request_close_pane(tab, pane);
                }
            }
            Action::FocusPane(side) => {
                if let Some(t) = self.workspace.active_mut() {
                    t.panes.move_focus(side);
                }
            }
            Action::ZoomPane => {
                if let Some(t) = self.workspace.active_mut() {
                    t.panes.toggle_zoom();
                }
            }
            Action::ToggleMultiExec => self.toggle_multi_exec(ctx),
            Action::MultiPaste => self.open_multi_paste(),
            Action::OpenSettings => self.open_settings(None),
            Action::Snippets => self.open_snippets(),
            Action::CommandPalette => self.open_palette(),
            Action::EqualizePanes => {
                if let Some(t) = self.workspace.active_mut() {
                    t.panes.equalize();
                }
            }
        }
        // A newly active tab's terminal takes the keyboard straight away.
        if let Some(tab) = self.workspace.active().filter(|t| Some(t.id) != before) {
            let id = TerminalView::id_for(tab.pane().session.id);
            ctx.memory_mut(|m| m.request_focus(id));
        }
    }

    /// Terminal font zoom (all tabs); the grids reflow to the new cell size.
    fn zoom(&mut self, step: f32) {
        self.term_view.font_size = (self.term_view.font_size + step).clamp(MIN_FONT, MAX_FONT);
    }

    /// Closes the tabs, asking first if programs are still running in them (setting).
    fn request_close(&mut self, ids: Vec<TabId>) {
        let programs = self.running_programs(&ids);
        if self.settings.confirm_close_running && !programs.is_empty() {
            self.close_request = Some(CloseRequest::Tabs {
                tabs: ids,
                programs,
                dont_ask: false,
            });
        } else {
            self.close_tabs(&ids);
        }
    }

    fn close_tabs(&mut self, ids: &[TabId]) {
        for id in ids {
            if let Some(i) = self.workspace.tabs().iter().position(|t| t.id == *id) {
                // Dropping the tab ends its session (kills the shell).
                self.workspace.remove(i);
            }
        }
    }

    /// Names of programs running in these tabs (all tabs if `ids` is empty), deduplicated.
    fn running_programs(&self, ids: &[TabId]) -> Vec<String> {
        let mut names: Vec<String> = self
            .workspace
            .tabs()
            .iter()
            .filter(|t| ids.is_empty() || ids.contains(&t.id))
            .flat_map(|t| t.panes.iter())
            .flat_map(|(_, p)| p.session.running_programs())
            .collect();
        names.sort_unstable_by_key(|n| n.to_ascii_lowercase());
        names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        names
    }

    /// The window's close button / Alt+F4: ask first if programs are running (setting).
    fn intercept_window_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) || self.allow_close {
            return;
        }
        if !self.settings.confirm_close_running {
            return;
        }
        let programs = self.running_programs(&[]);
        if !programs.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.close_request = Some(CloseRequest::Window {
                programs,
                dont_ask: false,
            });
        }
    }

    fn close_confirmation(&mut self, ctx: &egui::Context, theme: &Theme) {
        let Some(req) = self.close_request.as_mut() else {
            return;
        };
        let (heading, programs, dont_ask) = match req {
            CloseRequest::Tabs {
                tabs,
                programs,
                dont_ask,
            } => (
                if tabs.len() == 1 {
                    "Close this tab?".to_owned()
                } else {
                    format!("Close {} tabs?", tabs.len())
                },
                programs,
                dont_ask,
            ),
            CloseRequest::Window { programs, dont_ask } => {
                ("Quit climinal?".to_owned(), programs, dont_ask)
            }
            CloseRequest::Pane {
                programs, dont_ask, ..
            } => ("Close this pane?".to_owned(), programs, dont_ask),
        };
        let list = programs.join(", ");
        let quit = heading.starts_with("Quit");
        let mut clicked = dialog::Actions::default();
        let shown = Dialog::new("close-confirm", heading, theme)
            .width(400.0)
            .icon(dialog::glyph(
                egui_phosphor::regular::WARNING,
                theme.warning.color(),
                theme,
            ))
            .show(ctx, |ui, part| match part {
                Part::Body => {
                    dialog::note(
                        ui,
                        format!("Still running: {list}. Closing will end it."),
                        theme,
                    );
                    dialog::toggle_row(ui, dont_ask, "Don't ask again", "", theme);
                }
                Part::Footer => {
                    let primary = if quit { "Quit" } else { "Close" };
                    clicked =
                        dialog::actions(ui, Some("Cancel"), primary, Kind::Primary, true, theme);
                }
            });
        let decision = if clicked.primary || shown.enter {
            Some(true)
        } else if clicked.cancel || shown.close {
            Some(false)
        } else {
            None
        };
        let Some(confirmed) = decision else {
            return;
        };
        let req = self.close_request.take();
        if !confirmed {
            return;
        }
        match req {
            Some(CloseRequest::Tabs { tabs, dont_ask, .. }) => {
                self.remember_dont_ask(dont_ask);
                self.close_tabs(&tabs);
            }
            Some(CloseRequest::Pane {
                tab,
                pane,
                dont_ask,
                ..
            }) => {
                self.remember_dont_ask(dont_ask);
                self.close_pane(tab, pane);
            }
            Some(CloseRequest::Window { dont_ask, .. }) => {
                self.remember_dont_ask(dont_ask);
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            None => {}
        }
    }

    fn remember_dont_ask(&mut self, dont_ask: bool) {
        if dont_ask {
            self.settings.confirm_close_running = false;
            self.save_settings();
        }
    }

    fn terminal_area(&mut self, ui: &mut egui::Ui, rect: Rect, theme: &Theme) {
        if self.workspace.active().is_none() {
            ui.painter()
                .rect_filled(rect, theme.panel_radius(), theme.terminal_background());
            glass::edge(ui.painter(), rect, theme);
            self.start_page(ui, rect, theme);
            self.show_notice(ui, rect, theme);
            return;
        }
        self.draw_panes(ui, rect, theme);
        self.drop_to_upload(ui, rect, theme);
        self.show_notice(ui, rect, theme);
    }

    fn show_notice(&mut self, ui: &egui::Ui, rect: Rect, theme: &Theme) {
        let now = ui.input(|i| i.time);
        if self
            .notice
            .as_ref()
            .is_some_and(|(_, until, _)| now >= *until)
        {
            self.notice = None;
        }
        if let Some((msg, _, error)) = &self.notice {
            let r = rect.with_max_y(rect.bottom() - 40.0);
            let color = if *error {
                theme.danger.color()
            } else {
                theme.text.color()
            };
            banner(ui, r, msg, color, theme);
        }
    }
}

/// Login fields (password, keyboard-interactive). True once answered or cancelled.
fn login_dialog(
    ctx: &egui::Context,
    prompt: &Arc<AuthPrompt>,
    answers: &mut Vec<Zeroizing<String>>,
    focused: &mut bool,
    theme: &Theme,
) -> bool {
    let mut clicked = dialog::Actions::default();
    let [ok, cancel] = prompt.buttons;
    let shown = Dialog::new("login", prompt.title.as_str(), theme)
        .width(360.0)
        .icon(dialog::glyph(
            egui_phosphor::regular::KEY,
            theme.accent_fg(),
            theme,
        ))
        .show(ctx, |ui, part| match part {
            Part::Body => {
                if !prompt.instructions.is_empty() {
                    dialog::note(ui, prompt.instructions.as_str(), theme);
                }
                if let Some(e) = &prompt.error {
                    dialog::error(ui, e.as_str(), theme);
                }
                for (i, field) in prompt.fields.iter().enumerate() {
                    let response = dialog::labeled(ui, &field.label, theme, |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut *answers[i])
                                .password(!field.echo)
                                .desired_width(f32::INFINITY),
                        )
                    });
                    if i == 0 && !*focused {
                        response.request_focus();
                        *focused = true;
                    }
                }
            }
            Part::Footer => {
                clicked = dialog::actions(ui, Some(cancel), ok, Kind::Primary, true, theme);
            }
        });
    let decision = if clicked.primary || shown.enter {
        Some(true)
    } else if clicked.cancel || shown.close {
        Some(false)
    } else {
        None
    };
    let Some(log_in) = decision else {
        return false;
    };
    prompt.answer(log_in.then(|| std::mem::take(answers)));
    true
}

/// A new or changed SSH host key. True once decided.
fn host_key_dialog(ctx: &egui::Context, prompt: &Arc<HostKeyPrompt>, theme: &Theme) -> bool {
    let mut decision = None;
    let changed = prompt.changed.as_ref();
    let (title, icon) = match changed {
        Some(_) => (
            format!("The host key of {} has changed!", prompt.host),
            dialog::glyph(
                egui_phosphor::regular::SHIELD_WARNING,
                theme.danger.color(),
                theme,
            ),
        ),
        None => (
            format!("New host: {}", prompt.host),
            dialog::glyph(
                egui_phosphor::regular::SHIELD_CHECK,
                theme.accent_fg(),
                theme,
            ),
        ),
    };
    let shown = Dialog::new("host-key", title, theme)
        .width(460.0)
        .danger(changed.is_some())
        .icon(icon)
        .show(ctx, |ui, part| match part {
            Part::Body => host_key_body(ui, prompt, theme),
            Part::Footer => {
                if changed.is_some() {
                    if dialog::button(ui, None, "Replace the saved key", Kind::Danger, true, theme)
                        .clicked()
                    {
                        decision = Some(HostKeyDecision::AcceptAndSave);
                    }
                    // Default: don't connect.
                    let a = dialog::actions(
                        ui,
                        Some("Connect once"),
                        "Don't connect",
                        Kind::Primary,
                        true,
                        theme,
                    );
                    if a.cancel {
                        decision = Some(HostKeyDecision::AcceptOnce);
                    }
                    if a.primary {
                        decision = Some(HostKeyDecision::Reject);
                    }
                } else {
                    if dialog::button(ui, None, "Trust once", Kind::Normal, true, theme).clicked() {
                        decision = Some(HostKeyDecision::AcceptOnce);
                    }
                    let a = dialog::actions(
                        ui,
                        Some("Cancel"),
                        "Trust and save",
                        Kind::Primary,
                        true,
                        theme,
                    );
                    if a.cancel {
                        decision = Some(HostKeyDecision::Reject);
                    }
                    if a.primary {
                        decision = Some(HostKeyDecision::AcceptAndSave);
                    }
                }
            }
        });
    if shown.close {
        decision = Some(HostKeyDecision::Reject);
    }
    if shown.enter {
        decision = Some(if changed.is_some() {
            HostKeyDecision::Reject
        } else {
            HostKeyDecision::AcceptAndSave
        });
    }
    let Some(decision) = decision else {
        return false;
    };
    prompt.answer(decision);
    true
}

/// Why to check the key, and its fingerprint.
fn host_key_body(ui: &mut egui::Ui, prompt: &HostKeyPrompt, theme: &Theme) {
    if let Some(saved) = prompt.changed.as_ref() {
        dialog::note(
            ui,
            format!(
                "It doesn't match the key saved in {} (line {}). Someone may be intercepting \
                 the connection, or the server was reinstalled. Only continue if you know why \
                 the key changed.",
                saved.file.display(),
                saved.line
            ),
            theme,
        );
    } else {
        dialog::note(
            ui,
            "climinal hasn't seen this server before. Compare the fingerprint with the one \
             from the server's administrator (ssh-keygen -lf on the server) before trusting it.",
            theme,
        );
        if !prompt.other_types.is_empty() {
            dialog::note(
                ui,
                format!(
                    "A key of another type ({}) is saved for this host.",
                    prompt.other_types.join(", ")
                ),
                theme,
            );
        }
    }
    dialog::labeled(
        ui,
        &format!("{} key fingerprint", prompt.key_type),
        theme,
        |ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(&prompt.fingerprint).monospace())
                    .selectable(true),
            )
        },
    );
}
/// The known_hosts file: the `known_hosts_file` setting, or `known_hosts` in the config folder.
/// How SSH sessions log in, from the settings (bookmarks will override this).
fn auth_options(settings: &Settings) -> AuthOptions {
    let (order, unknown) = AuthMethod::parse_order(&settings.ssh_auth_order);
    if !unknown.is_empty() {
        tracing::warn!(
            ?unknown,
            "settings.toml ssh_auth_order: unknown methods (use agent, key, password)"
        );
    }
    let files = if settings.ssh_keys.is_empty() {
        crate::keys::default_key_files()
    } else {
        settings
            .ssh_keys
            .iter()
            .map(std::path::PathBuf::from)
            .collect()
    };
    let keys = files.into_iter().map(KeySpec::File).collect();
    AuthOptions {
        order,
        keys,
        agents: crate::keys::AgentSource::defaults(),
        saved: Default::default(),
    }
}

fn known_hosts_file(settings: &Settings, paths: Option<&Paths>) -> std::path::PathBuf {
    let custom = settings.known_hosts_file.trim();
    if !custom.is_empty() {
        return std::path::PathBuf::from(custom);
    }
    match paths {
        Some(p) => p.known_hosts_file(),
        // No config folder (rare): OpenSSH's file.
        None => directories::UserDirs::new()
            .map(|d| d.home_dir().join(".ssh").join("known_hosts"))
            .unwrap_or_else(|| "known_hosts".into()),
    }
}

/// A small pill at the bottom of the terminal panel (exit status, errors).
/// Where a dropped session is in getting back.
#[derive(Clone, Copy)]
enum Reconnect {
    /// Waiting: until the instant (automatic), or for the user.
    Waiting(Option<std::time::Instant>),
    /// An attempt is under way.
    Trying,
}

/// The card over a session whose connection dropped: why, when it retries, and a button to
/// retry now. Returns whether the button was clicked.
fn disconnected_overlay(
    ui: &mut egui::Ui,
    rect: Rect,
    reason: &str,
    status: Reconnect,
    theme: &Theme,
) -> bool {
    ui.painter().rect_filled(
        rect,
        theme.panel_radius(),
        theme.terminal_background().gamma_multiply(0.55),
    );
    let card = Rect::from_center_size(
        rect.center(),
        Vec2::new((rect.width() - 32.0).clamp(160.0, 420.0), 168.0),
    );
    ui.painter()
        .rect_filled(card, theme.panel_radius(), theme.dialog_fill.color());
    let waiting = matches!(status, Reconnect::Waiting(_));
    let status = match status {
        Reconnect::Trying => "Reconnecting…".to_owned(),
        Reconnect::Waiting(Some(at)) => {
            let left = at.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                "Reconnecting…".to_owned()
            } else {
                // Repaint when the countdown changes.
                let to_next = left.as_millis() % 1000;
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(
                        u64::try_from(to_next).unwrap_or(0) + 20,
                    ));
                format!("Reconnecting in {} s…", left.as_secs() + 1)
            }
        }
        Reconnect::Waiting(None) => "Automatic reconnect is off.".to_owned(),
    };
    let mut clicked = false;
    ui.scope_builder(egui::UiBuilder::new().max_rect(card.shrink(16.0)), |ui| {
        ui.vertical_centered(|ui| {
            ui.label(
                egui::RichText::new(format!("{}  Disconnected", egui_phosphor::regular::PLUGS))
                    .size(theme.size.title)
                    .color(theme.danger.color()),
            );
            ui.add_space(4.0);
            ui.label(egui::RichText::new(reason).color(theme.text_dim.color()));
            ui.add_space(4.0);
            ui.label(egui::RichText::new(status).color(theme.text.color()));
            ui.add_space(10.0);
            ui.add_enabled_ui(waiting, |ui| {
                clicked = glass::button(
                    ui,
                    Some(egui_phosphor::regular::ARROW_CLOCKWISE),
                    "Reconnect now (R)",
                    theme,
                )
                .clicked();
            });
        });
    });
    clicked
}

fn banner(ui: &egui::Ui, rect: Rect, msg: &str, color: egui::Color32, theme: &Theme) {
    // Long messages (paths) wrap instead of running off the window.
    let wrap = (rect.width() - 48.0).max(120.0);
    let galley = ui
        .painter()
        .layout(msg.to_owned(), theme.body_font(), color, wrap);
    let size = galley.size() + Vec2::new(24.0, 12.0);
    let pill = Rect::from_center_size(
        Pos2::new(rect.center().x, rect.bottom() - 16.0 - size.y / 2.0),
        size,
    );
    ui.painter()
        .rect_filled(pill, theme.widget_radius(), theme.dialog_fill.color());
    ui.painter()
        .galley(pill.min + Vec2::new(12.0, 6.0), galley, color);
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        if self.backdrop.is_glass() && self.theme.glass {
            [0.0; 4]
        } else {
            egui::Rgba::from(self.theme.window_bg.color()).to_array()
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let started = std::time::Instant::now();
        self.backdrop_tick(ui.ctx(), frame);
        // The OS glass is tinted light or dark by the window's mode: keep it with the theme.
        if self.window_dark != Some(self.theme.dark) {
            backdrop::set_dark_mode(frame, self.theme.dark);
            self.window_dark = Some(self.theme.dark);
        }
        self.frame(ui);
        self.frame_stats.record(started.elapsed());
        if self.frame_stats.first_output
            && self
                .workspace
                .active()
                .is_some_and(|t| t.pane().session.quiet_for().is_some())
        {
            self.frame_stats.first_output = false;
            FrameStats::milestone("shell output on screen");
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.flush_settings();
        self.save_workspace_on_exit();
        self.edits.remove_all();
    }
}

impl App {
    fn frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.motion_checked.elapsed() >= Duration::from_secs(1) {
            self.motion_checked = Instant::now();
            crate::ui::motion::refresh_from_windows();
        }
        self.intercept_window_close(&ctx);
        self.poll_sessions(&ctx);
        self.bookmark_events(&ctx);
        self.icons.poll(&ctx);
        self.vault_events(&ctx);
        self.key_events(&ctx);
        self.persist_workspace(&ctx);
        // App shortcuts are consumed before the terminal sees the keyboard events.
        if cfg!(debug_assertions)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F12))
        {
            self.show_gallery = !self.show_gallery;
        }
        self.shortcuts(&ctx);
        titlebar::resize_edges(&ctx);
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let full = if maximized {
            ctx.viewport_rect()
                .shrink(backdrop::maximized_inset(ctx.pixels_per_point()))
        } else {
            ctx.viewport_rect()
        };

        let theme = self.theme.clone();
        let glass = self.backdrop.is_glass() && theme.glass;
        if glass {
            // The theme's own scene in place of the desktop, unless the settings ask for it.
            if !self.settings.behind_glass.eq_ignore_ascii_case("desktop") {
                crate::ui::glass::scene(ui.painter(), ctx.viewport_rect(), &theme);
            }
            // A light tint over the OS glass keeps text readable on any wallpaper.
            ui.painter()
                .rect_filled(ctx.viewport_rect(), 0.0, theme.glass_tint.color());
        }
        // Over glass, dialogs are glass windows of their own, blurring the app behind them.
        dialog::set_window_glass(
            &ctx,
            glass.then_some(dialog::WindowGlass {
                backdrop: self.backdrop,
                dark: theme.dark,
            }),
        );

        let style = titlebar::TitlebarStyle {
            icon: self.app_icon.as_ref(),
            text: theme.text.color(),
            hover: theme.widget_hover.color(),
            close_hover: egui::Color32::from_rgb(196, 43, 28),
        };
        let bar_middle = titlebar::show(ui, full, &style);
        self.app_menu(ui, bar_middle, &theme);
        let lock_shown = self.vault_indicator(ui, bar_middle, &theme);
        self.multi_exec_button(ui, bar_middle, lock_shown, &theme);
        let update_shown = self.update_button(ui, bar_middle, lock_shown, &theme);
        // Tabs fill the bar up to the menu, leaving some empty bar to drag the window by.
        let reserved = 44.0
            + 56.0
            + 32.0
            + if lock_shown { 32.0 } else { 0.0 }
            + if update_shown { 32.0 } else { 0.0 };
        let tab_area = Rect::from_min_max(
            bar_middle.min,
            Pos2::new(bar_middle.right() - reserved, bar_middle.bottom()),
        );
        self.tab_bar(ui, tab_area, &theme);
        self.update_os_title(&ctx);
        self.about_dialog(&ctx, &theme);
        self.settings_tick(&ctx);
        self.settings_window(&ctx, &theme);
        self.close_confirmation(&ctx, &theme);
        self.question_dialog(&ctx);
        self.bookmark_editor_dialog(&ctx, &theme);
        self.icon_chooser(&ctx, &theme);
        self.import_dialog(&ctx, &theme);
        self.multi_paste_dialog(&ctx, &theme);
        self.run_pastes(&ctx);
        // The vault dialog goes on top: the key manager can ask for an unlock.
        self.key_manager_dialog(&ctx, &theme);
        self.tunnel_dialog(&ctx, &theme);
        self.snippets_dialog(&ctx, &theme);
        self.palette_dialog(&ctx, &theme);
        self.update_ask_dialog(&ctx, &theme);
        self.vault_dialog(&ctx, &theme);
        self.updates_tick(&ctx);
        self.transfers_tick(&ctx, &theme);
        self.edits_tick(&ctx);

        let body = Rect::from_min_max(
            full.min + Vec2::new(10.0, titlebar::HEIGHT),
            full.max - Vec2::splat(10.0),
        );
        if self.show_gallery {
            if let Some(name) = gallery::show(ui, body, &theme, &self.themes) {
                self.set_theme(&ctx, &name);
            }
            return;
        }

        let mut term = body;
        let mut sidebar = None;
        if self.show_sidebar {
            let rect = Rect::from_min_size(body.min, Vec2::new(SIDEBAR_W, body.height()));
            term.min.x = rect.right() + PANEL_GAP;
            glass::panel(ui.painter(), rect, &theme);
            sidebar = Some(rect);
        }
        let mut files = None;
        if self.file_panel_shown() {
            let width = self.file_panel_width(body.right() - term.left());
            let edge = Rect::from_min_max(
                Pos2::new(body.right() - width - PANEL_GAP, body.top()),
                Pos2::new(body.right() - width, body.bottom()),
            );
            self.file_panel_edge(ui, edge, width);
            let rect = Rect::from_min_max(Pos2::new(body.right() - width, body.top()), body.max);
            term.max.x = rect.left() - PANEL_GAP;
            glass::panel(ui.painter(), rect, &theme);
            files = Some(rect);
        }
        self.terminal_area(ui, term, &theme);
        if let Some(rect) = files {
            self.file_panel(ui, rect, &theme);
        }
        if let Some(rect) = sidebar {
            self.bookmark_sidebar(ui, rect, &theme);
        }
    }

    /// Keeps the OS window title (taskbar, Alt+Tab) on the active tab.
    fn update_os_title(&mut self, ctx: &egui::Context) {
        let title = match self.workspace.active() {
            Some(tab) => format!("{} - climinal", tab.title()),
            None => "climinal".to_owned(),
        };
        if title != self.os_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.os_title = title;
        }
    }
}

/// How shells start, from the settings: the start folder, and the busybox applets folder first
/// on PATH in PowerShell and cmd when `busybox_in_path` is on (and busybox is installed).
fn shell_prefs(settings: &Settings, paths: Option<&Paths>) -> ShellPrefs {
    let applets = (settings.busybox_in_path && shells::busybox_exe().is_some())
        .then(|| paths.map(Paths::applets_dir))
        .flatten();
    ShellPrefs::new(&settings.start_directory, applets)
}

/// The menu's vault entries for the vault's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VaultAction {
    Setup,
    Unlock,
    Lock,
    ChangePassword,
    Export,
    Import,
    Reset,
    /// Windows Hello may unlock the vault from now on (asks Hello once).
    EnableHello,
    DisableHello,
}

/// `hello`: (Windows Hello is set up on this PC, it is set up for this vault).
fn vault_menu(
    ui: &mut egui::Ui,
    status: Option<VaultStatus>,
    hello: (bool, bool),
    keymap: &Keymap,
) -> Option<VaultAction> {
    let status = status?;
    let (hello_supported, hello_enrolled) = hello;
    let mut picked = None;
    let mut item = |ui: &mut egui::Ui, label: &str, action: VaultAction| {
        if ui.button(label).clicked() {
            picked = Some(action);
        }
    };
    ui.label(egui::RichText::new("Saved passwords").small());
    match status {
        VaultStatus::Absent => {
            item(ui, "Set up a master password…", VaultAction::Setup);
            item(ui, "Import a vault backup…", VaultAction::Import);
        }
        VaultStatus::Locked => {
            if hello_enrolled {
                item(ui, "Unlock with Windows Hello…", VaultAction::Unlock);
            } else {
                item(ui, "Unlock…", VaultAction::Unlock);
            }
            item(ui, "Import a vault backup…", VaultAction::Import);
            item(ui, "Delete saved passwords…", VaultAction::Reset);
        }
        VaultStatus::Unlocked => {
            let lock = match keymap.label(Action::LockVault) {
                Some(k) => format!("Lock now ({k})"),
                None => "Lock now".to_owned(),
            };
            item(ui, &lock, VaultAction::Lock);
            item(ui, "Change master password…", VaultAction::ChangePassword);
            if hello_supported && hello_enrolled {
                item(
                    ui,
                    "Stop unlocking with Windows Hello",
                    VaultAction::DisableHello,
                );
            } else if hello_supported {
                item(
                    ui,
                    "Unlock with Windows Hello from now on…",
                    VaultAction::EnableHello,
                );
            }
            item(ui, "Export a backup…", VaultAction::Export);
            item(ui, "Import a vault backup…", VaultAction::Import);
            item(ui, "Delete saved passwords…", VaultAction::Reset);
        }
    }
    ui.separator();
    picked
}

impl App {
    fn vault_action(&mut self, ctx: &egui::Context, action: VaultAction) {
        match action {
            VaultAction::Setup => self.vault_dialog = Some(VaultDialog::setup()),
            VaultAction::Unlock => self.vault_dialog = Some(VaultDialog::unlock()),
            VaultAction::Lock => self.lock_vault(ctx, ""),
            VaultAction::ChangePassword => self.vault_dialog = Some(VaultDialog::change()),
            VaultAction::Export => self.pick_file(ctx, FilePick::ExportVault),
            VaultAction::Import => self.pick_file(ctx, FilePick::ImportVault),
            VaultAction::Reset => self.vault_dialog = Some(VaultDialog::Reset { error: None }),
            VaultAction::EnableHello => {
                if let Some(v) = self.vault.as_mut() {
                    v.enable_hello();
                }
            }
            VaultAction::DisableHello => {
                match self.vault.as_mut().map(VaultManager::disable_hello) {
                    Some(Ok(())) => {
                        self.inform(ctx, "Windows Hello no longer unlocks saved passwords");
                    }
                    Some(Err(e)) => self.notify(ctx, e.to_string()),
                    None => {}
                }
            }
        }
    }

    /// Keeps the notification area icon and its menu in step with the setting and the
    /// bookmarks (T11.8). Every frame; nothing is sent while nothing changed.
    fn tray_tick(&mut self) {
        let shown = self.settings.tray_icon;
        let bookmarks = if shown {
            self.bookmarks
                .as_ref()
                .map(|s| {
                    s.contents()
                        .bookmarks
                        .iter()
                        .take(os_events::TRAY_MAX_BOOKMARKS)
                        .map(|b| (b.id.clone(), b.name.clone()))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let menu = os_events::TrayMenu { shown, bookmarks };
        if self.tray_sent.as_ref() != Some(&menu) {
            self.tray.set(menu.clone());
            self.tray_sent = Some(menu);
        }
    }

    /// A click in the tray icon or its menu.
    fn tray_event(&mut self, ctx: &egui::Context, event: os_events::TrayEvent) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        match event {
            os_events::TrayEvent::Show => {}
            os_events::TrayEvent::NewShell => self.open_default_shell(ctx),
            os_events::TrayEvent::Bookmark(id) => {
                if let Some(b) = self.find_bookmark(&id) {
                    self.connect_bookmark(ctx, &b, Place::NEW_TAB);
                }
            }
        }
    }

    /// (Windows Hello is set up on this PC, it is set up for this vault).
    pub(super) fn hello_state(&self) -> (bool, bool) {
        self.vault.as_ref().map_or((false, false), |v| {
            (v.hello_supported(), v.hello_enrolled())
        })
    }

    /// Wipes the vault's key and secrets from memory. `why` ends the notice ("" or " (…)").
    fn lock_vault(&mut self, ctx: &egui::Context, why: &str) {
        let Some(vault) = self.vault.as_mut() else {
            return;
        };
        if vault.status() == VaultStatus::Unlocked {
            vault.lock();
            self.inform(ctx, format!("Saved passwords locked{why}"));
        }
        if self
            .vault_dialog
            .as_ref()
            .is_some_and(VaultDialog::needs_unlocked)
        {
            self.close_vault_dialog(ctx);
        }
    }

    fn close_vault_dialog(&mut self, ctx: &egui::Context) {
        self.vault_dialog = None;
        // egui keeps a text field's undo history: forget the password fields' state.
        ctx.memory_mut(|m| m.data.remove_by_type::<egui::text_edit::TextEditState>());
    }

    /// Windows lock/sleep, idle auto-lock, finished vault work and file dialogs. Every frame.
    fn vault_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.os_events.try_recv() {
            let why = match event {
                OsEvent::Tray(ev) => {
                    self.tray_event(ctx, ev);
                    continue;
                }
                OsEvent::SessionLocked => " (Windows was locked)",
                OsEvent::Suspending => " (the PC went to sleep)",
            };
            if self.settings.vault_lock_on_windows_lock {
                self.lock_vault(ctx, why);
            }
        }
        self.tray_tick();
        let Some(vault) = self.vault.as_mut() else {
            return;
        };
        let now = Instant::now();
        if ctx.input(|i| !i.events.is_empty()) {
            vault.touch(now);
        }
        let was_unlocked = vault.status() == VaultStatus::Unlocked;
        match vault.tick(now) {
            Some(wait) => ctx.request_repaint_after(wait),
            None if was_unlocked => {
                let minutes = self.settings.vault_auto_lock_minutes;
                self.inform(
                    ctx,
                    format!("Saved passwords locked after {minutes} min without use"),
                );
                if self
                    .vault_dialog
                    .as_ref()
                    .is_some_and(VaultDialog::needs_unlocked)
                {
                    self.close_vault_dialog(ctx);
                }
            }
            None => {}
        }
        if let Some(done) = self.vault.as_mut().and_then(VaultManager::poll) {
            self.vault_done(ctx, done);
        }
        self.file_picked(ctx);
    }

    fn vault_done(&mut self, ctx: &egui::Context, done: Done) {
        let ours = |d: &VaultDialog, job: Job| d.waits_for(job);
        match done {
            Done::Ok(Job::Save) => {}
            Done::Ok(job) => {
                if job == Job::Import {
                    self.keys.vault_changed();
                }
                if matches!(
                    job,
                    Job::Create | Job::Unlock | Job::UnlockHello | Job::Import
                ) {
                    self.vault_opened(ctx);
                }
                if self.vault_dialog.as_ref().is_some_and(|d| ours(d, job)) {
                    self.close_vault_dialog(ctx);
                }
                self.inform(
                    ctx,
                    match job {
                        Job::Create => "Master password set: saved passwords will be encrypted",
                        Job::Unlock => "Saved passwords unlocked",
                        Job::ChangePassword => "Master password changed",
                        Job::Import => "Vault backup imported",
                        Job::UnlockHello => "Saved passwords unlocked with Windows Hello",
                        Job::EnableHello => "Windows Hello can now unlock saved passwords",
                        Job::Save => "",
                    },
                );
            }
            Done::Failed(job, e) => {
                let msg = match (job, &e) {
                    (Job::ChangePassword, VaultError::CouldNotUnlock) => {
                        "The current master password is wrong.".to_owned()
                    }
                    (Job::UnlockHello, VaultError::Hello(HelloError::Cancelled)) => {
                        "Windows Hello was cancelled: type the master password, or try again."
                            .to_owned()
                    }
                    (Job::UnlockHello, VaultError::CouldNotUnlock) => {
                        "Windows Hello's key does not open this vault any more; use the master \
                         password and set Hello up again."
                            .to_owned()
                    }
                    (Job::Save, e) => format!("Cannot save the vault: {e}"),
                    (Job::Import, VaultError::CouldNotUnlock) => {
                        "Could not open the backup: wrong master password, or the file is damaged."
                            .to_owned()
                    }
                    _ => e.to_string(),
                };
                match self.vault_dialog.as_mut().filter(|d| ours(d, job)) {
                    Some(d) => d.set_error(msg),
                    None => self.notify(ctx, msg),
                }
            }
        }
    }

    fn vault_dialog(&mut self, ctx: &egui::Context, theme: &Theme) {
        let (Some(dialog), Some(vault)) = (self.vault_dialog.as_mut(), self.vault.as_mut()) else {
            return;
        };
        match vault_dialog::show(ctx, dialog, vault, theme) {
            vault_dialog::Outcome::Open => {}
            vault_dialog::Outcome::Close => {
                self.close_vault_dialog(ctx);
                self.vault_not_opened(ctx);
            }
            vault_dialog::Outcome::Reset => match vault.reset() {
                Ok(()) => {
                    self.close_vault_dialog(ctx);
                    self.inform(ctx, "Saved passwords deleted");
                }
                Err(e) => dialog.set_error(e.to_string()),
            },
        }
    }

    /// The lock in the title bar while a vault exists: click to lock, or to unlock.
    fn vault_indicator(&mut self, ui: &mut egui::Ui, bar_middle: Rect, theme: &Theme) -> bool {
        let Some(status) = self.vault.as_ref().map(VaultManager::status) else {
            return false;
        };
        let (icon, tip) = match status {
            VaultStatus::Absent => return false,
            VaultStatus::Locked => (
                egui_phosphor::regular::LOCK_SIMPLE,
                "Saved passwords are locked. Click to unlock.".to_owned(),
            ),
            VaultStatus::Unlocked => (
                egui_phosphor::regular::LOCK_SIMPLE_OPEN,
                match self.keymap.label(Action::LockVault) {
                    Some(k) => format!("Saved passwords are unlocked. Click to lock ({k})."),
                    None => "Saved passwords are unlocked. Click to lock.".to_owned(),
                },
            ),
        };
        let slot = Rect::from_min_max(
            Pos2::new(bar_middle.right() - 68.0, bar_middle.top() + 6.0),
            Pos2::new(bar_middle.right() - 40.0, bar_middle.bottom() - 6.0),
        );
        let button = ui
            .scope_builder(egui::UiBuilder::new().max_rect(slot), |ui| {
                glass::icon_button(ui, icon, &tip, theme)
            })
            .inner;
        if status == VaultStatus::Unlocked {
            // The open and closed padlocks look alike at this size: a dot marks "unlocked".
            let dot = button.rect.right_bottom() - Vec2::new(6.0, 6.0);
            ui.painter().circle_filled(dot, 3.0, theme.accent_fg());
        }
        if button.clicked() {
            match status {
                VaultStatus::Unlocked => self.lock_vault(ui.ctx(), ""),
                _ => self.vault_dialog = Some(VaultDialog::unlock()),
            }
        }
        true
    }

    /// Opens a Windows file dialog on its own thread (it would block the UI otherwise).
    fn pick_file(&mut self, ctx: &egui::Context, purpose: FilePick) {
        if self.file_pick.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let parent = self.hwnd;
        let documents = directories::UserDirs::new()
            .and_then(|d| d.document_dir().map(std::path::Path::to_path_buf));
        let ssh = crate::keys::ssh_dir().filter(|d| d.is_dir());
        let vault_filter: (&str, &[&str]) = ("climinal vault backup", &["clvault", "bin"]);
        let any: (&str, &[&str]) = ("All files", &["*"]);
        let (title, filter, dir, save_as) = match &purpose {
            FilePick::ExportVault => (
                "Export a vault backup",
                vault_filter,
                documents,
                Some("climinal-vault-backup.clvault".to_owned()),
            ),
            FilePick::ImportVault => ("Import a vault backup", vault_filter, documents, None),
            FilePick::ImportKey => (
                "Import a private key into the vault",
                any,
                ssh.or(documents),
                None,
            ),
            FilePick::BrowseKey | FilePick::BookmarkKey => {
                ("Choose a private key", any, ssh.or(documents), None)
            }
            FilePick::MobaXterm => (
                "Import MobaXterm sessions",
                ("MobaXterm sessions", &["mxtsessions", "ini"][..]),
                documents,
                None,
            ),
            FilePick::ImportSnippets => (
                "Import snippets",
                ("Snippets", &["toml"][..]),
                documents.clone(),
                None,
            ),
            FilePick::ExportSnippets => (
                "Export the snippets",
                ("Snippets", &["toml"][..]),
                documents.clone(),
                Some("climinal-snippets.toml".to_owned()),
            ),
            FilePick::IconImage => (
                "Choose an image for the icon",
                ("Images", &["png", "jpg", "jpeg", "ico"][..]),
                directories::UserDirs::new()
                    .and_then(|d| d.picture_dir().map(std::path::Path::to_path_buf))
                    .or(documents),
                None,
            ),
            FilePick::ExportPublicKey { name, .. } => (
                "Export the public key",
                ("Public key", &["pub"][..]),
                documents,
                Some(format!("{name}.pub")),
            ),
        };
        let spawned = std::thread::Builder::new()
            .name("file dialog".into())
            .spawn(move || {
                let mut dialog = rfd::FileDialog::new()
                    .set_title(title)
                    .add_filter(filter.0, filter.1);
                if let Some(dir) = dir {
                    dialog = dialog.set_directory(dir);
                }
                if let Some(hwnd) = parent {
                    dialog = dialog.set_parent(&ParentWindow(hwnd));
                }
                let path = match save_as {
                    Some(name) => dialog.set_file_name(name).save_file(),
                    None => dialog.pick_file(),
                };
                let _ = tx.send(path);
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => self.file_pick = Some((purpose, rx)),
            Err(e) => tracing::warn!("cannot open a file dialog: {e}"),
        }
    }

    fn file_picked(&mut self, ctx: &egui::Context) {
        let Some((purpose, rx)) = &self.file_pick else {
            return;
        };
        let purpose = purpose.clone();
        let path = match rx.try_recv() {
            Ok(path) => path,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        self.file_pick = None;
        let Some(path) = path else {
            return;
        };
        match purpose {
            FilePick::ExportVault => {
                let result = match &self.vault {
                    Some(v) => v.export(&path),
                    None => return,
                };
                match result {
                    Ok(()) => self.inform(
                        ctx,
                        format!(
                            "Backup saved to {}. It opens with your master password on any PC.",
                            path.display()
                        ),
                    ),
                    Err(e) => self.notify(ctx, format!("Cannot export the vault: {e}")),
                }
            }
            FilePick::ImportVault => self.vault_dialog = Some(VaultDialog::import(path)),
            FilePick::ImportKey => self.import_key_file(ctx, path),
            FilePick::BookmarkKey => self.editor_key_picked(ctx, path),
            FilePick::IconImage => self.icon_image_picked(ctx, path),
            FilePick::MobaXterm => self.import_file_picked(ctx, path),
            FilePick::ImportSnippets => self.snippets_import_picked(ctx, path),
            FilePick::ExportSnippets => self.snippets_export_picked(ctx, &path),
            FilePick::BrowseKey => {
                self.keys.add_file(ctx, path.clone());
                self.quick_key = Some(KeySource::File(path));
                self.quick_connect_error = None;
            }
            FilePick::ExportPublicKey { text, .. } => {
                match std::fs::write(&path, format!("{text}\n")) {
                    Ok(()) => self.inform(ctx, format!("Public key saved to {}", path.display())),
                    Err(e) => self.notify(ctx, format!("Cannot save {}: {e}", path.display())),
                }
            }
        }
    }
}

fn idle_timeout(settings: &Settings) -> Option<Duration> {
    let minutes = settings.vault_auto_lock_minutes;
    (minutes > 0).then(|| Duration::from_secs(minutes.saturating_mul(60)))
}

fn main_hwnd(window: &impl raw_window_handle::HasWindowHandle) -> Option<std::num::NonZeroIsize> {
    match window.window_handle().ok()?.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(h) => Some(h.hwnd),
        _ => None,
    }
}

/// The main window as a file dialog's owner (the dialog runs on another thread).
struct ParentWindow(std::num::NonZeroIsize);

impl raw_window_handle::HasWindowHandle for ParentWindow {
    #[allow(unsafe_code)]
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let raw = raw_window_handle::RawWindowHandle::Win32(
            raw_window_handle::Win32WindowHandle::new(self.0),
        );
        // SAFETY: the main window outlives the file dialog, which closes before the app exits
        // (it is modal to the window).
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw) })
    }
}

impl raw_window_handle::HasDisplayHandle for ParentWindow {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(raw_window_handle::DisplayHandle::windows())
    }
}
