//! Master password dialogs: create, unlock, change, import a backup, reset.

use std::path::PathBuf;
use std::time::Instant;

use eframe::egui::{self, RichText, Vec2};
use zeroize::Zeroizing;

use crate::ui::dialog::{self, Dialog, Kind, Part};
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
        /// Windows Hello was prompted once when the dialog opened (T11.7).
        hello_tried: bool,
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
            hello_tried: false,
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

    /// Whether a finished `job` is this dialog's (the unlock dialog also waits for Hello).
    pub fn waits_for(&self, job: Job) -> bool {
        self.job() == Some(job) || (matches!(self, Self::Unlock { .. }) && job == Job::UnlockHello)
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
    // Hello is prompted as the unlock dialog opens; the password field stays for a cancel.
    if let VaultDialog::Unlock { hello_tried, .. } = dialog
        && !*hello_tried
        && vault.hello_enrolled()
        && vault.busy().is_none()
    {
        *hello_tried = true;
        vault.unlock_with_hello();
    }
    let busy = vault.busy().is_some_and(|j| dialog.waits_for(j));
    let hello_busy = vault.busy() == Some(Job::UnlockHello);
    let retry_in = vault.retry_in(Instant::now());
    if let Some(wait) = retry_in {
        ctx.request_repaint_after(wait.min(std::time::Duration::from_millis(250)));
    }
    let reset = matches!(dialog, VaultDialog::Reset { .. });
    let (title, primary, working) = match dialog {
        VaultDialog::Setup { .. } => (
            "Create a master password",
            "Create vault",
            "Setting up encryption for this PC…",
        ),
        VaultDialog::Unlock { .. } if hello_busy => (
            "Unlock saved passwords",
            "Unlock",
            "Waiting for Windows Hello…",
        ),
        VaultDialog::Unlock { .. } => ("Unlock saved passwords", "Unlock", "Unlocking…"),
        VaultDialog::Change { .. } => (
            "Change the master password",
            "Change password",
            "Re-encrypting…",
        ),
        VaultDialog::Import { .. } => ("Import a vault backup", "Import", "Importing…"),
        VaultDialog::Reset { .. } => ("Delete all saved passwords?", "Delete saved passwords", ""),
    };
    let subtitle = match dialog {
        VaultDialog::Import { backup, .. } => backup.display().to_string(),
        _ => String::new(),
    };
    let icon = if reset {
        dialog::glyph(egui_phosphor::regular::TRASH, theme.danger.color(), theme)
    } else {
        dialog::glyph(egui_phosphor::regular::LOCK_KEY, theme.accent_fg(), theme)
    };
    let mut ready = false;
    let mut clicked = dialog::Actions::default();
    let shown = Dialog::new("vault", title, theme)
        .width(400.0)
        .subtitle(subtitle)
        .danger(reset)
        .icon(icon)
        .show(ctx, |ui, part| match part {
            Part::Body => ready = body(ui, dialog, vault, busy, retry_in, theme),
            Part::Footer => {
                if busy {
                    ui.spinner();
                    dialog::note(ui, working, theme);
                }
                let kind = if reset { Kind::Danger } else { Kind::Primary };
                clicked = dialog::actions(ui, Some("Cancel"), primary, kind, ready || reset, theme);
            }
        });
    if reset {
        // Enter and Esc both keep the vault.
        if clicked.primary {
            return Outcome::Reset;
        }
        if clicked.cancel || shown.close || shown.enter {
            return Outcome::Close;
        }
        return Outcome::Open;
    }
    if clicked.primary || (shown.enter && ready) {
        match dialog {
            VaultDialog::Setup {
                password,
                repeat,
                error,
                ..
            } => {
                *error = None;
                vault.create(std::mem::replace(password, field()));
                *repeat = field();
            }
            VaultDialog::Unlock {
                password, error, ..
            } => {
                *error = None;
                vault.unlock(std::mem::replace(password, field()));
            }
            VaultDialog::Change {
                current,
                password,
                repeat,
                error,
                ..
            } => {
                *error = None;
                vault.change_password(
                    std::mem::replace(current, field()),
                    std::mem::replace(password, field()),
                );
                *repeat = field();
            }
            VaultDialog::Import {
                backup,
                password,
                error,
                ..
            } => {
                *error = None;
                vault.import(backup.clone(), std::mem::replace(password, field()));
            }
            VaultDialog::Reset { .. } => {}
        }
    }
    if clicked.cancel || shown.close {
        return Outcome::Close;
    }
    Outcome::Open
}

/// The fields; returns whether the primary action can go ahead.
fn body(
    ui: &mut egui::Ui,
    dialog: &mut VaultDialog,
    vault: &mut VaultManager,
    busy: bool,
    retry_in: Option<std::time::Duration>,
    theme: &Theme,
) -> bool {
    match dialog {
        VaultDialog::Setup {
            password,
            repeat,
            strength: st,
            error,
            focused,
        } => {
            dialog::note(
                ui,
                "Saved passwords are encrypted with this password. It isn't stored anywhere, \
                 so only you can unlock them.",
                theme,
            );
            dialog::labeled(ui, "Master password", theme, |ui| {
                if secret_field(ui, password, !busy, focused).changed() {
                    *st = strength::check(password);
                }
            });
            meter(ui, st, password.is_empty(), theme);
            dialog::labeled(ui, "Repeat it", theme, |ui| {
                secret_field(ui, repeat, !busy, &mut true)
            });
            let mismatch = !repeat.is_empty() && **repeat != **password;
            if mismatch {
                dialog::error(ui, "The passwords don't match.", theme);
            }
            dialog::warning(
                ui,
                "If you forget it, saved passwords can't be recovered. Bookmarks are kept.",
                theme,
            );
            show_error(ui, error, theme);
            st.acceptable() && !repeat.is_empty() && !mismatch && !busy
        }
        VaultDialog::Unlock {
            password,
            error,
            focused,
            ..
        } => {
            if vault.hello_enrolled() {
                ui.horizontal(|ui| {
                    if dialog::button(
                        ui,
                        Some(egui_phosphor::regular::FINGERPRINT),
                        "Unlock with Windows Hello",
                        Kind::Normal,
                        !busy,
                        theme,
                    )
                    .clicked()
                    {
                        *error = None;
                        vault.unlock_with_hello();
                    }
                });
                dialog::note(
                    ui,
                    "Face, fingerprint or PIN; or the master password:",
                    theme,
                );
                ui.add_space(4.0);
            }
            dialog::labeled(ui, "Master password", theme, |ui| {
                secret_field(ui, password, !busy, focused)
            });
            show_error(ui, error, theme);
            if let Some(wait) = retry_in {
                dialog::note(
                    ui,
                    format!("You can try again in {} s.", wait.as_secs() + 1),
                    theme,
                );
            }
            !password.is_empty() && !busy && retry_in.is_none()
        }
        VaultDialog::Change {
            current,
            password,
            repeat,
            strength: st,
            error,
            focused,
        } => {
            dialog::labeled(ui, "Current master password", theme, |ui| {
                secret_field(ui, current, !busy, focused)
            });
            dialog::labeled(ui, "New master password", theme, |ui| {
                if secret_field(ui, password, !busy, &mut true).changed() {
                    *st = strength::check(password);
                }
            });
            meter(ui, st, password.is_empty(), theme);
            dialog::labeled(ui, "Repeat the new password", theme, |ui| {
                secret_field(ui, repeat, !busy, &mut true)
            });
            let mismatch = !repeat.is_empty() && **repeat != **password;
            if mismatch {
                dialog::error(ui, "The new passwords don't match.", theme);
            }
            show_error(ui, error, theme);
            !current.is_empty() && st.acceptable() && !repeat.is_empty() && !mismatch && !busy
        }
        VaultDialog::Import {
            password,
            error,
            focused,
            ..
        } => {
            dialog::labeled(ui, "Master password of the backup", theme, |ui| {
                secret_field(ui, password, !busy, focused)
            });
            if vault.path().exists() {
                dialog::warning(
                    ui,
                    "This replaces the saved passwords on this PC (the current vault is kept \
                     as vault.bin.bak).",
                    theme,
                );
            }
            show_error(ui, error, theme);
            !password.is_empty() && !busy
        }
        VaultDialog::Reset { error } => {
            dialog::note(
                ui,
                "This deletes the vault with every saved password and passphrase. Bookmarks \
                 are kept. It can't be undone.",
                theme,
            );
            show_error(ui, error, theme);
            false
        }
    }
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
                .color(theme.dialog_text_dim.color()),
        );
    }
}

fn show_error(ui: &mut egui::Ui, error: &Option<String>, theme: &Theme) {
    if let Some(e) = error {
        dialog::error(ui, e.as_str(), theme);
    }
}
