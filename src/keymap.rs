//! App keyboard shortcuts: `[keybindings]` in settings.toml, turned into [`Action`]s. The app
//! takes matching key presses out of the frame's input before the terminal reads it, so a
//! shortcut never also reaches the shell.

use std::collections::BTreeMap;
use std::fmt;

use eframe::egui::{self, Event, Key, Modifiers};

use crate::config::settings::DEFAULT_KEYBINDINGS;
use crate::workspace::Side;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    /// Ctrl+1..8 go to that tab; 9 goes to the last one (as in browsers).
    GoToTab(u8),
    Copy,
    Paste,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ToggleSidebar,
    ToggleFilePanel,
    /// Lock the password vault (wipes saved passwords from memory).
    LockVault,
    /// Split the focused pane; the new pane shows the same (bookmark, shell or server).
    SplitRight,
    SplitDown,
    /// Close the focused pane (the tab, if it is the last one).
    ClosePane,
    /// Move the keyboard to the pane on that side.
    FocusPane(Side),
    /// Show the focused pane alone, or all panes again.
    ZoomPane,
    /// Give the panes equal sizes.
    EqualizePanes,
    /// Type into several panes at once, or stop.
    ToggleMultiExec,
    /// Paste one text into several panes (a dialog picks them).
    MultiPaste,
    /// Open the settings window.
    OpenSettings,
    /// Open the snippets dialog (T11.3).
    Snippets,
    /// Open the command palette (T11.5).
    CommandPalette,
}

impl Action {
    /// The `[keybindings]` name, e.g. `new_tab` or `tab_3`.
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "new_tab" => Self::NewTab,
            "close_tab" => Self::CloseTab,
            "next_tab" => Self::NextTab,
            "prev_tab" => Self::PrevTab,
            "copy" => Self::Copy,
            "paste" => Self::Paste,
            "zoom_in" => Self::ZoomIn,
            "zoom_out" => Self::ZoomOut,
            "zoom_reset" => Self::ZoomReset,
            "toggle_sidebar" => Self::ToggleSidebar,
            "toggle_file_panel" => Self::ToggleFilePanel,
            "lock_vault" => Self::LockVault,
            "split_right" => Self::SplitRight,
            "split_down" => Self::SplitDown,
            "close_pane" => Self::ClosePane,
            "focus_pane_left" => Self::FocusPane(Side::Left),
            "focus_pane_right" => Self::FocusPane(Side::Right),
            "focus_pane_up" => Self::FocusPane(Side::Up),
            "focus_pane_down" => Self::FocusPane(Side::Down),
            "zoom_pane" => Self::ZoomPane,
            "equalize_panes" => Self::EqualizePanes,
            "toggle_multi_exec" => Self::ToggleMultiExec,
            "multi_paste" => Self::MultiPaste,
            "open_settings" => Self::OpenSettings,
            "snippets" => Self::Snippets,
            "command_palette" => Self::CommandPalette,
            _ => {
                let n: u8 = name.strip_prefix("tab_")?.parse().ok()?;
                return (1..=9).contains(&n).then_some(Self::GoToTab(n));
            }
        })
    }

    /// The actions the command palette lists (T11.5): everything but the tab numbers and the
    /// palette itself.
    pub const PALETTE: &'static [Action] = &[
        Self::NewTab,
        Self::CloseTab,
        Self::NextTab,
        Self::PrevTab,
        Self::SplitRight,
        Self::SplitDown,
        Self::ClosePane,
        Self::ZoomPane,
        Self::EqualizePanes,
        Self::FocusPane(Side::Left),
        Self::FocusPane(Side::Right),
        Self::FocusPane(Side::Up),
        Self::FocusPane(Side::Down),
        Self::ToggleMultiExec,
        Self::MultiPaste,
        Self::Snippets,
        Self::Copy,
        Self::Paste,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::ZoomReset,
        Self::ToggleSidebar,
        Self::ToggleFilePanel,
        Self::LockVault,
        Self::OpenSettings,
    ];

    /// What the action is called in menus and the palette.
    pub fn label(self) -> &'static str {
        match self {
            Self::NewTab => "New tab",
            Self::CloseTab => "Close tab",
            Self::NextTab => "Next tab",
            Self::PrevTab => "Previous tab",
            Self::GoToTab(_) => "Go to tab",
            Self::Copy => "Copy",
            Self::Paste => "Paste",
            Self::ZoomIn => "Larger text",
            Self::ZoomOut => "Smaller text",
            Self::ZoomReset => "Reset text size",
            Self::ToggleSidebar => "Show or hide the sidebar",
            Self::ToggleFilePanel => "Show or hide the file panel",
            Self::LockVault => "Lock the vault",
            Self::SplitRight => "Split right",
            Self::SplitDown => "Split down",
            Self::ClosePane => "Close pane",
            Self::FocusPane(Side::Left) => "Focus the pane on the left",
            Self::FocusPane(Side::Right) => "Focus the pane on the right",
            Self::FocusPane(Side::Up) => "Focus the pane above",
            Self::FocusPane(Side::Down) => "Focus the pane below",
            Self::ZoomPane => "Zoom the pane (show it alone)",
            Self::EqualizePanes => "Equalize the panes",
            Self::ToggleMultiExec => "MultiExec on or off",
            Self::MultiPaste => "MultiPaste…",
            Self::OpenSettings => "Settings…",
            Self::Snippets => "Snippets…",
            Self::CommandPalette => "Command palette",
        }
    }

    /// Whether holding the keys down repeats the action (opening or closing a tab doesn't).
    fn repeats(self) -> bool {
        matches!(
            self,
            Self::NextTab | Self::PrevTab | Self::ZoomIn | Self::ZoomOut | Self::FocusPane(_)
        )
    }

    /// Only a shortcut while the tab has several panes; otherwise the keys reach the terminal
    /// (Alt+arrows mean something to shells and editors).
    pub fn needs_panes(self) -> bool {
        matches!(
            self,
            Self::FocusPane(_) | Self::ZoomPane | Self::EqualizePanes
        )
    }
}

/// Defaults that changed: a settings file still holding the old one gets the new default (the
/// old chord now belongs to another action).
const RETIRED_DEFAULTS: &[(&str, &str)] = &[("toggle_file_panel", "Ctrl+Shift+E")];

/// A key with modifiers, written like `Ctrl+Shift+T`, `Ctrl+Tab`, `Ctrl+=` or `Ctrl++`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chord {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: Key,
}

impl Chord {
    pub fn parse(text: &str) -> Option<Self> {
        let mut rest = text.trim();
        let (mut ctrl, mut shift, mut alt) = (false, false, false);
        // Modifiers first; whatever is left is the key (which may itself be "+").
        loop {
            let lower = rest.to_ascii_lowercase();
            let flag = if lower.starts_with("ctrl+") || lower.starts_with("control+") {
                &mut ctrl
            } else if lower.starts_with("shift+") {
                &mut shift
            } else if lower.starts_with("alt+") {
                &mut alt
            } else {
                break;
            };
            let after = &rest[lower.find('+')? + 1..];
            if after.is_empty() {
                break;
            }
            *flag = true;
            rest = after;
        }
        let key = key_from_name(rest)?;
        Some(Self {
            ctrl,
            shift,
            alt,
            key,
        })
    }

    fn matches(&self, key: Key, mods: Modifiers) -> bool {
        // "+" usually needs Shift (Ctrl+Shift+= on a US layout), so Shift doesn't matter for it.
        let shift_ok = mods.shift == self.shift || self.key == Key::Plus;
        key == self.key && mods.ctrl == self.ctrl && mods.alt == self.alt && shift_ok
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (on, name) in [
            (self.ctrl, "Ctrl+"),
            (self.shift, "Shift+"),
            (self.alt, "Alt+"),
        ] {
            if on {
                f.write_str(name)?;
            }
        }
        f.write_str(self.key.symbol_or_name())
    }
}

/// Key names are matched leniently: `Tab`, `tab`, `t`, `T`, `=`, `Equals`, `F5`, `PageUp`.
fn key_from_name(name: &str) -> Option<Key> {
    Key::from_name(name).or_else(|| {
        Key::ALL
            .iter()
            .copied()
            .find(|k| k.name().eq_ignore_ascii_case(name))
    })
}

/// The active shortcuts.
#[derive(Debug, Clone, Default)]
pub struct Keymap {
    bindings: Vec<(Chord, Action)>,
}

impl Keymap {
    /// The defaults with the user's `[keybindings]` on top. Each value is one or more chords
    /// separated by spaces; an empty value or `none` turns the shortcut off. Returns the
    /// problems found (unknown names, unreadable chords: those keep their default).
    pub fn from_settings(user: &BTreeMap<String, String>) -> (Self, Vec<String>) {
        let mut problems = Vec::new();
        let mut merged: BTreeMap<&str, &str> = DEFAULT_KEYBINDINGS.iter().copied().collect();
        for (name, value) in user {
            if Action::from_name(name).is_none() {
                problems.push(format!("unknown shortcut name `{name}`"));
                continue;
            }
            let value = value.trim();
            if RETIRED_DEFAULTS
                .iter()
                .any(|(n, v)| n == name && v.eq_ignore_ascii_case(value))
            {
                continue;
            }
            let readable = value.eq_ignore_ascii_case("none")
                || value.split_whitespace().all(|c| Chord::parse(c).is_some());
            if readable {
                merged.insert(name, value);
            } else {
                problems.push(format!("cannot read shortcut `{name} = \"{value}\"`"));
            }
        }
        let mut bindings: Vec<(Chord, Action)> = Vec::new();
        for (name, value) in merged {
            let Some(action) = Action::from_name(name) else {
                continue;
            };
            if value.eq_ignore_ascii_case("none") {
                continue;
            }
            for chord in value.split_whitespace().filter_map(Chord::parse) {
                if let Some((_, other)) = bindings.iter().find(|(c, _)| *c == chord) {
                    problems.push(format!("{chord} is used twice ({other:?} and {action:?})"));
                    continue;
                }
                bindings.push((chord, action));
            }
        }
        (Self { bindings }, problems)
    }

    fn lookup(&self, key: Key, mods: Modifiers) -> Option<Action> {
        self.bindings
            .iter()
            .find(|(c, _)| c.matches(key, mods))
            .map(|(_, a)| *a)
    }

    /// The first chord bound to `action`, for menus ("Ctrl+Shift+C").
    pub fn label(&self, action: Action) -> Option<String> {
        self.bindings
            .iter()
            .find(|(_, a)| *a == action)
            .map(|(c, _)| c.to_string())
    }

    /// Removes this frame's key events that are shortcuts and returns their actions in order.
    #[cfg(test)]
    pub fn take(&self, ctx: &egui::Context) -> Vec<Action> {
        self.take_if(ctx, |_| true)
    }

    /// Like `take`, for the actions `enabled` allows; other key presses stay in the input.
    pub fn take_if(&self, ctx: &egui::Context, enabled: impl Fn(Action) -> bool) -> Vec<Action> {
        let mut actions = Vec::new();
        ctx.input_mut(|i| {
            i.events.retain(|ev| {
                let Event::Key {
                    key,
                    pressed,
                    repeat,
                    modifiers,
                    ..
                } = ev
                else {
                    return true;
                };
                let Some(action) = self.lookup(*key, *modifiers).filter(|a| enabled(*a)) else {
                    return true;
                };
                if *pressed && (!repeat || action.repeats()) {
                    actions.push(action);
                }
                false
            });
        });
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(s: &str) -> Chord {
        Chord::parse(s).unwrap_or_else(|| panic!("cannot parse {s:?}"))
    }

    #[test]
    fn parses_chords() {
        let c = chord("Ctrl+Shift+T");
        assert!(c.ctrl && c.shift && !c.alt && c.key == Key::T);
        assert_eq!(chord("ctrl+tab").key, Key::Tab);
        assert_eq!(chord("Ctrl+=").key, Key::Equals);
        assert_eq!(chord("Ctrl++").key, Key::Plus);
        assert_eq!(chord("Ctrl+-").key, Key::Minus);
        assert_eq!(chord("Ctrl+0").key, Key::Num0);
        assert_eq!(chord("Alt+F4").key, Key::F4);
        assert_eq!(chord("control+shift+pageup").key, Key::PageUp);
        assert!(Chord::parse("Ctrl+").is_none());
        assert!(Chord::parse("Ctrl+Nope").is_none());
        assert_eq!(chord("ctrl+shift+c").to_string(), "Ctrl+Shift+C");
        assert_eq!(chord("Ctrl+Tab").to_string(), "Ctrl+Tab");
    }

    #[test]
    fn defaults_cover_every_action() {
        let (map, problems) = Keymap::from_settings(&BTreeMap::new());
        assert!(problems.is_empty(), "{problems:?}");
        let ctrl = Modifiers::CTRL;
        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        let cases = [
            (Key::T, ctrl_shift, Action::NewTab),
            (Key::W, ctrl_shift, Action::CloseTab),
            (Key::Tab, ctrl, Action::NextTab),
            (Key::Tab, ctrl_shift, Action::PrevTab),
            (Key::Num1, ctrl, Action::GoToTab(1)),
            (Key::Num9, ctrl, Action::GoToTab(9)),
            (Key::C, ctrl_shift, Action::Copy),
            (Key::V, ctrl_shift, Action::Paste),
            (Key::Equals, ctrl, Action::ZoomIn),
            (Key::Plus, ctrl_shift, Action::ZoomIn),
            (Key::Plus, ctrl, Action::ZoomIn),
            (Key::Minus, ctrl, Action::ZoomOut),
            (Key::Num0, ctrl, Action::ZoomReset),
            (Key::B, ctrl_shift, Action::ToggleSidebar),
            (Key::F, ctrl_shift, Action::ToggleFilePanel),
            (Key::L, ctrl_shift, Action::LockVault),
            (Key::D, ctrl_shift, Action::SplitRight),
            (Key::E, ctrl_shift, Action::SplitDown),
            (Key::X, ctrl_shift, Action::ClosePane),
            (
                Key::ArrowLeft,
                Modifiers::ALT,
                Action::FocusPane(Side::Left),
            ),
            (
                Key::ArrowRight,
                Modifiers::ALT,
                Action::FocusPane(Side::Right),
            ),
            (Key::ArrowUp, Modifiers::ALT, Action::FocusPane(Side::Up)),
            (
                Key::ArrowDown,
                Modifiers::ALT,
                Action::FocusPane(Side::Down),
            ),
            (Key::Z, ctrl_shift, Action::ZoomPane),
            (Key::M, ctrl_shift, Action::EqualizePanes),
            (Key::I, ctrl_shift, Action::ToggleMultiExec),
            (Key::V, ctrl_shift | Modifiers::ALT, Action::MultiPaste),
            (Key::S, ctrl_shift, Action::Snippets),
            (Key::P, ctrl_shift, Action::CommandPalette),
            (Key::Comma, ctrl, Action::OpenSettings),
        ];
        for (key, mods, action) in cases {
            assert_eq!(map.lookup(key, mods), Some(action), "{key:?} {mods:?}");
        }
        // Not shortcuts: these belong to the terminal.
        assert_eq!(map.lookup(Key::C, ctrl), None);
        assert_eq!(map.lookup(Key::T, ctrl), None);
        assert_eq!(map.lookup(Key::Tab, Modifiers::NONE), None);
        assert_eq!(map.lookup(Key::Num1, Modifiers::ALT), None);
        assert_eq!(map.label(Action::Copy).as_deref(), Some("Ctrl+Shift+C"));
    }

    #[test]
    fn an_old_default_saved_in_settings_gives_way() {
        // settings.toml written before split panes has the file panel on Ctrl+Shift+E.
        let user: BTreeMap<String, String> = [("toggle_file_panel", "ctrl+shift+e")]
            .into_iter()
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .collect();
        let (map, problems) = Keymap::from_settings(&user);
        assert!(problems.is_empty(), "{problems:?}");
        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        assert_eq!(map.lookup(Key::E, ctrl_shift), Some(Action::SplitDown));
        assert_eq!(
            map.lookup(Key::F, ctrl_shift),
            Some(Action::ToggleFilePanel)
        );
        // Chosen on purpose, it is a conflict as usual.
        let user: BTreeMap<String, String> = [("toggle_file_panel", "Ctrl+Shift+D")]
            .into_iter()
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .collect();
        let (_, problems) = Keymap::from_settings(&user);
        assert_eq!(problems.len(), 1, "{problems:?}");
    }

    #[test]
    fn pane_keys_reach_the_terminal_without_panes() {
        let ctx = egui::Context::default();
        let (map, _) = Keymap::from_settings(&BTreeMap::new());
        let alt_left = Event::Key {
            key: Key::ArrowLeft,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::ALT,
        };
        let frame = |panes: bool| {
            let mut got = (Vec::new(), 0);
            let input = egui::RawInput {
                events: vec![alt_left.clone()],
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                got.0 = map.take_if(ui.ctx(), |a| panes || !a.needs_panes());
                got.1 = ui.input(|i| i.events.len());
            });
            out.textures_delta.clear();
            got
        };
        // One pane: Alt+Left stays in the input for the shell.
        assert_eq!(frame(false), (vec![], 1));
        assert_eq!(frame(true), (vec![Action::FocusPane(Side::Left)], 0));
    }

    #[test]
    fn user_bindings_override_defaults() {
        let user: BTreeMap<String, String> = [
            ("new_tab", "Ctrl+T Alt+N"),
            ("toggle_sidebar", "none"),
            ("zoom_out", "Ctrl+Banana"),
            ("make_coffee", "Ctrl+K"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .collect();
        let (map, problems) = Keymap::from_settings(&user);
        assert_eq!(map.lookup(Key::T, Modifiers::CTRL), Some(Action::NewTab));
        assert_eq!(map.lookup(Key::N, Modifiers::ALT), Some(Action::NewTab));
        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        // Replaced, not added to.
        assert_eq!(map.lookup(Key::T, ctrl_shift), None);
        assert_eq!(map.lookup(Key::B, ctrl_shift), None);
        // An unreadable value keeps the default.
        assert_eq!(
            map.lookup(Key::Minus, Modifiers::CTRL),
            Some(Action::ZoomOut)
        );
        assert_eq!(problems.len(), 2, "{problems:?}");
    }

    #[test]
    fn shortcuts_are_taken_out_of_the_input() {
        let (map, _) = Keymap::from_settings(&BTreeMap::new());
        let ctx = egui::Context::default();
        let key = |key, pressed, repeat, modifiers| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat,
            modifiers,
        };
        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        let input = egui::RawInput {
            events: vec![
                key(Key::T, true, false, ctrl_shift),
                key(Key::T, true, true, ctrl_shift), // held down: no second tab
                key(Key::T, false, false, ctrl_shift),
                Event::Text("x".into()),
                key(Key::Tab, true, false, Modifiers::CTRL),
                key(Key::Tab, true, true, Modifiers::CTRL), // repeats
                key(Key::C, true, false, Modifiers::CTRL),
            ],
            ..Default::default()
        };
        let mut actions = Vec::new();
        let mut left = Vec::new();
        let mut out = ctx.run_ui(input, |ui| {
            actions = map.take(ui.ctx());
            left = ui.input(|i| i.events.clone());
        });
        out.textures_delta.clear();
        assert_eq!(actions, [Action::NewTab, Action::NextTab, Action::NextTab]);
        assert_eq!(
            left,
            [
                Event::Text("x".into()),
                key(Key::C, true, false, Modifiers::CTRL)
            ]
        );
    }
}
