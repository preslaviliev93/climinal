//! The app's side of bookmarks: the store kept in step in the background, the sidebar's
//! actions, the editor, connecting from a bookmark, and the bookmarks' secrets in the vault.
//!
//! Secrets (a login password, a key passphrase) live only in the vault, under
//! `bookmark/<id>/password` and `bookmark/<id>/passphrase`; the bookmark has just a flag saying
//! one is saved, so a locked vault can be unlocked before connecting. Work that needs the vault
//! while it is locked (saving a secret, connecting with one, forgetting one) waits in [`Pending`]
//! until the next unlock, which asks once however much is waiting.

use std::collections::HashSet;
use std::sync::{Arc, mpsc};

use eframe::egui::{self, Rect};
use zeroize::Zeroizing;

use super::{App, FilePick, Place, VaultAction};
use crate::config::Paths;
use crate::config::bookmark_sync::{BookmarkSync, Notice};
use crate::config::bookmarks::{
    Bookmark, BookmarkKind, Change, Contents, Secret, in_folder, secret_id, secret_owner,
};
use crate::keys::catalog::KeySource;
use crate::transport::probe::{self, Protocol};
use crate::transport::shells;
use crate::transport::ssh::{self, SshTarget};
use crate::transport::ssh_auth::{AuthMethod, AuthOptions};
use crate::transport::telnet::{self, TelnetLogin, TelnetTarget};
use crate::ui::bookmark_editor::{self, Editor, SecretEdit, TestState, key_source};
use crate::ui::sidebar::{self, SidebarAction};
use crate::ui::theme::Theme;
use crate::vault::Vault;
use crate::vault::manager::{Status as VaultStatus, VaultManager};
use crate::workspace::{Origin, PaneId, TabId};

/// Starts loading the bookmarks in the background (none without a config folder).
pub(super) fn start(paths: Option<&Paths>, ctx: &egui::Context) -> Option<BookmarkSync> {
    let path = paths?.bookmarks_file();
    let ctx = ctx.clone();
    Some(BookmarkSync::start(&path, move || ctx.request_repaint()))
}

/// Bookmark work waiting for the vault to be unlocked.
#[derive(Default)]
pub(super) struct Pending {
    /// Bookmarks to open (id, tab position).
    connects: Vec<(String, Place)>,
    /// Secrets to save (bookmark id, which, the secret).
    secrets: Vec<(String, Secret, Zeroizing<String>)>,
    /// Vault ids to delete.
    forget: Vec<String>,
}

impl Pending {
    fn is_empty(&self) -> bool {
        self.connects.is_empty() && self.secrets.is_empty() && self.forget.is_empty()
    }
}

/// The editor dialog and what goes with it.
pub(super) struct EditorState {
    pub(super) editor: Editor,
    /// "Save as bookmark" from this tab: the tab becomes the bookmark's.
    /// "Save as bookmark": the pane that becomes the bookmark's.
    tab: Option<(TabId, PaneId)>,
    test: Option<mpsc::Receiver<Result<String, String>>>,
}

/// A bookmark for what a tab is connected to.
fn bookmark_for(origin: &Origin, title: Option<&str>) -> Bookmark {
    let mut b = match origin {
        Origin::Ssh(t) => {
            let mut b = Bookmark::new(BookmarkKind::Ssh, t.label());
            b.host = t.host.clone();
            b.user = t.user.clone();
            b.port = (t.port != 22).then_some(t.port);
            b
        }
        Origin::Telnet(t) => {
            let mut b = Bookmark::new(BookmarkKind::Telnet, t.label());
            b.host = t.host.clone();
            b.port = (t.port != 23).then_some(t.port);
            b
        }
        Origin::Local(p) => {
            let mut b = Bookmark::new(BookmarkKind::Local, p.name.clone());
            b.shell = Some(p.id.clone());
            b
        }
    };
    // A tab the user renamed keeps its name.
    if let Some(title) = title.map(str::trim).filter(|t| !t.is_empty()) {
        b.name = title.to_owned();
    }
    b
}

/// Deletes the `forget` ids, and the secrets of bookmarks not in `live` (deleted elsewhere: another
/// window, a hand edit); true if anything was deleted.
fn tidy_vault(vault: &mut Vault, forget: &[String], live: Option<&HashSet<String>>) -> bool {
    let mut changed = false;
    for id in forget {
        changed |= vault.remove(id);
    }
    if let Some(live) = live {
        let stale: Vec<String> = vault
            .ids()
            .filter(|id| secret_owner(id).is_some_and(|owner| !live.contains(owner)))
            .map(str::to_owned)
            .collect();
        for id in stale {
            changed |= vault.remove(&id);
        }
    }
    changed
}

/// The bookmarks a change deletes.
fn removed_by<'a>(change: &Change, contents: &'a Contents) -> Vec<&'a Bookmark> {
    match change {
        Change::Remove(id) => contents.get(id).into_iter().collect(),
        Change::RemoveFolder(folder) => contents
            .bookmarks
            .iter()
            .filter(|b| in_folder(&b.folder, folder))
            .collect(),
        _ => Vec::new(),
    }
}

impl App {
    fn vault_status(&self) -> Option<VaultStatus> {
        self.vault.as_ref().map(VaultManager::status)
    }

    /// A bookmark's secret, while the vault is unlocked.
    fn secret(&self, bookmark: &str, which: Secret) -> Option<Arc<Zeroizing<String>>> {
        let vault = self.vault.as_ref()?.vault()?;
        let text = vault.get(&secret_id(bookmark, which))?;
        Some(Arc::new(Zeroizing::new(text.to_owned())))
    }

    /// Takes in what the bookmarks worker sent, and "Test connection" results. Once a frame.
    pub(super) fn bookmark_events(&mut self, ctx: &egui::Context) {
        if let Some(state) = self.bookmark_editor.as_mut()
            && let Some(rx) = &state.test
            && let Ok(result) = rx.try_recv()
        {
            state.editor.test = Some(TestState::Done(result));
            state.test = None;
        }
        let Some(sync) = self.bookmarks.as_mut() else {
            return;
        };
        sync.poll();
        let notices = sync.take_notices();
        let (loaded, failed) = (sync.is_loaded(), sync.error().is_some());
        if let Some(wanted) = self.pending_bookmark.take() {
            if loaded {
                self.open_launch_bookmark(ctx, &wanted);
            } else if failed {
                self.open_default_shell(ctx);
                self.notify(
                    ctx,
                    format!("Cannot open the bookmark \"{wanted}\": the bookmarks can't be read."),
                );
            } else {
                self.pending_bookmark = Some(wanted);
            }
        }
        if (loaded || failed) && !self.restoring.is_empty() {
            self.wake_restored(ctx);
        }
        if loaded && let Some(wanted) = self.pending_edit.take() {
            let editor = match self.find_bookmark(&wanted) {
                Some(b) => Editor::edit(&b),
                None => Editor::new_bookmark(BookmarkKind::Ssh, ""),
            };
            self.open_editor(ctx, editor, None);
        }
        if loaded && std::mem::take(&mut self.pending_import) {
            self.open_import();
        }
        for notice in notices {
            match notice {
                Notice::MovedAside(path) => self.notify(
                    ctx,
                    format!(
                        "bookmarks.toml could not be read. It was kept as {} and the list starts empty.",
                        path.display()
                    ),
                ),
            }
        }
    }

    /// A bookmark by id, else by name (ignoring case).
    pub(super) fn find_bookmark(&self, wanted: &str) -> Option<Bookmark> {
        let list = &self.bookmarks.as_ref()?.contents().bookmarks;
        list.iter()
            .find(|b| b.id == wanted)
            .or_else(|| {
                list.iter()
                    .find(|b| b.name.eq_ignore_ascii_case(wanted.trim()))
            })
            .cloned()
    }

    /// `--bookmark`: by id, else by name (ignoring case); the default shell if there is none.
    fn open_launch_bookmark(&mut self, ctx: &egui::Context, wanted: &str) {
        match self.find_bookmark(wanted) {
            Some(b) => {
                self.sidebar.reveal(&b);
                self.connect_bookmark(ctx, &b, Place::NEW_TAB);
            }
            None => {
                self.open_default_shell(ctx);
                self.notify(ctx, format!("There is no bookmark named \"{wanted}\"."));
            }
        }
    }

    /// The sidebar: header, the search-or-connect field, the bookmark tree.
    pub(super) fn bookmark_sidebar(&mut self, ui: &mut egui::Ui, rect: Rect, theme: &Theme) {
        let ctx = ui.ctx().clone();
        let empty = Contents::default();
        let (contents, error) = match &self.bookmarks {
            Some(sync) if sync.is_loaded() => (Some(sync.contents()), sync.error()),
            Some(sync) => (Some(&empty), sync.error()),
            None => (None, None),
        };
        // A quick-connect failure shows while the field still holds what failed.
        let quick_error = self
            .quick_connect_error
            .as_ref()
            .filter(|(typed, _)| typed == self.sidebar.query())
            .map(|(_, e)| e.clone())
            .or_else(|| self.keys.browse_error.clone());
        let login = crate::ui::key_picker::label(self.quick_key.as_ref(), &self.keys);
        let chosen_key = self.quick_key.is_some();
        let mut picked = crate::ui::key_picker::Picked::default();
        let (quick_key, keys) = (&mut self.quick_key, &self.keys);
        let mut menu = |ui: &mut egui::Ui| {
            let p = crate::ui::key_picker::choices(ui, quick_key, keys, theme);
            picked.changed |= p.changed;
            picked.browse |= p.browse;
        };
        let actions = sidebar::show(
            ui,
            rect,
            &mut self.sidebar,
            contents,
            error,
            sidebar::QuickConnect {
                error: quick_error.as_deref(),
                login: &login,
                chosen_key,
                menu: &mut menu,
            },
            &self.icons,
            theme,
        );
        if picked.changed {
            self.quick_connect_error = None;
        }
        if picked.browse {
            self.pick_file(&ctx, super::FilePick::BrowseKey);
        }
        for action in actions {
            match action {
                SidebarAction::Connect(id) => {
                    if let Some(b) = self.bookmark(&id) {
                        self.connect_bookmark(&ctx, &b, Place::NEW_TAB);
                    }
                }
                SidebarAction::Edit(id) => {
                    if let Some(b) = self.bookmark(&id) {
                        self.open_editor(&ctx, Editor::edit(&b), None);
                    }
                }
                SidebarAction::New { folder } => {
                    let editor = Editor::new_bookmark(BookmarkKind::Ssh, &folder);
                    self.open_editor(&ctx, editor, None);
                }
                SidebarAction::Change(change) => self.change_bookmarks(&ctx, change),
                SidebarAction::BookmarkIcon(id) => {
                    self.open_icon_dialog(super::icons::IconTarget::Bookmark(id));
                }
                SidebarAction::FolderIcon(path) => {
                    self.open_icon_dialog(super::icons::IconTarget::Folder(path));
                }
                SidebarAction::Hide => self.show_sidebar = false,
                SidebarAction::QuickConnect(typed) => self.quick_connect(&ctx, typed),
            }
        }
    }

    pub(super) fn bookmark(&self, id: &str) -> Option<Bookmark> {
        self.bookmarks.as_ref()?.contents().get(id).cloned()
    }

    /// Applies an edit; deleted bookmarks take their secrets with them.
    pub(super) fn change_bookmarks(&mut self, ctx: &egui::Context, change: Change) {
        let Some(sync) = self.bookmarks.as_mut() else {
            return;
        };
        let removed = removed_by(&change, sync.contents());
        let doomed: Vec<String> = removed
            .iter()
            .filter(|b| b.password_saved || b.passphrase_saved)
            .map(|b| b.id.clone())
            .collect();
        let gone: Vec<String> = removed.iter().map(|b| b.id.clone()).collect();
        sync.apply(change);
        // The start page's recent list stops pointing at them.
        if gone.iter().any(|id| {
            self.recent
                .entries
                .iter()
                .any(|e| e.bookmark.as_deref() == Some(id))
        }) {
            for id in &gone {
                self.recent.forget_bookmark(id);
            }
            self.save_recent();
        }
        if !doomed.is_empty() {
            let ids = doomed
                .iter()
                .flat_map(|id| {
                    [
                        secret_id(id, Secret::Password),
                        secret_id(id, Secret::Passphrase),
                    ]
                })
                .collect();
            self.forget_secrets(ctx, ids);
        }
    }

    /// Deletes vault entries now, or at the next unlock.
    fn forget_secrets(&mut self, ctx: &egui::Context, ids: Vec<String>) {
        match self.vault.as_mut().and_then(VaultManager::vault_mut) {
            Some(vault) => {
                let mut removed = false;
                for id in &ids {
                    removed |= vault.remove(id);
                }
                if removed {
                    self.save_bookmark_secrets(ctx);
                }
            }
            None => self.bookmark_pending.forget.extend(ids),
        }
    }

    /// Saves the vault quietly (the editor shows its own notice).
    fn save_bookmark_secrets(&mut self, ctx: &egui::Context) {
        if let Some(Err(e)) = self.vault.as_mut().map(VaultManager::save) {
            self.notify(ctx, format!("Cannot save the vault: {e}"));
        }
    }

    /// Opens `b` where `at` says. With saved secrets and a locked vault, asks for the master
    /// password first (once, for every bookmark waiting).
    pub(super) fn connect_bookmark(&mut self, ctx: &egui::Context, b: &Bookmark, at: Place) {
        if self.wants_vault(b) && self.vault_status() == Some(VaultStatus::Locked) {
            self.bookmark_pending.connects.push((b.id.clone(), at));
            if self.vault_dialog.is_none() {
                self.vault_action(ctx, VaultAction::Unlock);
            }
            return;
        }
        self.record_recent(crate::config::recent::RecentEntry::from_bookmark(b));
        self.open_bookmark(ctx, b, at);
    }

    /// The tmux/screen session a persistent-shell pane of bookmark `id` runs in: the one the
    /// pane being replaced had (reconnect, restore), else `climinal-<id>`, or `-2`, `-3`, …
    /// when other open panes use it, so split panes don't mirror each other.
    fn remote_session_for(&self, id: &str, at: Place) -> String {
        let panes = || self.workspace.tabs().iter().flat_map(|t| t.panes.iter());
        if let Place::Replace { tab, pane, .. } = at
            && let Some(name) = self
                .workspace
                .index_of(tab)
                .and_then(|i| self.workspace.tabs()[i].panes.get(pane))
                .and_then(|p| p.remote_session.clone())
        {
            return name;
        }
        let base = ssh::remote_session_name(&format!("climinal-{id}"));
        let taken = |name: &str| panes().any(|(_, p)| p.remote_session.as_deref() == Some(name));
        std::iter::once(base.clone())
            .chain((2..).map(|k| format!("{base}-{k}")))
            .find(|name| !taken(name))
            .unwrap_or(base)
    }

    /// Whether a pane is already waiting for the vault to open (to be connected in place).
    pub(super) fn waits_for_vault(&self, tab: TabId, pane: PaneId) -> bool {
        self.bookmark_pending.connects.iter().any(|(_, at)| {
            matches!(at, Place::Replace { tab: t, pane: p, .. } if *t == tab && *p == pane)
        })
    }

    /// How to log in to SSH bookmark `b`: its key and login order, and the password and
    /// passphrase the vault has for it. `Err`: the user was told (and asked to unlock the
    /// vault when that is what's missing).
    fn ssh_auth_of(&mut self, ctx: &egui::Context, b: &Bookmark) -> Result<AuthOptions, ()> {
        let key = b
            .key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .map(key_source);
        let mut auth = match self.auth_for(key.as_ref()) {
            Ok(auth) => auth,
            Err(e) => {
                self.notify(ctx, e);
                if self.vault_status() == Some(VaultStatus::Locked) {
                    self.vault_action(ctx, VaultAction::Unlock);
                }
                return Err(());
            }
        };
        if let Some(order) = b.auth_order.as_deref() {
            let (order, _) = AuthMethod::parse_order(order);
            if !order.is_empty() {
                auth.order = order;
            }
        }
        auth.saved.password = b
            .password_saved
            .then(|| self.secret(&b.id, Secret::Password))
            .flatten();
        // auth_for puts the chosen key first.
        if key.is_some()
            && b.passphrase_saved
            && let (Some(spec), Some(secret)) =
                (auth.keys.first(), self.secret(&b.id, Secret::Passphrase))
        {
            auth.saved.passphrase = Some((spec.clone(), secret));
        }
        Ok(auth)
    }

    /// The jump hosts of `b`, nearest first (T11.2): each name in `b.jump` is another SSH
    /// bookmark (with its own login, and its own jump hosts before it) or `user@host[:port]`
    /// (logged in with the default options). `Err` says which hop is wrong.
    fn jump_hops(&mut self, ctx: &egui::Context, b: &Bookmark) -> Result<Vec<ssh::Hop>, String> {
        let mut hops = Vec::new();
        let mut seen = vec![b.id.clone()];
        self.resolve_jumps(ctx, b.jump.as_deref().unwrap_or(""), &mut seen, &mut hops)?;
        Ok(hops)
    }

    fn resolve_jumps(
        &mut self,
        ctx: &egui::Context,
        spec: &str,
        seen: &mut Vec<String>,
        out: &mut Vec<ssh::Hop>,
    ) -> Result<(), String> {
        const MAX_HOPS: usize = 8;
        for hop in spec.split(',').map(str::trim).filter(|h| !h.is_empty()) {
            if out.len() >= MAX_HOPS {
                return Err(format!("More than {MAX_HOPS} jump hosts"));
            }
            match self
                .find_bookmark(hop)
                .filter(|j| j.kind == BookmarkKind::Ssh)
            {
                Some(j) => {
                    if seen.contains(&j.id) {
                        return Err(format!("Jump host {hop:?} leads back to itself"));
                    }
                    seen.push(j.id.clone());
                    self.resolve_jumps(ctx, j.jump.as_deref().unwrap_or(""), seen, out)?;
                    let auth = self
                        .ssh_auth_of(ctx, &j)
                        .map_err(|()| format!("Jump host {hop:?}: its login is not available"))?;
                    out.push(ssh::Hop {
                        target: ssh_target_of(&j),
                        auth,
                    });
                }
                None => {
                    let target = SshTarget::parse(hop, &ssh::default_user()).map_err(|e| {
                        format!("Jump host {hop:?} is neither an SSH bookmark nor user@host: {e}")
                    })?;
                    let auth = self
                        .auth_for(None)
                        .map_err(|e| format!("Jump host {hop:?}: {e}"))?;
                    out.push(ssh::Hop { target, auth });
                }
            }
        }
        Ok(())
    }

    /// Whether connecting `b` wants a secret from the vault: its own, or a jump host's.
    fn wants_vault(&self, b: &Bookmark) -> bool {
        fn saved(b: &Bookmark) -> bool {
            b.kind != BookmarkKind::Local && (b.password_saved || b.passphrase_saved)
        }
        if saved(b) {
            return true;
        }
        let mut seen = vec![b.id.clone()];
        let mut queue: Vec<String> = jump_names(b);
        while let Some(name) = queue.pop() {
            let Some(j) = self.find_bookmark(&name) else {
                continue;
            };
            if seen.contains(&j.id) || seen.len() > 9 {
                continue;
            }
            if saved(&j) {
                return true;
            }
            seen.push(j.id.clone());
            queue.extend(jump_names(&j));
        }
        false
    }

    /// Opens `b` with whatever secrets the vault has for it now.
    fn open_bookmark(&mut self, ctx: &egui::Context, b: &Bookmark, at: Place) {
        tracing::info!(kind = ?b.kind, "opening bookmark");
        self.placed = None;
        let password = b
            .password_saved
            .then(|| self.secret(&b.id, Secret::Password))
            .flatten();
        match b.kind {
            BookmarkKind::Ssh => {
                let target = ssh_target_of(b);
                let Ok(auth) = self.ssh_auth_of(ctx, b) else {
                    return;
                };
                let jumps = match self.jump_hops(ctx, b) {
                    Ok(jumps) => jumps,
                    Err(e) => {
                        self.notify(ctx, e);
                        return;
                    }
                };
                let remote_session = b
                    .persistent_shell
                    .then(|| self.remote_session_for(&b.id, at));
                let (forwards, bad) = crate::transport::forward::Forward::parse_lines(&b.forwards);
                if let Some((line, why)) = bad.first() {
                    self.notify(
                        ctx,
                        format!("Port forward {line:?} of {} skipped: {why}", b.name),
                    );
                }
                self.open_ssh(
                    ctx,
                    target,
                    auth,
                    at,
                    b.auto_reconnect,
                    remote_session,
                    forwards,
                    jumps,
                );
            }
            BookmarkKind::Telnet => {
                let target = TelnetTarget {
                    host: b.host.trim().to_owned(),
                    port: b.port().unwrap_or(23),
                };
                let login = TelnetLogin {
                    user: b.user.trim().to_owned(),
                    password,
                    user_prompts: telnet::prompt_list(b.login_prompt.as_deref()),
                    password_prompts: telnet::prompt_list(b.password_prompt.as_deref()),
                };
                self.open_telnet(ctx, target, at, b.auto_reconnect, login);
            }
            BookmarkKind::Local => {
                let setting = b
                    .shell
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&self.settings.default_shell);
                let mut profile = shells::for_setting(setting, &self.start_dir());
                if let Some(dir) = b
                    .start_dir
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                {
                    profile.cmd.cwd = Some(std::path::PathBuf::from(dir));
                }
                self.open_local(ctx, profile, at);
            }
        }
        // Opening can fail (a shell that doesn't start).
        if let Some((tab, pane_id)) = self.placed.take() {
            if let Some(pane) = self.pane_mut(tab, pane_id) {
                pane.name = Some(b.name.clone());
                pane.bookmark = Some(b.id.clone());
                // Typing the hook into a tmux shell could land in a running program; tmux
                // keeps OSC 7 to itself anyway.
                pane.follow_cwd =
                    b.kind == BookmarkKind::Ssh && b.follow_cwd && !b.persistent_shell;
            }
            // The bookmark's own tab title (T11.8), for a tab opened by it.
            let title = b
                .tab_title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty());
            if let Some(title) = title
                && matches!(at, Place::Tab(_))
                && let Some(i) = self.workspace.index_of(tab)
            {
                self.workspace.tabs_mut()[i].custom_title = Some(title.to_owned());
            }
            if b.log {
                self.toggle_log(ctx, tab, pane_id);
            }
        }
    }

    /// After the vault opens (unlock, setup, import): what was waiting for it.
    pub(super) fn vault_opened(&mut self, ctx: &egui::Context) {
        let pending = std::mem::take(&mut self.bookmark_pending);
        let live: Option<HashSet<String>> =
            self.bookmarks.as_ref().filter(|s| s.is_loaded()).map(|s| {
                s.contents()
                    .bookmarks
                    .iter()
                    .map(|b| b.id.clone())
                    .collect()
            });
        let mut stored = Vec::new();
        let mut changed = false;
        if let Some(vault) = self.vault.as_mut().and_then(VaultManager::vault_mut) {
            changed |= tidy_vault(vault, &pending.forget, live.as_ref());
            for (bookmark, which, text) in pending.secrets {
                vault.put(&secret_id(&bookmark, which), text);
                stored.push((bookmark, which));
                changed = true;
            }
        }
        if changed {
            self.save_bookmark_secrets(ctx);
        }
        for (id, which) in stored {
            if let Some(mut b) = self.bookmark(&id) {
                match which {
                    Secret::Password => b.password_saved = true,
                    Secret::Passphrase => b.passphrase_saved = true,
                }
                if let Some(sync) = self.bookmarks.as_mut() {
                    sync.apply(Change::Update(b));
                }
            }
        }
        for (id, at) in pending.connects {
            if let Some(b) = self.bookmark(&id) {
                self.open_bookmark(ctx, &b, at);
            }
        }
    }

    /// The vault dialog closed without opening the vault: connect without the secrets, and
    /// say that secrets typed in the editor weren't saved.
    pub(super) fn vault_not_opened(&mut self, ctx: &egui::Context) {
        if self.vault_status() == Some(VaultStatus::Unlocked) || self.bookmark_pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.bookmark_pending);
        // Deletes wait for a later unlock.
        self.bookmark_pending.forget = pending.forget;
        if !pending.secrets.is_empty() {
            self.notify(
                ctx,
                "The password was not saved: the vault stayed locked. Edit the bookmark to try again."
                    .into(),
            );
        }
        for (id, at) in pending.connects {
            // Restored panes wait for a click rather than asking for the password one by one.
            if let Place::Replace {
                tab,
                pane,
                unattended: true,
            } = at
            {
                self.put_to_sleep(tab, pane, "The vault stayed locked.");
                continue;
            }
            if let Some(b) = self.bookmark(&id) {
                self.open_bookmark(ctx, &b, at);
            }
        }
    }

    /// The tab menu's "Save as bookmark": the editor, filled in from the tab.
    pub(super) fn save_tab_as_bookmark(&mut self, ctx: &egui::Context, index: usize) {
        if self.bookmarks.is_none() {
            self.notify(ctx, "Bookmarks need a config folder.".into());
            return;
        }
        let Some(tab) = self.workspace.tabs().get(index) else {
            return;
        };
        let pane = tab.pane();
        if let Some(existing) = pane.bookmark.as_deref().and_then(|id| self.bookmark(id)) {
            self.sidebar.reveal(&existing);
            self.show_sidebar = true;
            self.inform(ctx, format!("\"{}\" is already a bookmark.", existing.name));
            return;
        }
        let name = tab.custom_title.as_deref().or(pane.name.as_deref());
        let draft = bookmark_for(&pane.origin, name);
        let tab = Some((tab.id, tab.panes.focus()));
        self.open_editor(ctx, Editor::new_from(draft), tab);
    }

    fn open_editor(&mut self, ctx: &egui::Context, editor: Editor, tab: Option<(TabId, PaneId)>) {
        self.scan_shells(ctx);
        self.keys.ensure_scanned(ctx);
        // A key kept outside ~/.ssh is listed too, so the picker shows it rather than "not found".
        if let Some(KeySource::File(path)) = editor.key() {
            self.keys.learn_file(ctx, path.clone());
        }
        self.bookmark_editor = Some(EditorState {
            editor,
            tab,
            test: None,
        });
    }

    /// A key file picked with "Browse…" in the editor.
    pub(super) fn editor_key_picked(&mut self, ctx: &egui::Context, path: std::path::PathBuf) {
        self.keys.add_file(ctx, path.clone());
        if let Some(state) = self.bookmark_editor.as_mut() {
            state.editor.set_key(KeySource::File(path));
        }
    }

    pub(super) fn bookmark_editor_dialog(&mut self, ctx: &egui::Context, theme: &Theme) {
        let covered = self.icon_dialog_covers_editor();
        let Some(state) = self.bookmark_editor.as_mut() else {
            return;
        };
        let folders = self
            .bookmarks
            .as_ref()
            .map(|s| s.contents().all_folders())
            .unwrap_or_default();
        let shells: Vec<(String, String)> = self
            .shells
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list
            .as_ref()
            .map(|l| l.iter().map(|p| (p.id.clone(), p.name.clone())).collect())
            .unwrap_or_default();
        let app = bookmark_editor::Context {
            folders: &folders,
            shells: &shells,
            keys: &self.keys,
            vault_open: self.vault.as_ref().map(VaultManager::status)
                == Some(VaultStatus::Unlocked),
            icons: &self.icons,
            covered,
        };
        match bookmark_editor::show(ctx, &mut state.editor, &app, theme) {
            bookmark_editor::Outcome::Open => {}
            bookmark_editor::Outcome::Cancel => self.close_editor(ctx),
            bookmark_editor::Outcome::BrowseKey => self.pick_file(ctx, FilePick::BookmarkKey),
            bookmark_editor::Outcome::ChooseIcon => {
                self.open_icon_dialog(super::icons::IconTarget::Editor);
            }
            bookmark_editor::Outcome::Test(b) => {
                let protocol = match b.kind {
                    BookmarkKind::Telnet => Protocol::Telnet,
                    _ => Protocol::Ssh,
                };
                let port = b.port().unwrap_or(22);
                let (tx, rx) = mpsc::channel();
                let repaint = ctx.clone();
                crate::runtime::handle().spawn(async move {
                    let result = probe::probe(protocol, &b.host, port).await;
                    let _ = tx.send(result);
                    repaint.request_repaint();
                });
                state.editor.test = Some(TestState::Running);
                state.test = Some(rx);
            }
            bookmark_editor::Outcome::Save {
                bookmark,
                is_new,
                password,
                passphrase,
            } => {
                let tab = state.tab;
                let id = bookmark.id.clone();
                self.close_editor(ctx);
                self.save_bookmark(ctx, bookmark, is_new, password, passphrase);
                // "Save as bookmark": the tab is now that bookmark's.
                if let Some(p) = tab.and_then(|(tab, pane)| {
                    self.workspace
                        .tabs_mut()
                        .iter_mut()
                        .find(|t| t.id == tab)?
                        .panes
                        .get_mut(pane)
                }) {
                    p.bookmark = Some(id);
                }
            }
        }
    }

    fn close_editor(&mut self, ctx: &egui::Context) {
        self.bookmark_editor = None;
        if self.icon_dialog_covers_editor() {
            self.icon_dialog = None;
        }
        // Forget the password fields' undo history.
        ctx.memory_mut(|m| m.data.remove_by_type::<egui::text_edit::TextEditState>());
    }

    /// Saves the editor's bookmark and its secrets. Secrets need the vault: when it is locked
    /// (or not set up yet) they wait for the master password.
    fn save_bookmark(
        &mut self,
        ctx: &egui::Context,
        mut bookmark: Bookmark,
        is_new: bool,
        password: SecretEdit,
        passphrase: SecretEdit,
    ) {
        let mut forget = Vec::new();
        let mut store = Vec::new();
        for (edit, which) in [
            (password, Secret::Password),
            (passphrase, Secret::Passphrase),
        ] {
            let flag = match which {
                Secret::Password => &mut bookmark.password_saved,
                Secret::Passphrase => &mut bookmark.passphrase_saved,
            };
            match edit {
                SecretEdit::Keep => {}
                SecretEdit::Forget => {
                    *flag = false;
                    forget.push(secret_id(&bookmark.id, which));
                }
                SecretEdit::Set(text) => store.push((which, text)),
            }
        }
        // A passphrase means nothing without a key.
        if bookmark.key.is_none() {
            store.retain(|(which, _)| *which != Secret::Passphrase);
            if bookmark.passphrase_saved {
                bookmark.passphrase_saved = false;
                forget.push(secret_id(&bookmark.id, Secret::Passphrase));
            }
        }
        // Local shells log in to nothing.
        if bookmark.kind == BookmarkKind::Local {
            store.clear();
            for which in [Secret::Password, Secret::Passphrase] {
                forget.push(secret_id(&bookmark.id, which));
            }
            bookmark.password_saved = false;
            bookmark.passphrase_saved = false;
        }
        let mut need_vault = false;
        let no_vault = self.vault.is_none();
        if !store.is_empty() {
            match self.vault.as_mut().and_then(VaultManager::vault_mut) {
                Some(vault) => {
                    for (which, text) in store {
                        vault.put(&secret_id(&bookmark.id, which), text);
                        match which {
                            Secret::Password => bookmark.password_saved = true,
                            Secret::Passphrase => bookmark.passphrase_saved = true,
                        }
                    }
                    self.save_bookmark_secrets(ctx);
                }
                None if no_vault => {
                    self.notify(
                        ctx,
                        "Passwords can't be saved: there is no config folder.".into(),
                    );
                }
                None => {
                    for (which, text) in store {
                        self.bookmark_pending
                            .secrets
                            .push((bookmark.id.clone(), which, text));
                    }
                    need_vault = true;
                }
            }
        }
        if !forget.is_empty() {
            self.forget_secrets(ctx, forget);
        }
        let Some(sync) = self.bookmarks.as_mut() else {
            return;
        };
        let exists = sync.contents().get(&bookmark.id).is_some();
        let name = bookmark.name.clone();
        self.sidebar.reveal(&bookmark);
        sync.apply(if is_new || !exists {
            Change::Add(bookmark)
        } else {
            Change::Update(bookmark)
        });
        self.show_sidebar = true;
        self.inform(ctx, format!("Saved \"{name}\"."));
        if need_vault {
            let action = match self.vault_status() {
                Some(VaultStatus::Absent) => VaultAction::Setup,
                _ => VaultAction::Unlock,
            };
            self.vault_action(ctx, action);
        }
    }
}

/// The SSH address of bookmark `b` (the Windows user name when it names none).
fn ssh_target_of(b: &Bookmark) -> SshTarget {
    let user = match b.user.trim() {
        "" => ssh::default_user(),
        u => u.to_owned(),
    };
    SshTarget {
        user,
        host: b.host.trim().to_owned(),
        port: b.port().unwrap_or(22),
    }
}

/// The names in a bookmark's `jump`, nearest first.
fn jump_names(b: &Bookmark) -> Vec<String> {
    b.jump
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::shells::ShellPrefs;

    #[test]
    fn tabs_become_bookmarks() {
        let ssh = Origin::Ssh(SshTarget {
            user: "root".into(),
            host: "pve".into(),
            port: 2222,
        });
        let b = bookmark_for(&ssh, None);
        assert_eq!(
            (
                b.kind,
                b.name.as_str(),
                b.host.as_str(),
                b.user.as_str(),
                b.port
            ),
            (
                BookmarkKind::Ssh,
                "root@pve:2222",
                "pve",
                "root",
                Some(2222)
            )
        );
        let telnet = Origin::Telnet(TelnetTarget {
            host: "switch".into(),
            port: 23,
        });
        let b = bookmark_for(&telnet, Some("Core switch"));
        assert_eq!((b.name.as_str(), b.port), ("Core switch", None));
        let profile = shells::for_setting("cmd", &ShellPrefs::default());
        let b = bookmark_for(&Origin::Local(profile.clone()), None);
        assert_eq!(
            (b.kind, b.shell.as_deref()),
            (BookmarkKind::Local, Some(profile.id.as_str()))
        );
        assert!(b.problems().is_empty());
    }

    /// Deleting a bookmark deletes its secrets (checked in the decrypted vault), and the
    /// password is in no file of the config folder.
    #[test]
    fn deleted_bookmarks_lose_their_secrets() {
        use crate::config::bookmarks::BookmarkStore;
        use crate::vault::{KdfParams, Seal};
        const PASSWORD: &str = "T5.5-test-password-9f3a";
        const MASTER: &str = "master password for the test";
        let dir = tempfile::tempdir().unwrap();
        let vault_path = dir.path().join("vault.bin");
        let cheap = KdfParams {
            m_kib: 8 * 1024,
            t: 1,
            p: 1,
        };
        let mut vault = Vault::create(&vault_path, Seal::None, MASTER, cheap).unwrap();
        let (mut store, _) = BookmarkStore::load(&dir.path().join("bookmarks.toml")).unwrap();
        let mut ids = Vec::new();
        for name in ["kept", "deleted here", "deleted elsewhere"] {
            let mut b = Bookmark::new(BookmarkKind::Telnet, name);
            b.host = "switch".into();
            b.password_saved = true;
            vault.put(
                &secret_id(&b.id, Secret::Password),
                Zeroizing::new(PASSWORD.into()),
            );
            ids.push(b.id.clone());
            store.apply(&Change::Add(b));
        }
        vault.put(
            "ssh-key/work",
            Zeroizing::new("not a bookmark secret".into()),
        );
        store.save().unwrap();
        vault.save().unwrap();

        // Deleted in this window: its ids are forgotten. Deleted elsewhere: tidied at unlock.
        let doomed = removed_by(&Change::Remove(ids[1].clone()), store.contents())
            .iter()
            .map(|b| secret_id(&b.id, Secret::Password))
            .collect::<Vec<_>>();
        store.apply(&Change::Remove(ids[1].clone()));
        store.apply(&Change::Remove(ids[2].clone()));
        let live: HashSet<String> = store.bookmarks().iter().map(|b| b.id.clone()).collect();
        assert!(tidy_vault(&mut vault, &doomed, Some(&live)));
        store.save().unwrap();
        vault.save().unwrap();

        let reopened = Vault::open(&vault_path, Seal::None, MASTER).unwrap();
        let mut left: Vec<&str> = reopened.ids().collect();
        left.sort_unstable();
        let mut want = vec![
            secret_id(&ids[0], Secret::Password),
            "ssh-key/work".to_owned(),
        ];
        want.sort();
        assert_eq!(left, want);

        // Not in bookmarks.toml, the vault file, or anything else there.
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            assert!(
                !bytes
                    .windows(PASSWORD.len())
                    .any(|w| w == PASSWORD.as_bytes())
            );
        }
        // Nor in what would be logged.
        let login = TelnetLogin {
            user: "admin".into(),
            password: Some(Arc::new(Zeroizing::new(PASSWORD.into()))),
            ..Default::default()
        };
        assert!(!format!("{login:?}").contains(PASSWORD));
    }

    #[test]
    fn deletes_find_their_bookmarks() {
        let mut c = Contents::default();
        for (name, folder) in [("a", "Lab"), ("b", "Lab/Sub"), ("c", "Other")] {
            let mut b = Bookmark::new(BookmarkKind::Ssh, name);
            b.folder = folder.into();
            c.add(b);
        }
        let names = |list: Vec<&Bookmark>| list.iter().map(|b| b.name.clone()).collect::<Vec<_>>();
        assert_eq!(
            names(removed_by(&Change::RemoveFolder("Lab".into()), &c)),
            ["a", "b"]
        );
        let id = c.bookmarks[2].id.clone();
        assert_eq!(names(removed_by(&Change::Remove(id), &c)), ["c"]);
        assert!(removed_by(&Change::AddFolder("x".into()), &c).is_empty());
    }
}
