//! The command palette in the app (T11.5): what it lists, and what running a row does.

use eframe::egui;
use egui_phosphor::regular as ph;

use super::{App, Place};
use crate::keymap::Action;
use crate::ui::palette::{self, Cmd, Entry, Palette};
use crate::ui::settings_window::Page;
use crate::ui::theme::Theme;
use crate::workspace;

impl App {
    pub(super) fn open_palette(&mut self) {
        self.palette = Some(Palette::default());
    }

    pub(super) fn palette_dialog(&mut self, ctx: &egui::Context, theme: &Theme) {
        if self.palette.is_none() {
            return;
        }
        let entries = self.palette_entries();
        let Some(state) = self.palette.as_mut() else {
            return;
        };
        match palette::show(ctx, state, &entries, theme) {
            Ok(None) => {}
            Err(()) => self.palette = None,
            Ok(Some(cmd)) => {
                self.palette = None;
                self.run_palette(ctx, cmd);
            }
        }
    }

    /// Every row: the shortcut actions, the menu's dialogs, the settings pages, the local
    /// shells, the bookmarks and the snippets.
    fn palette_entries(&self) -> Vec<Entry> {
        let mut out = Vec::new();
        let entry = |icon, label: String, detail: String, shortcut: Option<String>, cmd| Entry {
            icon,
            label,
            detail,
            shortcut,
            cmd,
        };
        for &a in Action::PALETTE {
            out.push(entry(
                action_icon(a),
                a.label().to_owned(),
                String::new(),
                self.keymap.label(a),
                Cmd::Action(a),
            ));
        }
        if let Some(logging) = self.focused_pane_logging() {
            let label = if logging {
                "Stop logging this session"
            } else {
                "Log this session to a file"
            };
            out.push(entry(
                ph::RECORD,
                label.to_owned(),
                String::new(),
                None,
                Cmd::ToggleLog,
            ));
        }
        if self.workspace.active().is_some() {
            out.push(entry(
                ph::ARROW_CLOCKWISE,
                "Reconnect this session".to_owned(),
                String::new(),
                None,
                Cmd::Reconnect,
            ));
        }
        for (icon, label, cmd) in [
            (ph::KEY, "SSH keys…", Cmd::KeyManager),
            (ph::ARROWS_LEFT_RIGHT, "Tunnels…", Cmd::Tunnels),
            (
                ph::DOWNLOAD_SIMPLE,
                "Import bookmarks…",
                Cmd::ImportBookmarks,
            ),
            (ph::INFO, "About climinal", Cmd::About),
        ] {
            out.push(entry(icon, label.to_owned(), String::new(), None, cmd));
        }
        for page in Page::ALL {
            out.push(entry(
                ph::GEAR,
                format!("Settings: {}", page.label()),
                String::new(),
                None,
                Cmd::Settings(page),
            ));
        }
        if let Ok(scan) = self.shells.lock()
            && let Some(list) = scan.list.as_deref()
        {
            for shell in list {
                out.push(entry(
                    workspace::shell_icon(shell.kind),
                    format!("New shell: {}", shell.name),
                    String::new(),
                    None,
                    Cmd::Shell(shell.id.clone()),
                ));
            }
        }
        if let Some(sync) = self.bookmarks.as_ref() {
            for b in &sync.contents().bookmarks {
                let place = match b.kind {
                    crate::config::bookmarks::BookmarkKind::Local => {
                        b.shell.clone().unwrap_or_default()
                    }
                    _ if b.user.is_empty() => b.host.clone(),
                    _ => format!("{}@{}", b.user, b.host),
                };
                let detail = if b.folder.is_empty() {
                    place
                } else if place.is_empty() {
                    b.folder.clone()
                } else {
                    format!("{} · {place}", b.folder)
                };
                out.push(entry(
                    crate::ui::sidebar::kind_icon(b),
                    b.name.clone(),
                    detail,
                    None,
                    Cmd::Bookmark(b.id.clone()),
                ));
            }
        }
        for s in &self.snippets.snippets {
            out.push(entry(
                ph::TERMINAL,
                format!("Run snippet: {}", s.name),
                s.folder.clone(),
                None,
                Cmd::Snippet(s.id.clone()),
            ));
        }
        out
    }

    fn run_palette(&mut self, ctx: &egui::Context, cmd: Cmd) {
        match cmd {
            Cmd::Action(a) => self.run_action(ctx, a),
            Cmd::Bookmark(id) => {
                if let Some(b) = self.find_bookmark(&id) {
                    self.connect_bookmark(ctx, &b, Place::NEW_TAB);
                }
            }
            Cmd::Shell(id) => self.open_shell_by_id(ctx, &id),
            Cmd::Snippet(id) => {
                self.snippet_dialog = Some(crate::ui::snippets::SnippetsDialog::for_run(id));
            }
            Cmd::Settings(page) => self.open_settings(Some(page)),
            Cmd::KeyManager => self.open_key_manager(ctx),
            Cmd::Tunnels => self.tunnel_manager = Some(Default::default()),
            Cmd::ImportBookmarks => self.open_import(),
            Cmd::About => self.show_about = true,
            Cmd::ToggleLog => {
                if let Some((tab, pane)) = self.focused_pane() {
                    self.toggle_log(ctx, tab, pane);
                }
            }
            Cmd::Reconnect => {
                if let Some((tab, pane)) = self.focused_pane()
                    && let Some(p) = self.pane_mut(tab, pane)
                {
                    p.session.reconnect();
                }
            }
        }
    }
}

fn action_icon(a: Action) -> &'static str {
    match a {
        Action::NewTab => ph::PLUS,
        Action::CloseTab | Action::ClosePane => ph::X,
        Action::NextTab | Action::PrevTab | Action::GoToTab(_) => ph::ARROWS_LEFT_RIGHT,
        Action::Copy => ph::COPY,
        Action::Paste | Action::MultiPaste => ph::CLIPBOARD_TEXT,
        Action::ZoomIn | Action::ZoomOut | Action::ZoomReset => ph::TEXT_AA,
        Action::ToggleSidebar => ph::SIDEBAR,
        Action::ToggleFilePanel => ph::FOLDER_OPEN,
        Action::LockVault => ph::LOCK_KEY,
        Action::SplitRight | Action::SplitDown => ph::SQUARE_SPLIT_HORIZONTAL,
        Action::FocusPane(_) => ph::ARROWS_OUT_CARDINAL,
        Action::ZoomPane => ph::ARROWS_OUT,
        Action::EqualizePanes => ph::SQUARES_FOUR,
        Action::ToggleMultiExec => ph::BROADCAST,
        Action::OpenSettings => ph::GEAR,
        Action::Snippets => ph::TERMINAL,
        Action::CommandPalette => ph::COMMAND,
    }
}
