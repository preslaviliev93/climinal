//! Keeping sessions across restarts (T7.1): the workspace is saved to `workspace.toml` while
//! it changes and on exit, and the next start rebuilds its tabs and panes. Local shells start
//! again at once; SSH and Telnet panes reconnect once the bookmarks are loaded, asking once
//! for the vault's master password. A pane that would have to ask anything else (a password
//! that isn't saved, a host key) waits behind a "Click to connect" card instead.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use eframe::egui::{self, Rect, Vec2};

use super::App;
use super::panes::Place;
use crate::config::Paths;
use crate::terminal::{Session, SessionOptions};
use crate::transport::TermSize;
use crate::transport::shells::{self, ShellPrefs};
use crate::ui::glass;
use crate::ui::theme::Theme;
use crate::workspace::saved::{SavedPane, SavedWorkspace};
use crate::workspace::{self, Origin, Pane, PaneId, Panes, Tab, TabId};

/// How often the workspace is compared with what was last saved.
const CHECK_EVERY: f64 = 1.0;

/// Saves the workspace for the next start, on a thread of its own.
pub(super) struct Persist {
    path: PathBuf,
    /// What the file holds, or is about to.
    saved: String,
    /// When the workspace was last compared with it (egui time).
    checked: f64,
    writer: Option<(mpsc::Sender<String>, std::thread::JoinHandle<()>)>,
}

impl Persist {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            saved: String::new(),
            checked: f64::NEG_INFINITY,
            writer: None,
        }
    }

    fn write_later(&mut self, text: String) {
        if self.writer.is_none() {
            let (tx, rx) = mpsc::channel::<String>();
            let path = self.path.clone();
            let spawned = std::thread::Builder::new()
                .name("workspace-save".into())
                .spawn(move || {
                    while let Ok(mut text) = rx.recv() {
                        // Only the latest state matters.
                        while let Ok(newer) = rx.try_recv() {
                            text = newer;
                        }
                        write(&path, &text);
                    }
                });
            match spawned {
                Ok(handle) => self.writer = Some((tx, handle)),
                Err(e) => tracing::warn!("cannot start the workspace saver: {e}"),
            }
        }
        match &self.writer {
            Some((tx, _)) => {
                if tx.send(text).is_err() {
                    tracing::warn!("the workspace saver stopped");
                }
            }
            None => write(&self.path, &text),
        }
    }

    /// Waits for the writer, then saves `text` if it isn't what the file holds.
    fn finish(&mut self, text: String) {
        if let Some((tx, handle)) = self.writer.take() {
            drop(tx);
            let _ = handle.join();
        }
        if text != self.saved {
            write(&self.path, &text);
            self.saved = text;
        }
    }
}

fn write(path: &std::path::Path, text: &str) {
    match crate::config::write_atomic(path, text.as_bytes()) {
        Ok(()) => tracing::debug!(bytes = text.len(), "workspace saved"),
        Err(e) => tracing::warn!("cannot save the workspace: {e:#}"),
    }
}

/// The title and icon a pane opened from `origin` starts with.
fn looks(origin: &Origin) -> (String, &'static str) {
    match origin {
        Origin::Local(p) => (p.title.clone(), workspace::shell_icon(p.kind)),
        Origin::Ssh(t) => (t.label(), workspace::SSH_ICON),
        Origin::Telnet(t) => (t.label(), workspace::TELNET_ICON),
    }
}

fn idle_options() -> SessionOptions {
    SessionOptions {
        size: TermSize::new(80, 24),
        scrollback: 0,
        osc52_clipboard: false,
        repaint: None,
    }
}

impl App {
    /// Saves the workspace for this run from now on (not for runs started with a target).
    pub(super) fn start_persisting(&mut self) {
        self.persist = self
            .paths
            .as_ref()
            .map(|p| Persist::new(p.workspace_file()));
    }

    /// Reopens the last run's tabs and panes (setting). False if there was nothing to reopen.
    pub(super) fn restore_workspace(&mut self, ctx: &egui::Context) -> bool {
        let Some(path) = self.paths.as_ref().map(Paths::workspace_file) else {
            return false;
        };
        let saved = match SavedWorkspace::load(&path) {
            Ok(Some(saved)) => saved,
            Ok(None) => return false,
            Err(e) => {
                tracing::warn!("{e:#}");
                self.notify(
                    ctx,
                    "The last session's tabs could not be read (workspace.toml); starting fresh."
                        .into(),
                );
                return false;
            }
        };
        // The file panel's folders are remembered whether or not the tabs come back.
        self.files.paths = saved.file_paths.clone();
        if !self.settings.restore_workspace {
            return false;
        }
        let start = self.start_dir();
        let (mut local, mut remote) = (Vec::new(), Vec::new());
        for t in saved.tabs {
            let tree = t.layout.map(&mut |p| self.dormant_pane(&p, &start));
            let mut tab = Tab::with_panes(Panes::from_tree(tree, t.focus));
            tab.custom_title = t.title.filter(|t| !t.trim().is_empty());
            for (id, pane) in tab.panes.iter() {
                match pane.origin {
                    Origin::Local(_) => local.push((tab.id, id)),
                    _ => remote.push((tab.id, id)),
                }
            }
            self.workspace.insert(None, tab);
        }
        if self.workspace.tabs().is_empty() {
            return false;
        }
        self.workspace.select(saved.active);
        tracing::info!(
            tabs = self.workspace.tabs().len(),
            local = local.len(),
            remote = remote.len(),
            "restoring the workspace"
        );
        for (tab, pane) in local {
            self.connect_pane(ctx, tab, pane, false);
        }
        if self.settings.restore_connect_remote {
            self.restoring = remote;
            if self.bookmarks.is_none() {
                self.wake_restored(ctx);
            }
        }
        true
    }

    /// A pane as `saved` describes it, waiting to be connected.
    fn dormant_pane(&self, saved: &SavedPane, start: &ShellPrefs) -> Pane {
        // A hand-edited file may name a server without a host: that pane gets the shell.
        let origin = saved.origin(start).unwrap_or_else(|| {
            Origin::Local(shells::for_setting(&self.settings.default_shell, start))
        });
        let (title, icon) = looks(&origin);
        let mut pane = Pane::new(Session::idle(&title, idle_options()), origin, icon);
        pane.name = saved.name.clone();
        pane.bookmark = saved.bookmark.clone();
        pane.remote_session = saved.remote_session.clone();
        pane.dormant = Some("Restored from the last session.".into());
        pane
    }

    /// Connects the restored SSH and Telnet panes (once the bookmarks are loaded, so their
    /// latest settings and saved passwords are used). Locked secrets ask for the vault once.
    pub(super) fn wake_restored(&mut self, ctx: &egui::Context) {
        for (tab, pane) in std::mem::take(&mut self.restoring) {
            self.connect_pane(ctx, tab, pane, true);
        }
    }

    /// Connects a dormant pane in place, if it still waits (not closed, not connected by hand
    /// meanwhile, not already waiting for the vault).
    pub(super) fn connect_pane(
        &mut self,
        ctx: &egui::Context,
        tab: TabId,
        pane: PaneId,
        unattended: bool,
    ) {
        let waits = self
            .pane_mut(tab, pane)
            .is_some_and(|p| p.dormant.is_some());
        if !waits || self.waits_for_vault(tab, pane) {
            return;
        }
        self.open_like(
            ctx,
            tab,
            pane,
            Place::Replace {
                tab,
                pane,
                unattended,
            },
        );
    }

    /// Ends a pane's session and leaves it waiting for a click, saying why.
    pub(super) fn put_to_sleep(&mut self, tab: TabId, pane: PaneId, why: &str) {
        let Some(p) = self.pane_mut(tab, pane) else {
            return;
        };
        tracing::info!(why, "pane waits to be connected");
        let (title, _) = looks(&p.origin);
        p.session = Session::idle(&title, idle_options());
        p.dormant = Some(why.to_owned());
        p.unattended = false;
    }

    /// Once a frame: saves the workspace if it changed since the last check (at most once a
    /// second, written in the background).
    pub(super) fn persist_workspace(&mut self, ctx: &egui::Context) {
        let Some(checked) = self.persist.as_ref().map(|p| p.checked) else {
            return;
        };
        let now = ctx.input(|i| i.time);
        let wait = checked + CHECK_EVERY - now;
        if wait > 0.0 {
            // Make sure the check happens even if nothing else repaints.
            ctx.request_repaint_after(Duration::from_secs_f64(wait));
            return;
        }
        let text = self.snapshot();
        let Some(persist) = self.persist.as_mut() else {
            return;
        };
        persist.checked = now;
        if text != persist.saved {
            persist.saved.clone_from(&text);
            persist.write_later(text);
        }
    }

    /// What `workspace.toml` should hold now.
    fn snapshot(&self) -> String {
        let mut saved = SavedWorkspace::of(self.workspace.tabs(), self.workspace.active_index());
        saved.file_paths.clone_from(&self.files.paths);
        saved.to_toml()
    }

    /// On exit: the workspace as the window closes, written before the process ends.
    pub(super) fn save_workspace_on_exit(&mut self) {
        let text = self.snapshot();
        if let Some(persist) = self.persist.as_mut() {
            persist.finish(text);
        }
    }
}

/// The card over a pane waiting to be connected. True when the user clicks it.
pub(super) fn connect_overlay(
    ui: &mut egui::Ui,
    rect: Rect,
    title: &str,
    why: &str,
    theme: &Theme,
) -> bool {
    ui.painter().rect_filled(
        rect,
        theme.panel_radius(),
        theme.terminal_background().gamma_multiply(0.55),
    );
    let card = Rect::from_center_size(
        rect.center(),
        Vec2::new((rect.width() - 32.0).clamp(160.0, 420.0), 150.0),
    );
    ui.painter()
        .rect_filled(card, theme.panel_radius(), theme.dialog_fill.color());
    let mut clicked = false;
    ui.scope_builder(egui::UiBuilder::new().max_rect(card.shrink(16.0)), |ui| {
        ui.vertical_centered(|ui| {
            ui.label(
                egui::RichText::new(format!("{}  {title}", egui_phosphor::regular::PLUGS))
                    .size(theme.size.title)
                    .color(theme.text.color()),
            );
            ui.add_space(4.0);
            ui.label(egui::RichText::new(why).color(theme.text_dim.color()));
            ui.add_space(12.0);
            clicked = glass::button(
                ui,
                Some(egui_phosphor::regular::PLUGS_CONNECTED),
                "Click to connect (Enter)",
                theme,
            )
            .clicked();
        });
    });
    clicked
}
