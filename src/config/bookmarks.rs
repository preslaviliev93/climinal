//! Saved connections: `bookmarks.toml` in the config folder.
//!
//! A bookmark is a saved connection (SSH, Telnet or a local shell); folders are implicit, from
//! each bookmark's `/`-separated `folder` path. Passwords and passphrases never live here: they
//! go in the encrypted vault, keyed by the bookmark's id.
//!
//! Saving is safe against other writers (a second climinal window, a hand edit): under a lock
//! file, the store re-reads the file and merges its own changes into what is there now (by id),
//! then replaces the file atomically. Two windows adding, editing and deleting different
//! bookmarks both keep their changes; for the same bookmark, the last save wins; a delete wins
//! over an edit.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The file format version written to `bookmarks.toml`.
const FORMAT_VERSION: u32 = 1;
/// How long a save waits for another writer to finish.
const LOCK_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BookmarkKind {
    Ssh,
    Telnet,
    Local,
}

impl BookmarkKind {
    pub fn default_port(self) -> Option<u16> {
        match self {
            Self::Ssh => Some(22),
            Self::Telnet => Some(23),
            Self::Local => None,
        }
    }
}

/// How files are transferred for an SSH bookmark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transfer {
    /// SFTP, or SCP when the server has no SFTP subsystem.
    #[default]
    Auto,
    Sftp,
    Scp,
}

impl Transfer {
    fn is_auto(&self) -> bool {
        *self == Self::Auto
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    /// Stable across renames and moves; the vault keys saved passwords by it.
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// `/`-separated folder path; empty = top level.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub folder: String,
    pub kind: BookmarkKind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
    /// None = the kind's default (22 for SSH, 23 for Telnet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// Telnet auto-login: how the device's login prompt ends (`|` between alternatives);
    /// None = `login:`, `username:`, `user name:`, `user:`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_prompt: Option<String>,
    /// Telnet auto-login: how the password prompt ends; None = `password:`, `passcode:`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_prompt: Option<String>,
    /// SSH login order (`agent key password`); None = the `ssh_auth_order` setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_order: Option<String>,
    /// SSH key: a key file path, or `vault:<name>` for a key in the vault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// A password is saved in the vault for it (SSH login, or Telnet auto-login). Only this
    /// flag is here, so a locked vault can be unlocked before connecting.
    #[serde(default, skip_serializing_if = "is_false")]
    pub password_saved: bool,
    /// The SSH key's passphrase is saved in the vault.
    #[serde(default, skip_serializing_if = "is_false")]
    pub passphrase_saved: bool,
    /// Local bookmarks: the shell, as in the `default_shell` setting (`pwsh`, `wsl:Ubuntu`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Local bookmarks: the folder the shell starts in; None = the `start_directory` setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Transfer::is_auto")]
    pub transfer: Transfer,
    /// The file panel follows the shell's folder (OSC 7).
    #[serde(default, skip_serializing_if = "is_false")]
    pub follow_cwd: bool,
    /// Attach to a tmux/screen session after logging in.
    #[serde(default, skip_serializing_if = "is_false")]
    pub persistent_shell: bool,
    /// None = the `ssh_auto_reconnect` setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_reconnect: Option<bool>,
    /// `phosphor:<name>` or `file:<name in icons/>`; None = the kind's icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// `#rrggbb`; None = the theme's text colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_color: Option<String>,
    /// Listed on the start page.
    #[serde(default, skip_serializing_if = "is_false")]
    pub favourite: bool,
    /// SSH port forwards, one per line in OpenSSH's form: `L 8080:localhost:80`,
    /// `R 2222:localhost:22`, `D 1080` (see `transport::forward::Forward::parse`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forwards: Vec<String>,
    /// SSH jump hosts (ProxyJump, T11.2): the name of another SSH bookmark or
    /// `user@host[:port]`, several separated by commas, nearest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump: Option<String>,
    /// Log the session to a file from the start (T11.4).
    #[serde(default, skip_serializing_if = "is_false")]
    pub log: bool,
    /// The tab's title when opened from this bookmark (T11.8); None = the bookmark's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_title: Option<String>,
    /// `#rrggbb`: a colour mark on the tab (T11.8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_color: Option<String>,
    /// Keys this version doesn't know (written by a newer climinal), kept as they are.
    #[serde(flatten)]
    pub extra: toml::Table,
}

impl Bookmark {
    /// A new bookmark with a fresh id.
    pub fn new(kind: BookmarkKind, name: impl Into<String>) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
            folder: String::new(),
            kind,
            host: String::new(),
            port: None,
            user: String::new(),
            auth_order: None,
            key: None,
            password_saved: false,
            passphrase_saved: false,
            login_prompt: None,
            password_prompt: None,
            shell: None,
            start_dir: None,
            transfer: Transfer::Auto,
            follow_cwd: false,
            persistent_shell: false,
            auto_reconnect: None,
            icon: None,
            icon_color: None,
            favourite: false,
            forwards: Vec::new(),
            jump: None,
            log: false,
            tab_title: None,
            tab_color: None,
            extra: toml::Table::new(),
        }
    }

    /// The port to connect to.
    pub fn port(&self) -> Option<u16> {
        self.port.or(self.kind.default_port())
    }

    /// What is wrong with it, for the editor; empty when it can be saved.
    #[allow(dead_code)] // the bookmark editor (T5.3)
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.name.trim().is_empty() {
            problems.push("Give it a name".to_owned());
        }
        match self.kind {
            BookmarkKind::Ssh | BookmarkKind::Telnet => {
                let host = self.host.trim();
                if host.is_empty() {
                    problems.push("Enter a host".to_owned());
                } else if host.chars().any(char::is_whitespace) {
                    problems.push("A host can't contain spaces".to_owned());
                }
                if self.port == Some(0) {
                    problems.push("The port must be 1–65535".to_owned());
                }
            }
            BookmarkKind::Local => {}
        }
        problems
    }
}

/// A secret kept in the vault for a bookmark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Secret {
    Password,
    Passphrase,
}

/// The vault id of a bookmark's secret: `bookmark/<id>/password`.
pub fn secret_id(bookmark: &str, secret: Secret) -> String {
    let what = match secret {
        Secret::Password => "password",
        Secret::Passphrase => "passphrase",
    };
    format!("{SECRET_PREFIX}{bookmark}/{what}")
}

/// Vault ids of bookmark secrets start with this.
pub const SECRET_PREFIX: &str = "bookmark/";

/// The bookmark id in a vault id made by [`secret_id`].
pub fn secret_owner(vault_id: &str) -> Option<&str> {
    vault_id.strip_prefix(SECRET_PREFIX)?.split('/').next()
}

/// A random (version 4) UUID.
pub fn new_id() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        // No OS randomness is all but impossible; time and a counter still give unique ids.
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        b[..8].copy_from_slice(&(t as u64).to_le_bytes());
        b[8..].copy_from_slice(&COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// `" Production // Web/ "` → `"Production/Web"`.
pub fn normalize_folder(folder: &str) -> String {
    folder
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// Is `folder` the folder `prefix` or inside it?
pub fn in_folder(folder: &str, prefix: &str) -> bool {
    prefix.is_empty()
        || folder == prefix
        || (folder.len() > prefix.len()
            && folder.starts_with(prefix)
            && folder.as_bytes()[prefix.len()] == b'/')
}

/// `folder` moved from under `from` to under `to` (`from` must contain it).
fn reparent(folder: &str, from: &str, to: &str) -> String {
    let rest = &folder[from.len()..];
    normalize_folder(&format!("{to}{rest}"))
}

/// The last part of a folder path: `a/b/c` → `c`.
pub fn folder_name(folder: &str) -> &str {
    folder.rsplit('/').next().unwrap_or(folder)
}

/// The parent of a folder path: `a/b/c` → `a/b`, `a` → ``.
pub fn folder_parent(folder: &str) -> &str {
    folder.rsplit_once('/').map_or("", |(p, _)| p)
}

/// A folder's own icon (`[folder_icons."a/b"]` in the file).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderIcon {
    /// `phosphor:<name>` or `file:<name in icons/>`; None = the folder icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// `#rrggbb`; None = the theme's accent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl FolderIcon {
    pub fn is_default(&self) -> bool {
        self.icon.is_none() && self.color.is_none()
    }
}

/// Everything `bookmarks.toml` holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Contents {
    pub bookmarks: Vec<Bookmark>,
    /// Folders made with "New folder", so they exist before anything is put in them; sorted.
    /// Folders that hold bookmarks need no entry.
    pub folders: Vec<String>,
    /// Folders with an icon of their own, by path.
    pub folder_icons: BTreeMap<String, FolderIcon>,
}

/// One edit, applied the same way to the UI's copy and to the saved store.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Add(Bookmark),
    Update(Bookmark),
    Remove(String),
    AddFolder(String),
    /// Removes the folder, its subfolders and every bookmark in them.
    RemoveFolder(String),
    /// Renames or moves a folder (`a/b` → `c/b`), with everything in it.
    MoveFolder {
        from: String,
        to: String,
    },
    /// Sets a folder's icon (the default one removes it).
    FolderIcon {
        folder: String,
        icon: FolderIcon,
    },
}

impl Contents {
    pub fn get(&self, id: &str) -> Option<&Bookmark> {
        self.bookmarks.iter().find(|b| b.id == id)
    }

    /// Adds a bookmark (a fresh id if it has none or one already in use); returns its id.
    pub fn add(&mut self, mut bookmark: Bookmark) -> String {
        if bookmark.id.trim().is_empty() || self.get(&bookmark.id).is_some() {
            bookmark.id = new_id();
        }
        bookmark.folder = normalize_folder(&bookmark.folder);
        let id = bookmark.id.clone();
        self.bookmarks.push(bookmark);
        id
    }

    /// Replaces the bookmark with the same id; false if there is none.
    pub fn update(&mut self, mut bookmark: Bookmark) -> bool {
        bookmark.folder = normalize_folder(&bookmark.folder);
        match self.bookmarks.iter_mut().find(|b| b.id == bookmark.id) {
            Some(slot) => {
                *slot = bookmark;
                true
            }
            None => false,
        }
    }

    pub fn remove(&mut self, id: &str) -> Option<Bookmark> {
        let i = self.bookmarks.iter().position(|b| b.id == id)?;
        Some(self.bookmarks.remove(i))
    }

    pub fn add_folder(&mut self, folder: &str) {
        let folder = normalize_folder(folder);
        if !folder.is_empty() && !self.folders.contains(&folder) {
            self.folders.push(folder);
            self.folders.sort();
        }
    }

    /// Removes a folder with its subfolders and bookmarks; returns the bookmarks removed.
    pub fn remove_folder(&mut self, folder: &str) -> Vec<Bookmark> {
        let folder = normalize_folder(folder);
        if folder.is_empty() {
            return Vec::new();
        }
        self.folders.retain(|f| !in_folder(f, &folder));
        self.folder_icons.retain(|f, _| !in_folder(f, &folder));
        let (gone, kept) = std::mem::take(&mut self.bookmarks)
            .into_iter()
            .partition(|b| in_folder(&b.folder, &folder));
        self.bookmarks = kept;
        gone
    }

    /// Renames or moves `from` (and everything in it) to `to`. False when there is nothing to
    /// do or it would put a folder inside itself.
    pub fn move_folder(&mut self, from: &str, to: &str) -> bool {
        let (from, to) = (normalize_folder(from), normalize_folder(to));
        if from.is_empty() || to.is_empty() || from == to || in_folder(&to, &from) {
            return false;
        }
        let mut moved = false;
        for b in &mut self.bookmarks {
            if in_folder(&b.folder, &from) {
                b.folder = reparent(&b.folder, &from, &to);
                moved = true;
            }
        }
        let mut folders = Vec::with_capacity(self.folders.len());
        for f in std::mem::take(&mut self.folders) {
            if in_folder(&f, &from) {
                folders.push(reparent(&f, &from, &to));
                moved = true;
            } else {
                folders.push(f);
            }
        }
        self.folders = folders;
        if !moved {
            return false;
        }
        let icons = std::mem::take(&mut self.folder_icons);
        self.folder_icons = icons
            .into_iter()
            .map(|(f, icon)| match in_folder(&f, &from) {
                true => (reparent(&f, &from, &to), icon),
                false => (f, icon),
            })
            .collect();
        // The folder it left stays visible, even if this emptied it.
        let parent = folder_parent(&from).to_owned();
        self.add_folder(&parent);
        self.folders.sort();
        self.folders.dedup();
        true
    }

    pub fn apply(&mut self, change: &Change) {
        match change {
            Change::Add(b) => {
                self.add(b.clone());
            }
            Change::Update(b) => {
                self.update(b.clone());
            }
            Change::Remove(id) => {
                self.remove(id);
            }
            Change::AddFolder(f) => self.add_folder(f),
            Change::RemoveFolder(f) => {
                self.remove_folder(f);
            }
            Change::MoveFolder { from, to } => {
                self.move_folder(from, to);
            }
            Change::FolderIcon { folder, icon } => self.set_folder_icon(folder, icon.clone()),
        }
    }

    pub fn set_folder_icon(&mut self, folder: &str, icon: FolderIcon) {
        let folder = normalize_folder(folder);
        if folder.is_empty() {
            return;
        }
        if icon.is_default() {
            self.folder_icons.remove(&folder);
        } else {
            self.folder_icons.insert(folder, icon);
        }
    }

    /// Every folder, parents included (`a/b` gives `a` and `a/b`), sorted.
    pub fn all_folders(&self) -> Vec<String> {
        let mut all = BTreeSet::new();
        let paths = self
            .bookmarks
            .iter()
            .map(|b| b.folder.as_str())
            .chain(self.folders.iter().map(String::as_str));
        for folder in paths {
            let mut path = String::new();
            for part in folder.split('/').filter(|p| !p.is_empty()) {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(part);
                all.insert(path.clone());
            }
        }
        all.into_iter().collect()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct BookmarkFile {
    #[serde(default)]
    version: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    folders: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    folder_icons: BTreeMap<String, FolderIcon>,
    #[serde(default, rename = "bookmark")]
    bookmarks: Vec<Bookmark>,
}

fn parse(text: &str) -> Result<Contents, toml::de::Error> {
    let file = toml::from_str::<BookmarkFile>(text)?;
    Ok(Contents {
        bookmarks: file.bookmarks,
        folders: file.folders,
        folder_icons: file.folder_icons,
    })
}

fn serialize(contents: &Contents) -> Result<String> {
    let file = BookmarkFile {
        version: FORMAT_VERSION,
        folders: contents.folders.clone(),
        folder_icons: contents.folder_icons.clone(),
        bookmarks: contents.bookmarks.clone(),
    };
    toml::to_string_pretty(&file).context("cannot serialize bookmarks")
}

/// Gives missing and repeated ids fresh ones and tidies folders; true if anything changed.
fn repair(contents: &mut Contents) -> bool {
    let mut seen = HashSet::new();
    let mut changed = false;
    for b in &mut contents.bookmarks {
        if b.id.trim().is_empty() || !seen.insert(b.id.clone()) {
            b.id = new_id();
            seen.insert(b.id.clone());
            changed = true;
        }
        let folder = normalize_folder(&b.folder);
        if folder != b.folder {
            b.folder = folder;
            changed = true;
        }
    }
    let mut folders: Vec<String> = contents
        .folders
        .iter()
        .map(|f| normalize_folder(f))
        .filter(|f| !f.is_empty())
        .collect();
    folders.sort();
    folders.dedup();
    if folders != contents.folders {
        contents.folders = folders;
        changed = true;
    }
    let icons: BTreeMap<String, FolderIcon> = contents
        .folder_icons
        .iter()
        .map(|(f, icon)| (normalize_folder(f), icon.clone()))
        .filter(|(f, icon)| !f.is_empty() && !icon.is_default())
        .collect();
    if icons != contents.folder_icons {
        contents.folder_icons = icons;
        changed = true;
    }
    changed
}

/// Puts our changes (`ours` relative to `base`) into what is on disk now (`theirs`).
fn merge(base: &Contents, ours: &Contents, theirs: &Contents) -> Contents {
    Contents {
        bookmarks: merge_bookmarks(&base.bookmarks, &ours.bookmarks, &theirs.bookmarks),
        folders: merge_folders(&base.folders, &ours.folders, &theirs.folders),
        folder_icons: merge_map(&base.folder_icons, &ours.folder_icons, &theirs.folder_icons),
    }
}

/// Per key: ours where we changed it (set, changed or removed) since `base`, else theirs.
fn merge_map<V: Clone + PartialEq>(
    base: &BTreeMap<String, V>,
    ours: &BTreeMap<String, V>,
    theirs: &BTreeMap<String, V>,
) -> BTreeMap<String, V> {
    let keys: BTreeSet<&String> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .collect();
    keys.into_iter()
        .filter_map(|k| {
            let ours_v = ours.get(k);
            let pick = if ours_v != base.get(k) {
                ours_v
            } else {
                theirs.get(k)
            };
            pick.map(|v| (k.clone(), v.clone()))
        })
        .collect()
}

fn merge_bookmarks(base: &[Bookmark], ours: &[Bookmark], theirs: &[Bookmark]) -> Vec<Bookmark> {
    let index = |list: &[Bookmark]| -> HashMap<String, Bookmark> {
        list.iter().map(|b| (b.id.clone(), b.clone())).collect()
    };
    let (base, mine) = (index(base), index(ours));
    let mut merged = Vec::with_capacity(theirs.len().max(ours.len()));
    let mut placed = HashSet::new();
    for t in theirs {
        let we_changed = |m: &Bookmark| base.get(&t.id) != Some(m);
        match (mine.get(&t.id), base.contains_key(&t.id)) {
            // Ours if we changed it, else theirs (which may have changed it).
            (Some(m), _) => merged.push(if we_changed(m) { m.clone() } else { t.clone() }),
            // We deleted it: the delete wins.
            (None, true) => {}
            // Added elsewhere.
            (None, false) => merged.push(t.clone()),
        }
        placed.insert(t.id.clone());
    }
    for m in ours {
        // Added by us. (One we had but that is gone from disk was deleted there: it stays gone.)
        if !placed.contains(&m.id) && !base.contains_key(&m.id) {
            merged.push(m.clone());
        }
    }
    merged
}

/// Theirs, minus the folders we removed, plus the ones we added.
fn merge_folders(base: &[String], ours: &[String], theirs: &[String]) -> Vec<String> {
    let mut merged: BTreeSet<&String> = theirs
        .iter()
        .filter(|f| !(base.contains(f) && !ours.contains(f)))
        .collect();
    merged.extend(ours.iter().filter(|f| !base.contains(f)));
    merged.into_iter().cloned().collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadOutcome {
    Loaded,
    /// No file yet: no bookmarks.
    Missing,
    /// The file was invalid: it was moved aside (kept for the user) and the list starts empty.
    MovedAsideInvalid(PathBuf),
}

/// Bookmarks in memory, plus what the file held when last read or written (to merge with
/// changes made elsewhere).
#[derive(Debug)]
pub struct BookmarkStore {
    path: PathBuf,
    base: Contents,
    items: Contents,
}

impl BookmarkStore {
    /// Loads `path`. A missing file is an empty list; an invalid one is moved aside to
    /// `bookmarks.toml.invalid-<time>` so nothing is lost, and the list starts empty.
    pub fn load(path: &Path) -> Result<(Self, LoadOutcome)> {
        let _lock = lock(path)?;
        let (mut items, outcome) = match read(path)? {
            Read::Missing => (Contents::default(), LoadOutcome::Missing),
            Read::Parsed(items) => (items, LoadOutcome::Loaded),
            Read::Invalid(e) => {
                let aside = move_aside(path)?;
                tracing::warn!(error = %e, moved_to = %aside.display(), "invalid bookmarks.toml, moved aside");
                (Contents::default(), LoadOutcome::MovedAsideInvalid(aside))
            }
        };
        // Ids are how merges and the vault find bookmarks: fix them on disk at once.
        if repair(&mut items) {
            super::write_atomic(path, serialize(&items)?.as_bytes())?;
        }
        let store = Self {
            path: path.to_owned(),
            base: items.clone(),
            items,
        };
        Ok((store, outcome))
    }

    pub fn contents(&self) -> &Contents {
        &self.items
    }

    pub fn bookmarks(&self) -> &[Bookmark] {
        &self.items.bookmarks
    }

    pub fn apply(&mut self, change: &Change) {
        self.items.apply(change);
    }

    /// Unsaved changes.
    pub fn is_dirty(&self) -> bool {
        self.items != self.base
    }

    /// Writes the bookmarks, merged with whatever another writer saved since we last read.
    pub fn save(&mut self) -> Result<()> {
        let _lock = lock(&self.path)?;
        let theirs = self.read_theirs()?;
        let mut merged = merge(&self.base, &self.items, &theirs);
        repair(&mut merged);
        super::write_atomic(&self.path, serialize(&merged)?.as_bytes())?;
        self.base = merged.clone();
        self.items = merged;
        Ok(())
    }

    /// Picks up changes saved elsewhere, keeping our unsaved ones on top.
    pub fn reload(&mut self) -> Result<()> {
        let theirs = {
            let _lock = lock(&self.path)?;
            self.read_theirs()?
        };
        self.items = merge(&self.base, &self.items, &theirs);
        self.base = theirs;
        Ok(())
    }

    /// The file as it is now. An invalid file is moved aside (and counts as empty), so a
    /// broken hand edit is kept for the user rather than overwritten.
    fn read_theirs(&self) -> Result<Contents> {
        Ok(match read(&self.path)? {
            Read::Missing => Contents::default(),
            Read::Parsed(mut items) => {
                repair(&mut items);
                items
            }
            Read::Invalid(e) => {
                let aside = move_aside(&self.path)?;
                tracing::warn!(error = %e, moved_to = %aside.display(), "bookmarks.toml became invalid, moved aside");
                Contents::default()
            }
        })
    }
}

/// Shortcuts for the tests (the app edits through [`Change`]s).
#[cfg(test)]
impl BookmarkStore {
    fn get(&self, id: &str) -> Option<&Bookmark> {
        self.items.get(id)
    }

    fn add(&mut self, bookmark: Bookmark) -> String {
        self.items.add(bookmark)
    }

    fn update(&mut self, bookmark: Bookmark) -> bool {
        self.items.update(bookmark)
    }

    fn remove(&mut self, id: &str) -> Option<Bookmark> {
        self.items.remove(id)
    }

    fn folders(&self) -> Vec<String> {
        self.items.all_folders()
    }
}

enum Read {
    Missing,
    Parsed(Contents),
    Invalid(String),
}

fn read(path: &Path) -> Result<Read> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(match parse(&text) {
            Ok(items) => Read::Parsed(items),
            Err(e) => Read::Invalid(e.to_string()),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Read::Missing),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Ok(Read::Invalid(e.to_string())),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// Renames an invalid file to `<name>.invalid-<unix time>` (never replacing an earlier one).
fn move_aside(path: &Path) -> Result<PathBuf> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "bookmarks.toml".into());
    let mut n = 0;
    let aside = loop {
        let suffix = if n == 0 {
            format!("invalid-{secs}")
        } else {
            format!("invalid-{secs}-{n}")
        };
        let candidate = path.with_file_name(format!("{name}.{suffix}"));
        if !candidate.exists() {
            break candidate;
        }
        n += 1;
    };
    std::fs::rename(path, &aside)
        .with_context(|| format!("cannot move {} aside", path.display()))?;
    Ok(aside)
}

/// An exclusive lock on `<file>.lock` (Windows sharing mode 0: other opens fail until it is
/// closed, also when the process dies). Waits up to [`LOCK_WAIT`] for another writer.
fn lock(path: &Path) -> Result<std::fs::File> {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let lock_path = PathBuf::from(name);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
        match options.open(&lock_path) {
            Ok(file) => return Ok(file),
            Err(e) if Instant::now() < deadline => {
                tracing::trace!(error = %e, "bookmarks are being saved elsewhere, waiting");
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("{} is busy (another climinal saving?)", lock_path.display())
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssh(name: &str, host: &str) -> Bookmark {
        let mut b = Bookmark::new(BookmarkKind::Ssh, name);
        b.host = host.into();
        b
    }

    const SAMPLE: &str = r##"version = 1

[[bookmark]]
id = "6f1c0c2e-1111-4a2b-8c3d-000000000001"
name = "web-1"
folder = "Production/Web"
kind = "ssh"
host = "10.0.0.5"
port = 2222
user = "deploy"
auth_order = "key password"
key = "vault:deploy-key"
password_saved = true
passphrase_saved = true
transfer = "scp"
follow_cwd = true
persistent_shell = true
auto_reconnect = false
icon = "phosphor:hard-drives"
icon_color = "#5ec8ff"
forwards = ["L 8080:localhost:80", "D 1080"]
jump = "bastion, ops@10.0.0.1:2200"
log = true
tab_title = "prod web"
tab_color = "#e5484d"
added_by_a_newer_version = "kept"

[[bookmark]]
id = "6f1c0c2e-1111-4a2b-8c3d-000000000002"
name = "core-switch"
folder = "Network"
kind = "telnet"
host = "192.168.1.2"

[[bookmark]]
id = "6f1c0c2e-1111-4a2b-8c3d-000000000003"
name = "Ubuntu (WSL)"
kind = "local"
shell = "wsl:Ubuntu"
start_dir = 'C:\work'
"##;

    #[test]
    fn round_trip_is_identical() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookmarks.toml");
        std::fs::write(&path, SAMPLE).unwrap();
        let (mut store, outcome) = BookmarkStore::load(&path).unwrap();
        assert_eq!(outcome, LoadOutcome::Loaded);
        let loaded = store.bookmarks().to_vec();
        assert_eq!(loaded.len(), 3);
        let web = &loaded[0];
        assert_eq!(
            (web.port(), web.transfer, web.auto_reconnect),
            (Some(2222), Transfer::Scp, Some(false))
        );
        assert_eq!(web.key.as_deref(), Some("vault:deploy-key"));
        assert!(web.password_saved && web.passphrase_saved);
        assert_eq!(web.forwards, ["L 8080:localhost:80", "D 1080"]);
        assert!(loaded[1].forwards.is_empty());
        assert_eq!(web.jump.as_deref(), Some("bastion, ops@10.0.0.1:2200"));
        assert_eq!(loaded[1].jump, None);
        assert!(web.log && !loaded[1].log);
        assert_eq!(web.tab_title.as_deref(), Some("prod web"));
        assert_eq!(web.tab_color.as_deref(), Some("#e5484d"));
        assert_eq!((&loaded[1].tab_title, &loaded[1].tab_color), (&None, &None));
        assert_eq!(loaded[2].start_dir.as_deref(), Some(r"C:\work"));
        assert_eq!(
            secret_id(&web.id, Secret::Password),
            format!("bookmark/{}/password", web.id)
        );
        assert_eq!(
            secret_owner(&secret_id(&web.id, Secret::Passphrase)),
            Some(web.id.as_str())
        );
        assert_eq!(secret_owner("ssh-key/x"), None);
        assert_eq!(
            web.extra
                .get("added_by_a_newer_version")
                .and_then(|v| v.as_str()),
            Some("kept")
        );
        assert_eq!(loaded[1].port(), Some(23));
        assert_eq!(loaded[2].port(), None);

        store.save().unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        let (mut again, _) = BookmarkStore::load(&path).unwrap();
        assert_eq!(again.bookmarks(), &loaded[..]);
        again.save().unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            first,
            "saving is stable"
        );
        // Nothing secret-looking and no default noise in the file.
        assert!(!first.contains("password ="));
        assert!(!first.contains("transfer = \"auto\""));
    }

    #[test]
    fn missing_file_is_empty_and_save_creates_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("bookmarks.toml");
        let (mut store, outcome) = BookmarkStore::load(&path).unwrap();
        assert_eq!(outcome, LoadOutcome::Missing);
        assert!(store.bookmarks().is_empty());
        let id = store.add(ssh("a", "h"));
        assert!(store.is_dirty());
        store.save().unwrap();
        assert!(!store.is_dirty());
        let (loaded, _) = BookmarkStore::load(&path).unwrap();
        assert_eq!(loaded.get(&id).unwrap().host, "h");
    }

    #[test]
    fn invalid_file_is_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookmarks.toml");
        std::fs::write(&path, "[[bookmark]\nname = ").unwrap();
        let (store, outcome) = BookmarkStore::load(&path).unwrap();
        assert!(store.bookmarks().is_empty());
        let LoadOutcome::MovedAsideInvalid(aside) = outcome else {
            panic!("{outcome:?}")
        };
        assert_eq!(
            std::fs::read_to_string(aside).unwrap(),
            "[[bookmark]\nname = "
        );
        assert!(!path.exists());
    }

    #[test]
    fn missing_and_repeated_ids_are_fixed_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookmarks.toml");
        std::fs::write(
            &path,
            "[[bookmark]]\nname = \"a\"\nkind = \"local\"\nfolder = \" x // y/ \"\n\
             [[bookmark]]\nid = \"same\"\nname = \"b\"\nkind = \"local\"\n\
             [[bookmark]]\nid = \"same\"\nname = \"c\"\nkind = \"local\"\n",
        )
        .unwrap();
        let (store, _) = BookmarkStore::load(&path).unwrap();
        let ids: HashSet<_> = store.bookmarks().iter().map(|b| b.id.clone()).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.iter().all(|id| !id.is_empty()));
        assert_eq!(store.bookmarks()[0].folder, "x/y");
        // Written back at once, so every window sees the same ids.
        let (other, _) = BookmarkStore::load(&path).unwrap();
        assert_eq!(other.bookmarks(), store.bookmarks());
    }

    /// Two windows editing the same file: each keeps the other's changes.
    #[test]
    fn concurrent_edits_merge() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookmarks.toml");
        let (mut setup, _) = BookmarkStore::load(&path).unwrap();
        let keep = setup.add(ssh("keep", "k"));
        let edit = setup.add(ssh("edit-me", "e"));
        let gone = setup.add(ssh("delete-me", "d"));
        setup.save().unwrap();

        let (mut a, _) = BookmarkStore::load(&path).unwrap();
        let (mut b, _) = BookmarkStore::load(&path).unwrap();
        let a_new = a.add(ssh("from-a", "a"));
        let mut edited = a.get(&edit).unwrap().clone();
        edited.host = "edited-by-a".into();
        a.update(edited);
        let b_new = b.add(ssh("from-b", "b"));
        b.remove(&gone);
        a.save().unwrap();
        b.save().unwrap();

        let (result, _) = BookmarkStore::load(&path).unwrap();
        let names: Vec<_> = result.bookmarks().iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["keep", "edit-me", "from-a", "from-b"]);
        assert_eq!(result.get(&edit).unwrap().host, "edited-by-a");
        assert!(result.get(&keep).is_some() && result.get(&a_new).is_some());
        assert!(result.get(&b_new).is_some() && result.get(&gone).is_none());
        // b now holds the merged list too.
        assert_eq!(b.bookmarks(), result.bookmarks());

        // A stale window that deleted something: the delete wins over an edit elsewhere.
        let mut stale = a;
        stale.remove(&keep);
        let mut c = BookmarkStore::load(&path).unwrap().0;
        let mut k = c.get(&keep).unwrap().clone();
        k.user = "changed".into();
        c.update(k);
        c.save().unwrap();
        stale.save().unwrap();
        assert!(BookmarkStore::load(&path).unwrap().0.get(&keep).is_none());
    }

    /// Many writers at once (threads standing in for windows): the file always parses and no
    /// addition is lost.
    #[test]
    fn simultaneous_saves_never_corrupt_or_lose() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookmarks.toml");
        let threads: Vec<_> = (0..6)
            .map(|t| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let (mut store, _) = BookmarkStore::load(&path).unwrap();
                    for i in 0..15 {
                        store.add(ssh(&format!("t{t}-{i}"), "h"));
                        store.save().unwrap();
                        let text = std::fs::read_to_string(&path).unwrap();
                        parse(&text).expect("the file always parses");
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let (store, outcome) = BookmarkStore::load(&path).unwrap();
        assert_eq!(outcome, LoadOutcome::Loaded);
        assert_eq!(store.bookmarks().len(), 6 * 15);
    }

    #[test]
    fn reload_keeps_unsaved_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookmarks.toml");
        let (mut a, _) = BookmarkStore::load(&path).unwrap();
        let (mut b, _) = BookmarkStore::load(&path).unwrap();
        b.add(ssh("saved-elsewhere", "x"));
        b.save().unwrap();
        a.add(ssh("unsaved-here", "y"));
        a.reload().unwrap();
        let names: Vec<_> = a.bookmarks().iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["saved-elsewhere", "unsaved-here"]);
        assert!(a.is_dirty());
    }

    #[test]
    fn folder_operations() {
        let mut c = Contents::default();
        for (name, folder) in [
            ("w1", "Prod/Web"),
            ("w2", "Prod/Web/Old"),
            ("db", "Prod/DB"),
            ("n", "Net"),
        ] {
            let mut b = ssh(name, "h");
            b.folder = folder.into();
            c.add(b);
        }
        c.add_folder(" Empty// ");
        c.add_folder("Empty");
        assert_eq!(c.folders, ["Empty"]);
        assert!(c.all_folders().contains(&"Empty".to_owned()));

        // Renaming a folder carries its subfolders and bookmarks; Prodx is not inside Prod.
        assert!(c.move_folder("Prod/Web", "Live"));
        let folder = |c: &Contents, n: &str| {
            c.bookmarks
                .iter()
                .find(|b| b.name == n)
                .unwrap()
                .folder
                .clone()
        };
        assert_eq!(
            (folder(&c, "w1"), folder(&c, "w2")),
            ("Live".into(), "Live/Old".into())
        );
        assert_eq!(folder(&c, "db"), "Prod/DB");
        assert!(!c.move_folder("Live", "Live/Old/x"), "never into itself");
        assert!(!c.move_folder("Nope", "Other"));
        assert!(in_folder("Prod/DB", "Prod") && !in_folder("Prodx", "Prod") && in_folder("x", ""));

        // Moving the only subfolder out keeps the parent visible.
        assert!(c.move_folder("Prod/DB", "DB"));
        assert!(c.all_folders().contains(&"Prod".to_owned()));

        let gone = c.remove_folder("Live");
        assert_eq!(gone.len(), 2);
        assert!(c.all_folders().iter().all(|f| !f.starts_with("Live")));
        assert_eq!(
            (
                folder_name("a/b/c"),
                folder_parent("a/b/c"),
                folder_parent("a")
            ),
            ("c", "a/b", "")
        );
    }

    #[test]
    fn empty_folders_are_saved_and_merged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookmarks.toml");
        let (mut a, _) = BookmarkStore::load(&path).unwrap();
        a.apply(&Change::AddFolder("Kept".into()));
        a.apply(&Change::AddFolder("Dropped".into()));
        a.save().unwrap();
        let (mut b, _) = BookmarkStore::load(&path).unwrap();
        assert_eq!(b.contents().folders, ["Dropped", "Kept"]);
        // a removes one folder while b adds another: both happen.
        a.apply(&Change::RemoveFolder("Dropped".into()));
        b.apply(&Change::AddFolder("New".into()));
        b.save().unwrap();
        a.save().unwrap();
        let (c, _) = BookmarkStore::load(&path).unwrap();
        assert_eq!(c.contents().folders, ["Kept", "New"]);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("version = 1"), "{text}");
    }

    #[test]
    fn folder_icons_follow_their_folders() {
        let icon = |name: &str| FolderIcon {
            icon: Some(format!("phosphor:{name}")),
            color: Some("#ff8800".into()),
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookmarks.toml");
        let (mut a, _) = BookmarkStore::load(&path).unwrap();
        let mut b1 = Bookmark::new(BookmarkKind::Ssh, "web");
        b1.host = "h".into();
        b1.folder = "Lab/Web".into();
        a.apply(&Change::Add(b1));
        a.apply(&Change::FolderIcon {
            folder: "Lab/Web".into(),
            icon: icon("globe"),
        });
        a.apply(&Change::FolderIcon {
            folder: " Lab ".into(),
            icon: icon("flask"),
        });
        a.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("phosphor:globe"), "{text}");
        let (mut b, _) = BookmarkStore::load(&path).unwrap();
        assert_eq!(b.contents().folder_icons.len(), 2);
        assert_eq!(b.contents().folder_icons["Lab"], icon("flask"));

        // A rename carries the icons along; a delete drops them.
        b.apply(&Change::MoveFolder {
            from: "Lab".into(),
            to: "Test".into(),
        });
        let keys: Vec<_> = b.contents().folder_icons.keys().cloned().collect();
        assert_eq!(keys, ["Test", "Test/Web"]);
        b.apply(&Change::RemoveFolder("Test/Web".into()));
        let keys: Vec<_> = b.contents().folder_icons.keys().cloned().collect();
        assert_eq!(keys, ["Test"]);
        // Setting the default removes the entry.
        b.apply(&Change::FolderIcon {
            folder: "Test".into(),
            icon: FolderIcon::default(),
        });
        assert!(b.contents().folder_icons.is_empty());

        // Two writers: a changes one folder's icon, c sets another; both are kept.
        let (mut c, _) = BookmarkStore::load(&path).unwrap();
        a.apply(&Change::FolderIcon {
            folder: "Lab".into(),
            icon: icon("cube"),
        });
        c.apply(&Change::FolderIcon {
            folder: "Other".into(),
            icon: icon("star"),
        });
        c.save().unwrap();
        a.save().unwrap();
        let (d, _) = BookmarkStore::load(&path).unwrap();
        let icons = &d.contents().folder_icons;
        assert_eq!(icons["Lab"], icon("cube"));
        assert_eq!(icons["Other"], icon("star"));
        assert_eq!(icons["Lab/Web"], icon("globe"));
    }

    #[test]
    fn folders_and_helpers() {
        let mut s = BookmarkStore {
            path: PathBuf::new(),
            base: Contents::default(),
            items: Contents::default(),
        };
        for f in ["Production/Web", "Production/DB", "Network", ""] {
            let mut b = ssh("x", "h");
            b.folder = f.into();
            s.add(b);
        }
        assert_eq!(
            s.folders(),
            ["Network", "Production", "Production/DB", "Production/Web"]
        );
        assert_eq!(normalize_folder(r" a \ b//c/ "), "a/b/c");
        let id = new_id();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert_ne!(id, new_id());
        assert!(ssh("", "").problems().len() == 2);
        assert!(ssh("n", "h").problems().is_empty());
        assert!(
            Bookmark::new(BookmarkKind::Local, "pwsh")
                .problems()
                .is_empty()
        );
    }
}
