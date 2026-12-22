//! The settings window: every `settings.toml` preference, a page per topic.
//!
//! It edits the app's [`Settings`] in place; the app sees the change the same frame, applies it
//! live and saves it (see `app/settings.rs`). Nothing here is kept apart from the settings, so a
//! hand-edited `settings.toml` that the app reloads shows at once.

use eframe::egui::{self, RichText};

use crate::config::bookmarks::Transfer;
use crate::config::settings::{DEFAULT_KEYBINDINGS, Settings};
use crate::transfer::queue::MAX_PARALLEL;
use crate::ui::dialog::{self, Dialog, Kind, Part};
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
    /// (Windows Hello is set up on this PC, it is set up for this vault) (T11.7).
    pub hello: (bool, bool),
    /// The Store copy: the Store updates it, so no update check is offered.
    pub packaged: bool,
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
    /// Windows Hello may unlock the vault from now on.
    EnableHello,
    DisableHello,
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
    ("acrylic", "Acrylic"),
    ("mica", "Mica"),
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
    let mut clicked = dialog::Actions::default();
    let shown = Dialog::new("settings", "Settings", theme)
        .width(680.0)
        .subtitle("Changes apply at once and are saved to settings.toml.")
        .icon(dialog::glyph(
            egui_phosphor::regular::GEAR_SIX,
            theme.accent_fg(),
            theme,
        ))
        // Several pages have multi-line boxes; the settings apply as they are typed anyway.
        .enter_submits(false)
        .show(ctx, |ui, part| match part {
            Part::Body => {
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(140.0);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for page in Page::ALL {
                            if nav_item(ui, page, win.page == page, theme).clicked() {
                                win.page = page;
                            }
                        }
                    });
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        if let Some(e) = c.file_error {
                            dialog::error(ui, e, theme);
                        }
                        egui::ScrollArea::vertical()
                            .id_salt(win.page.label())
                            .max_height(400.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if let Some(request) = page(ui, win, s, c, theme) {
                                    outcome = Outcome::Vault(request);
                                }
                            });
                    });
                });
            }
            Part::Footer => {
                if c.have_file
                    && dialog::button(
                        ui,
                        Some(egui_phosphor::regular::FILE_TEXT),
                        "Open settings.toml",
                        Kind::Normal,
                        true,
                        theme,
                    )
                    .clicked()
                {
                    outcome = Outcome::OpenFile;
                }
                clicked = dialog::actions(ui, None, "Close", Kind::Primary, true, theme);
            }
        });
    if clicked.primary || shown.close {
        outcome = Outcome::Close;
    }
    outcome
}

/// A page in the list on the left: icon and name, raised when it is the one shown.
fn nav_item(ui: &mut egui::Ui, page: Page, on: bool, theme: &Theme) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        egui::Vec2::new(ui.available_width(), 32.0),
        egui::Sense::click(),
    );
    let p = ui.painter();
    if on {
        p.rect_filled(rect, theme.widget_radius(), theme.raised_fill.color());
    } else if resp.hovered() {
        p.rect_filled(rect, theme.widget_radius(), theme.widget_fill.color());
    }
    let color = if on {
        theme.text
    } else {
        theme.dialog_text_dim
    };
    p.text(
        rect.left_center() + egui::vec2(10.0, 0.0),
        egui::Align2::LEFT_CENTER,
        format!("{}   {}", page.icon(), page.label()),
        theme.body_font(),
        color.color(),
    );
    if resp.has_focus() {
        p.rect_stroke(
            rect,
            theme.widget_radius(),
            egui::Stroke::new(2.0, theme.accent_fg()),
            egui::StrokeKind::Inside,
        );
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, on, page.label()));
    resp
}
/// How wide a single-line field or a drop-down is on a page.
const FIELD: f32 = 320.0;

fn page(
    ui: &mut egui::Ui,
    win: &mut SettingsWindow,
    s: &mut Settings,
    c: &Context,
    theme: &Theme,
) -> Option<VaultRequest> {
    ui.spacing_mut().item_spacing.y = 14.0;
    ui.spacing_mut().slider_width = FIELD - 90.0;
    // The rail alone is faint on a light card; the filled part shows the value.
    ui.visuals_mut().slider_trailing_fill = true;
    let note = |ui: &mut egui::Ui, text: &str| {
        dialog::note(ui, text, theme);
    };
    let mut request = None;
    match win.page {
        Page::Appearance => {
            dialog::labeled(ui, "Theme", theme, |ui| {
                combo(ui, "theme", &mut s.theme, c.themes, theme);
                // With `auto` the terminal follows the theme; otherwise say why it doesn't.
                if !s.color_scheme.eq_ignore_ascii_case("auto") {
                    note(
                        ui,
                        &format!(
                            "The terminal keeps its own colours ({}, under Terminal colours below) on every theme.",
                            s.color_scheme
                        ),
                    );
                    if dialog::button(
                        ui,
                        None,
                        "Let the terminal follow the theme",
                        Kind::Normal,
                        true,
                        theme,
                    )
                    .clicked()
                    {
                        s.color_scheme = "auto".into();
                    }
                }
            });

            dialog::labeled(ui, "Window glass", theme, |ui| {
                ui.add_enabled_ui(c.no_glass.is_none(), |ui| {
                    let mut current = BACKDROPS
                        .iter()
                        .find(|(v, _)| s.backdrop.eq_ignore_ascii_case(v))
                        .map_or("", |(v, _)| *v);
                    if dialog::segmented(
                        ui,
                        "backdrop",
                        &mut current,
                        &BACKDROPS,
                        FIELD + 80.0,
                        theme,
                    ) {
                        s.backdrop = current.to_owned();
                    }
                });
                match c.no_glass {
                    Some(why) => note(ui, &format!("Not available: {why}.")),
                    None => note(
                        ui,
                        "Acrylic blurs what is behind the window; Mica tints it.",
                    ),
                }
            });

            ui.add_enabled_ui(c.no_glass.is_none(), |ui| {
                let mut desktop = s.behind_glass.eq_ignore_ascii_case("desktop");
                if dialog::toggle_row(
                    ui,
                    &mut desktop,
                    "Show the desktop behind the glass",
                    "Off: the theme's own colours, the same on any wallpaper.",
                    theme,
                ) {
                    s.behind_glass = if desktop { "desktop" } else { "colors" }.to_owned();
                }
            });

            dialog::labeled(ui, "Glass tint", theme, |ui| {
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
                note(
                    ui,
                    "100 % is the theme's own; less is clearer, more is denser.",
                );
            });

            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                let mut own = s.terminal_opacity.is_none();
                if dialog::toggle_row(
                    ui,
                    &mut own,
                    "The theme's terminal opacity",
                    "Off: choose how much of the glass shows through the terminal.",
                    theme,
                ) {
                    s.terminal_opacity = if own { None } else { Some(0.8) };
                }
                if let Some(o) = s.terminal_opacity.as_mut() {
                    ui.add(
                        egui::Slider::new(o, 0.2..=1.0)
                            .custom_formatter(|v, _| format!("{:.0} %", v * 100.0)),
                    );
                }
            });

            // The terminal's own looks, apart from the theme: the user mistook the colour
            // scheme for the theme, so they are set apart under a heading.
            dialog::section(ui, "Terminal", theme);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                dialog::labeled(ui, "Font", theme, |ui| {
                    font_combo(ui, &mut s.font_family, c.fonts, theme);
                    if let Some(e) = c.font_error {
                        dialog::error(ui, e, theme);
                    }
                });
                dialog::labeled(ui, "Size", theme, |ui| {
                    ui.add(
                        egui::DragValue::new(&mut s.font_size)
                            .range(6.0..=48.0)
                            .speed(0.25)
                            .max_decimals(1)
                            .suffix(" pt"),
                    );
                });
            });

            dialog::labeled(ui, "Terminal colours", theme, |ui| {
                combo(ui, "scheme", &mut s.color_scheme, c.schemes, theme);
                swatches(ui, c.scheme);
                for p in c.scheme_problems {
                    dialog::error(ui, p.as_str(), theme);
                }
                note(
                    ui,
                    r"The terminal's colours only; the window's theme is set above. auto follows the theme; any other scheme keeps its colours on every theme. Your own: schemes\*.toml in the settings folder, read when this window opens.",
                );
            });
        }
        Page::Terminal => {
            dialog::labeled(ui, "Scrollback", theme, |ui| {
                ui.add(
                    egui::DragValue::new(&mut s.scrollback_lines)
                        .range(0..=MAX_SCROLLBACK)
                        .speed(100.0)
                        .suffix(" lines"),
                );
            });

            dialog::labeled(ui, "Cursor", theme, |ui| {
                let mut current = CURSORS
                    .iter()
                    .find(|(v, _)| s.cursor_style.eq_ignore_ascii_case(v))
                    .map_or("", |(v, _)| *v);
                if dialog::segmented(ui, "cursor", &mut current, &CURSORS, FIELD, theme) {
                    s.cursor_style = current.to_owned();
                }
            });
            dialog::toggle_row(
                ui,
                &mut s.cursor_blink,
                "Blinking cursor",
                "Programs can ask for another cursor (vim does).",
                theme,
            );

            dialog::section(ui, "Mouse and clipboard", theme);
            dialog::toggle_row(
                ui,
                &mut s.copy_on_select,
                "Copy as soon as text is selected",
                "",
                theme,
            );
            dialog::toggle_row(
                ui,
                &mut s.right_click_paste,
                "Right click pastes",
                "Shift+right-click opens the menu then.",
                theme,
            );
            dialog::toggle_row(
                ui,
                &mut s.confirm_multiline_paste,
                "Ask before pasting several lines into a program",
                "",
                theme,
            );
            dialog::toggle_row(
                ui,
                &mut s.osc52_clipboard,
                "Programs may copy to the clipboard",
                "OSC 52, e.g. tmux or vim over SSH. They can never read it.",
                theme,
            );
        }
        Page::Shells => {
            dialog::labeled(ui, "Default shell", theme, |ui| {
                let current = c
                    .shells
                    .iter()
                    .find(|(_, v)| v.eq_ignore_ascii_case(&s.default_shell))
                    .map_or(s.default_shell.as_str(), |(l, _)| l.as_str())
                    .to_owned();
                dialog::dropdown("settings-shell", theme)
                    .width(FIELD)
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
                        .desired_width(FIELD)
                        .hint_text("Or pwsh, cmd, busybox, wsl:Ubuntu or a path"),
                );
            });

            dialog::labeled(ui, "Start in", theme, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut s.start_directory)
                        .desired_width(FIELD)
                        .hint_text("Your home folder"),
                );
            });

            dialog::toggle_row(
                ui,
                &mut s.busybox_in_path,
                "Linux commands in PowerShell and Command Prompt too",
                "ls, grep, … come first on PATH, ahead of Windows' own find and sort.",
                theme,
            );
            note(ui, "Shell settings apply to shells opened from now on.");
        }
        Page::Ssh => {
            dialog::labeled(ui, "Log in with", theme, |ui| {
                let current = LOGIN_ORDERS
                    .iter()
                    .find(|(_, v)| *v == s.ssh_auth_order.trim())
                    .map_or(s.ssh_auth_order.as_str(), |(l, _)| l)
                    .to_owned();
                dialog::dropdown("settings-auth", theme)
                    .width(FIELD)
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
            });

            dialog::labeled(ui, "Keys to try", theme, |ui| {
                if parse_lines(&win.keys_text) != s.ssh_keys {
                    win.keys_text = s.ssh_keys.join("\n");
                }
                let edit = ui.add(
                    egui::TextEdit::multiline(&mut win.keys_text)
                        .desired_width(ui.available_width())
                        .desired_rows(3)
                        .hint_text("OpenSSH's in ~/.ssh (id_ed25519, id_ecdsa, id_rsa)"),
                );
                if edit.changed() {
                    s.ssh_keys = parse_lines(&win.keys_text);
                }
                note(ui, "Private key files, one per line.");
            });

            dialog::labeled(ui, "Keepalive", theme, |ui| {
                ui.add(
                    egui::DragValue::new(&mut s.ssh_keepalive_secs)
                        .range(0..=600)
                        .suffix(" s"),
                );
                note(ui, "Probe a quiet server this often; 0 = never.");
            });

            dialog::labeled(ui, "Host keys", theme, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut s.known_hosts_file)
                        .desired_width(ui.available_width())
                        .hint_text("climinal's own known_hosts"),
                );
                note(ui, r"Or OpenSSH's, e.g. C:\Users\you\.ssh\known_hosts.");
            });

            dialog::toggle_row(
                ui,
                &mut s.ssh_auto_reconnect,
                "Reconnect dropped connections by themselves",
                "",
                theme,
            );
            note(ui, "SSH settings apply to connections made from now on.");
        }
        Page::Sessions => {
            dialog::section(ui, "At start", theme);
            dialog::toggle_row(
                ui,
                &mut s.restore_workspace,
                "Reopen the last tabs and panes",
                "",
                theme,
            );
            ui.add_enabled_ui(s.restore_workspace, |ui| {
                dialog::toggle_row(
                    ui,
                    &mut s.restore_connect_remote,
                    "Reconnect SSH and Telnet by themselves",
                    "Off: they reopen as a button to connect.",
                    theme,
                );
            });
            dialog::toggle_row(
                ui,
                &mut s.start_page,
                "Begin on the start page",
                "When there is nothing to reopen: the start page (shells, favourites, recent) instead of the default shell.",
                theme,
            );
            if !c.packaged {
                let mut on = s.update_check == Some(true);
                if dialog::toggle_row(
                    ui,
                    &mut on,
                    "Check for updates once a day",
                    "Asks GitHub where the latest release is; a newer one shows in the title bar and on the start page. Nothing else is sent.",
                    theme,
                ) {
                    s.update_check = Some(on);
                }
            }
            dialog::toggle_row(
                ui,
                &mut s.tray_icon,
                "Show an icon in the notification area",
                "Its menu opens a bookmark or a shell in a new tab and brings the window up.",
                theme,
            );

            dialog::section(ui, "Session logs", theme);
            dialog::labeled(ui, "Folder", theme, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut s.log_dir)
                        .desired_width(f32::INFINITY)
                        .hint_text(r"Documents\climinal logs"),
                );
            });
            dialog::note(
                ui,
                "Plain text with a time on every line, escape sequences left out, one file per \
                 session: … menu → Log this session, or a bookmark's \"Log the session\" switch.",
                theme,
            );

            dialog::section(ui, "Tabs", theme);
            dialog::toggle_row(
                ui,
                &mut s.remote_exit_to_shell,
                "When a remote ends, carry on in the default shell in the same tab",
                "",
                theme,
            );
            dialog::toggle_row(
                ui,
                &mut s.confirm_close_running,
                "Ask before closing tabs with programs running",
                "",
                theme,
            );
            dialog::toggle_row(
                ui,
                &mut s.pane_headers,
                "A header on each pane of a split tab",
                "",
                theme,
            );
        }
        Page::Files => {
            dialog::labeled(ui, "Transfer with", theme, |ui| {
                dialog::segmented(
                    ui,
                    "transfer",
                    &mut s.file_transfer,
                    &[
                        (Transfer::Auto, "Automatic"),
                        (Transfer::Sftp, "SFTP"),
                        (Transfer::Scp, "SCP"),
                    ],
                    FIELD,
                    theme,
                );
                note(
                    ui,
                    "Automatic: SFTP, or SCP when the server has no SFTP. A bookmark can choose its own.",
                );
            });

            dialog::labeled(ui, "At the same time", theme, |ui| {
                ui.add(
                    egui::DragValue::new(&mut s.parallel_transfers)
                        .range(1..=MAX_PARALLEL)
                        .suffix(" transfers"),
                );
            });

            dialog::labeled(ui, "Edit files in", theme, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut s.editor)
                        .desired_width(ui.available_width())
                        .hint_text("Windows' app for the file type"),
                );
                note(
                    ui,
                    "A command line; {file} stands for the file (else it goes last).",
                );
            });
        }
        Page::Security => {
            dialog::section(ui, "Saved passwords", theme);
            request = vault_buttons(ui, c.vault, theme);

            if let Some(status) = c.vault.filter(|s| *s != VaultStatus::Absent) {
                dialog::section(ui, "Windows Hello", theme);
                request = hello_row(ui, status, c.hello, theme).or(request);
            }

            dialog::section(ui, "Lock the vault", theme);
            dialog::labeled(ui, "After this long without input", theme, |ui| {
                ui.add(
                    egui::DragValue::new(&mut s.vault_auto_lock_minutes)
                        .range(0..=1440)
                        .suffix(" min"),
                );
                note(ui, "0 = never.");
            });
            dialog::toggle_row(
                ui,
                &mut s.vault_lock_on_windows_lock,
                "When Windows locks or goes to sleep",
                "",
                theme,
            );
        }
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

/// A drop-down over `options`; a value that isn't one of them (hand-edited) still shows.
fn combo(ui: &mut egui::Ui, id: &str, value: &mut String, options: &[String], theme: &Theme) {
    dialog::dropdown(("settings", id), theme)
        .width(FIELD)
        .selected_text(value.as_str())
        .show_ui(ui, |ui| {
            for o in options {
                if ui.selectable_label(o == value, o).clicked() {
                    value.clone_from(o);
                }
            }
        });
}

fn font_combo(ui: &mut egui::Ui, value: &mut String, fonts: Option<&[String]>, theme: &Theme) {
    let shown = if fonts::is_bundled(value) {
        format!("{} (built in)", fonts::BUNDLED)
    } else {
        value.clone()
    };
    dialog::dropdown("settings-font", theme)
        .width(FIELD - 120.0)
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
        dialog::note(ui, "Not available (no settings folder).", theme);
        return None;
    };
    let mut picked = None;
    let (text, color) = match status {
        VaultStatus::Absent => ("No master password set up yet.", theme.dialog_text_dim),
        VaultStatus::Locked => ("Locked.", theme.warning),
        VaultStatus::Unlocked => ("Unlocked.", theme.success),
    };
    ui.label(RichText::new(text).color(color.color()));
    let mut button = |ui: &mut egui::Ui, label: &str, kind: Kind, request: VaultRequest| {
        if dialog::button(ui, None, label, kind, true, theme).clicked() {
            picked = Some(request);
        }
    };
    ui.horizontal_wrapped(|ui| {
        match status {
            VaultStatus::Absent => {
                button(
                    ui,
                    "Set up a master password…",
                    Kind::Normal,
                    VaultRequest::Setup,
                );
                button(ui, "Import a backup…", Kind::Normal, VaultRequest::Import);
            }
            VaultStatus::Locked => {
                button(ui, "Unlock…", Kind::Normal, VaultRequest::Unlock);
                button(ui, "Import a backup…", Kind::Normal, VaultRequest::Import);
            }
            VaultStatus::Unlocked => {
                button(ui, "Lock now", Kind::Normal, VaultRequest::Lock);
                button(
                    ui,
                    "Change master password…",
                    Kind::Normal,
                    VaultRequest::ChangePassword,
                );
                button(ui, "Export a backup…", Kind::Normal, VaultRequest::Export);
                button(ui, "Import a backup…", Kind::Normal, VaultRequest::Import);
            }
        }
        if status != VaultStatus::Absent {
            button(
                ui,
                "Delete saved passwords…",
                Kind::Danger,
                VaultRequest::Reset,
            );
        }
    });
    picked
}

/// The "Unlock with Windows Hello" switch: usable while the vault is unlocked (the master
/// password was just proven), read-only otherwise.
fn hello_row(
    ui: &mut egui::Ui,
    status: VaultStatus,
    (supported, enrolled): (bool, bool),
    theme: &Theme,
) -> Option<VaultRequest> {
    if !supported {
        dialog::note(
            ui,
            "Windows Hello is not set up on this PC (Settings → Accounts → Sign-in options).",
            theme,
        );
        return None;
    }
    let mut on = enrolled;
    let detail = if status == VaultStatus::Unlocked {
        "Face, fingerprint or PIN instead of the master password. The password keeps working \
         and is what the vault's own settings ask for."
    } else {
        "Unlock saved passwords with the master password to change this."
    };
    let mut picked = None;
    ui.add_enabled_ui(status == VaultStatus::Unlocked, |ui| {
        if dialog::toggle_row(ui, &mut on, "Unlock with Windows Hello", detail, theme) {
            picked = Some(if on {
                VaultRequest::EnableHello
            } else {
                VaultRequest::DisableHello
            });
        }
    });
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
    ui.spacing_mut().item_spacing.y = 8.0;
    dialog::note(
        ui,
        "One or more shortcuts, separated by spaces, like Ctrl+Shift+T. \
         Empty or “none” turns one off.",
        theme,
    );
    for p in c.keymap_problems {
        dialog::error(ui, p.as_str(), theme);
    }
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
                    .add(egui::TextEdit::singleline(&mut value).desired_width(190.0))
                    .changed()
                {
                    s.keybindings.insert((*name).to_owned(), value.clone());
                }
                let changed = value.trim() != *default;
                if ui
                    .add_enabled(
                        changed,
                        egui::Button::new(egui_phosphor::regular::ARROW_COUNTER_CLOCKWISE),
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
    if dialog::button(ui, None, "Reset all shortcuts", Kind::Normal, true, theme).clicked() {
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
            hello: (false, false),
            packaged: false,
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
        assert!(t.iter().any(|(x, _)| x == "my-own"), "my-own in {t:?}");
        // The font and its size are below the fold of the Appearance page: scroll to them.
        let page = find(&t, "Window glass");
        let wheel = |dy: f32| {
            vec![
                egui::Event::PointerMoved(page),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, dy),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        frame(&ctx, &mut win, &mut s, &c, wheel(-600.0));
        let t = texts(&mut win, &mut s);
        for want in ["Cascadia Mono", "17.5"] {
            assert!(t.iter().any(|(x, _)| x == want), "{want} in {t:?}");
        }
        // Back to the top, so the scrolling (smoothed over frames) does not reach the next pages.
        frame(&ctx, &mut win, &mut s, &c, wheel(600.0));
        texts(&mut win, &mut s);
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
