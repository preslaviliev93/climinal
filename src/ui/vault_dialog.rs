//! Master password dialogs: create, unlock, change, import a backup, reset.

use std::path::PathBuf;
use std::time::Instant;

use eframe::egui::{self, RichText, Vec2};
use zeroize::Zeroizing;

use crate::ui::theme::Theme;
use crate::vault::manager::{Job, VaultManager};
use crate::vault::strength::{self, Strength};

/// Master passwords are typed into buffers this big, so typing never reallocates (which would
/// leave copies of the password behind in freed memory).
const FIELD_CAPACITY: usize = 256;

fn field() -> Zeroizing<String> {
    Zeroizing::new(String::with_capacity(FIELD_CAPACITY))
}

pub enum VaultDialog {
    Setup {
        password: Zeroizing<String>,
        repeat: Zeroizing<String>,
        strength: Strength,
        error: Option<String>,
        focused: bool,
    },
    Unlock {
        password: Zeroizing<String>,
        error: Option<String>,
        focused: bool,
    },
    Change {
        current: Zeroizing<String>,
        password: Zeroizing<String>,
        repeat: Zeroizing<String>,
        strength: Strength,
        error: Option<String>,
        focused: bool,
    },
    Import {
        backup: PathBuf,
        password: Zeroizing<String>,
        error: Option<String>,
        focused: bool,
    },
    Reset {
        error: Option<String>,
    },
}

impl VaultDialog {
    pub fn setup() -> Self {
        Self::Setup {
            password: field(),
            repeat: field(),
            strength: strength::check(""),
            error: None,
            focused: false,
        }
    }

    pub fn unlock() -> Self {
        Self::Unlock {
            password: field(),
            error: None,
            focused: false,
        }
    }

    pub fn change() -> Self {
        Self::Change {
            current: field(),
            password: field(),
            repeat: field(),
            strength: strength::check(""),
            error: None,
            focused: false,
        }
    }

    pub fn import(backup: PathBuf) -> Self {
        Self::Import {
            backup,
            password: field(),
            error: None,
            focused: false,
        }
    }

    /// The job this dialog waits for.
    pub fn job(&self) -> Option<Job> {
        match self {
            Self::Setup { .. } => Some(Job::Create),
            Self::Unlock { .. } => Some(Job::Unlock),
            Self::Change { .. } => Some(Job::ChangePassword),
            Self::Import { .. } => Some(Job::Import),
            Self::Reset { .. } => None,
        }
    }

    /// Only makes sense while the vault is unlocked.
    pub fn needs_unlocked(&self) -> bool {
        matches!(self, Self::Change { .. })
    }

    /// Shows why the last attempt failed, with the keyboard back in the first field (it was
    /// disabled while the attempt ran, which dropped its focus).
    pub fn set_error(&mut self, message: String) {
        match self {
            Self::Setup { error, focused, .. }
            | Self::Unlock { error, focused, .. }
            | Self::Change { error, focused, .. }
            | Self::Import { error, focused, .. } => {
                *error = Some(message);
                *focused = false;
            }
            Self::Reset { error } => *error = Some(message),
        }
    }
}

/// What the dialog wants after this frame.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Open,
    Close,
    /// The user confirmed "Reset the vault".
    Reset,
}

/// Draws the dialog and starts the manager's work when the user confirms.
pub fn show(
    ctx: &egui::Context,
    dialog: &mut VaultDialog,
    vault: &mut VaultManager,
    theme: &Theme,
) -> Outcome {
    let busy = vault.busy().is_some_and(|j| Some(j) == dialog.job());
    let retry_in = vault.retry_in(Instant::now());
    if let Some(wait) = retry_in {
        ctx.request_repaint_after(wait.min(std::time::Duration::from_millis(250)));
    }
    let mut outcome = Outcome::Open;
    let (enter, esc) = ctx.input(|i| {
        (
            i.key_pressed(egui::Key::Enter),
            i.key_pressed(egui::Key::Escape),
        )
    });
    egui::Modal::new(egui::Id::unique("climinal-vault-dialog")).show(ctx, |ui| {
        ui.set_width(400.0);
        match dialog {
            VaultDialog::Setup {
                password,
                repeat,
                strength: st,
                error,
                focused,
            } => {
                ui.heading("Create a master password");
                ui.label(
                    "Saved passwords are encrypted with this password. It isn't stored \
                     anywhere, so only you can unlock them.",
                );
                ui.add_space(6.0);
                ui.label("Master password");
                let r = secret_field(ui, password, !busy, focused);
                if r.changed() {
                    *st = strength::check(password);
                }
                meter(ui, st, password.is_empty(), theme);
                ui.label("Repeat it");
                secret_field(ui, repeat, !busy, &mut true);
                let mismatch = !repeat.is_empty() && **repeat != **password;
                if mismatch {
                    ui.colored_label(theme.danger.color(), "The passwords don't match.");
                }
                ui.add_space(6.0);
                ui.colored_label(
                    theme.warning.color(),
                    "If you forget the master password, saved passwords cannot be recovered. \
                     Bookmarks are not affected.",
                );
                show_error(ui, error, theme);
                let ready = st.acceptable() && !repeat.is_empty() && !mismatch && !busy;
                let (ok, cancel) = buttons(
                    ui,
                    "Create vault",
                    ready,
                    busy,
                    "Setting up encryption for this PC…",
                    theme,
                );
                if ok || (enter && ready) {
                    *error = None;
                    vault.create(std::mem::replace(password, field()));
                    *repeat = field();
                }
                if cancel || esc {
                    outcome = Outcome::Close;
                }
            }
            VaultDialog::Unlock {
                password,
                error,
                focused,
            } => {
                ui.heading("Unlock saved passwords");
                ui.label("Enter your master password.");
                ui.add_space(6.0);
                secret_field(ui, password, !busy, focused);
                show_error(ui, error, theme);
                if let Some(wait) = retry_in {
                    ui.colored_label(
                        theme.text_dim.color(),
                        format!("You can try again in {} s.", wait.as_secs() + 1),
                    );
                }
                let ready = !password.is_empty() && !busy && retry_in.is_none();
                let (ok, cancel) = buttons(ui, "Unlock", ready, busy, "Unlocking…", theme);
                if ok || (enter && ready) {
                    *error = None;
                    vault.unlock(std::mem::replace(password, field()));
                }
                if cancel || esc {
                    outcome = Outcome::Close;
                }
            }
            VaultDialog::Change {
                current,
                password,
                repeat,
                strength: st,
                error,
                focused,
            } => {
                ui.heading("Change the master password");
                ui.label("Current master password");
                secret_field(ui, current, !busy, focused);
                ui.label("New master password");
                if secret_field(ui, password, !busy, &mut true).changed() {
                    *st = strength::check(password);
                }
                meter(ui, st, password.is_empty(), theme);
                ui.label("Repeat the new password");
                secret_field(ui, repeat, !busy, &mut true);
                let mismatch = !repeat.is_empty() && **repeat != **password;
                if mismatch {
                    ui.colored_label(theme.danger.color(), "The new passwords don't match.");
                }
                show_error(ui, error, theme);
                let ready = !current.is_empty()
                    && st.acceptable()
                    && !repeat.is_empty()
                    && !mismatch
                    && !busy;
                let (ok, cancel) =
                    buttons(ui, "Change password", ready, busy, "Re-encrypting…", theme);
                if ok || (enter && ready) {
                    *error = None;
                    vault.change_password(
                        std::mem::replace(current, field()),
                        std::mem::replace(password, field()),
                    );
                    *repeat = field();
                }
                if cancel || esc {
                    outcome = Outcome::Close;
                }
            }
            VaultDialog::Import {
                backup,
                password,
                error,
                focused,
            } => {
                ui.heading("Import a vault backup");
                ui.label(RichText::new(backup.display().to_string()).monospace());
                ui.add_space(6.0);
                ui.label("Master password of the backup");
                secret_field(ui, password, !busy, focused);
                if vault.path().exists() {
                    ui.colored_label(
                        theme.warning.color(),
                        "This replaces the saved passwords on this PC (the current vault is kept \
                         as vault.bin.bak).",
                    );
                }
                show_error(ui, error, theme);
                let ready = !password.is_empty() && !busy;
                let (ok, cancel) = buttons(ui, "Import", ready, busy, "Importing…", theme);
                if ok || (enter && ready) {
                    *error = None;
                    vault.import(backup.clone(), std::mem::replace(password, field()));
                }
                if cancel || esc {
                    outcome = Outcome::Close;
                }
            }
            VaultDialog::Reset { error } => {
                ui.heading(
                    RichText::new("Delete all saved passwords?").color(theme.danger.color()),
                );
                ui.label(
                    "This deletes the vault with every saved password and passphrase. \
                     Bookmarks are kept. It can't be undone.",
                );
                show_error(ui, error, theme);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let delete = egui::Button::new(
                        RichText::new("Delete saved passwords").color(theme.danger.color()),
                    );
                    if ui.add(delete).clicked() {
                        outcome = Outcome::Reset;
                    }
                    // Enter and Esc both keep the vault.
                    if ui.button("Cancel").clicked() || enter || esc {
                        outcome = Outcome::Close;
                    }
                });
            }
        }
    });
    outcome
}

fn secret_field(
    ui: &mut egui::Ui,
    text: &mut Zeroizing<String>,
    enabled: bool,
    focused: &mut bool,
) -> egui::Response {
    let edit = egui::TextEdit::singleline(&mut **text)
        .password(true)
        .char_limit(FIELD_CAPACITY)
        .desired_width(f32::INFINITY);
    let r = ui.add_enabled(enabled, edit);
    if !*focused {
        r.request_focus();
        *focused = true;
    }
    r
}

/// Four segments that fill up with the zxcvbn score, plus the advice.
fn meter(ui: &mut egui::Ui, st: &Strength, empty: bool, theme: &Theme) {
    let color = match st.score {
        0 | 1 => theme.danger.color(),
        2 => theme.warning.color(),
        _ => theme.success.color(),
    };
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(160.0, 6.0), egui::Sense::hover());
        let gap = 4.0;
        let w = (rect.width() - 3.0 * gap) / 4.0;
        for i in 0..4u8 {
            let seg = egui::Rect::from_min_size(
                rect.min + Vec2::new(f32::from(i) * (w + gap), 0.0),
                Vec2::new(w, rect.height()),
            );
            let fill = if !empty && i < st.score.max(1) {
                color
            } else {
                theme.widget_fill.color()
            };
            ui.painter().rect_filled(seg, 3.0, fill);
        }
        if !empty {
            ui.colored_label(color, st.label());
        }
    });
    if !empty && !st.acceptable() {
        ui.label(
            RichText::new(&st.advice)
                .small()
                .color(theme.text_dim.color()),
        );
    }
}

fn show_error(ui: &mut egui::Ui, error: &Option<String>, theme: &Theme) {
    if let Some(e) = error {
        ui.colored_label(theme.danger.color(), e);
    }
}

/// The confirm and Cancel buttons, or a spinner with `working` while busy.
fn buttons(
    ui: &mut egui::Ui,
    ok: &str,
    ready: bool,
    busy: bool,
    working: &str,
    theme: &Theme,
) -> (bool, bool) {
    ui.add_space(8.0);
    let mut clicked = (false, false);
    ui.horizontal(|ui| {
        clicked.0 = ui.add_enabled(ready, egui::Button::new(ok)).clicked();
        clicked.1 = ui.button("Cancel").clicked();
        if busy {
            ui.spinner();
            ui.label(RichText::new(working).color(theme.text_dim.color()));
        }
    });
    clicked
}
