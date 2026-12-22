//! The bookmark editor: create or edit an SSH, Telnet or local-shell bookmark.
//!
//! Draws from a draft and returns an [`Outcome`]; the app saves the bookmark (through
//! `BookmarkSync`) and its secrets (in the vault), and runs "Test connection".

use eframe::egui;
use zeroize::Zeroizing;

use crate::config::bookmarks::{Bookmark, BookmarkKind, Transfer, normalize_folder};
use crate::keys::catalog::{KeyCatalog, KeySource};
use crate::ui::dialog::{self, Dialog, Kind, Part};
use crate::ui::icon_set::{self, IconCache};
use crate::ui::key_picker;
use crate::ui::theme::Theme;

/// The login orders offered: (label, `auth_order` value; None = the settings' order).
const LOGIN_ORDERS: [(&str, Option<&str>); 6] = [
    ("Default (from the settings)", None),
    ("Agent, key, then password", Some("agent key password")),
    ("Key, then password", Some("key password")),
    ("Key only", Some("key")),
    ("Agent only", Some("agent")),
    ("Password only", Some("password")),
];

/// What to do with a saved secret.
#[derive(Debug, PartialEq, Eq)]
pub enum SecretEdit {
    Keep,
    Set(Zeroizing<String>),
    Forget,
}

impl SecretEdit {
    fn from(text: &Zeroizing<String>, forget: bool) -> Self {
        if forget {
            Self::Forget
        } else if text.is_empty() {
            Self::Keep
        } else {
            Self::Set(text.clone())
        }
    }
}

#[derive(Debug)]
pub enum Outcome {
    Open,
    Cancel,
    Save {
        bookmark: Bookmark,
        is_new: bool,
        password: SecretEdit,
        passphrase: SecretEdit,
    },
    /// "Browse…" in the key picker.
    BrowseKey,
    /// "Test connection" with what is in the form now.
    Test(Bookmark),
    /// The icon button: open the icon chooser, then [`Editor::set_icon`].
    ChooseIcon,
}

/// "Test connection": running, or how it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestState {
    Running,
    Done(Result<String, String>),
}

pub struct Editor {
    draft: Bookmark,
    is_new: bool,
    port: String,
    /// SSH port forwards, one per line (`draft.forwards` joined).
    forwards: String,
    /// SSH jump hosts (`draft.jump`), as typed.
    jump: String,
    /// The tab's title (`draft.tab_title`), as typed (T11.8).
    tab_title: String,
    key: Option<KeySource>,
    password: Zeroizing<String>,
    forget_password: bool,
    passphrase: Zeroizing<String>,
    forget_passphrase: bool,
    /// Show the inline errors (after Save was clicked once).
    checked: bool,
    focus: bool,
    /// "Browse…" was clicked in the key picker.
    browse: bool,
    pub test: Option<TestState>,
}

impl Editor {
    pub fn new_bookmark(kind: BookmarkKind, folder: &str) -> Self {
        let mut b = Bookmark::new(kind, "");
        b.folder = normalize_folder(folder);
        Self::from_draft(b, true)
    }

    /// Prefilled, but not saved yet ("Save as bookmark").
    pub fn new_from(bookmark: Bookmark) -> Self {
        Self::from_draft(bookmark, true)
    }

    pub fn edit(bookmark: &Bookmark) -> Self {
        Self::from_draft(bookmark.clone(), false)
    }

    fn from_draft(draft: Bookmark, is_new: bool) -> Self {
        Self {
            port: draft.port.map(|p| p.to_string()).unwrap_or_default(),
            forwards: draft.forwards.join("\n"),
            jump: draft.jump.clone().unwrap_or_default(),
            tab_title: draft.tab_title.clone().unwrap_or_default(),
            key: draft
                .key
                .as_deref()
                .filter(|k| !k.trim().is_empty())
                .map(key_source),
            draft,
            is_new,
            password: Zeroizing::default(),
            forget_password: false,
            passphrase: Zeroizing::default(),
            forget_passphrase: false,
            checked: false,
            focus: true,
            browse: false,
            test: None,
        }
    }

    /// The key the form names, if any.
    pub fn key(&self) -> Option<&KeySource> {
        self.key.as_ref()
    }

    /// A key file picked with "Browse…".
    pub fn set_key(&mut self, key: KeySource) {
        self.key = Some(key);
    }

    /// The bookmark as the form describes it now.
    fn bookmark(&self) -> Bookmark {
        let mut b = self.draft.clone();
        b.name = b.name.trim().to_owned();
        b.host = b.host.trim().to_owned();
        b.user = b.user.trim().to_owned();
        b.folder = normalize_folder(&b.folder);
        b.port = self.port.trim().parse().ok();
        let network = b.kind != BookmarkKind::Local;
        let ssh = b.kind == BookmarkKind::Ssh;
        // A bookmark without a name is named after where it goes.
        if b.name.is_empty() {
            b.name = match b.kind {
                BookmarkKind::Local => b.shell.clone().unwrap_or_else(|| "Local shell".into()),
                _ => b.host.clone(),
            };
        }
        // Only the fields of its kind are kept.
        if b.kind != BookmarkKind::Telnet {
            b.login_prompt = None;
            b.password_prompt = None;
        }
        b.login_prompt = b.login_prompt.filter(|p| !p.trim().is_empty());
        b.password_prompt = b.password_prompt.filter(|p| !p.trim().is_empty());
        if !ssh {
            b.key = None;
            b.auth_order = None;
            b.transfer = Transfer::Auto;
            b.follow_cwd = false;
            b.persistent_shell = false;
        } else {
            b.key = self.key.as_ref().map(key_text);
        }
        b.jump = ssh
            .then(|| self.jump.trim())
            .filter(|j| !j.is_empty())
            .map(str::to_owned);
        b.forwards = if ssh {
            self.forwards
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        } else {
            Vec::new()
        };
        if !network {
            b.host.clear();
            b.port = None;
            b.user.clear();
            b.auto_reconnect = None;
        } else {
            b.shell = None;
            b.start_dir = None;
        }
        b.shell = b.shell.filter(|s| !s.trim().is_empty());
        b.start_dir = b.start_dir.filter(|s| !s.trim().is_empty());
        b.tab_title = Some(self.tab_title.trim())
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        b.tab_color = b.tab_color.filter(|c| !c.is_empty());
        b
    }

    /// Inline errors: (field, message).
    fn problems(&self) -> Vec<(Field, String)> {
        let mut out = Vec::new();
        let b = &self.draft;
        if b.kind != BookmarkKind::Local {
            let host = b.host.trim();
            if host.is_empty() {
                out.push((Field::Host, "Enter a host name or address".to_owned()));
            } else if host.chars().any(char::is_whitespace) {
                out.push((Field::Host, "A host can't contain spaces".to_owned()));
            }
            let port = self.port.trim();
            if !port.is_empty() && !matches!(port.parse::<u16>(), Ok(1..)) {
                out.push((
                    Field::Port,
                    "The port must be a number from 1 to 65535".to_owned(),
                ));
            }
        }
        if b.name.trim().is_empty() && b.kind != BookmarkKind::Local && b.host.trim().is_empty() {
            out.push((Field::Name, "Give it a name".to_owned()));
        }
        if b.kind == BookmarkKind::Ssh
            && let Some(why) = jump_problem(&self.jump, &b.name)
        {
            out.push((Field::Jump, why));
        }
        if b.kind == BookmarkKind::Ssh {
            let lines: Vec<String> = self.forwards.lines().map(str::to_owned).collect();
            let (_, bad) = crate::transport::forward::Forward::parse_lines(&lines);
            if let Some((line, why)) = bad.first() {
                out.push((Field::Forwards, format!("{line:?}: {why}")));
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Name,
    Host,
    Port,
    Forwards,
    Jump,
}

/// What is wrong with a jump host line: a hop that looks like an address but isn't one, or
/// the bookmark itself. A bare word is a bookmark name, checked when connecting.
fn jump_problem(jump: &str, own_name: &str) -> Option<String> {
    for hop in jump.split(',').map(str::trim) {
        if hop.is_empty() {
            if jump.trim().is_empty() {
                return None;
            }
            return Some("An empty hop between commas".to_owned());
        }
        if hop.eq_ignore_ascii_case(own_name.trim()) {
            return Some("A bookmark cannot jump through itself".to_owned());
        }
        if hop.contains(['@', ':'])
            && let Err(e) = crate::transport::ssh::SshTarget::parse(hop, "user")
        {
            return Some(format!("{hop:?}: {e}"));
        }
    }
    None
}

/// A bookmark's `key` text as a key source: `vault:<name>`, else a file (`~` = home).
pub fn key_source(key: &str) -> KeySource {
    let key = key.trim();
    if let Some(name) = key.strip_prefix("vault:") {
        return KeySource::Vault(name.to_owned());
    }
    let home = std::env::var_os("USERPROFILE").map(std::path::PathBuf::from);
    let path = match (key.strip_prefix("~/").or(key.strip_prefix("~\\")), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => std::path::PathBuf::from(key),
    };
    KeySource::File(path)
}

/// The reverse of [`key_source`].
pub fn key_text(key: &KeySource) -> String {
    match key {
        KeySource::Vault(name) => format!("vault:{name}"),
        KeySource::File(path) => path.display().to_string(),
    }
}

/// Everything the dialog needs from the app.
pub struct Context<'a> {
    pub folders: &'a [String],
    /// Installed shells: (`default_shell` value, name).
    pub shells: &'a [(String, String)],
    pub keys: &'a KeyCatalog,
    /// Whether the vault is unlocked (otherwise saving a secret asks for the master password).
    pub vault_open: bool,
    pub icons: &'a IconCache,
    /// Another dialog (the icon chooser) is on top: Enter and Esc are its.
    pub covered: bool,
}

/// The card's inner width: two columns with [`COLUMN_GAP`] between them.
const WIDTH: f32 = 752.0;
const COLUMN_GAP: f32 = 32.0;
/// Between two fields side by side (Name | Folder, Host | Port).
const PAIR_GAP: f32 = 12.0;
const PORT_WIDTH: f32 = 96.0;

pub fn show(ctx: &egui::Context, ed: &mut Editor, app: &Context, theme: &Theme) -> Outcome {
    let mut outcome = Outcome::Open;
    let focus = std::mem::take(&mut ed.focus);
    let problems = ed.problems();
    let drawn = app.icons.resolve(
        ctx,
        ed.draft.icon.as_deref(),
        crate::ui::sidebar::kind_icon(&ed.draft),
    );
    let icon_color = ed
        .draft
        .icon_color
        .as_deref()
        .and_then(icon_set::parse_color)
        .unwrap_or(theme.accent_fg());
    let title = if ed.is_new {
        "New bookmark"
    } else {
        "Edit bookmark"
    };
    let mut clicked = dialog::Actions::default();
    let shown = Dialog::new("bookmark-editor", title, theme)
        .width(WIDTH)
        .subtitle(ed.subtitle(app))
        .icon_button(
            move |p, rect| drawn.paint(p, rect.center(), rect.height(), icon_color),
            "Change the icon",
        )
        .covered(app.covered)
        .show(ctx, |ui, part| match part {
            Part::Body => body(ui, ed, app, &problems, focus, theme),
            Part::Footer => {
                if ed.draft.kind != BookmarkKind::Local && test_row(ui, ed, &problems, theme) {
                    outcome = Outcome::Test(ed.bookmark());
                }
                clicked = dialog::actions(ui, Some("Cancel"), "Save", Kind::Primary, true, theme);
            }
        });
    if shown.icon {
        outcome = Outcome::ChooseIcon;
    }
    if clicked.primary || shown.enter {
        ed.checked = true;
        if problems.is_empty() {
            outcome = Outcome::Save {
                bookmark: ed.bookmark(),
                is_new: ed.is_new,
                password: SecretEdit::from(&ed.password, ed.forget_password),
                passphrase: SecretEdit::from(&ed.passphrase, ed.forget_passphrase),
            };
        }
    }
    if clicked.cancel || shown.close {
        outcome = Outcome::Cancel;
    }
    if matches!(outcome, Outcome::Open) && ed.key_browse_requested() {
        outcome = Outcome::BrowseKey;
    }
    outcome
}

impl Editor {
    fn key_browse_requested(&mut self) -> bool {
        std::mem::take(&mut self.browse)
    }

    /// The icon chooser's result.
    pub fn set_icon(&mut self, icon: Option<String>, color: Option<String>) {
        self.draft.icon = icon;
        self.draft.icon_color = color;
    }

    /// The form's bookmark as it is now (for the icon chooser's title and default icon).
    pub fn draft(&self) -> &Bookmark {
        &self.draft
    }

    /// Under the title: `Folder / Sub · user@host:port` (or the shell).
    fn subtitle(&self, app: &Context) -> String {
        let b = &self.draft;
        let folder = normalize_folder(&b.folder).replace('/', " / ");
        let place = match b.kind {
            BookmarkKind::Local => {
                let shell = b.shell.as_deref().map(str::trim).unwrap_or_default();
                if shell.is_empty() {
                    "Default shell".to_owned()
                } else {
                    app.shells
                        .iter()
                        .find(|(id, _)| id.eq_ignore_ascii_case(shell))
                        .map_or_else(|| shell.to_owned(), |(_, name)| name.clone())
                }
            }
            kind => {
                let host = b.host.trim();
                let user = b.user.trim();
                let port = match self.port.trim() {
                    "" if kind == BookmarkKind::Ssh => "22",
                    "" => "23",
                    p => p,
                };
                match (host, user) {
                    ("", _) => String::new(),
                    (h, "") => format!("{h}:{port}"),
                    (h, u) => format!("{u}@{h}:{port}"),
                }
            }
        };
        [folder, place]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// The type row, then the two columns.
fn body(
    ui: &mut egui::Ui,
    ed: &mut Editor,
    app: &Context,
    problems: &[(Field, String)],
    focus: bool,
    theme: &Theme,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 14.0;
        dialog::segmented(
            ui,
            "bookmark-type",
            &mut ed.draft.kind,
            &[
                (BookmarkKind::Ssh, "SSH"),
                (BookmarkKind::Telnet, "Telnet"),
                (BookmarkKind::Local, "Local shell"),
            ],
            330.0,
            theme,
        );
        if ed.draft.kind == BookmarkKind::Telnet {
            dialog::warning(ui, "Unencrypted: the password is sent in clear text", theme);
        }
    });
    ui.add_space(6.0);
    dialog::divider(ui, theme);
    ui.add_space(8.0);
    // The SSH form is the tallest: the others keep its height, so the footer stays put when
    // the type changes.
    let min_height = if ed.draft.kind == BookmarkKind::Ssh {
        0.0
    } else {
        ssh_height(ui, ed, app, theme)
    };
    columns(ui, ed, app, problems, focus, min_height, theme);
}

/// How tall the columns are for an SSH bookmark with a key: laid out unseen, with its own ids.
fn ssh_height(ui: &mut egui::Ui, ed: &Editor, app: &Context, theme: &Theme) -> f32 {
    let mut draft = ed.draft.clone();
    draft.kind = BookmarkKind::Ssh;
    let mut probe = Editor::from_draft(draft, ed.is_new);
    probe.key = Some(KeySource::Vault(String::new()));
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("bookmark-editor-ssh-probe")
            .max_rect(ui.max_rect())
            .invisible(),
    );
    columns(&mut child, &mut probe, app, &[], false, 0.0, theme);
    child.min_rect().height()
}

fn columns(
    ui: &mut egui::Ui,
    ed: &mut Editor,
    app: &Context,
    problems: &[(Field, String)],
    focus: bool,
    min_height: f32,
    theme: &Theme,
) {
    let width = (ui.available_width() - COLUMN_GAP) / 2.0;
    ui.horizontal_top(|ui| {
        ui.set_min_height(min_height);
        ui.spacing_mut().item_spacing.x = COLUMN_GAP;
        column(ui, width, 10.0, |ui| {
            left_column(ui, ed, app, problems, focus, width, theme);
        });
        column(ui, width, 10.0, |ui| {
            right_column(ui, ed, problems, width, theme)
        });
    });
}

/// A top-down column `width` wide, `gap` between its rows.
fn column<R>(ui: &mut egui::Ui, width: f32, gap: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.allocate_ui_with_layout(
        egui::Vec2::new(width, 0.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing = egui::Vec2::new(8.0, gap);
            add(ui)
        },
    )
    .inner
}

/// Two fields side by side, `first` wide and the rest for the second.
fn pair<S>(
    ui: &mut egui::Ui,
    state: &mut S,
    first: f32,
    a: impl FnOnce(&mut egui::Ui, &mut S),
    b: impl FnOnce(&mut egui::Ui, &mut S, f32),
) {
    let second = ui.available_width() - first - PAIR_GAP;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = PAIR_GAP;
        column(ui, first, 6.0, |ui| a(ui, state));
        column(ui, second, 6.0, |ui| b(ui, state, second));
    });
}

fn text(ui: &mut egui::Ui, value: &mut String, hint: &str, width: f32) -> egui::Response {
    ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(hint)
            .desired_width(width),
    )
}

fn field_error(
    ui: &mut egui::Ui,
    ed: &Editor,
    problems: &[(Field, String)],
    field: Field,
    theme: &Theme,
) {
    if !ed.checked {
        return;
    }
    if let Some((_, message)) = problems.iter().find(|(f, _)| *f == field) {
        dialog::error(ui, message.as_str(), theme);
    }
}

/// Connection, then (for SSH and Telnet) Login with the password, as in the mockup.
fn left_column(
    ui: &mut egui::Ui,
    ed: &mut Editor,
    app: &Context,
    problems: &[(Field, String)],
    focus: bool,
    width: f32,
    theme: &Theme,
) {
    let kind = ed.draft.kind;
    dialog::section(ui, "Connection", theme);
    let half = (width - PAIR_GAP) / 2.0;
    pair(
        ui,
        ed,
        half,
        |ui, ed| {
            let name = dialog::labeled(ui, "Name", theme, |ui| {
                text(ui, &mut ed.draft.name, "Defaults to the host", half)
            });
            if focus {
                name.request_focus();
            }
            field_error(ui, ed, problems, Field::Name, theme);
        },
        |ui, ed, w| folder_field(ui, ed, app, w, theme),
    );
    if kind == BookmarkKind::Local {
        shell_field(ui, ed, app, width, theme);
        return;
    }
    let host_w = width - PORT_WIDTH - PAIR_GAP;
    pair(
        ui,
        ed,
        host_w,
        |ui, ed| {
            dialog::labeled(ui, "Host", theme, |ui| {
                text(
                    ui,
                    &mut ed.draft.host,
                    "server.example.com or 10.0.0.5",
                    host_w,
                )
            });
            field_error(ui, ed, problems, Field::Host, theme);
        },
        |ui, ed, w| {
            let default = if kind == BookmarkKind::Ssh {
                "22"
            } else {
                "23"
            };
            dialog::labeled(ui, "Port", theme, |ui| text(ui, &mut ed.port, default, w));
            field_error(ui, ed, problems, Field::Port, theme);
        },
    );
    let hint = if kind == BookmarkKind::Ssh {
        "Your Windows user name"
    } else {
        "Typed at the device's login: prompt"
    };
    dialog::labeled(ui, "User", theme, |ui| {
        text(ui, &mut ed.draft.user, hint, width)
    });
    if kind == BookmarkKind::Ssh {
        dialog::labeled(ui, "Jump host", theme, |ui| {
            text(
                ui,
                &mut ed.jump,
                "A bookmark's name, or user@host[:port]; commas for several",
                width,
            )
        });
        field_error(ui, ed, problems, Field::Jump, theme);
    }

    ui.add_space(8.0);
    dialog::section(ui, "Login", theme);
    if kind == BookmarkKind::Ssh {
        login_order(ui, ed, width, theme);
        dialog::labeled(ui, "SSH key", theme, |ui| {
            let picked = key_picker::show(ui, "bookmark-key", &mut ed.key, app.keys, theme);
            if picked.browse {
                ed.browse = true;
            }
        });
    } else {
        login_prompts(ui, ed, width, theme);
    }
    secrets(ui, ed, app, width, theme);
}

/// Files (SSH), then Session; for a local shell, Session alone.
fn right_column(
    ui: &mut egui::Ui,
    ed: &mut Editor,
    problems: &[(Field, String)],
    width: f32,
    theme: &Theme,
) {
    if ed.draft.kind == BookmarkKind::Ssh {
        dialog::section(ui, "Files", theme);
        dialog::labeled(ui, "File transfer", theme, |ui| {
            dialog::segmented(
                ui,
                "bookmark-transfer",
                &mut ed.draft.transfer,
                &[
                    (Transfer::Auto, "As in settings"),
                    (Transfer::Sftp, "SFTP"),
                    (Transfer::Scp, "SCP"),
                ],
                width,
                theme,
            );
        });
        dialog::toggle_row(
            ui,
            &mut ed.draft.follow_cwd,
            "File panel follows the shell's folder",
            "The panel opens wherever you cd",
            theme,
        );
        ui.add_space(8.0);
    }
    session(ui, ed, width, theme);
    ui.add_space(8.0);
    tab(ui, ed, width, theme);
    if ed.draft.kind == BookmarkKind::Ssh {
        ui.add_space(8.0);
        forwards(ui, ed, problems, width, theme);
    }
}

/// Tab colours to pick from (T11.8).
const TAB_COLORS: [(&str, &str); 8] = [
    ("#e5484d", "Red"),
    ("#f76b15", "Orange"),
    ("#f5d90a", "Yellow"),
    ("#30a46c", "Green"),
    ("#12a594", "Teal"),
    ("#0090ff", "Blue"),
    ("#8e4ec6", "Purple"),
    ("#e93d82", "Pink"),
];

/// The tab's own title and colour (T11.8).
fn tab(ui: &mut egui::Ui, ed: &mut Editor, width: f32, theme: &Theme) {
    dialog::section(ui, "Tab", theme);
    dialog::labeled(ui, "Tab title", theme, |ui| {
        text(ui, &mut ed.tab_title, "The bookmark's name", width)
    });
    dialog::labeled(ui, "Tab colour", theme, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let current = ed.draft.tab_color.as_deref().unwrap_or("");
            let mut pick: Option<Option<String>> = None;
            let ring = theme.text.color();
            // "None" first: a crossed circle.
            let (r, resp) = ui.allocate_exact_size(egui::Vec2::splat(22.0), egui::Sense::click());
            let p = ui.painter();
            p.circle_stroke(
                r.center(),
                8.0,
                egui::Stroke::new(1.5, theme.text_dim.color()),
            );
            p.line_segment(
                [
                    r.center() + egui::Vec2::new(-5.0, 5.0),
                    r.center() + egui::Vec2::new(5.0, -5.0),
                ],
                egui::Stroke::new(1.5, theme.text_dim.color()),
            );
            if current.is_empty() {
                p.circle_stroke(r.center(), 10.5, egui::Stroke::new(1.5, ring));
            }
            if resp.on_hover_text("No colour").clicked() {
                pick = Some(None);
            }
            for (hex, name) in TAB_COLORS {
                let (r, resp) =
                    ui.allocate_exact_size(egui::Vec2::splat(22.0), egui::Sense::click());
                let color = icon_set::parse_color(hex).unwrap_or(theme.accent_fg());
                let p = ui.painter();
                p.circle_filled(r.center(), 8.0, color);
                if current.eq_ignore_ascii_case(hex) {
                    p.circle_stroke(r.center(), 10.5, egui::Stroke::new(1.5, ring));
                }
                if resp.on_hover_text(name).clicked() {
                    pick = Some(Some(hex.to_owned()));
                }
            }
            if let Some(color) = pick {
                ed.draft.tab_color = color;
            }
        });
    });
}

/// SSH port forwards, one per line, started with the session (T11.1).
fn forwards(
    ui: &mut egui::Ui,
    ed: &mut Editor,
    problems: &[(Field, String)],
    width: f32,
    theme: &Theme,
) {
    dialog::section(ui, "Port forwards", theme);
    dialog::labeled(ui, "One per line", theme, |ui| {
        ui.add(
            egui::TextEdit::multiline(&mut ed.forwards)
                .desired_rows(3)
                .desired_width(width)
                .font(egui::TextStyle::Monospace)
                .hint_text("8080:localhost:80\nR 2222:localhost:22\nD 1080"),
        );
    });
    dialog::note(
        ui,
        "L port:host:hostport (local, the default), R port:host:hostport (remote), \
         D port (SOCKS5 proxy). They start with the session; see … → Tunnels.",
        theme,
    );
    field_error(ui, ed, problems, Field::Forwards, theme);
}

/// How the session runs: tmux/screen and reconnecting, or a local shell's start folder.
fn session(ui: &mut egui::Ui, ed: &mut Editor, width: f32, theme: &Theme) {
    dialog::section(ui, "Session", theme);
    dialog::toggle_row(
        ui,
        &mut ed.draft.log,
        "Log the session to a file",
        "Plain text with timestamps, in the logs folder (Settings → Sessions)",
        theme,
    );
    match ed.draft.kind {
        BookmarkKind::Ssh | BookmarkKind::Telnet => {
            if ed.draft.kind == BookmarkKind::Ssh {
                dialog::toggle_row(
                    ui,
                    &mut ed.draft.persistent_shell,
                    "Keep the shell running on the server",
                    "Runs in tmux or screen and reattaches after a drop",
                    theme,
                );
            }
            dialog::labeled(ui, "Reconnect", theme, |ui| {
                let label = |v: Option<bool>| match v {
                    None => "Default (from the settings)",
                    Some(true) => "Automatically",
                    Some(false) => "Only when asked",
                };
                dialog::dropdown("bookmark-reconnect", theme)
                    .selected_text(label(ed.draft.auto_reconnect))
                    .width(width)
                    .show_ui(ui, |ui| {
                        for v in [None, Some(true), Some(false)] {
                            ui.selectable_value(&mut ed.draft.auto_reconnect, v, label(v));
                        }
                    });
            });
        }
        BookmarkKind::Local => {
            dialog::labeled(ui, "Start in", theme, |ui| {
                text(
                    ui,
                    ed.draft.start_dir.get_or_insert_default(),
                    "The start_directory setting, else home",
                    width,
                )
            });
        }
    }
}

/// The folder: one field, typed (`/` for subfolders) or picked from the arrow inside it.
fn folder_field(ui: &mut egui::Ui, ed: &mut Editor, app: &Context, width: f32, theme: &Theme) {
    dialog::labeled(ui, "Folder", theme, |ui| {
        let edit = ui.add(
            egui::TextEdit::singleline(&mut ed.draft.folder)
                .hint_text("Top level")
                .desired_width(width)
                .margin(egui::Margin {
                    left: 10,
                    right: 34,
                    top: 7,
                    bottom: 7,
                }),
        );
        let caret = egui::Rect::from_center_size(
            egui::pos2(edit.rect.right() - 17.0, edit.rect.center().y),
            egui::Vec2::splat(26.0),
        );
        let sense = if app.folders.is_empty() {
            egui::Sense::hover()
        } else {
            egui::Sense::click()
        };
        let pick = ui.interact(caret, ui.scope_id().with("folder-pick"), sense);
        if pick.hovered() && !app.folders.is_empty() {
            ui.painter()
                .rect_filled(caret, 6.0, theme.widget_hover.color());
        }
        ui.painter().text(
            caret.center(),
            egui::Align2::CENTER_CENTER,
            egui_phosphor::regular::CARET_DOWN,
            theme.icon_font(theme.size.icon),
            theme.dialog_text_dim.color(),
        );
        let pick = pick.on_hover_text("Pick a folder");
        egui::Popup::menu(&pick)
            .align(egui::RectAlign::BOTTOM_END)
            .width(width)
            .show(|ui| {
                if ui.button("(Top level)").clicked() {
                    ed.draft.folder.clear();
                }
                for f in app.folders {
                    if ui.button(f).clicked() {
                        ed.draft.folder = f.clone();
                    }
                }
            });
    });
}

fn login_order(ui: &mut egui::Ui, ed: &mut Editor, width: f32, theme: &Theme) {
    dialog::labeled(ui, "Log in with", theme, |ui| {
        let current = ed.draft.auth_order.clone();
        let label = LOGIN_ORDERS
            .iter()
            .find(|(_, v)| v.map(str::to_owned) == current)
            .map_or_else(
                || format!("Custom: {}", current.clone().unwrap_or_default()),
                |(l, _)| (*l).to_owned(),
            );
        dialog::dropdown("bookmark-login-order", theme)
            .selected_text(label)
            .width(width)
            .show_ui(ui, |ui| {
                for (l, v) in LOGIN_ORDERS {
                    let value = v.map(str::to_owned);
                    if ui
                        .selectable_label(ed.draft.auth_order == value, l)
                        .clicked()
                    {
                        ed.draft.auth_order = value;
                    }
                }
            });
    });
}

/// Telnet: how the device's prompts end, if not the usual ones.
fn login_prompts(ui: &mut egui::Ui, ed: &mut Editor, width: f32, theme: &Theme) {
    let half = (width - PAIR_GAP) / 2.0;
    pair(
        ui,
        ed,
        half,
        |ui, ed| {
            dialog::labeled(ui, "Login prompt", theme, |ui| {
                text(
                    ui,
                    ed.draft.login_prompt.get_or_insert_default(),
                    "login: | username:",
                    half,
                )
            });
        },
        |ui, ed, w| {
            dialog::labeled(ui, "Password prompt", theme, |ui| {
                text(
                    ui,
                    ed.draft.password_prompt.get_or_insert_default(),
                    "password:",
                    w,
                )
            });
        },
    );
    dialog::note(
        ui,
        "Only if the device's prompts end differently. Separate alternatives with |.",
        theme,
    );
}

/// The password (and the key's passphrase), kept in the vault.
fn secrets(ui: &mut egui::Ui, ed: &mut Editor, app: &Context, width: f32, theme: &Theme) {
    let ssh = ed.draft.kind == BookmarkKind::Ssh;
    let hint = if ssh {
        "Not saved: asked when connecting"
    } else {
        "Typed at the device's Password: prompt"
    };
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        secret_field(
            ui,
            "Password",
            hint,
            &mut ed.password,
            ed.draft.password_saved,
            &mut ed.forget_password,
            width,
            theme,
        );
        // Once one is saved the field's hint says so.
        if !ed.draft.password_saved {
            dialog::note(
                ui,
                "Saved in the encrypted vault, never in the bookmarks file.",
                theme,
            );
        }
        if ssh && !ed.password.is_empty() {
            dialog::note(
                ui,
                "Tip: an SSH key (ideally in an agent) is safer than a saved password.",
                theme,
            );
        }
    });
    if ssh && ed.key.is_some() {
        secret_field(
            ui,
            "Key passphrase",
            "Not saved: asked when the key is used",
            &mut ed.passphrase,
            ed.draft.passphrase_saved,
            &mut ed.forget_passphrase,
            width,
            theme,
        );
    }
    let setting_secret = !ed.password.is_empty() || !ed.passphrase.is_empty();
    if setting_secret && !app.vault_open {
        dialog::note(
            ui,
            "Saving asks for your master password (or sets one up).",
            theme,
        );
    }
}

/// A secret: its label with Forget (or Undo) at the right when one is saved, then a full-width
/// field with a lock inside.
#[allow(clippy::too_many_arguments)]
fn secret_field(
    ui: &mut egui::Ui,
    label: &str,
    hint: &str,
    text: &mut Zeroizing<String>,
    saved: bool,
    forget: &mut bool,
    width: f32,
    theme: &Theme,
) {
    let (hint, action) = if *forget {
        (
            "Will be forgotten when you save",
            Some(("Undo", theme.accent_fg_hex())),
        )
    } else if saved && text.is_empty() {
        (
            "Saved: type a new one to replace it",
            Some(("Forget", theme.danger)),
        )
    } else {
        (hint, None)
    };
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.allocate_ui_with_layout(
            egui::Vec2::new(width, 16.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_width(width);
                ui.label(
                    egui::RichText::new(label)
                        .font(theme.caption_font())
                        .color(theme.dialog_text_dim.color()),
                );
                if let Some((action, color)) = action {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().button_padding = egui::Vec2::ZERO;
                        ui.spacing_mut().interact_size.y = 0.0;
                        let link = egui::Button::new(
                            egui::RichText::new(action)
                                .font(theme.caption_font())
                                .color(color.color())
                                .strong(),
                        )
                        .frame(false)
                        .min_size(egui::Vec2::ZERO);
                        if ui.add(link).clicked() {
                            *forget = !*forget;
                        }
                    });
                }
            },
        );
        let edit = ui.add(
            egui::TextEdit::singleline(&mut **text)
                .password(true)
                .hint_text(hint)
                .desired_width(width)
                .margin(egui::Margin {
                    left: 34,
                    right: 10,
                    top: 7,
                    bottom: 7,
                }),
        );
        ui.painter().text(
            egui::pos2(edit.rect.left() + 17.0, edit.rect.center().y),
            egui::Align2::CENTER_CENTER,
            egui_phosphor::regular::LOCK_SIMPLE,
            theme.icon_font(theme.size.icon),
            theme.dialog_text_dim.color(),
        );
        if edit.changed() && !text.is_empty() {
            *forget = false;
        }
    });
}

fn shell_field(ui: &mut egui::Ui, ed: &mut Editor, app: &Context, width: f32, theme: &Theme) {
    let current = ed.draft.shell.clone().unwrap_or_default();
    let label = if current.is_empty() {
        "Default shell".to_owned()
    } else {
        app.shells
            .iter()
            .find(|(id, _)| id.eq_ignore_ascii_case(&current))
            .map_or(current.clone(), |(_, name)| name.clone())
    };
    dialog::labeled(ui, "Shell", theme, |ui| {
        dialog::dropdown("bookmark-shell", theme)
            .selected_text(label)
            .width(width)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(current.is_empty(), "Default shell")
                    .clicked()
                {
                    ed.draft.shell = None;
                }
                for (id, name) in app.shells {
                    if ui
                        .selectable_label(id.eq_ignore_ascii_case(&current), name)
                        .clicked()
                    {
                        ed.draft.shell = Some(id.clone());
                    }
                }
            });
    });
    dialog::labeled(ui, "Or a program", theme, |ui| {
        text(
            ui,
            ed.draft.shell.get_or_insert_default(),
            "A program's path, e.g. C:\\tools\\nu.exe",
            width,
        )
    });
}

/// "Test connection" and how it went, at the footer's left.
fn test_row(ui: &mut egui::Ui, ed: &Editor, problems: &[(Field, String)], theme: &Theme) -> bool {
    let running = ed.test == Some(TestState::Running);
    let can_test = !running
        && !problems
            .iter()
            .any(|(f, _)| matches!(f, Field::Host | Field::Port));
    let clicked = dialog::button(
        ui,
        Some(egui_phosphor::regular::ARROW_RIGHT),
        "Test connection",
        Kind::Normal,
        can_test,
        theme,
    )
    .on_hover_text("Checks that the server answers; doesn't log in")
    .clicked();
    // Leave room for Cancel and Save.
    let room = ui.available_width() - 200.0;
    if room > 40.0 {
        let (text, color) = match &ed.test {
            None => (None, theme.text_dim),
            Some(TestState::Running) => (Some("Testing…".to_owned()), theme.text_dim),
            Some(TestState::Done(Ok(msg))) => (Some(format!("● {msg}")), theme.success),
            Some(TestState::Done(Err(msg))) => (Some(format!("✖ {msg}")), theme.danger),
        };
        if let Some(text) = text {
            ui.allocate_ui(egui::Vec2::new(room, dialog::CONTROL_HEIGHT), |ui| {
                ui.horizontal_centered(|ui| {
                    if running {
                        ui.spinner();
                    }
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&text)
                                .font(theme.caption_font())
                                .color(color.color())
                                .strong(),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&text);
                });
            });
        }
    }
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_ssh() -> Bookmark {
        let mut b = Bookmark::new(BookmarkKind::Ssh, "web-1");
        b.folder = "Prod/Web".into();
        b.host = "10.0.0.5".into();
        b.port = Some(2222);
        b.user = "deploy".into();
        b.auth_order = Some("key password".into());
        b.key = Some("vault:deploy".into());
        b.transfer = Transfer::Scp;
        b.follow_cwd = true;
        b.persistent_shell = true;
        b.auto_reconnect = Some(false);
        b.password_saved = true;
        b.icon = Some("phosphor:database".into());
        b.log = true;
        b.tab_title = Some("prod".into());
        b.tab_color = Some("#e5484d".into());
        b
    }

    #[test]
    fn every_field_round_trips() {
        let b = full_ssh();
        assert_eq!(Editor::edit(&b).bookmark(), b);
        let mut local = Bookmark::new(BookmarkKind::Local, "Ubuntu");
        local.shell = Some("wsl:Ubuntu".into());
        local.start_dir = Some(r"C:\work".into());
        assert_eq!(Editor::edit(&local).bookmark(), local);
        let mut telnet = Bookmark::new(BookmarkKind::Telnet, "switch");
        telnet.host = "192.168.1.2".into();
        telnet.user = "admin".into();
        telnet.auto_reconnect = Some(true);
        telnet.login_prompt = Some("Benutzer: | user id:".into());
        telnet.password_prompt = Some("Kennwort:".into());
        assert_eq!(Editor::edit(&telnet).bookmark(), telnet);
        let mut file_key = full_ssh();
        file_key.key = Some(r"C:\keys\id_ed25519".into());
        assert_eq!(Editor::edit(&file_key).bookmark(), file_key);
        // Port forwards: one per line, blank lines and spaces dropped, SSH only (T11.1).
        let mut forwarding = full_ssh();
        forwarding.forwards = vec!["L 8080:localhost:80".into(), "D 1080".into()];
        let mut ed = Editor::edit(&forwarding);
        assert_eq!(ed.forwards, "L 8080:localhost:80\nD 1080");
        ed.forwards = "  L 8080:localhost:80 \n\n D 1080\n".into();
        assert_eq!(ed.bookmark(), forwarding);
        assert!(ed.problems().is_empty());
        ed.forwards = "L 8080:localhost:80\nnonsense".into();
        let problems = ed.problems();
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].0, Field::Forwards);
        assert!(
            problems[0].1.starts_with("\"nonsense\": "),
            "{}",
            problems[0].1
        );
        ed.draft.kind = BookmarkKind::Telnet;
        assert!(ed.bookmark().forwards.is_empty() && ed.problems().is_empty());
        // Jump hosts (T11.2): kept as typed, trimmed; SSH only; checked where it can be.
        let mut jumping = full_ssh();
        jumping.jump = Some("bastion, ops@10.0.0.1:2200".into());
        let mut ed = Editor::edit(&jumping);
        assert_eq!(ed.jump, "bastion, ops@10.0.0.1:2200");
        ed.jump = "  bastion, ops@10.0.0.1:2200  ".into();
        assert_eq!(ed.bookmark(), jumping);
        assert!(ed.problems().is_empty());
        for (bad, why) in [
            ("web-1", "itself"),
            ("bastion,,other", "empty hop"),
            ("ops@10.0.0.1:99999", "port"),
            ("@host", "user"),
        ] {
            ed.jump = bad.into();
            let problems = ed.problems();
            assert_eq!(problems.len(), 1, "{bad}: {problems:?}");
            assert_eq!(problems[0].0, Field::Jump);
            assert!(
                problems[0].1.to_lowercase().contains(why),
                "{bad}: {}",
                problems[0].1
            );
        }
        ed.jump = String::new();
        assert_eq!(ed.bookmark().jump, None);
        ed.jump = "bastion".into();
        ed.draft.kind = BookmarkKind::Telnet;
        assert_eq!(ed.bookmark().jump, None);
        assert!(ed.problems().is_empty());
    }

    #[test]
    fn bad_input_is_caught() {
        let mut ed = Editor::new_bookmark(BookmarkKind::Ssh, "");
        let fields = |ed: &Editor| ed.problems().iter().map(|(f, _)| *f).collect::<Vec<_>>();
        assert_eq!(fields(&ed), [Field::Host, Field::Name]);
        ed.draft.host = "my host".into();
        assert_eq!(fields(&ed), [Field::Host]);
        ed.draft.host = "host".into();
        for bad in ["0", "65536", "ssh", "-1"] {
            ed.port = bad.into();
            assert_eq!(fields(&ed), [Field::Port], "{bad}");
        }
        ed.port = " 2222 ".into();
        assert!(fields(&ed).is_empty());
        // No name: named after the host.
        assert_eq!(ed.bookmark().name, "host");
        assert_eq!(ed.bookmark().port, Some(2222));
        // A local shell needs nothing.
        assert!(
            Editor::new_bookmark(BookmarkKind::Local, "")
                .problems()
                .is_empty()
        );
    }

    #[test]
    fn switching_kind_drops_other_fields() {
        let mut ed = Editor::edit(&full_ssh());
        ed.draft.kind = BookmarkKind::Telnet;
        let b = ed.bookmark();
        assert_eq!(
            (b.key, b.auth_order, b.transfer),
            (None, None, Transfer::Auto)
        );
        assert_eq!(b.host, "10.0.0.5");
        ed.draft.login_prompt = Some("x:".into());
        ed.draft.kind = BookmarkKind::Ssh;
        assert_eq!(ed.bookmark().login_prompt, None);
        ed.draft.kind = BookmarkKind::Local;
        let b = ed.bookmark();
        assert!(b.host.is_empty() && b.user.is_empty() && b.port.is_none());
    }

    /// The real dialog, in egui frames: Enter with a bad form shows the errors and saves
    /// nothing; fixed, it saves.
    #[test]
    fn the_dialog_blocks_bad_input() {
        let ctx = egui::Context::default();
        let keys = KeyCatalog::default();
        let icons = IconCache::new(None);
        let app = Context {
            folders: &[],
            shells: &[],
            keys: &keys,
            vault_open: false,
            icons: &icons,
            covered: false,
        };
        let theme = Theme::default();
        let mut ed = Editor::new_bookmark(BookmarkKind::Telnet, "Lab");
        let frame = |ed: &mut Editor, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 900.0),
                )),
                events,
                ..Default::default()
            };
            let mut outcome = None;
            let mut out = ctx.run_ui(input, |ui| outcome = Some(show(ui.ctx(), ed, &app, &theme)));
            out.textures_delta.clear();
            outcome.unwrap()
        };
        let enter = || egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        frame(&mut ed, Vec::new());
        ed.port = "99999".into();
        assert!(matches!(frame(&mut ed, vec![enter()]), Outcome::Open));
        assert!(ed.checked, "errors are shown");
        ed.draft.host = "switch".into();
        ed.port = "2323".into();
        ed.draft.user = "admin".into();
        *ed.password = "pw".into();
        match frame(&mut ed, vec![enter()]) {
            Outcome::Save {
                bookmark,
                is_new,
                password,
                ..
            } => {
                assert!(is_new);
                assert_eq!(
                    (
                        bookmark.name.as_str(),
                        bookmark.folder.as_str(),
                        bookmark.port
                    ),
                    ("switch", "Lab", Some(2323))
                );
                assert_eq!(password, SecretEdit::Set(Zeroizing::new("pw".into())));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn secrets() {
        let empty = Zeroizing::new(String::new());
        assert_eq!(SecretEdit::from(&empty, false), SecretEdit::Keep);
        assert_eq!(SecretEdit::from(&empty, true), SecretEdit::Forget);
        let typed = Zeroizing::new("pw".to_owned());
        assert_eq!(
            SecretEdit::from(&typed, false),
            SecretEdit::Set(Zeroizing::new("pw".into()))
        );
        assert_eq!(key_text(&key_source("vault:k")), "vault:k");
        assert_eq!(key_text(&key_source(r"C:\k")), r"C:\k");
    }
}
