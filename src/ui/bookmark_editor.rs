//! The bookmark editor: create or edit an SSH, Telnet or local-shell bookmark.
//!
//! Draws from a draft and returns an [`Outcome`]; the app saves the bookmark (through
//! `BookmarkSync`) and its secrets (in the vault), and runs "Test connection".

use eframe::egui;
use zeroize::Zeroizing;

use crate::config::bookmarks::{Bookmark, BookmarkKind, Transfer, normalize_folder};
use crate::keys::catalog::{KeyCatalog, KeySource};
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
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Name,
    Host,
    Port,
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

pub fn show(ctx: &egui::Context, ed: &mut Editor, app: &Context, theme: &Theme) -> Outcome {
    let mut outcome = Outcome::Open;
    let focus = std::mem::take(&mut ed.focus);
    let problems = ed.problems();
    let error_for = |field: Field| {
        problems
            .iter()
            .find(|(f, _)| *f == field)
            .map(|(_, m)| m.clone())
    };
    let danger = theme.danger.color();
    let dim = theme.text_dim.color();
    egui::Modal::new(egui::Id::unique("climinal-bookmark-editor")).show(ctx, |ui| {
        ui.set_width(440.0);
        ui.heading(if ed.is_new {
            "New bookmark"
        } else {
            "Edit bookmark"
        });
        ui.add_space(6.0);
        let show_error = |ui: &mut egui::Ui, field: Field, checked: bool| {
            if let Some(e) = error_for(field).filter(|_| checked) {
                ui.label(egui::RichText::new(e).color(danger).small());
            }
        };
        egui::Grid::new("bookmark-editor-grid")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .min_col_width(110.0)
            .show(ui, |ui| {
                ui.label("Type");
                ui.horizontal(|ui| {
                    for (kind, label) in [
                        (BookmarkKind::Ssh, "SSH"),
                        (BookmarkKind::Telnet, "Telnet"),
                        (BookmarkKind::Local, "Local shell"),
                    ] {
                        ui.radio_value(&mut ed.draft.kind, kind, label);
                    }
                });
                ui.end_row();

                ui.label("Name");
                ui.vertical(|ui| {
                    let field = ui
                        .horizontal(|ui| {
                            if icon_button(ui, ed, app, theme) {
                                outcome = Outcome::ChooseIcon;
                            }
                            ui.add(
                                egui::TextEdit::singleline(&mut ed.draft.name)
                                    .hint_text("Defaults to the host")
                                    .desired_width(f32::INFINITY),
                            )
                        })
                        .inner;
                    if focus {
                        field.request_focus();
                    }
                    show_error(ui, Field::Name, ed.checked);
                });
                ui.end_row();

                ui.label("Folder");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut ed.draft.folder)
                            .hint_text("Top level; use / for subfolders")
                            .desired_width(ui.available_width() - 34.0),
                    );
                    ui.add_enabled_ui(!app.folders.is_empty(), |ui| {
                        ui.menu_button("⌄", |ui| {
                            ui.set_min_width(180.0);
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
                });
                ui.end_row();

                match ed.draft.kind {
                    BookmarkKind::Ssh | BookmarkKind::Telnet => {
                        network_fields(ui, ed, app, &show_error, theme);
                    }
                    BookmarkKind::Local => local_fields(ui, ed, app),
                }
            });

        if ed.draft.kind != BookmarkKind::Local {
            ui.add_space(8.0);
            ui.label(egui::RichText::new("Saved in the vault").strong());
            secret_row(
                ui,
                "Password",
                if ed.draft.kind == BookmarkKind::Telnet {
                    "Typed at the device's Password: prompt"
                } else {
                    "Not saved: asked when connecting"
                },
                &mut ed.password,
                ed.draft.password_saved,
                &mut ed.forget_password,
                dim,
            );
            if ed.draft.kind == BookmarkKind::Ssh && !ed.password.is_empty() {
                ui.label(
                    egui::RichText::new(
                        "Tip: an SSH key (ideally in an agent) is safer than a saved password.",
                    )
                    .color(dim)
                    .small(),
                );
            }
            if ed.draft.kind == BookmarkKind::Ssh && ed.key.is_some() {
                secret_row(
                    ui,
                    "Key passphrase",
                    "Not saved: asked when the key is used",
                    &mut ed.passphrase,
                    ed.draft.passphrase_saved,
                    &mut ed.forget_passphrase,
                    dim,
                );
            }
            let setting_secret = !ed.password.is_empty() || !ed.passphrase.is_empty();
            if setting_secret && !app.vault_open {
                ui.label(
                    egui::RichText::new(
                        "Saving asks for your master password (or sets one up): secrets are \
                         kept only in the encrypted vault.",
                    )
                    .color(dim)
                    .small(),
                );
            }
        }

        if let Some(test) = &ed.test {
            ui.add_space(6.0);
            match test {
                TestState::Running => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Testing…");
                    });
                }
                TestState::Done(Ok(msg)) => {
                    ui.label(egui::RichText::new(format!("✔ {msg}")).color(theme.success.color()));
                }
                TestState::Done(Err(msg)) => {
                    ui.label(egui::RichText::new(format!("✖ {msg}")).color(danger));
                }
            }
        }

        ui.add_space(10.0);
        let (enter, escape) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::Enter) && !i.modifiers.shift && !app.covered,
                i.key_pressed(egui::Key::Escape) && !app.covered,
            )
        });
        ui.horizontal(|ui| {
            if ui.button("Save").clicked() || enter {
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
            if ui.button("Cancel").clicked() || escape {
                outcome = Outcome::Cancel;
            }
            if ed.draft.kind != BookmarkKind::Local {
                let running = ed.test == Some(TestState::Running);
                let can_test = !running
                    && !problems
                        .iter()
                        .any(|(f, _)| matches!(f, Field::Host | Field::Port));
                if ui
                    .add_enabled(can_test, egui::Button::new("Test connection"))
                    .on_hover_text("Checks that the server answers; doesn't log in")
                    .clicked()
                {
                    outcome = Outcome::Test(ed.bookmark());
                }
            }
        });
    });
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
}

/// The bookmark's icon, as a button that opens the chooser.
fn icon_button(ui: &mut egui::Ui, ed: &Editor, app: &Context, theme: &Theme) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::Vec2::new(28.0, 22.0), egui::Sense::click());
    let fill = if resp.hovered() {
        theme.widget_hover.color()
    } else {
        theme.widget_fill.color()
    };
    ui.painter().rect_filled(rect, theme.radius_widget, fill);
    let color = ed
        .draft
        .icon_color
        .as_deref()
        .and_then(icon_set::parse_color)
        .unwrap_or(theme.text_dim.color());
    app.icons
        .resolve(
            ui.ctx(),
            ed.draft.icon.as_deref(),
            crate::ui::sidebar::kind_icon(&ed.draft),
        )
        .paint(ui.painter(), rect.center(), 16.0, color);
    resp.on_hover_text("Change the icon").clicked()
}

fn network_fields(
    ui: &mut egui::Ui,
    ed: &mut Editor,
    app: &Context,
    show_error: &dyn Fn(&mut egui::Ui, Field, bool),
    theme: &Theme,
) {
    let ssh = ed.draft.kind == BookmarkKind::Ssh;
    ui.label("Host");
    ui.vertical(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut ed.draft.host)
                .hint_text("server.example.com or 10.0.0.5")
                .desired_width(f32::INFINITY),
        );
        show_error(ui, Field::Host, ed.checked);
    });
    ui.end_row();

    ui.label("Port");
    ui.vertical(|ui| {
        let default = if ssh { "22" } else { "23" };
        ui.add(
            egui::TextEdit::singleline(&mut ed.port)
                .hint_text(default)
                .desired_width(80.0),
        );
        show_error(ui, Field::Port, ed.checked);
    });
    ui.end_row();

    ui.label("User");
    ui.add(
        egui::TextEdit::singleline(&mut ed.draft.user)
            .hint_text(if ssh {
                "Your Windows user name"
            } else {
                "Typed at the device's login: prompt"
            })
            .desired_width(f32::INFINITY),
    );
    ui.end_row();

    if !ssh {
        ui.label("Login prompts").on_hover_text(
            "How the device's prompts end, if not the usual \"login:\" / \"Password:\". \
             Separate alternatives with |. Used when a user name or password is saved.",
        );
        ui.horizontal(|ui| {
            let half = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
            ui.add(
                egui::TextEdit::singleline(ed.draft.login_prompt.get_or_insert_default())
                    .hint_text("login: | username:")
                    .desired_width(half),
            );
            ui.add(
                egui::TextEdit::singleline(ed.draft.password_prompt.get_or_insert_default())
                    .hint_text("password:")
                    .desired_width(half),
            );
        });
        ui.end_row();
    }

    if ssh {
        ui.label("Log in with");
        let current = ed.draft.auth_order.clone();
        let label = LOGIN_ORDERS
            .iter()
            .find(|(_, v)| v.map(str::to_owned) == current)
            .map_or_else(
                || format!("Custom: {}", current.clone().unwrap_or_default()),
                |(l, _)| (*l).to_owned(),
            );
        egui::ComboBox::from_id_salt("bookmark-login-order")
            .selected_text(label)
            .width(ui.available_width())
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
        ui.end_row();

        ui.label("SSH key");
        let picked = key_picker::show(ui, "bookmark-key", &mut ed.key, app.keys, theme);
        if picked.browse {
            ed.browse = true;
        }
        ui.end_row();

        ui.label("File transfer");
        ui.horizontal(|ui| {
            for (t, l) in [
                (Transfer::Auto, "As in the settings"),
                (Transfer::Sftp, "SFTP"),
                (Transfer::Scp, "SCP"),
            ] {
                ui.radio_value(&mut ed.draft.transfer, t, l);
            }
        });
        ui.end_row();

        ui.label("");
        ui.checkbox(
            &mut ed.draft.follow_cwd,
            "File panel follows the shell's folder",
        );
        ui.end_row();
        ui.label("");
        ui.checkbox(
            &mut ed.draft.persistent_shell,
            "Keep the shell running on the server (tmux/screen)",
        );
        ui.end_row();
    }

    ui.label("Reconnect");
    egui::ComboBox::from_id_salt("bookmark-reconnect")
        .selected_text(match ed.draft.auto_reconnect {
            None => "Default (from the settings)",
            Some(true) => "Automatically",
            Some(false) => "Only when asked",
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(
                &mut ed.draft.auto_reconnect,
                None,
                "Default (from the settings)",
            );
            ui.selectable_value(&mut ed.draft.auto_reconnect, Some(true), "Automatically");
            ui.selectable_value(&mut ed.draft.auto_reconnect, Some(false), "Only when asked");
        });
    ui.end_row();
}

fn local_fields(ui: &mut egui::Ui, ed: &mut Editor, app: &Context) {
    ui.label("Shell");
    let current = ed.draft.shell.clone().unwrap_or_default();
    let label = if current.is_empty() {
        "Default shell".to_owned()
    } else {
        app.shells
            .iter()
            .find(|(id, _)| id.eq_ignore_ascii_case(&current))
            .map_or(current.clone(), |(_, name)| name.clone())
    };
    ui.vertical(|ui| {
        egui::ComboBox::from_id_salt("bookmark-shell")
            .selected_text(label)
            .width(ui.available_width())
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
        let mut text = ed.draft.shell.clone().unwrap_or_default();
        if ui
            .add(
                egui::TextEdit::singleline(&mut text)
                    .hint_text("or a program's path")
                    .desired_width(f32::INFINITY),
            )
            .changed()
        {
            ed.draft.shell = Some(text);
        }
    });
    ui.end_row();

    ui.label("Start in");
    let mut dir = ed.draft.start_dir.clone().unwrap_or_default();
    if ui
        .add(
            egui::TextEdit::singleline(&mut dir)
                .hint_text("Default: the start_directory setting, else home")
                .desired_width(f32::INFINITY),
        )
        .changed()
    {
        ed.draft.start_dir = Some(dir);
    }
    ui.end_row();
}

/// A secret: saved (with Change / Forget) or a field to type one in.
fn secret_row(
    ui: &mut egui::Ui,
    label: &str,
    hint: &str,
    text: &mut Zeroizing<String>,
    saved: bool,
    forget: &mut bool,
    dim: egui::Color32,
) {
    ui.horizontal(|ui| {
        ui.add_sized([110.0, 20.0], egui::Label::new(label));
        if saved && !*forget && text.is_empty() {
            ui.label(egui::RichText::new("Saved ✔").color(dim));
            if ui.small_button("Forget").clicked() {
                *forget = true;
            }
            ui.label(egui::RichText::new("or type a new one:").color(dim).small());
        }
        let edit = ui.add(
            egui::TextEdit::singleline(&mut **text)
                .password(true)
                .hint_text(if *forget { "Will be forgotten" } else { hint })
                .desired_width(f32::INFINITY),
        );
        if edit.changed() && !text.is_empty() {
            *forget = false;
        }
    });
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
