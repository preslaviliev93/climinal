//! `settings.toml`: user preferences. Every field has a default, so a partial file is fine.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Bumped when the format changes in a way that needs migration.
pub const SETTINGS_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub config_version: u32,
    /// Theme preset name: aurora-dark (default) | aurora-light | sunset-dark | sunset-light |
    /// orchid-dark | orchid-light | glass-dark | glass-light | solid-dark | solid-light, or a
    /// theme file's name.
    pub theme: String,
    /// Window backdrop: auto | acrylic | mica | none.
    pub backdrop: String,
    /// What the glass shows: colors (the theme's own scene, the same on any wallpaper) |
    /// desktop (whatever is behind the window). Glass themes only.
    pub behind_glass: String,
    /// How dense the glass tint is over the desktop: 1.0 = as the theme draws it, 0.0 = clear,
    /// 2.0 = twice as dense. Glass themes only.
    pub glass_intensity: f32,
    /// How opaque the terminal background is, 0.0 to 1.0; unset = the theme's own.
    pub terminal_opacity: Option<f32>,
    /// pwsh | powershell | cmd | busybox | gitbash | wsl:<distro> | <path>
    pub default_shell: String,
    /// Where new local shells start; empty = the user's home folder.
    pub start_directory: String,
    /// Make the busybox commands (ls, grep, …) available in PowerShell and cmd too, ahead of
    /// Windows' own `find`/`sort` on PATH.
    pub busybox_in_path: bool,
    pub font_family: String,
    pub font_size: f32,
    pub color_scheme: String,
    pub scrollback_lines: usize,
    /// The cursor's shape unless the program asks for another: block | beam | underline.
    pub cursor_style: String,
    /// The cursor blinks (while typing and for a while after; then it stays on).
    pub cursor_blink: bool,
    pub copy_on_select: bool,
    /// Right-click pastes (Shift+right-click opens the menu) instead of opening the menu.
    pub right_click_paste: bool,
    /// Ask before pasting several lines into a program without bracketed paste.
    pub confirm_multiline_paste: bool,
    pub confirm_close_running: bool,
    /// A slim header (icon, title, zoom, close) on each pane of a split tab.
    pub pane_headers: bool,
    /// Reopen the last run's tabs and panes at start (`workspace.toml`).
    pub restore_workspace: bool,
    /// With nothing to reopen, begin on the start page instead of the default shell.
    pub start_page: bool,
    /// When restoring, reconnect SSH and Telnet panes by themselves. Off: they wait behind a
    /// "Click to connect" card.
    pub restore_connect_remote: bool,
    pub osc52_clipboard: bool,
    /// Where session logs go (T11.4); empty = `Documents\climinal logs`.
    #[serde(default)]
    pub log_dir: String,
    /// Look for a newer release once a day (T11.6). `None`: never asked yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_check: Option<bool>,
    /// An icon in the notification area with a menu of bookmarks (T11.8).
    #[serde(default)]
    pub tray_icon: bool,
    /// The program remote files are edited in: a command line, `{file}` standing for the file
    /// (else it goes last). Empty: Windows' app for the file's type, Notepad when it has none.
    pub editor: String,
    /// How the file panel transfers files when the bookmark doesn't say: auto (SFTP, or SCP
    /// when the server has no SFTP) | sftp | scp.
    pub file_transfer: crate::config::bookmarks::Transfer,
    /// Transfers running at the same time (1 to 8); the others wait their turn.
    pub parallel_transfers: usize,
    /// SSH host keys file; empty = climinal's own (`known_hosts` in the config folder). Set it
    /// to e.g. `C:\Users\me\.ssh\known_hosts` to share OpenSSH's.
    pub known_hosts_file: String,
    /// SSH login methods, tried in this order: `agent`, `key`, `password` (which includes
    /// keyboard-interactive).
    pub ssh_auth_order: String,
    /// Private key files to try; empty = OpenSSH's defaults in `~/.ssh` (`id_ed25519`,
    /// `id_ecdsa`, `id_rsa`).
    pub ssh_keys: Vec<String>,
    /// Seconds without traffic before probing an SSH server (0 = never). Three unanswered
    /// probes count as a lost connection.
    pub ssh_keepalive_secs: u64,
    /// Reconnect SSH sessions by themselves after the connection drops.
    pub ssh_auto_reconnect: bool,
    /// When an SSH or Telnet session ends (`exit`, Ctrl+D), carry on in the default shell in
    /// the same tab, keeping its scrollback, like a terminal after `ssh` returns. Off: the tab
    /// stays on the finished session.
    pub remote_exit_to_shell: bool,
    /// Lock the password vault after this many minutes without input (0 = never).
    pub vault_auto_lock_minutes: u64,
    /// Lock the password vault when Windows locks (Win+L, switch user) or goes to sleep.
    pub vault_lock_on_windows_lock: bool,
    pub keybindings: BTreeMap<String, String>,
}

/// Default app shortcuts (see `keymap`): one or more chords separated by spaces.
pub const DEFAULT_KEYBINDINGS: &[(&str, &str)] = &[
    ("new_tab", "Ctrl+Shift+T"),
    ("close_tab", "Ctrl+Shift+W"),
    ("next_tab", "Ctrl+Tab"),
    ("prev_tab", "Ctrl+Shift+Tab"),
    ("tab_1", "Ctrl+1"),
    ("tab_2", "Ctrl+2"),
    ("tab_3", "Ctrl+3"),
    ("tab_4", "Ctrl+4"),
    ("tab_5", "Ctrl+5"),
    ("tab_6", "Ctrl+6"),
    ("tab_7", "Ctrl+7"),
    ("tab_8", "Ctrl+8"),
    ("tab_9", "Ctrl+9"),
    ("copy", "Ctrl+Shift+C"),
    ("paste", "Ctrl+Shift+V"),
    ("zoom_in", "Ctrl+= Ctrl++"),
    ("zoom_out", "Ctrl+-"),
    ("zoom_reset", "Ctrl+0"),
    ("toggle_sidebar", "Ctrl+Shift+B"),
    ("toggle_file_panel", "Ctrl+Shift+F"),
    ("lock_vault", "Ctrl+Shift+L"),
    ("split_right", "Ctrl+Shift+D"),
    ("split_down", "Ctrl+Shift+E"),
    ("close_pane", "Ctrl+Shift+X"),
    ("focus_pane_left", "Alt+Left"),
    ("focus_pane_right", "Alt+Right"),
    ("focus_pane_up", "Alt+Up"),
    ("focus_pane_down", "Alt+Down"),
    ("zoom_pane", "Ctrl+Shift+Z"),
    ("equalize_panes", "Ctrl+Shift+M"),
    ("toggle_multi_exec", "Ctrl+Shift+I"),
    ("multi_paste", "Ctrl+Shift+Alt+V"),
    ("open_settings", "Ctrl+,"),
    ("snippets", "Ctrl+Shift+S"),
    ("command_palette", "Ctrl+Shift+P"),
];

impl Default for Settings {
    fn default() -> Self {
        let keybindings = DEFAULT_KEYBINDINGS
            .iter()
            .map(|(a, k)| ((*a).to_owned(), (*k).to_owned()))
            .collect();
        Self {
            config_version: SETTINGS_VERSION,
            theme: "aurora-dark".into(),
            backdrop: "auto".into(),
            behind_glass: "colors".into(),
            glass_intensity: 1.0,
            terminal_opacity: None,
            default_shell: "pwsh".into(),
            start_directory: String::new(),
            busybox_in_path: false,
            font_family: "JetBrains Mono".into(),
            font_size: 14.0,
            color_scheme: "auto".into(),
            scrollback_lines: 10_000,
            cursor_style: "block".into(),
            cursor_blink: false,
            copy_on_select: false,
            right_click_paste: false,
            confirm_multiline_paste: true,
            confirm_close_running: true,
            pane_headers: true,
            restore_workspace: true,
            start_page: false,
            restore_connect_remote: true,
            osc52_clipboard: false,
            log_dir: String::new(),
            update_check: None,
            tray_icon: false,
            editor: String::new(),
            file_transfer: crate::config::bookmarks::Transfer::Auto,
            parallel_transfers: 2,
            known_hosts_file: String::new(),
            ssh_auth_order: "agent key password".into(),
            ssh_keys: Vec::new(),
            ssh_keepalive_secs: 15,
            ssh_auto_reconnect: true,
            remote_exit_to_shell: true,
            vault_auto_lock_minutes: 15,
            vault_lock_on_windows_lock: true,
            keybindings,
        }
    }
}

/// What happened while loading, so the caller can tell the user.
#[derive(Debug, PartialEq, Eq)]
pub enum LoadOutcome {
    Loaded,
    CreatedDefaults,
    /// The file was invalid; it was moved to `settings.toml.bak` and defaults were written.
    RecoveredFromInvalid,
}

impl Settings {
    /// Loads `path`, creating it with defaults if missing. An unreadable/invalid file is backed up
    /// to `<name>.bak` and replaced by defaults: a broken config never stops the app starting.
    pub fn load_or_create(path: &Path) -> Result<(Self, LoadOutcome)> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let s = Self::default();
                s.save(path)?;
                tracing::info!(path = %path.display(), "created default settings");
                return Ok((s, LoadOutcome::CreatedDefaults));
            }
            Err(e) => {
                tracing::warn!(error = %e, "cannot read settings, using defaults");
                return Self::recover(path);
            }
        };
        match toml::from_str::<Settings>(&text) {
            Ok(s) => Ok((s, LoadOutcome::Loaded)),
            Err(e) => {
                tracing::warn!(error = %e, "invalid settings.toml, backing it up and using defaults");
                Self::recover(path)
            }
        }
    }

    fn recover(path: &Path) -> Result<(Self, LoadOutcome)> {
        let bak = path.with_extension("toml.bak");
        std::fs::rename(path, &bak)
            .with_context(|| format!("cannot back up {} to {}", path.display(), bak.display()))?;
        let s = Self::default();
        s.save(path)?;
        Ok((s, LoadOutcome::RecoveredFromInvalid))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).context("cannot serialize settings")?;
        super::write_atomic(path, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_defaults_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("settings.toml");
        let (s, outcome) = Settings::load_or_create(&f).unwrap();
        assert_eq!(outcome, LoadOutcome::CreatedDefaults);
        assert_eq!(s, Settings::default());
        assert!(f.is_file());
        let (again, outcome) = Settings::load_or_create(&f).unwrap();
        assert_eq!(outcome, LoadOutcome::Loaded);
        assert_eq!(again, s);
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("settings.toml");
        std::fs::write(&f, "font_size = 18.5\n").unwrap();
        let (s, outcome) = Settings::load_or_create(&f).unwrap();
        assert_eq!(outcome, LoadOutcome::Loaded);
        assert_eq!(s.font_size, 18.5);
        assert_eq!(s.theme, "aurora-dark");
    }

    #[test]
    fn broken_file_is_backed_up() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("settings.toml");
        std::fs::write(&f, "this is = = not toml").unwrap();
        let (s, outcome) = Settings::load_or_create(&f).unwrap();
        assert_eq!(outcome, LoadOutcome::RecoveredFromInvalid);
        assert_eq!(s, Settings::default());
        let bak = dir.path().join("settings.toml.bak");
        assert_eq!(
            std::fs::read_to_string(bak).unwrap(),
            "this is = = not toml"
        );
        assert!(toml::from_str::<Settings>(&std::fs::read_to_string(&f).unwrap()).is_ok());
    }
}
