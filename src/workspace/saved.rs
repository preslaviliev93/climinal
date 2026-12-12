//! `workspace.toml`: the tabs and panes of the last run, so the next start can reopen them
//! (T7.1). It holds what each pane was opened from (bookmark id, shell, server), never a
//! secret: passwords come from the vault when the panes reconnect.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::panes::Tree;
use super::{Origin, Pane, Tab};
use crate::transport::shells::{self, ShellPrefs};
use crate::transport::ssh::SshTarget;
use crate::transport::telnet::TelnetTarget;

/// Bumped when the format changes in a way that needs migration.
pub const WORKSPACE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedWorkspace {
    #[serde(default)]
    pub version: u32,
    /// The active tab's index.
    #[serde(default)]
    pub active: usize,
    #[serde(default, rename = "tab")]
    pub tabs: Vec<SavedTab>,
    /// The file panel's last folder per bookmark id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub file_paths: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    /// The name the user gave the tab, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The focused pane's place in screen order.
    #[serde(default)]
    pub focus: usize,
    pub layout: Tree<SavedPane>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaneKind {
    Local,
    Ssh,
    Telnet,
}

/// What a pane was opened from. With a bookmark id the bookmark wins (it may have changed
/// since); the rest is the fallback when it is gone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedPane {
    pub kind: PaneKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmark: Option<String>,
    /// The bookmark's name, shown until the bookmarks are loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Local: the shell (`default_shell`-style id) and the folder it started in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// SSH and Telnet: the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Persistent shell: the tmux/screen session to attach to again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_session: Option<String>,
}

impl SavedPane {
    pub fn of(pane: &Pane) -> Self {
        let mut saved = Self {
            kind: PaneKind::Local,
            bookmark: pane.bookmark.clone(),
            name: pane.name.clone(),
            shell: None,
            cwd: None,
            host: None,
            port: None,
            user: None,
            remote_session: pane.remote_session.clone(),
        };
        match &pane.origin {
            Origin::Local(profile) => {
                saved.shell = Some(profile.id.clone());
                saved.cwd = profile.cmd.cwd.clone();
            }
            Origin::Ssh(t) => {
                saved.kind = PaneKind::Ssh;
                saved.host = Some(t.host.clone());
                saved.port = Some(t.port);
                saved.user = Some(t.user.clone());
            }
            Origin::Telnet(t) => {
                saved.kind = PaneKind::Telnet;
                saved.host = Some(t.host.clone());
                saved.port = Some(t.port);
            }
        }
        saved
    }

    /// What to open again. `None` for a server pane without a host (a hand-edited file).
    pub fn origin(&self, start: &ShellPrefs) -> Option<Origin> {
        let host = self
            .host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(str::to_owned);
        Some(match self.kind {
            PaneKind::Local => {
                let mut profile =
                    shells::for_setting(self.shell.as_deref().unwrap_or_default(), start);
                if let Some(dir) = &self.cwd {
                    profile.cmd.cwd = Some(dir.clone());
                }
                Origin::Local(profile)
            }
            PaneKind::Ssh => Origin::Ssh(SshTarget {
                user: self
                    .user
                    .clone()
                    .filter(|u| !u.trim().is_empty())
                    .unwrap_or_else(crate::transport::ssh::default_user),
                host: host?,
                port: self.port.unwrap_or(22),
            }),
            PaneKind::Telnet => Origin::Telnet(TelnetTarget {
                host: host?,
                port: self.port.unwrap_or(23),
            }),
        })
    }
}

impl SavedWorkspace {
    pub fn of(tabs: &[Tab], active: Option<usize>) -> Self {
        Self {
            version: WORKSPACE_VERSION,
            active: active.unwrap_or(0),
            tabs: tabs
                .iter()
                .map(|t| {
                    let (layout, focus) = t.panes.to_tree(|_, p| SavedPane::of(p));
                    SavedTab {
                        title: t.custom_title.clone(),
                        focus,
                        layout,
                    }
                })
                .collect(),
            file_paths: BTreeMap::new(),
        }
    }

    pub fn to_toml(&self) -> String {
        // Plain data: serialising it cannot fail.
        toml::to_string(self).unwrap_or_default()
    }

    /// The saved workspace, `None` if there is none yet.
    pub fn load(path: &Path) -> Result<Option<Self>> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        toml::from_str(&text)
            .map(Some)
            .with_context(|| format!("cannot parse {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::Side;
    use crate::workspace::panes::Layout;

    fn pane(kind: PaneKind) -> SavedPane {
        SavedPane {
            kind,
            bookmark: None,
            name: None,
            shell: None,
            cwd: None,
            host: None,
            port: None,
            user: None,
            remote_session: None,
        }
    }

    #[test]
    fn a_workspace_file_reads_back_the_same() {
        let ssh = SavedPane {
            bookmark: Some("0001".into()),
            name: Some("WSL sshd".into()),
            host: Some("127.0.0.1".into()),
            port: Some(2022),
            user: Some("me".into()),
            remote_session: Some("climinal-0001".into()),
            ..pane(PaneKind::Ssh)
        };
        let local = SavedPane {
            shell: Some("busybox".into()),
            cwd: Some(PathBuf::from(r"C:\Users\me")),
            ..pane(PaneKind::Local)
        };
        let saved = SavedWorkspace {
            version: WORKSPACE_VERSION,
            active: 1,
            file_paths: [("0001".to_owned(), "/var/log".to_owned())].into(),
            tabs: vec![
                SavedTab {
                    title: Some("logs".into()),
                    focus: 0,
                    layout: Tree::Pane(local.clone()),
                },
                SavedTab {
                    title: None,
                    focus: 1,
                    layout: Tree::Split {
                        layout: Layout::Row,
                        ratio: 0.25,
                        a: Box::new(Tree::Pane(ssh)),
                        b: Box::new(Tree::Pane(local)),
                    },
                },
            ],
        };
        let text = saved.to_toml();
        assert!(!text.contains("password"), "{text}");
        let back: SavedWorkspace = toml::from_str(&text).unwrap();
        assert_eq!(back, saved);
        // Files from a later version with fields this one doesn't know still load.
        let newer = text.replace("version = 1", "version = 9\nzoomed = true");
        assert!(toml::from_str::<SavedWorkspace>(&newer).is_ok());
    }

    #[test]
    fn a_missing_file_is_no_workspace_and_a_broken_one_an_error() {
        let dir = std::env::temp_dir().join(format!("climinal-ws-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("workspace.toml");
        assert!(SavedWorkspace::load(&path).unwrap().is_none());
        std::fs::write(&path, "tab = 3").unwrap();
        assert!(SavedWorkspace::load(&path).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn panes_remember_what_they_were_opened_from() {
        use crate::terminal::{Session, SessionOptions};
        use crate::transport::TermSize;
        let opts = SessionOptions {
            size: TermSize::new(80, 24),
            scrollback: 10,
            osc52_clipboard: false,
            repaint: None,
        };
        let start = ShellPrefs::default();
        let target = SshTarget {
            user: "me".into(),
            host: "example.org".into(),
            port: 2222,
        };
        let mut ssh = Pane::new(
            Session::idle("x", opts.clone()),
            Origin::Ssh(target.clone()),
            "",
        );
        ssh.bookmark = Some("b1".into());
        let mut tab = Tab::new(ssh);
        let first = tab.panes.focus();
        let telnet = TelnetTarget {
            host: "router".into(),
            port: 23,
        };
        tab.panes.split(
            first,
            Side::Down,
            Pane::new(Session::idle("y", opts), Origin::Telnet(telnet.clone()), ""),
        );
        let saved = SavedWorkspace::of(std::slice::from_ref(&tab), Some(0));
        let t = &saved.tabs[0];
        assert_eq!(t.focus, 1);
        let Tree::Split { layout, a, b, .. } = &t.layout else {
            panic!("{:?}", t.layout)
        };
        assert_eq!(*layout, Layout::Column);
        let (Tree::Pane(a), Tree::Pane(b)) = (&**a, &**b) else {
            panic!()
        };
        assert_eq!(a.bookmark.as_deref(), Some("b1"));
        assert!(matches!(a.origin(&start), Some(Origin::Ssh(t)) if t == target));
        assert!(matches!(b.origin(&start), Some(Origin::Telnet(t)) if t == telnet));
        // Without a host there is nothing to connect to.
        assert!(pane(PaneKind::Ssh).origin(&start).is_none());
    }
}
