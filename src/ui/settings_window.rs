//! The settings window: every `settings.toml` preference, a page per topic.
//!
//! It edits the app's [`Settings`] in place; the app sees the change the same frame, applies it
//! live and saves it (see `app/settings.rs`). Nothing here is kept apart from the settings, so a
//! hand-edited `settings.toml` that the app reloads shows at once.

use eframe::egui::{self, RichText};

use crate::config::bookmarks::Transfer;
use crate::config::settings::{DEFAULT_KEYBINDINGS, Settings};
use crate::transfer::queue::MAX_PARALLEL;
use crate::ui::fonts;
use crate::ui::theme::Theme;
use crate::vault::manager::Status as VaultStatus;

/// alacritty keeps at most this many lines of scrollback.
pub const MAX_SCROLLBACK: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Appearance,
    Terminal,
    Shells,
    Ssh,
    Sessions,
    Files,
    Security,
    Keys,
}

impl Page {
    pub const ALL: [Page; 8] = [
        Page::Appearance,
        Page::Terminal,
        Page::Shells,
        Page::Ssh,
        Page::Sessions,
        Page::Files,
        Page::Security,
        Page::Keys,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Page::Appearance => "Appearance",
            Page::Terminal => "Terminal",
            Page::Shells => "Shells",
            Page::Ssh => "SSH",
            Page::Sessions => "Sessions",
            Page::Files => "Files",
            Page::Security => "Security",
            Page::Keys => "Keyboard",
        }
    }

    fn icon(self) -> &'static str {
        use egui_phosphor::regular as i;
        match self {
            Page::Appearance => i::PALETTE,
            Page::Terminal => i::TERMINAL_WINDOW,
            Page::Shells => i::TERMINAL,
            Page::Ssh => i::GLOBE,
            Page::Sessions => i::BROWSERS,
            Page::Files => i::FOLDER_SIMPLE,
            Page::Security => i::LOCK_SIMPLE,
            Page::Keys => i::KEYBOARD,
        }
    }

    /// `--settings <page>`: the label, any case.
    pub fn from_name(name: &str) -> Option<Page> {
        Page::ALL
            .into_iter()
            .find(|p| p.label().eq_ignore_ascii_case(name.trim()))
    }
}

/// The window's own state (which page shows, half-typed text).
pub struct SettingsWindow {
    pub page: Page,
    /// The "Keys to try" box, one per line, as typed (blank lines and all).
    keys_text: String,
}

impl SettingsWindow {
    pub fn new(page: Page) -> Self {
        Self {
            page,
            keys_text: String::new(),
        }
    }
}

/// What the window knows about the app, besides the settings.
pub struct Context<'a> {
    /// Theme names (built in, then `themes/*.toml`).
    pub themes: &'a [String],
    /// Colour scheme names.
    pub schemes: &'a [String],
    /// The terminal colours in use (previewed under the choice).
    pub scheme: &'a crate::terminal::colors::ColorScheme,
    /// `schemes/*.toml` files that couldn't be read.
    pub scheme_problems: &'a [String],
    /// Shells found: (label, `default_shell` value).
    pub shells: &'a [(String, String)],
    /// Installed monospaced fonts; None while still looking.
    pub fonts: Option<&'a [String]>,
    /// None: no vault (no config folder).
    pub vault: Option<VaultStatus>,
    /// What's wrong with the keyboard shortcuts.
    pub keymap_problems: &'a [String],
    /// Why the window can't be glass, if it can't (old Windows, remote desktop…).
    pub no_glass: Option<&'a str>,
    /// The font couldn't be loaded.
    pub font_error: Option<&'a str>,
    /// Settings were reloaded from a hand-edited file that had a mistake.
    pub file_error: Option<&'a str>,
    /// There is a `settings.toml` to open.
    pub have_file: bool,
}

/// Vault work the Security page asks for (the app runs its dialogs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultRequest {
    Setup,
    Unlock,
    Lock,
    ChangePassword,
    Export,
    Import,
    Reset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Open,
    Close,
    Vault(VaultRequest),
    /// "Open settings.toml".
    OpenFile,
}

const LOGIN_ORDERS: [(&str, &str); 5] = [
    ("Agent, key, then password", "agent key password"),
    ("Key, then password", "key password"),
    ("Key only", "key"),
    ("Agent only", "agent"),
    ("Password only", "password"),
];

const CURSORS: [(&str, &str); 3] = [
    ("block", "Block"),
    ("beam", "Bar"),
    ("underline", "Underline"),
];

const BACKDROPS: [(&str, &str); 4] = [
    ("auto", "Automatic"),
    ("acrylic", "Acrylic (blurred)"),
    ("mica", "Mica (tinted)"),
    ("none", "None"),
];

pub fn show(
    ctx: &egui::Context,
    win: &mut SettingsWindow,
    s: &mut Settings,
    c: &Context,
    theme: &Theme,
) -> Outcome {
    let mut outcome = Outcome::Open;
    let mut open = true;
    egui::Window::new("Settings")
        .id(egui::Id::unique("climinal-settings"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .fixed_size([660.0, 440.0])
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ctx.content_rect().center())
        .show(ctx, |ui| {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(130.0);
                    for page in Page::ALL {
                        let text = format!("{}  {}", page.icon(), page.label());
                        if ui
                            .add_sized(
                                [130.0, 26.0],
                                egui::Button::selectable(win.page == page, text).right_text(""),
                            )
                            .clicked()
                        {
                            win.page = page;
                        }
                    }
                });
                ui.separator();
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    if let Some(e) = c.file_error {
                        ui.label(RichText::new(e).color(theme.danger.color()));
                        ui.add_space(4.0);
                    }
                    egui::ScrollArea::vertical()
                        .id_salt(win.page.label())
                        .max_height(390.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if let Some(request) = page(ui, win, s, c, theme) {
                                outcome = Outcome::Vault(request);
                            }
                        });
                });
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Changes apply at once and are saved to settings.toml.")
                        .color(theme.text_dim.color())
                        .small(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        outcome = Outcome::Close;
                    }
                    if c.have_file && ui.button("Open settings.toml").clicked() {
                        outcome = Outcome::OpenFile;
                    }
                });
            });
        });
    if !open {
        outcome = Outcome::Close;
    }
    outcome
}

fn page(
    ui: &mut egui::Ui,
    win: &mut SettingsWindow,
    s: &mut Settings,
    c: &Context,
    theme: &Theme,
) -> Option<VaultRequest> {
    let grid = |ui: &mut egui::Ui, name: &str, add: &mut dyn FnMut(&mut egui::Ui)| {
        egui::Grid::new(("settings-grid", name))
            .num_columns(2)
            .spacing([14.0, 10.0])
            .min_col_width(130.0)
            .show(ui, |ui| add(ui));
    };
    let dim = theme.text_dim.color();
    let hint = |ui: &mut egui::Ui, text: &str| {
        ui.label(RichText::new(text).color(dim).small());
    };
    let mut request = None;
    match win.page {
        Page::Appearance => grid(ui, "appearance", &mut |ui| {
            ui.label("Theme");
            combo(ui, "theme", &mut s.theme, c.themes);
            ui.end_row();

            ui.label("Window glass");
            ui.vertical(|ui| {
                ui.add_enabled_ui(c.no_glass.is_none(), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (value, label) in BACKDROPS {
                            let on = s.backdrop.eq_ignore_ascii_case(value);
                            if ui.radio(on, label).clicked() {
                                s.backdrop = value.to_owned();
                            }
                        }
                    });
                });
                if let Some(why) = c.no_glass {
                    hint(ui, &format!("Not available: {why}."));
                }
            });
            ui.end_row();

            ui.label("Glass tint");
            ui.vertical(|ui| {
                ui.add(
                    egui::Slider::new(&mut s.glass_intensity, 0.0..=2.0)
                        .custom_formatter(|v, _| format!("{:.0} %", v * 100.0))
                        .custom_parser(|t| {
                            t.trim_end_matches(['%', ' '])
                                .parse::<f64>()
                                .ok()
                                .map(|v| v / 100.0)
                        }),
                );
                hint(
                    ui,
                    "100 % is the theme's own; less is clearer, more is denser.",
                );
            });
            ui.end_row();

            ui.label("Terminal opacity");
            ui.horizontal(|ui| {
                let mut own = s.terminal_opacity.is_none();
                if ui.checkbox(&mut own, "The theme's").changed() {
                    s.terminal_opacity = if own { None } else { Some(0.8) };
                }
                if let Some(o) = s.terminal_opacity.as_mut() {
                    ui.add(
                        egui::Slider::new(o, 0.2..=1.0)
                            .custom_formatter(|v, _| format!("{:.0} %", v * 100.0)),
                    );
                }
            });
            ui.end_row();

            ui.label("Font");
            ui.vertical(|ui| {
                font_combo(ui, &mut s.font_family, c.fonts);
                if let Some(e) = c.font_error {
                    ui.label(RichText::new(e).color(theme.danger.color()).small());
                }
            });
            ui.end_row();

            ui.label("Font size");
            ui.add(
                egui::DragValue::new(&mut s.font_size)
                    .range(6.0..=48.0)
                    .speed(0.25)
                    .max_decimals(1)
                    .suffix(" pt"),
            );
            ui.end_row();

            ui.label("Colour scheme");
            ui.vertical(|ui| {
                combo(ui, "scheme", &mut s.color_scheme, c.schemes);
                swatches(ui, c.scheme);
                for p in c.scheme_problems {
                    ui.label(RichText::new(p).color(theme.danger.color()).small());
                }
                hint(ui, r"Your own: schemes\*.toml in the settings folder, read when this window opens.");
            });
            ui.end_row();
        }),
        Page::Terminal => grid(ui, "terminal", &mut |ui| {
            ui.label("Scrollback");
            ui.add(
                egui::DragValue::new(&mut s.scrollback_lines)
                    .range(0..=MAX_SCROLLBACK)
                    .speed(100.0)
                    .suffix(" lines"),
            );
            ui.end_row();

            ui.label("Cursor");
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    for (value, label) in CURSORS {
                        let on = s.cursor_style.eq_ignore_ascii_case(value);
                        if ui.radio(on, label).clicked() {
                            s.cursor_style = value.to_owned();
                        }
                    }
                });
                ui.checkbox(&mut s.cursor_blink, "Blink");
                hint(ui, "Programs can ask for another cursor (vim does).");
            });
            ui.end_row();

            ui.label("Selection");
            ui.checkbox(&mut s.copy_on_select, "Copy as soon as text is selected");
            ui.end_row();

            ui.label("Right click");
            ui.vertical(|ui| {
                ui.checkbox(&mut s.right_click_paste, "Pastes");
                hint(ui, "Shift+right-click opens the menu then.");
            });
            ui.end_row();

            ui.label("Pasting");
            ui.checkbox(
                &mut s.confirm_multiline_paste,
                "Ask before pasting several lines into a program",
            );
            ui.end_row();

            ui.label("Clipboard");
            ui.vertical(|ui| {
                ui.checkbox(&mut s.osc52_clipboard, "Programs may copy to the clipboard");
                hint(
                    ui,
                    "OSC 52, e.g. tmux or vim over SSH. They can never read it.",
                );
            });
            ui.end_row();
        }),
        Page::Shells => grid(ui, "shells", &mut |ui| {
            ui.label("Default shell");
            ui.vertical(|ui| {
                let current = c
                    .shells
                    .iter()
                    .find(|(_, v)| v.eq_ignore_ascii_case(&s.default_shell))
                    .map_or(s.default_shell.as_str(), |(l, _)| l.as_str())
                    .to_owned();
                egui::ComboBox::from_id_salt("settings-shell")
                    .width(260.0)
                    .selected_text(current)
                    .show_ui(ui, |ui| {
                        for (label, value) in c.shells {
                            let on = value.eq_ignore_ascii_case(&s.default_shell);
                            if ui.selectable_label(on, label).clicked() {
                                s.default_shell.clone_from(value);
                            }
                        }
                    });
                ui.add(
                    egui::TextEdit::singleline(&mut s.default_shell)
                        .desired_width(260.0)
                        .hint_text("pwsh, cmd, busybox, wsl:Ubuntu or a path"),
                );
            });
            ui.end_row();

            ui.label("Start in");
            ui.add(
                egui::TextEdit::singleline(&mut s.start_directory)
                    .desired_width(260.0)
                    .hint_text("Your home folder"),
            );
            ui.end_row();

            ui.label("Linux commands");
            ui.vertical(|ui| {
                ui.checkbox(
                    &mut s.busybox_in_path,
                    "ls, grep, … in PowerShell and Command Prompt too",
                );
                hint(
                    ui,
                    "They come first on PATH, ahead of Windows' own find and sort.",
                );
            });
            ui.end_row();

            ui.label("");
            hint(ui, "Shell settings apply to shells opened from now on.");
            ui.end_row();
        }),
        Page::Ssh => grid(ui, "ssh", &mut |ui| {
            ui.label("Log in with");
            let current = LOGIN_ORDERS
                .iter()
                .find(|(_, v)| *v == s.ssh_auth_order.trim())
                .map_or(s.ssh_auth_order.as_str(), |(l, _)| l)
                .to_owned();
            egui::ComboBox::from_id_salt("settings-auth")
                .width(260.0)
                .selected_text(current)
                .show_ui(ui, |ui| {
                    for (label, value) in LOGIN_ORDERS {
                        if ui
                            .selectable_label(s.ssh_auth_order.trim() == value, label)
                            .clicked()
                        {
                            s.ssh_auth_order = value.to_owned();
                        }
                    }
                });
            ui.end_row();

            ui.label("Keys to try");
            ui.vertical(|ui| {
                if parse_lines(&win.keys_text) != s.ssh_keys {
                    win.keys_text = s.ssh_keys.join("\n");
                }
                let edit = ui.add(
                    egui::TextEdit::multiline(&mut win.keys_text)
                        .desired_width(300.0)
                        .desired_rows(3)
                        .hint_text("OpenSSH's in ~/.ssh (id_ed25519, id_ecdsa, id_rsa)"),
                );
                if edit.changed() {
                    s.ssh_keys = parse_lines(&win.keys_text);
                }
                hint(ui, "Private key files, one per line.");
            });
            ui.end_row();

            ui.label("Keepalive");
            ui.vertical(|ui| {
                ui.add(
                    egui::DragValue::new(&mut s.ssh_keepalive_secs)
                        .range(0..=600)
                        .suffix(" s"),
                );
                hint(ui, "Probe a quiet server this often; 0 = never.");
            });
            ui.end_row();

            ui.label("Host keys");
            ui.vertical(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut s.known_hosts_file)
                        .desired_width(300.0)
                        .hint_text("climinal's own known_hosts"),
                );
                hint(ui, r"Or OpenSSH's, e.g. C:\Users\you\.ssh\known_hosts.");
            });
            ui.end_row();

            ui.label("Dropped connections");
            ui.checkbox(&mut s.ssh_auto_reconnect, "Reconnect by themselves");
            ui.end_row();

            ui.label("");
            hint(ui, "SSH settings apply to connections made from now on.");
            ui.end_row();
        }),
        Page::Sessions => grid(ui, "sessions", &mut |ui| {
            ui.label("At start");
            ui.vertical(|ui| {
                ui.checkbox(&mut s.restore_workspace, "Reopen the last tabs and panes");
                ui.add_enabled_ui(s.restore_workspace, |ui| {
                    ui.checkbox(
                        &mut s.restore_connect_remote,
                        "Reconnect SSH and Telnet by themselves",
                    );
                });
            });
            ui.end_row();

            ui.label("When a remote ends");
            ui.checkbox(
                &mut s.remote_exit_to_shell,
                "Carry on in the default shell in the same tab",
            );
            ui.end_row();

            ui.label("Closing");
            ui.checkbox(
                &mut s.confirm_close_running,
                "Ask before closing tabs with programs running",
            );
            ui.end_row();

            ui.label("Split tabs");
            ui.checkbox(&mut s.pane_headers, "A header on each pane");
            ui.end_row();
        }),
        Page::Files => grid(ui, "files", &mut |ui| {
            ui.label("Transfer with");
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    for (t, label) in [
                        (Transfer::Auto, "Automatic"),
                        (Transfer::Sftp, "SFTP"),
                        (Transfer::Scp, "SCP"),
                    ] {
                        ui.radio_value(&mut s.file_transfer, t, label);
                    }
                });
                hint(ui, "Automatic: SFTP, or SCP when the server has no SFTP.");
                hint(ui, "A bookmark can choose its own.");
            });
            ui.end_row();

            ui.label("At the same time");
            ui.add(
                egui::DragValue::new(&mut s.parallel_transfers)
                    .range(1..=MAX_PARALLEL)
                    .suffix(" transfers"),
            );
            ui.end_row();

            ui.label("Edit files in");
            ui.vertical(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut s.editor)
                        .desired_width(300.0)
                        .hint_text("Windows' app for the file type"),
                );
                hint(
                    ui,
                    "A command line; {file} stands for the file (else it goes last).",
                );
            });
            ui.end_row();
        }),
        Page::Security => grid(ui, "security", &mut |ui| {
            ui.label("Saved passwords");
            ui.vertical(|ui| {
                request = vault_buttons(ui, c.vault, theme);
            });
            ui.end_row();

            ui.label("Lock the vault");
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label("after");
                    ui.add(
                        egui::DragValue::new(&mut s.vault_auto_lock_minutes)
                            .range(0..=1440)
                            .suffix(" min"),
                    );
                    ui.label("without input");
                });
                hint(ui, "0 = never.");
                ui.checkbox(
                    &mut s.vault_lock_on_windows_lock,
                    "when Windows locks or goes to sleep",
                );
            });
            ui.end_row();
        }),
        Page::Keys => keys_page(ui, s, c, theme),
    }
    request
}

/// The scheme's background with its foreground and 16 colours on it.
fn swatches(ui: &mut egui::Ui, scheme: &crate::terminal::colors::ColorScheme) {
    const CELL: f32 = 14.0;
    let size = egui::vec2(CELL * 17.0 + 8.0, CELL + 8.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 4.0, scheme.background);
    let colors = std::iter::once(scheme.foreground).chain(scheme.ansi);
    for (i, color) in colors.enumerate() {
        let min = rect.min + egui::vec2(4.0 + i as f32 * CELL, 4.0);
        let cell = egui::Rect::from_min_size(min, egui::vec2(CELL - 3.0, CELL));
        painter.rect_filled(cell, 2.0, color);
    }
}

fn parse_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A combo box over `options`; a value that isn't one of them (hand-edited) still shows.
fn combo(ui: &mut egui::Ui, id: &str, value: &mut String, options: &[String]) {
    egui::ComboBox::from_id_salt(("settings", id))
        .width(220.0)
        .selected_text(value.as_str())
        .show_ui(ui, |ui| {
            for o in options {
                if ui.selectable_label(o == value, o).clicked() {
                    value.clone_from(o);
                }
            }
        });
}

fn font_combo(ui: &mut egui::Ui, value: &mut String, fonts: Option<&[String]>) {
    let shown = if fonts::is_bundled(value) {
        format!("{} (built in)", fonts::BUNDLED)
    } else {
        value.clone()
    };
    egui::ComboBox::from_id_salt("settings-font")
        .width(220.0)
        .height(300.0)
        .selected_text(shown)
        .show_ui(ui, |ui| {
            let label = format!("{} (built in)", fonts::BUNDLED);
            if ui
                .selectable_label(fonts::is_bundled(value), label)
                .clicked()
            {
                *value = fonts::BUNDLED.to_owned();
            }
            match fonts {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Looking for fonts…");
                    });
                }
                Some(list) => {
                    for f in list {
                        if ui.selectable_label(f == value, f).clicked() {
                            value.clone_from(f);
                        }
                    }
                }
            }
        });
}

fn vault_buttons(
    ui: &mut egui::Ui,
    status: Option<VaultStatus>,
    theme: &Theme,
) -> Option<VaultRequest> {
    let Some(status) = status else {
        ui.label("Not available (no settings folder).");
        return None;
    };
    let mut picked = None;
    let (text, color) = match status {
        VaultStatus::Absent => ("No master password set up yet.", theme.text_dim),
        VaultStatus::Locked => ("Locked.", theme.warning),
        VaultStatus::Unlocked => ("Unlocked.", theme.success),
    };
    ui.label(RichText::new(text).color(color.color()));
    let mut button = |ui: &mut egui::Ui, label: &str, request: VaultRequest| {
        if ui.button(label).clicked() {
            picked = Some(request);
        }
    };
    ui.horizontal_wrapped(|ui| match status {
        VaultStatus::Absent => {
            button(ui, "Set up a master password…", VaultRequest::Setup);
            button(ui, "Import a backup…", VaultRequest::Import);
        }
        VaultStatus::Locked => {
            button(ui, "Unlock…", VaultRequest::Unlock);
            button(ui, "Import a backup…", VaultRequest::Import);
        }
        VaultStatus::Unlocked => {
            button(ui, "Lock now", VaultRequest::Lock);
            button(ui, "Change master password…", VaultRequest::ChangePassword);
            button(ui, "Export a backup…", VaultRequest::Export);
            button(ui, "Import a backup…", VaultRequest::Import);
        }
    });
    if status != VaultStatus::Absent
        && ui
            .button(RichText::new("Delete saved passwords…").color(theme.danger.color()))
            .clicked()
    {
        picked = Some(VaultRequest::Reset);
    }
    picked
}

/// "new_tab" → "New tab", "toggle_multi_exec" → "Toggle MultiExec".
pub fn action_label(name: &str) -> String {
    let text = name
        .replace("multi_exec", "MultiExec")
        .replace("multi_paste", "MultiPaste")
        .replace('_', " ");
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => text,
    }
}

fn keys_page(ui: &mut egui::Ui, s: &mut Settings, c: &Context, theme: &Theme) {
    ui.label(
        RichText::new(
            "One or more shortcuts, separated by spaces, like Ctrl+Shift+T. \
             Empty or “none” turns one off.",
        )
        .color(theme.text_dim.color())
        .small(),
    );
    for p in c.keymap_problems {
        ui.label(RichText::new(p).color(theme.danger.color()).small());
    }
    ui.add_space(4.0);
    egui::Grid::new("settings-keys")
        .num_columns(3)
        .spacing([10.0, 6.0])
        .striped(true)
        .show(ui, |ui| {
            for (name, default) in DEFAULT_KEYBINDINGS {
                ui.label(action_label(name));
                let mut value = s
                    .keybindings
                    .get(*name)
                    .cloned()
                    .unwrap_or_else(|| (*default).to_owned());
                if ui
                    .add_sized([190.0, 20.0], egui::TextEdit::singleline(&mut value))
                    .changed()
                {
                    s.keybindings.insert((*name).to_owned(), value.clone());
                }
                let changed = value.trim() != *default;
                if ui
                    .add_enabled(
                        changed,
                        egui::Button::new(egui_phosphor::regular::ARROW_COUNTER_CLOCKWISE).small(),
                    )
                    .on_hover_text(format!("Back to {default}"))
                    .clicked()
                {
                    s.keybindings
                        .insert((*name).to_owned(), (*default).to_owned());
                }
                ui.end_row();
            }
        });
    ui.add_space(6.0);
    if ui.button("Reset all shortcuts").clicked() {
        s.keybindings = DEFAULT_KEYBINDINGS
            .iter()
            .map(|(a, k)| ((*a).to_owned(), (*k).to_owned()))
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context<'a>(themes: &'a [String], fonts: Option<&'a [String]>) -> Context<'a> {
        Context {
            themes,
            schemes: &[],
            scheme: &crate::terminal::colors::ColorScheme::DEFAULT_DARK,
            scheme_problems: &[],
            shells: &[],
            fonts,
            vault: Some(VaultStatus::Absent),
            keymap_problems: &[],
            no_glass: None,
            font_error: None,
            file_error: None,
            have_file: true,
        }
    }

    /// Runs one frame and returns the outcome and every text painted (with where).
    fn frame(
        ctx: &egui::Context,
        win: &mut SettingsWindow,
        s: &mut Settings,
        c: &Context,
        events: Vec<egui::Event>,
    ) -> (Outcome, Vec<(String, egui::Rect)>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 700.0),
            )),
            events,
            ..Default::default()
        };
        let theme = Theme::default();
        let mut outcome = Outcome::Open;
        let mut out = ctx.run_ui(input, |ui| outcome = show(ui.ctx(), win, s, c, &theme));
        out.textures_delta.clear();
        let mut texts = Vec::new();
        fn walk(shape: &egui::Shape, texts: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(t) => {
                    texts.push((t.galley.text().to_owned(), t.visual_bounding_rect()))
                }
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, texts)),
                _ => {}
            }
        }
        for s in &out.shapes {
            walk(&s.shape, &mut texts);
        }
        (outcome, texts)
    }

    fn click(at: egui::Pos2) -> Vec<egui::Event> {
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        vec![egui::Event::PointerMoved(at), button(true), button(false)]
    }

    fn find(texts: &[(String, egui::Rect)], text: &str) -> egui::Pos2 {
        texts
            .iter()
            .find(|(t, _)| t == text)
            .unwrap_or_else(|| {
                panic!(
                    "no {text:?} in {:?}",
                    texts.iter().map(|t| &t.0).collect::<Vec<_>>()
                )
            })
            .1
            .center()
    }

    #[test]
    fn pages_switch_and_a_click_changes_the_setting() {
        let ctx = egui::Context::default();
        let themes = vec!["glass-dark".to_owned(), "solid-light".to_owned()];
        let c = context(&themes, None);
        let mut win = SettingsWindow::new(Page::Appearance);
        let mut s = Settings::default();
        frame(&ctx, &mut win, &mut s, &c, Vec::new());
        let (_, texts) = frame(&ctx, &mut win, &mut s, &c, Vec::new());
        assert!(texts.iter().any(|(t, _)| t == "Glass tint"));
        let terminal = texts
            .iter()
            .find(|(t, _)| t.ends_with("Terminal"))
            .unwrap()
            .1
            .center();
        frame(&ctx, &mut win, &mut s, &c, click(terminal));
        assert_eq!(win.page, Page::Terminal);
        let (_, texts) = frame(&ctx, &mut win, &mut s, &c, Vec::new());
        assert!(!s.copy_on_select);
        let copy = find(&texts, "Copy as soon as text is selected");
        frame(&ctx, &mut win, &mut s, &c, click(copy));
        assert!(s.copy_on_select, "the checkbox wrote the setting");
        let (_, texts) = frame(&ctx, &mut win, &mut s, &c, Vec::new());
        let bar = find(&texts, "Bar");
        frame(&ctx, &mut win, &mut s, &c, click(bar));
        assert_eq!(s.cursor_style, "beam");
        let (_, texts) = frame(&ctx, &mut win, &mut s, &c, Vec::new());
        let close = find(&texts, "Close");
        let (outcome, _) = frame(&ctx, &mut win, &mut s, &c, click(close));
        assert_eq!(outcome, Outcome::Close);
    }

    /// The window draws whatever the settings hold, also values set by hand that no control
    /// offers (an unknown theme, a custom login order, odd keys).
    #[test]
    fn hand_edited_values_show_as_they_are() {
        let ctx = egui::Context::default();
        let themes = vec!["glass-dark".to_owned()];
        let fonts = vec!["Consolas".to_owned()];
        let c = context(&themes, Some(&fonts));
        let mut s = Settings {
            theme: "my-own".into(),
            font_family: "Cascadia Mono".into(),
            font_size: 17.5,
            ssh_auth_order: "password agent".into(),
            ssh_keys: vec![r"C:\keys\a".into(), r"C:\keys\b".into()],
            ..Settings::default()
        };
        s.keybindings.insert("new_tab".into(), "Ctrl+Alt+N".into());
        let mut win = SettingsWindow::new(Page::Appearance);
        let original = s.clone();
        let texts = |win: &mut SettingsWindow, s: &mut Settings| {
            frame(&ctx, win, s, &c, Vec::new());
            frame(&ctx, win, s, &c, Vec::new()).1
        };
        let t = texts(&mut win, &mut s);
        for want in ["my-own", "Cascadia Mono", "17.5"] {
            assert!(t.iter().any(|(x, _)| x == want), "{want} in {t:?}");
        }
        win.page = Page::Ssh;
        let t = texts(&mut win, &mut s);
        assert!(t.iter().any(|(x, _)| x == "password agent"));
        assert!(
            t.iter()
                .any(|(x, _)| x.contains(r"C:\keys\a") && x.contains(r"C:\keys\b"))
        );
        win.page = Page::Keys;
        let t = texts(&mut win, &mut s);
        assert!(t.iter().any(|(x, _)| x == "Ctrl+Alt+N"));
        assert_eq!(s, original, "drawing changes nothing");
    }

    #[test]
    fn the_security_page_asks_for_vault_work() {
        let ctx = egui::Context::default();
        let themes = Vec::new();
        let mut c = context(&themes, None);
        c.vault = Some(VaultStatus::Unlocked);
        let mut win = SettingsWindow::new(Page::Security);
        let mut s = Settings::default();
        frame(&ctx, &mut win, &mut s, &c, Vec::new());
        let (_, texts) = frame(&ctx, &mut win, &mut s, &c, Vec::new());
        let change = find(&texts, "Change master password…");
        let (outcome, _) = frame(&ctx, &mut win, &mut s, &c, click(change));
        assert_eq!(outcome, Outcome::Vault(VaultRequest::ChangePassword));
    }

    #[test]
    fn names_read_well() {
        assert_eq!(action_label("new_tab"), "New tab");
        assert_eq!(action_label("toggle_multi_exec"), "Toggle MultiExec");
        assert_eq!(action_label("tab_3"), "Tab 3");
        assert_eq!(Page::from_name("ssh"), Some(Page::Ssh));
        assert_eq!(Page::from_name("keyboard"), Some(Page::Keys));
        assert_eq!(Page::from_name("nope"), None);
    }
}
