//! The recent connections (`recent.toml`): what was opened lately, for the start page. Each
//! entry names its target (and the bookmark it came from, if any). Never a secret: a bookmark's
//! saved password stays in the vault, and a quick connect's is typed again.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::bookmarks::{Bookmark, BookmarkKind};

/// How many entries the list keeps.
pub const MAX_ENTRIES: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentEntry {
    pub kind: BookmarkKind,
    /// The bookmark it was opened from (its id), if it still exists it is opened again as such.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmark: Option<String>,
    /// What the row shows: the bookmark's name, else `user@host`, else the shell's name.
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// The `default_shell` setting value for a local shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// When it was opened, seconds since the Unix epoch.
    pub opened: u64,
}

impl RecentEntry {
    pub fn from_bookmark(b: &Bookmark) -> Self {
        Self {
            kind: b.kind,
            bookmark: Some(b.id.clone()),
            name: b.name.clone(),
            host: b.host.trim().to_owned(),
            port: b.port,
            user: b.user.trim().to_owned(),
            shell: b.shell.clone(),
            opened: now(),
        }
    }

    /// A quick connect over SSH; the row shows `user@host[:port]`.
    pub fn ssh(user: &str, host: &str, port: u16) -> Self {
        let mut e = Self {
            kind: BookmarkKind::Ssh,
            bookmark: None,
            name: String::new(),
            host: host.to_owned(),
            port: Some(port),
            user: user.to_owned(),
            shell: None,
            opened: now(),
        };
        e.name = e.address();
        e
    }

    /// A quick connect over Telnet; the row shows `host[:port]`.
    pub fn telnet(host: &str, port: u16) -> Self {
        let mut e = Self {
            kind: BookmarkKind::Telnet,
            bookmark: None,
            name: String::new(),
            host: host.to_owned(),
            port: Some(port),
            user: String::new(),
            shell: None,
            opened: now(),
        };
        e.name = e.address();
        e
    }

    pub fn shell(id: &str, name: &str) -> Self {
        Self {
            kind: BookmarkKind::Local,
            bookmark: None,
            name: name.to_owned(),
            host: String::new(),
            port: None,
            user: String::new(),
            shell: Some(id.to_owned()),
            opened: now(),
        }
    }

    /// Two entries open the same thing (so the newer replaces the older).
    fn same_target(&self, other: &Self) -> bool {
        if self.bookmark.is_some() || other.bookmark.is_some() {
            return self.bookmark == other.bookmark;
        }
        self.kind == other.kind
            && self.host.eq_ignore_ascii_case(&other.host)
            && self.port == other.port
            && self.user == other.user
            && self.shell == other.shell
    }

    /// `user@host:port` for a remote entry (the port only when it isn't the usual one), the
    /// shell's id for a local one.
    pub fn address(&self) -> String {
        match self.kind {
            BookmarkKind::Local => self.shell.clone().unwrap_or_default(),
            kind => {
                let mut s = String::new();
                if !self.user.is_empty() {
                    s.push_str(&self.user);
                    s.push('@');
                }
                s.push_str(&self.host);
                if let Some(p) = self.port.filter(|p| Some(*p) != kind.default_port()) {
                    s.push(':');
                    s.push_str(&p.to_string());
                }
                s
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    #[serde(default, rename = "recent")]
    pub entries: Vec<RecentEntry>,
}

impl Recent {
    /// Reads the file; an absent file is an empty list, a broken one too (it is only a
    /// convenience, so it is rebuilt rather than reported).
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
                tracing::warn!("recent.toml not readable, starting over: {e}");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).context("serialising the recent list")?;
        super::write_atomic(path, text.as_bytes()).context("writing recent.toml")
    }

    /// Puts `entry` first, dropping an older entry for the same target and anything past
    /// `MAX_ENTRIES`.
    pub fn push(&mut self, entry: RecentEntry) {
        self.entries.retain(|e| !e.same_target(&entry));
        self.entries.insert(0, entry);
        self.entries.truncate(MAX_ENTRIES);
    }

    /// Drops the entries that pointed at a bookmark that is gone.
    pub fn forget_bookmark(&mut self, id: &str) {
        self.entries.retain(|e| e.bookmark.as_deref() != Some(id));
    }
}

/// Seconds since the Unix epoch.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// "just now", "5 min ago", "3 h ago", "yesterday", "4 days ago", "3 weeks ago", "2 months ago".
pub fn relative(now: u64, then: u64) -> String {
    let secs = now.saturating_sub(then);
    let mins = secs / 60;
    let hours = mins / 60;
    let days = hours / 24;
    match () {
        _ if secs < 60 => "just now".into(),
        _ if mins < 60 => format!("{mins} min ago"),
        _ if hours < 24 => format!("{hours} h ago"),
        _ if days == 1 => "yesterday".into(),
        _ if days < 7 => format!("{days} days ago"),
        _ if days < 30 => match days / 7 {
            1 => "a week ago".into(),
            w => format!("{w} weeks ago"),
        },
        _ if days < 365 => match days / 30 {
            1 => "a month ago".into(),
            m => format!("{m} months ago"),
        },
        _ => "over a year ago".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_first_without_duplicates_and_capped() {
        let mut r = Recent::default();
        for i in 0..20u16 {
            r.push(RecentEntry::ssh("me", &format!("host{i}"), 22));
        }
        assert_eq!(r.entries.len(), MAX_ENTRIES);
        assert_eq!(r.entries[0].host, "host19");
        r.push(RecentEntry::ssh("me", "HOST19", 22));
        assert_eq!(
            r.entries.len(),
            MAX_ENTRIES,
            "same target, case ignored, replaces"
        );
        assert_eq!(r.entries[0].host, "HOST19");
        r.push(RecentEntry::ssh("me", "host19", 2222));
        assert_eq!(r.entries[0].port, Some(2222));
        assert_eq!(
            r.entries[1].host, "HOST19",
            "another port is another target"
        );
    }

    #[test]
    fn a_bookmark_entry_is_matched_by_its_id_only() {
        let mut b = Bookmark::new(BookmarkKind::Ssh, "prod");
        b.id = "abc".into();
        b.host = "h".into();
        b.user = "u".into();
        let mut r = Recent::default();
        r.push(RecentEntry::from_bookmark(&b));
        r.push(RecentEntry::ssh("u", "h", 22));
        assert_eq!(r.entries.len(), 2);
        b.name = "production".into();
        r.push(RecentEntry::from_bookmark(&b));
        assert_eq!(r.entries.len(), 2);
        assert_eq!(r.entries[0].name, "production");
        r.forget_bookmark("abc");
        assert_eq!(r.entries.len(), 1);
    }

    #[test]
    fn round_trips_through_toml_without_secrets() {
        let mut r = Recent::default();
        r.push(RecentEntry::ssh("root", "box", 22));
        r.push(RecentEntry::telnet("sw1", 2323));
        r.push(RecentEntry::shell("pwsh", "PowerShell 7"));
        let dir = std::env::temp_dir().join(format!("climinal-recent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("recent.toml");
        r.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("password"), "{text}");
        assert_eq!(Recent::load(&path), r);
        std::fs::write(&path, "recent = 5").unwrap();
        assert_eq!(
            Recent::load(&path),
            Recent::default(),
            "a broken file starts over"
        );
        assert_eq!(Recent::load(&dir.join("missing.toml")), Recent::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn addresses_hide_the_usual_port() {
        assert_eq!(RecentEntry::ssh("u", "h", 22).address(), "u@h");
        assert_eq!(RecentEntry::ssh("u", "h", 2022).address(), "u@h:2022");
        assert_eq!(RecentEntry::ssh("u", "h", 2022).name, "u@h:2022");
        assert_eq!(RecentEntry::telnet("h", 23).address(), "h");
        assert_eq!(RecentEntry::telnet("h", 2323).address(), "h:2323");
        assert_eq!(RecentEntry::shell("cmd", "Command Prompt").address(), "cmd");
    }

    #[test]
    fn relative_times_read_naturally() {
        let n = 100_000_000;
        assert_eq!(relative(n, n - 5), "just now");
        assert_eq!(relative(n, n - 300), "5 min ago");
        assert_eq!(relative(n, n - 3 * 3600), "3 h ago");
        assert_eq!(relative(n, n - 30 * 3600), "yesterday");
        assert_eq!(relative(n, n - 4 * 86400), "4 days ago");
        assert_eq!(relative(n, n - 10 * 86400), "a week ago");
        assert_eq!(relative(n, n - 20 * 86400), "2 weeks ago");
        assert_eq!(relative(n, n - 40 * 86400), "a month ago");
        assert_eq!(relative(n, n - 100 * 86400), "3 months ago");
        assert_eq!(relative(n, n - 400 * 86400), "over a year ago");
        assert_eq!(relative(5, 10), "just now", "a clock that went back");
    }
}
