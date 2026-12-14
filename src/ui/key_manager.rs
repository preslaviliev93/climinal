//! The key manager: keys in `~/.ssh` and in the vault, with import, generate, copy/export of
//! the public key, show in folder, and delete (vault keys only). It only asks; the app does
//! the work (in the background where it is slow).

use std::path::PathBuf;

use eframe::egui::{self, RichText};
use zeroize::Zeroizing;

use crate::keys::catalog::{self, KeyCatalog, KeyInfo, KeySource};
use crate::keys::generate::KeyKind;
use crate::ui::dialog::{self, Dialog, Kind, Part};
use crate::ui::theme::Theme;
use crate::vault::manager::Status as VaultStatus;

/// Passphrases are typed into buffers this big, so typing never reallocates.
const FIELD_CAPACITY: usize = 256;

fn field() -> Zeroizing<String> {
    Zeroizing::new(String::with_capacity(FIELD_CAPACITY))
}

#[derive(Default)]
pub struct KeyManager {
    form: Option<GenerateForm>,
    confirm_delete: Option<String>,
    /// The last failure, shown until the next action.
    pub error: Option<String>,
    /// Background work in progress ("Generating…").
    pub working: Option<String>,
}

struct GenerateForm {
    kind: KeyKind,
    name: String,
    name_edited: bool,
    comment: String,
    passphrase: Zeroizing<String>,
    repeat: Zeroizing<String>,
    to_vault: bool,
    focused: bool,
}

/// What to generate.
pub struct GenerateRequest {
    pub kind: KeyKind,
    pub name: String,
    pub comment: String,
    pub passphrase: Zeroizing<String>,
    /// Into the vault; else `~/.ssh/<name>` and `.pub`.
    pub to_vault: bool,
}

pub enum Action {
    Close,
    Rescan,
    /// Pick a private key file and copy it into the vault.
    Import,
    /// Unlock (or set up) the vault.
    Unlock,
    Generate(GenerateRequest),
    CopyPublic(String),
    ExportPublic {
        name: String,
        text: String,
    },
    ShowInFolder(PathBuf),
    /// Delete a vault key.
    Delete(String),
}

/// `user@computer`, as `ssh-keygen` puts in new keys.
fn default_comment() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let host = std::env::var("COMPUTERNAME").unwrap_or_default();
    match (user.is_empty(), host.is_empty()) {
        (false, false) => format!("{user}@{host}").to_lowercase(),
        (false, true) => user.to_lowercase(),
        _ => "climinal".to_owned(),
    }
}

fn name_taken(catalog: &KeyCatalog, name: &str, to_vault: bool) -> bool {
    if to_vault {
        catalog.vault_has(name)
    } else {
        catalog.keys().any(|k| match &k.source {
            KeySource::File(p) => {
                p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name))
                    && p.parent() == crate::keys::ssh_dir().as_deref()
            }
            KeySource::Vault(_) => false,
        })
    }
}

impl GenerateForm {
    fn new(catalog: &KeyCatalog, to_vault: bool) -> Self {
        let kind = KeyKind::default();
        let mut form = Self {
            kind,
            name: String::new(),
            name_edited: false,
            comment: default_comment(),
            passphrase: field(),
            repeat: field(),
            to_vault,
            focused: false,
        };
        form.suggest_name(catalog);
        form
    }

    fn suggest_name(&mut self, catalog: &KeyCatalog) {
        if !self.name_edited {
            let to_vault = self.to_vault;
            self.name = catalog::unique_name(self.kind.default_name(), |n| {
                name_taken(catalog, n, to_vault)
            });
        }
    }
}

impl KeyManager {
    /// Back to the list (after a key was generated).
    pub fn generated(&mut self) {
        self.form = None;
        self.working = None;
        self.error = None;
    }

    /// A vault key was deleted (or the delete was given up).
    pub fn deleted(&mut self) {
        self.confirm_delete = None;
    }
}

pub fn show(
    ctx: &egui::Context,
    state: &mut KeyManager,
    catalog: &KeyCatalog,
    vault: Option<VaultStatus>,
    theme: &Theme,
) -> Option<Action> {
    let mut action = None;
    let busy = state.working.is_some();
    let form_open = state.form.is_some();
    let (title, subtitle) = if form_open {
        ("Generate a key", "")
    } else {
        (
            "SSH keys",
            "Keys in ~/.ssh are used where they are; imported and generated ones are kept in \
             the vault.",
        )
    };
    let mut ready = false;
    let mut clicked = dialog::Actions::default();
    let shown = Dialog::new("key-manager", title, theme)
        .width(600.0)
        .subtitle(subtitle)
        .icon(dialog::glyph(
            egui_phosphor::regular::KEY,
            theme.accent.color(),
            theme,
        ))
        .show(ctx, |ui, part| match part {
            Part::Body => {
                if let Some(form) = state.form.as_mut() {
                    ready = generate_form(ui, form, catalog, vault, busy, theme);
                } else {
                    action = list(ui, state, catalog, vault, theme);
                }
                if let Some(e) = &state.error {
                    dialog::error(ui, e.as_str(), theme);
                }
            }
            Part::Footer => {
                if let Some(w) = &state.working {
                    ui.spinner();
                    dialog::note(ui, w.as_str(), theme);
                }
                clicked = if form_open {
                    let cancel = (!busy).then_some("Cancel");
                    dialog::actions(ui, cancel, "Generate", Kind::Primary, ready, theme)
                } else {
                    dialog::actions(ui, None, "Close", Kind::Primary, true, theme)
                };
            }
        });
    if let Some(form) = state.form.as_mut() {
        if (clicked.primary || shown.enter) && ready {
            state.error = None;
            action = Some(Action::Generate(GenerateRequest {
                kind: form.kind,
                name: form.name.clone(),
                comment: form.comment.trim().to_owned(),
                passphrase: std::mem::replace(&mut form.passphrase, field()),
                to_vault: form.to_vault,
            }));
            form.repeat = field();
        } else if (clicked.cancel || shown.close) && !busy {
            // Back to the list.
            state.form = None;
            state.error = None;
        }
    } else if clicked.primary || (shown.close && state.confirm_delete.take().is_none()) {
        action = Some(Action::Close);
    }
    action
}

fn list(
    ui: &mut egui::Ui,
    state: &mut KeyManager,
    catalog: &KeyCatalog,
    vault: Option<VaultStatus>,
    theme: &Theme,
) -> Option<Action> {
    let mut action = None;
    let unlocked = vault == Some(VaultStatus::Unlocked);
    ui.horizontal(|ui| {
        let plus = egui_phosphor::regular::PLUS;
        if dialog::button(ui, Some(plus), "Generate a key…", Kind::Normal, true, theme).clicked()
        {
            state.error = None;
            state.form = Some(GenerateForm::new(catalog, unlocked));
        }
        let import = dialog::button(
            ui,
            Some(egui_phosphor::regular::DOWNLOAD_SIMPLE),
            "Import a key file…",
            Kind::Normal,
            unlocked,
            theme,
        );
        let import = if unlocked {
            import
        } else {
            import.on_hover_text("Unlock the vault first: imported keys are kept there.")
        };
        if import.clicked() {
            action = Some(Action::Import);
        }
        let unlock = match vault {
            Some(VaultStatus::Locked) => Some("Unlock the vault…"),
            Some(VaultStatus::Absent) => Some("Set up the vault…"),
            _ => None,
        };
        if let Some(label) = unlock
            && dialog::button(
                ui,
                Some(egui_phosphor::regular::LOCK_KEY),
                label,
                Kind::Normal,
                true,
                theme,
            )
            .clicked()
        {
            action = Some(Action::Unlock);
        }
        if dialog::button(
            ui,
            Some(egui_phosphor::regular::ARROW_CLOCKWISE),
            "Refresh",
            Kind::Normal,
            true,
            theme,
        )
        .clicked()
        {
            action = Some(Action::Rescan);
        }
        if catalog.scanning() {
            ui.spinner();
        }
    });
    let keys: Vec<&KeyInfo> = catalog.keys().collect();
    egui::ScrollArea::vertical()
        .max_height(360.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            if keys.is_empty() && !catalog.scanning() {
                dialog::note(
                    ui,
                    "No keys yet. Generate one, or import a key file.",
                    theme,
                );
            }
            for info in keys {
                if let Some(a) = key_row(ui, state, info, theme) {
                    action = Some(a);
                }
            }
        });
    action
}
fn key_row(
    ui: &mut egui::Ui,
    state: &mut KeyManager,
    info: &KeyInfo,
    theme: &Theme,
) -> Option<Action> {
    let mut action = None;
    egui::Frame::group(ui.style())
        .fill(theme.widget_fill.color())
        .stroke(egui::Stroke::new(1.0, theme.widget_rim.color()))
        .corner_radius(theme.radius_widget)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(info.name())
                        .strong()
                        .color(theme.text.color()),
                );
                ui.label(RichText::new(info.kind()).color(theme.text_dim.color()));
                if info.encrypted {
                    ui.label(
                        RichText::new("passphrase")
                            .small()
                            .color(theme.warning.color()),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (place, color) = match &info.source {
                        KeySource::Vault(_) => ("vault".to_owned(), theme.accent.color()),
                        KeySource::File(_) => (info.source.place(), theme.text_faint.color()),
                    };
                    ui.add(egui::Label::new(RichText::new(place).small().color(color)).truncate());
                });
            });
            ui.label(
                RichText::new(
                    info.fingerprint
                        .as_deref()
                        .unwrap_or("Fingerprint unknown until the key is unlocked"),
                )
                .monospace()
                .color(theme.text_dim.color()),
            );
            if !info.comment.is_empty() {
                ui.label(
                    RichText::new(&info.comment)
                        .small()
                        .color(theme.text_faint.color()),
                );
            }
            let name = info.name();
            if state.confirm_delete.as_deref() == Some(name.as_str()) {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        theme.danger.color(),
                        "Delete this key from the vault? It cannot be undone.",
                    );
                    if ui.button("Delete").clicked() {
                        action = Some(Action::Delete(name.clone()));
                    }
                    if ui.button("Cancel").clicked() {
                        state.confirm_delete = None;
                    }
                });
                return;
            }
            ui.horizontal(|ui| {
                let public = info.public_openssh.clone();
                let has_public = public.is_some();
                let tip = "The public half is unknown until the key is unlocked.";
                let copy = ui
                    .add_enabled(has_public, egui::Button::new("Copy public key").small())
                    .on_disabled_hover_text(tip);
                if copy.clicked()
                    && let Some(text) = public.clone()
                {
                    action = Some(Action::CopyPublic(text));
                }
                let export = ui
                    .add_enabled(has_public, egui::Button::new("Export public key…").small())
                    .on_disabled_hover_text(tip);
                if export.clicked()
                    && let Some(text) = public
                {
                    action = Some(Action::ExportPublic {
                        name: name.clone(),
                        text,
                    });
                }
                match &info.source {
                    KeySource::File(path) => {
                        if ui
                            .add(egui::Button::new("Show in folder").small())
                            .clicked()
                        {
                            action = Some(Action::ShowInFolder(path.clone()));
                        }
                    }
                    KeySource::Vault(_) => {
                        if ui.add(egui::Button::new("Delete…").small()).clicked() {
                            state.confirm_delete = Some(name.clone());
                        }
                    }
                }
            });
        });
    ui.add_space(4.0);
    action
}

/// The generate form; returns whether it can generate.
fn generate_form(
    ui: &mut egui::Ui,
    form: &mut GenerateForm,
    catalog: &KeyCatalog,
    vault: Option<VaultStatus>,
    busy: bool,
    theme: &Theme,
) -> bool {
    let unlocked = vault == Some(VaultStatus::Unlocked);
    if !unlocked {
        form.to_vault = false;
    }
    let width = ui.available_width();
    ui.add_enabled_ui(!busy, |ui| {
        dialog::labeled(ui, "Type", theme, |ui| {
            let mut kind = form.kind;
            let options: Vec<(KeyKind, &str)> =
                KeyKind::ALL.iter().map(|k| (*k, k.label())).collect();
            if dialog::segmented(ui, "key-kind", &mut kind, &options, width, theme) {
                form.kind = kind;
                form.suggest_name(catalog);
            }
        });
        dialog::labeled(ui, "Keep it", theme, |ui| {
            if unlocked {
                let mut to_vault = form.to_vault;
                let options = [
                    (true, "In the vault (encrypted)"),
                    (false, "As a file in ~/.ssh"),
                ];
                if dialog::segmented(ui, "key-place", &mut to_vault, &options, width, theme) {
                    form.to_vault = to_vault;
                    form.suggest_name(catalog);
                }
            } else {
                dialog::note(
                    ui,
                    "As a file in ~/.ssh (unlock the vault to keep keys in it)",
                    theme,
                );
            }
        });
        let name = dialog::labeled(ui, "Name", theme, |ui| {
            ui.add(egui::TextEdit::singleline(&mut form.name).desired_width(f32::INFINITY))
        });
        if !form.focused {
            name.request_focus();
            form.focused = true;
        }
        if name.changed() {
            form.name_edited = true;
        }
        dialog::labeled(ui, "Comment", theme, |ui| {
            ui.add(egui::TextEdit::singleline(&mut form.comment).desired_width(f32::INFINITY))
        });
        let label = if form.to_vault {
            "Passphrase (optional: the vault already encrypts the key)"
        } else {
            "Passphrase (recommended for key files)"
        };
        dialog::labeled(ui, label, theme, |ui| secret(ui, &mut form.passphrase));
        if !form.passphrase.is_empty() {
            dialog::labeled(ui, "Repeat the passphrase", theme, |ui| {
                secret(ui, &mut form.repeat)
            });
        }
    });
    let name_error = catalog::check_name(&form.name).err().or_else(|| {
        name_taken(catalog, &form.name, form.to_vault)
            .then(|| "A key with this name exists already.".to_owned())
    });
    let mismatch = !form.passphrase.is_empty() && *form.repeat != *form.passphrase;
    if let Some(e) = &name_error
        && !form.name.is_empty()
    {
        dialog::error(ui, e.as_str(), theme);
    }
    if mismatch && !form.repeat.is_empty() {
        dialog::error(ui, "The passphrases don't match.", theme);
    }
    if form.kind == KeyKind::Rsa4096 {
        dialog::note(ui, "RSA keys take a few seconds to generate.", theme);
    }
    name_error.is_none() && !mismatch && !busy
}
fn secret(ui: &mut egui::Ui, text: &mut Zeroizing<String>) {
    ui.add(
        egui::TextEdit::singleline(&mut **text)
            .password(true)
            .char_limit(FIELD_CAPACITY)
            .desired_width(f32::INFINITY),
    );
}
