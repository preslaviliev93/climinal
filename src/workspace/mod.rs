//! The workspace: the open tabs and which one is active.
//!
//! Each tab holds a tree of panes (split screen), each pane a session. Keeping sessions (M7)
//! persists the workspace.

pub mod broadcast;
pub mod panes;
pub mod saved;

use std::sync::atomic::{AtomicU64, Ordering};

pub use panes::{Close, PaneId, Panes, Side};

use crate::terminal::{Session, SessionState};
use crate::transport::shells::{ShellKind, ShellProfile};
use crate::transport::ssh::SshTarget;
use crate::transport::telnet::TelnetTarget;

/// Stable identity of a tab: survives reordering (egui ids, drag state, rename).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TabId(pub u64);

impl TabId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// What a tab was started from, so it can be duplicated (and later restored).
#[derive(Debug, Clone)]
pub enum Origin {
    Local(ShellProfile),
    Ssh(SshTarget),
    Telnet(TelnetTarget),
}

/// Icon for SSH sessions.
pub const SSH_ICON: &str = egui_phosphor::regular::HARD_DRIVES;
/// Icon for Telnet sessions.
pub const TELNET_ICON: &str = egui_phosphor::regular::PLUGS_CONNECTED;

/// Shown as a small dot on the tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabState {
    Connecting,
    Running,
    Disconnected,
    Exited,
    Error,
}

/// One terminal in a tab: a session and what it was started from.
pub struct Pane {
    pub session: Session,
    pub origin: Origin,
    /// Phosphor glyph for the pane (and its tab while it has the focus).
    pub icon: &'static str,
    /// The bookmark's name when opened from one; otherwise the program's title is shown.
    pub name: Option<String>,
    /// The id of the bookmark it was opened from.
    pub bookmark: Option<String>,
    /// Persistent shell (T7.2): the tmux/screen session on the server its shell runs in.
    pub remote_session: Option<String>,
    /// The file panel follows the shell's folder (bookmark option, T8.3): the shell is sent a
    /// prompt hook that reports it (OSC 7) after each login.
    pub follow_cwd: bool,
    /// The login (`Session::connects`) the hook was sent for.
    pub hooked: u32,
    /// Waiting to be connected (restored workspace): why, shown on a "Click to connect" card.
    /// The session is an idle stand-in meanwhile.
    pub dormant: Option<String>,
    /// Connected without the user asking (restored workspace): a question from the session
    /// (password, host key) puts the pane back to sleep instead of popping up. Cleared once the
    /// session runs.
    pub unattended: bool,
    /// The session's `output_seq` the tab bar last saw (an activity dot marks newer output).
    pub seen_output: u64,
}

impl Pane {
    pub fn new(session: Session, origin: Origin, icon: &'static str) -> Self {
        Self {
            session,
            origin,
            icon,
            name: None,
            bookmark: None,
            remote_session: None,
            follow_cwd: false,
            hooked: 0,
            dormant: None,
            unattended: false,
            seen_output: 0,
        }
    }

    pub fn title(&self) -> &str {
        self.name.as_deref().unwrap_or_else(|| self.session.title())
    }

    pub fn state(&self) -> TabState {
        if self.dormant.is_some() {
            return TabState::Disconnected;
        }
        match self.session.state {
            SessionState::Connecting => TabState::Connecting,
            SessionState::Running => TabState::Running,
            SessionState::Disconnected { .. } => TabState::Disconnected,
            SessionState::Exited(_) => TabState::Exited,
            SessionState::Error(_) => TabState::Error,
        }
    }
}

/// A tab: its panes, and what the tab itself shows.
pub struct Tab<P = Pane> {
    pub id: TabId,
    pub panes: Panes<P>,
    /// Set by the user (rename); otherwise the focused pane's title is shown.
    pub custom_title: Option<String>,
    /// A program rang the bell while the tab was in the background.
    pub bell: bool,
    /// A pane printed output while the tab was in the background.
    pub activity: bool,
}

impl<P> Tab<P> {
    pub fn new(pane: P) -> Self {
        Self::with_panes(Panes::new(pane))
    }

    pub fn with_panes(panes: Panes<P>) -> Self {
        Self {
            id: TabId::next(),
            panes,
            custom_title: None,
            bell: false,
            activity: false,
        }
    }

    /// The focused pane.
    pub fn pane(&self) -> &P {
        self.panes.focused()
    }

    #[cfg(test)]
    pub fn pane_mut(&mut self) -> &mut P {
        self.panes.focused_mut()
    }
}

impl Tab {
    pub fn title(&self) -> &str {
        self.custom_title
            .as_deref()
            .unwrap_or_else(|| self.pane().title())
    }

    pub fn state(&self) -> TabState {
        self.pane().state()
    }

    /// Whether one of its panes shows this session.
    pub fn has_session(&self, id: crate::terminal::SessionId) -> bool {
        self.panes.iter().any(|(_, p)| p.session.id == id)
    }
}

/// Icon for a kind of local shell.
pub fn shell_icon(kind: ShellKind) -> &'static str {
    use egui_phosphor::regular as icons;
    match kind {
        ShellKind::Wsl | ShellKind::Busybox => icons::LINUX_LOGO,
        ShellKind::GitBash => icons::GIT_BRANCH,
        ShellKind::Pwsh | ShellKind::WindowsPowerShell => icons::TERMINAL_WINDOW,
        ShellKind::Cmd | ShellKind::Custom => icons::TERMINAL,
    }
}

/// The open tabs, in display order, and the active one.
pub struct Workspace<T = Tab> {
    tabs: Vec<T>,
    active: usize,
}

impl<T> Default for Workspace<T> {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
        }
    }
}

impl<T> Workspace<T> {
    pub fn tabs(&self) -> &[T] {
        &self.tabs
    }

    pub fn tabs_mut(&mut self) -> &mut [T] {
        &mut self.tabs
    }

    pub fn active_index(&self) -> Option<usize> {
        (!self.tabs.is_empty()).then_some(self.active)
    }

    pub fn active(&self) -> Option<&T> {
        self.tabs.get(self.active)
    }

    pub fn active_mut(&mut self) -> Option<&mut T> {
        self.tabs.get_mut(self.active)
    }

    /// Inserts `tab` at `index` (clamped; `None` = at the end) and makes it active.
    pub fn insert(&mut self, index: Option<usize>, tab: T) -> usize {
        let i = index.unwrap_or(self.tabs.len()).min(self.tabs.len());
        self.tabs.insert(i, tab);
        self.active = i;
        i
    }

    pub fn select(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.active = index;
        }
    }

    /// Selects the next (`+1`) or previous (`-1`) tab, wrapping around.
    pub fn cycle(&mut self, step: isize) {
        let n = self.tabs.len() as isize;
        if n > 0 {
            self.active = (self.active as isize + step).rem_euclid(n) as usize;
        }
    }

    /// Removes the tab at `index`. The active tab stays the same, or (if it was the one closed)
    /// its right neighbour becomes active, or the left one if it was last.
    pub fn remove(&mut self, index: usize) -> Option<T> {
        if index >= self.tabs.len() {
            return None;
        }
        let tab = self.tabs.remove(index);
        if index < self.active || (index == self.active && self.active == self.tabs.len()) {
            self.active = self.active.saturating_sub(1);
        }
        Some(tab)
    }

    /// Moves the tab at `from` to `to`; the active tab stays active wherever it ends up.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        let n = self.tabs.len();
        if from >= n || to >= n || from == to {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = if self.active == from {
            to
        } else if from < self.active && to >= self.active {
            self.active - 1
        } else if from > self.active && to <= self.active {
            self.active + 1
        } else {
            self.active
        };
    }
}

/// What closing a pane did.
#[derive(Debug, PartialEq)]
pub enum PaneClosed<P> {
    /// The pane is gone; the rest of its tab stays.
    Pane(P),
    /// It was the tab's last pane: the tab is gone.
    Tab(Tab<P>),
    NotFound,
}

impl<P> std::fmt::Debug for Tab<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tab")
            .field("id", &self.id)
            .field("panes", &self.panes.len())
            .finish()
    }
}

impl<P> PartialEq for Tab<P> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl<P> Workspace<Tab<P>> {
    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// Closes one pane of a tab; closing the last one closes the tab.
    pub fn close_pane(&mut self, tab: TabId, pane: PaneId) -> PaneClosed<P> {
        let Some(i) = self.index_of(tab) else {
            return PaneClosed::NotFound;
        };
        match self.tabs[i].panes.close(pane) {
            Close::Closed(p) => PaneClosed::Pane(p),
            Close::LastPane => match self.remove(i) {
                Some(t) => PaneClosed::Tab(t),
                None => PaneClosed::NotFound,
            },
            Close::NotFound => PaneClosed::NotFound,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(n: usize) -> Workspace<char> {
        let mut w = Workspace::default();
        for i in 0..n {
            w.insert(None, (b'a' + i as u8) as char);
        }
        w
    }

    fn order(w: &Workspace<char>) -> String {
        w.tabs().iter().collect()
    }

    #[test]
    fn closing_keeps_a_sensible_active_tab() {
        let mut w = ws(4); // abcd, d active
        assert_eq!(w.active(), Some(&'d'));
        w.select(1);
        assert_eq!(w.remove(3), Some('d')); // closing another tab keeps b
        assert_eq!(w.active(), Some(&'b'));
        w.remove(0); // a closed left of the active one
        assert_eq!((order(&w).as_str(), w.active()), ("bc", Some(&'b')));
        w.remove(0); // the active one: its right neighbour takes over
        assert_eq!(w.active(), Some(&'c'));
        w.insert(None, 'x');
        w.remove(1); // the active, last one: the left neighbour
        assert_eq!(w.active(), Some(&'c'));
        w.remove(0);
        assert!(w.tabs().is_empty() && w.active().is_none() && w.active_index().is_none());
        assert_eq!(w.remove(0), None);
    }

    #[test]
    fn moving_keeps_the_active_tab() {
        let mut w = ws(5); // abcde
        w.select(2); // c
        w.move_tab(0, 4);
        assert_eq!((order(&w).as_str(), w.active()), ("bcdea", Some(&'c')));
        w.move_tab(4, 0);
        assert_eq!((order(&w).as_str(), w.active()), ("abcde", Some(&'c')));
        w.move_tab(2, 3);
        assert_eq!((order(&w).as_str(), w.active()), ("abdce", Some(&'c')));
        w.move_tab(9, 0);
        assert_eq!(order(&w), "abdce");
    }

    #[test]
    fn closing_the_last_pane_closes_the_tab() {
        let mut w: Workspace<Tab<char>> = Workspace::default();
        w.insert(None, Tab::new('a'));
        let second = Tab::new('x');
        let (tab, x) = (second.id, second.panes.focus());
        w.insert(None, second);
        let y = w.tabs_mut()[1].panes.split(x, Side::Right, 'y');
        assert_eq!(w.close_pane(tab, x), PaneClosed::Pane('x'));
        assert_eq!(w.tabs().len(), 2);
        assert_eq!(*w.tabs()[1].pane(), 'y');
        assert_eq!(w.close_pane(tab, x), PaneClosed::NotFound);
        match w.close_pane(tab, y) {
            PaneClosed::Tab(t) => assert_eq!((t.id, *t.pane()), (tab, 'y')),
            other => panic!("the tab should close, got {other:?}"),
        }
        assert_eq!(w.tabs().len(), 1);
        assert_eq!(w.active().map(|t| *t.pane()), Some('a'));
        assert_eq!(w.close_pane(tab, y), PaneClosed::NotFound);
    }

    #[test]
    fn insert_and_cycle() {
        let mut w = ws(3);
        assert_eq!(w.insert(Some(1), 'x'), 1);
        assert_eq!((order(&w).as_str(), w.active()), ("axbc", Some(&'x')));
        w.cycle(1);
        assert_eq!(w.active(), Some(&'b'));
        w.cycle(3);
        assert_eq!(w.active(), Some(&'x'));
        w.cycle(-2);
        assert_eq!(w.active(), Some(&'c'));
    }
}
