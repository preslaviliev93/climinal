//! Split screen in the app: where new sessions go, drawing the active tab's panes, and what the
//! user does with them (focus, resize, zoom, close, drop a bookmark on a pane).

use eframe::egui::{self, Rect};

use super::{Action, App, CloseRequest, Reconnect, banner, disconnected_overlay, restore};
use crate::terminal::SessionState;
use crate::terminal::widget::{self, Keystroke, TerminalView};
use crate::ui::glass;
use crate::ui::icon_set;
use crate::ui::motion;
use crate::ui::panes::{self as pane_ui, HeaderView, PaneAction};
use crate::ui::sidebar;
use crate::ui::theme::Theme;
use crate::workspace::broadcast::Scope;
use crate::workspace::{Origin, Pane, PaneId, Side, Tab, TabId};

/// Where a new session opens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Place {
    /// A new tab at this index (`None` = at the end).
    Tab(Option<usize>),
    /// In a split next to a pane, on `side` (a new tab if that pane is gone).
    Split {
        tab: TabId,
        pane: PaneId,
        side: Side,
    },
    /// Instead of a pane (keeping its name and bookmark): a dormant pane being connected.
    /// `unattended`: nobody asked for it, so questions put it back to sleep (see
    /// [`Pane::unattended`]). Nothing opens if the pane is gone.
    Replace {
        tab: TabId,
        pane: PaneId,
        unattended: bool,
    },
}

impl Place {
    pub(crate) const NEW_TAB: Place = Place::Tab(None);
}

impl App {
    /// Puts a new pane where `at` says and gives it the focus (a replaced pane keeps its
    /// place and focus). Notes where it went in `self.placed`.
    pub(super) fn place(&mut self, mut pane: Pane, at: Place) {
        if let Place::Replace {
            tab,
            pane: slot,
            unattended,
        } = at
        {
            let old = self
                .workspace
                .index_of(tab)
                .and_then(|i| self.workspace.tabs_mut()[i].panes.get_mut(slot));
            if let Some(old) = old {
                pane.name = pane.name.or(old.name.take());
                pane.remote_session = pane.remote_session.or(old.remote_session.take());
                pane.bookmark = pane.bookmark.or(old.bookmark.take());
                pane.unattended = unattended;
                // Dropping the stand-in ends its idle session.
                *old = pane;
                self.placed = Some((tab, slot));
            }
            return;
        }
        if let Place::Split {
            tab,
            pane: next_to,
            side,
        } = at
            && let Some(i) = self.workspace.index_of(tab)
        {
            self.workspace.select(i);
            let id = self.workspace.tabs_mut()[i]
                .panes
                .split(next_to, side, pane);
            self.placed = Some((tab, id));
            return;
        }
        let index = match at {
            Place::Tab(i) => i,
            _ => None,
        };
        let tab = Tab::new(pane);
        self.placed = Some((tab.id, tab.panes.focus()));
        self.workspace.insert(index, tab);
    }

    /// A pane by its tab and id.
    pub(super) fn pane_mut(&mut self, tab: TabId, pane: PaneId) -> Option<&mut Pane> {
        let i = self.workspace.index_of(tab)?;
        self.workspace.tabs_mut()[i].panes.get_mut(pane)
    }

    /// The active tab's focused pane.
    pub(super) fn focused_pane(&self) -> Option<(TabId, PaneId)> {
        self.workspace.active().map(|t| (t.id, t.panes.focus()))
    }

    /// Opens what a pane shows (its bookmark, shell or server) again, at `at`.
    pub(super) fn open_like(&mut self, ctx: &egui::Context, tab: TabId, pane: PaneId, at: Place) {
        let Some(source) = self
            .workspace
            .index_of(tab)
            .and_then(|i| self.workspace.tabs()[i].panes.get(pane))
        else {
            return;
        };
        let origin = source.origin.clone();
        let bookmark = source.bookmark.as_deref().and_then(|id| self.bookmark(id));
        if let Some(b) = bookmark {
            self.connect_bookmark(ctx, &b, at);
            return;
        }
        match origin {
            Origin::Local(profile) => self.open_local(ctx, profile, at),
            Origin::Telnet(target) => self.open_telnet(ctx, target, at, None, Default::default()),
            Origin::Ssh(target) => {
                let auth = self
                    .auth_for(None)
                    .unwrap_or_else(|_| super::auth_options(&self.settings));
                self.open_ssh(ctx, target, auth, at, None, None, Vec::new(), Vec::new());
            }
        }
    }

    /// Splits the focused pane: the new pane, on `side`, shows the same as it.
    pub(super) fn split_focused(&mut self, ctx: &egui::Context, side: Side) {
        if let Some((tab, pane)) = self.focused_pane() {
            self.open_like(ctx, tab, pane, Place::Split { tab, pane, side });
        }
    }

    /// Closes a pane, asking first if a program still runs in it (setting). The last pane of a
    /// tab closes the tab.
    pub(super) fn request_close_pane(&mut self, tab: TabId, pane: PaneId) {
        let Some(t) = self
            .workspace
            .index_of(tab)
            .map(|i| &self.workspace.tabs()[i])
        else {
            return;
        };
        if t.panes.len() == 1 {
            self.request_close(vec![tab]);
            return;
        }
        let programs = t
            .panes
            .get(pane)
            .map(|p| p.session.running_programs())
            .unwrap_or_default();
        if self.settings.confirm_close_running && !programs.is_empty() {
            self.close_request = Some(CloseRequest::Pane {
                tab,
                pane,
                programs,
                dont_ask: false,
            });
        } else {
            self.close_pane(tab, pane);
        }
    }

    pub(super) fn close_pane(&mut self, tab: TabId, pane: PaneId) {
        // Dropping the pane (or the tab, with its last pane) ends its session.
        drop(self.workspace.close_pane(tab, pane));
        self.multi_exec.forget(pane);
    }

    /// Whether a dialog is over the panes: they leave the keyboard (and Enter, R) to it then.
    /// The dialogs are drawn before the panes, so the ones that can open in the same frame as
    /// a pane wants the keyboard (the vault prompt while restored panes wait for it) are named;
    /// egui reports any other modal from the frame after it opens.
    fn dialog_open(&self, ctx: &egui::Context) -> bool {
        self.close_request.is_some()
            || !self.questions.is_empty()
            || self.vault_dialog.is_some()
            || self.bookmark_editor.is_some()
            || self.import.is_some()
            || self.key_manager.is_some()
            || self.multi_paste.is_some()
            || self.icon_dialog.is_some()
            || ctx.memory(|m| m.top_modal_layer().is_some())
    }

    /// Keeps the keyboard and the active tab's focused pane in step: a click into a pane
    /// focuses it, and a pane focused by the app (split, shortcut, tab switch) gets the keyboard.
    fn sync_pane_focus(&mut self, ctx: &egui::Context, dialog_open: bool) {
        let Some(tab) = self.workspace.active_mut() else {
            return;
        };
        let focused = ctx.memory(|m| m.focused());
        let clicked = focused.and_then(|f| {
            tab.panes
                .iter()
                .find(|(_, p)| TerminalView::id_for(p.session.id) == f)
                .map(|(id, _)| id)
        });
        if let Some(pid) = clicked
            && self.synced_focus == Some(tab.panes.focus())
        {
            tab.panes.set_focus(pid);
        }
        let want = tab.panes.focus();
        // The terminal also takes the keyboard whenever no other widget has it (start-up, after
        // a menu or dialog closes).
        if !dialog_open && (self.synced_focus != Some(want) || focused.is_none()) {
            let id = TerminalView::id_for(tab.panes.focused().session.id);
            ctx.memory_mut(|m| m.request_focus(id));
        }
        self.synced_focus = Some(want);
    }

    /// Draws the active tab's panes into `rect`.
    pub(super) fn draw_panes(&mut self, ui: &mut egui::Ui, rect: Rect, theme: &Theme) {
        let ctx = ui.ctx().clone();
        let window_focused = ctx.input(|i| i.focused);
        let dialog_open = self.dialog_open(&ctx);
        self.sync_pane_focus(&ctx, dialog_open);
        let dragged = sidebar::dragged_bookmark(&ctx);
        let (pointer, released) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.any_released()));
        let keyboard_on = ctx.memory(|m| m.focused());
        let contents = self.bookmarks.as_ref().map(|s| s.contents());
        let Some(tab) = self.workspace.active_mut() else {
            return;
        };
        let tab_id = tab.id;
        let many = tab.panes.len() > 1;
        let zoomed = tab.panes.zoomed().is_some();
        let multi = &self.multi_exec;
        let headers = (many || multi.on) && self.settings.pane_headers;
        let focus = tab.panes.focus();
        let mut actions = Vec::new();
        // Keystrokes typed this frame, and the pane they went to (MultiExec copies them).
        self.term_view.typed.clear();
        let mut typed_into = None;
        for (pid, r) in tab.panes.rects(rect, pane_ui::GAP) {
            let Some(pane) = tab.panes.get_mut(pid) else {
                continue;
            };
            let (head, term) = pane_ui::layout(r, headers);
            if let Some(h) = head {
                let bookmark = pane
                    .bookmark
                    .as_deref()
                    .zip(contents)
                    .and_then(|(id, c)| c.get(id));
                let drawn =
                    bookmark.map(|b| self.icons.resolve(&ctx, b.icon.as_deref(), pane.icon));
                let (icon, image) = match drawn {
                    Some(icon_set::Drawn::Glyph(g)) => (g, None),
                    Some(icon_set::Drawn::Image(tex)) => (pane.icon, Some(tex)),
                    None => (pane.icon, None),
                };
                let place = pane_place(pane);
                let warning = pane.session.tunnels().and_then(|t| {
                    let problems = t.problems();
                    (!problems.is_empty())
                        .then(|| format!("Port forward failed:\n{}", problems.join("\n")))
                });
                let view = HeaderView {
                    icon,
                    icon_color: bookmark
                        .and_then(|b| b.icon_color.as_deref())
                        .and_then(icon_set::parse_color)
                        .map(|c| theme.readable_icon(c)),
                    image,
                    title: pane.title(),
                    place: place.as_deref(),
                    focused: pid == focus,
                    zoomed,
                    can_zoom: many,
                    receives: multi.on.then(|| multi.receives(pid, true)),
                    unencrypted: matches!(pane.origin, Origin::Telnet(_)),
                    state: pane.state(),
                    warning,
                    logging: pane.session.log_path().map(|p| p.display().to_string()),
                };
                if let Some(a) = pane_ui::header(ui, pid, h, &view, theme) {
                    actions.push(a);
                }
            }
            let session = &mut pane.session;
            let term_id = TerminalView::id_for(session.id);
            self.term_view
                .show(ui, term, session, theme, &self.scheme, window_focused);
            if typed_into.is_none() && !self.term_view.typed.is_empty() {
                typed_into = Some(pid);
            }
            if let Some(why) = &pane.dormant {
                let typing_here = keyboard_on.map_or(pid == focus, |id| id == term_id);
                let enter = !dialog_open
                    && typing_here
                    && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.is_none());
                let title = pane.name.as_deref().unwrap_or_else(|| pane.session.title());
                if restore::connect_overlay(ui, term, title, why, theme) || enter {
                    actions.push(PaneAction::Connect(pid));
                }
            }
            let session = &mut pane.session;
            let overlay = match (&session.state, &session.dropped) {
                (SessionState::Disconnected { reason, retry_at }, _) => {
                    Some((reason.clone(), Reconnect::Waiting(*retry_at)))
                }
                (SessionState::Connecting, Some(reason)) => {
                    Some((reason.clone(), Reconnect::Trying))
                }
                _ => None,
            };
            if let Some((reason, status)) = overlay {
                let typing_here = keyboard_on.map_or(pid == focus, |id| id == term_id);
                let r_pressed = !dialog_open
                    && typing_here
                    && ui.input(|i| i.key_pressed(egui::Key::R) && i.modifiers.is_none());
                if disconnected_overlay(ui, term, &reason, status, theme) || r_pressed {
                    session.reconnect();
                }
            }
            // A network session has no process of ours: its end is the connection's.
            let network = !matches!(pane.origin, Origin::Local(_));
            let ended = match &pane.session.state {
                SessionState::Exited(Some(code)) => {
                    Some(format!("Process exited with code {code}"))
                }
                SessionState::Exited(None) if network => Some("Session ended".to_owned()),
                SessionState::Exited(None) => Some("Process exited".to_owned()),
                SessionState::Error(e) => Some(format!("Session error: {e}")),
                _ => None,
            };
            if let Some(msg) = ended {
                banner(ui, term, &msg, theme.text_dim.color(), theme);
            }
            let receives = multi.receives(pid, true);
            if receives {
                pane_ui::multi_border(ui.painter(), r, theme);
            }
            if many && !zoomed {
                // The ring fades from the pane that lost the keyboard to the one that has it.
                let ring_id = egui::Id::unique(("climinal-pane-focus", tab_id.0, pid.0));
                let alpha = motion::animate(ui.ctx(), ring_id, pid == focus, motion::SECS);
                if alpha > 0.0 {
                    pane_ui::focus_ring(ui.painter(), r, receives, alpha, theme);
                }
            }
            if let (Some(bookmark), Some(pos)) = (&dragged, pointer)
                && r.contains(pos)
            {
                let side = pane_ui::drop_side(r, pos);
                pane_ui::drop_preview(ui.painter(), r, side, theme);
                if released {
                    actions.push(PaneAction::DropBookmark {
                        bookmark: bookmark.clone(),
                        pane: pid,
                        side,
                    });
                }
            }
        }
        let dividers = tab.panes.dividers(rect, pane_ui::GAP);
        pane_ui::dividers(ui, tab_id.0, &dividers, theme, &mut actions);
        let typed = std::mem::take(&mut self.term_view.typed);
        if let Some(from) = typed_into {
            self.broadcast(from, &typed);
        }
        self.pane_actions(&ctx, tab_id, actions);
    }

    /// MultiExec: sends what was typed into `from` to the other receiving panes, in tab order
    /// and screen order, each encoded for that terminal's modes.
    fn broadcast(&mut self, from: PaneId, typed: &[Keystroke]) {
        if !self.multi_exec.on || typed.is_empty() {
            return;
        }
        let active = self.workspace.active_index();
        let order: Vec<(PaneId, bool)> = self
            .workspace
            .tabs()
            .iter()
            .enumerate()
            .flat_map(|(i, t)| {
                t.panes
                    .ids()
                    .into_iter()
                    .map(move |p| (p, Some(i) == active))
            })
            .collect();
        let targets = self.multi_exec.targets(order, from);
        for tab in self.workspace.tabs() {
            for (id, pane) in tab.panes.iter() {
                if targets.contains(&id) {
                    widget::send_keystrokes(&pane.session, typed);
                }
            }
        }
    }

    /// Turns MultiExec on or off (shortcut and title bar), saying where typing goes now.
    pub(super) fn toggle_multi_exec(&mut self, ctx: &egui::Context) {
        self.multi_exec.on = !self.multi_exec.on;
        let msg = if self.multi_exec.on {
            format!(
                "MultiExec on: {}. Untick a pane's header box to leave it out.",
                self.multi_exec.scope().label().to_lowercase()
            )
        } else {
            "MultiExec off: typing goes to one pane.".to_owned()
        };
        self.inform(ctx, msg);
    }

    /// The MultiExec button in the title bar (left of the vault lock): on/off and scope.
    pub(super) fn multi_exec_button(
        &mut self,
        ui: &mut egui::Ui,
        bar_middle: Rect,
        lock_shown: bool,
        theme: &Theme,
    ) {
        let right = bar_middle.right() - 40.0 - if lock_shown { 32.0 } else { 0.0 };
        let slot = Rect::from_min_max(
            egui::Pos2::new(right - 28.0, bar_middle.top() + 6.0),
            egui::Pos2::new(right, bar_middle.bottom() - 6.0),
        );
        let shortcut = self.keymap.label(Action::ToggleMultiExec);
        let tip = match (&shortcut, self.multi_exec.on) {
            (Some(k), true) => format!("MultiExec is on: typing goes to several panes ({k})"),
            (None, true) => "MultiExec is on: typing goes to several panes".to_owned(),
            (Some(k), false) => format!("MultiExec: type into several panes at once ({k})"),
            (None, false) => "MultiExec: type into several panes at once".to_owned(),
        };
        if self.multi_exec.on {
            ui.painter().rect_filled(
                slot.shrink2(egui::Vec2::new(0.0, 1.0)),
                theme.widget_radius(),
                theme.warning.color().gamma_multiply(0.35),
            );
        }
        let resp = ui
            .scope_builder(egui::UiBuilder::new().max_rect(slot), |ui| {
                glass::icon_button(ui, egui_phosphor::regular::BROADCAST, &tip, theme)
            })
            .inner;
        let mut toggle = false;
        egui::Popup::menu(&resp).show(|ui| {
            ui.set_min_width(220.0);
            let mut on = self.multi_exec.on;
            let label = match &shortcut {
                Some(k) => format!("MultiExec ({k})"),
                None => "MultiExec".to_owned(),
            };
            if ui.checkbox(&mut on, label).changed() {
                toggle = true;
            }
            ui.separator();
            ui.label(egui::RichText::new("What you type goes to").color(theme.text_dim.color()));
            for scope in Scope::ALL {
                if ui
                    .radio(self.multi_exec.scope() == scope, scope.label())
                    .clicked()
                {
                    self.multi_exec.set_scope(scope);
                }
            }
        });
        if toggle {
            self.toggle_multi_exec(ui.ctx());
        }
    }

    fn pane_actions(&mut self, ctx: &egui::Context, tab: TabId, actions: Vec<PaneAction>) {
        for action in actions {
            let panes = self
                .workspace
                .index_of(tab)
                .map(|i| &mut self.workspace.tabs_mut()[i].panes);
            match action {
                PaneAction::Focus(p) => {
                    if let Some(panes) = panes {
                        panes.set_focus(p);
                    }
                }
                PaneAction::ToggleZoom(p) => {
                    if let Some(panes) = panes {
                        panes.set_focus(p);
                        panes.toggle_zoom();
                    }
                }
                PaneAction::Resize { path, ratio } => {
                    if let Some(panes) = panes {
                        panes.set_ratio(&path, ratio);
                    }
                }
                PaneAction::Close(p) => self.request_close_pane(tab, p),
                PaneAction::Connect(p) => self.connect_pane(ctx, tab, p, false),
                PaneAction::ToggleReceive(p) => self.multi_exec.toggle(p, true),
                PaneAction::OpenAgain(p) => self.open_like(ctx, tab, p, Place::NEW_TAB),
                PaneAction::DropBookmark {
                    bookmark,
                    pane,
                    side,
                } => {
                    sidebar::take_dragged(ctx);
                    if let Some(b) = self.bookmark(&bookmark) {
                        self.connect_bookmark(ctx, &b, Place::Split { tab, pane, side });
                    }
                }
            }
        }
    }
}

/// Where a pane is, for its header: `user@host[:port]` for SSH, `host[:port]` for Telnet, the
/// folder a local shell reported (OSC 7) or was started in.
pub(super) fn pane_place(pane: &Pane) -> Option<String> {
    match &pane.origin {
        Origin::Ssh(t) if t.port == 22 => Some(format!("{}@{}", t.user, t.host)),
        Origin::Ssh(t) => Some(format!("{}@{}:{}", t.user, t.host, t.port)),
        Origin::Telnet(t) if t.port == 23 => Some(t.host.clone()),
        Origin::Telnet(t) => Some(format!("{}:{}", t.host, t.port)),
        Origin::Local(profile) => pane
            .session
            .cwd
            .clone()
            .or_else(|| profile.cmd.cwd.as_ref().map(|c| c.display().to_string())),
    }
}

impl App {
    /// "Tunnels…": the port forwards of every SSH session, with switches (T11.1).
    pub(super) fn tunnel_dialog(&mut self, ctx: &egui::Context, theme: &Theme) {
        use crate::ui::tunnels::{self, Action, SessionTunnels};
        let Some(state) = self.tunnel_manager.as_mut() else {
            return;
        };
        let sessions: Vec<SessionTunnels> = self
            .workspace
            .tabs()
            .iter()
            .flat_map(|tab| tab.panes.iter())
            .filter_map(|(_, pane)| {
                let tunnels = pane.session.tunnels()?;
                Some(SessionTunnels {
                    session: pane.session.id,
                    title: pane.title().to_owned(),
                    place: pane_place(pane).unwrap_or_default(),
                    connected: pane.session.state == SessionState::Running,
                    tunnels: tunnels.snapshot(),
                })
            })
            .collect();
        let Some(action) = tunnels::show(ctx, state, &sessions, theme) else {
            return;
        };
        match action {
            Action::Close => self.tunnel_manager = None,
            Action::Tunnel { session, cmd } => {
                if let Some(pane) = self
                    .workspace
                    .tabs()
                    .iter()
                    .flat_map(|tab| tab.panes.iter())
                    .map(|(_, p)| p)
                    .find(|p| p.session.id == session)
                {
                    pane.session.tunnel(cmd);
                }
            }
        }
    }
}

impl App {
    /// Starts or ends the log of pane `(tab, pane)` (T11.4): a plain-text file named after
    /// the pane in the logs folder.
    pub(super) fn toggle_log(&mut self, ctx: &egui::Context, tab: TabId, pane: PaneId) {
        let dir = self.log_dir();
        let Some(pane) = self.pane_mut(tab, pane) else {
            return;
        };
        if pane.session.log_path().is_some() {
            pane.session.stop_log();
            self.inform(ctx, "Logging stopped.");
            return;
        }
        let path = dir.join(crate::terminal::log::file_name(pane.title()));
        match pane.session.start_log(&path) {
            Ok(()) => {
                let msg = format!("Logging to {}", path.display());
                self.inform(ctx, msg);
            }
            Err(e) => {
                let msg = format!("Cannot log to {}: {e}", path.display());
                self.notify(ctx, msg);
            }
        }
    }

    /// Whether the focused pane is being logged (for the menu).
    pub(super) fn focused_pane_logging(&self) -> Option<bool> {
        let (tab, pane) = self.focused_pane()?;
        let i = self.workspace.index_of(tab)?;
        let pane = self.workspace.tabs()[i].panes.get(pane)?;
        Some(pane.session.log_path().is_some())
    }

    /// The folder session logs go to: the `log_dir` setting, else `Documents\climinal logs`,
    /// else `logs` next to the config.
    pub(super) fn log_dir(&self) -> std::path::PathBuf {
        let set = self.settings.log_dir.trim();
        if !set.is_empty() {
            return std::path::PathBuf::from(set);
        }
        directories::UserDirs::new()
            .and_then(|d| d.document_dir().map(|p| p.join("climinal logs")))
            .or_else(|| self.paths.as_ref().map(|p| p.config_dir.join("logs")))
            .unwrap_or_else(|| std::path::PathBuf::from("logs"))
    }
}
