//! The file panel's dialogs (T8.6): rename, delete, new folder, new file, permissions and
//! properties. Each says what it will do; the app runs the operation in the background
//! ([`crate::transfer::ops`]) and shows its error here, or closes the dialog and lists the
//! folder again.

use eframe::egui;

use crate::transfer::ops::{FileOp, name_problem, octal, parse_octal};
use crate::transfer::{Entry, EntryKind, join};
use crate::ui::dialog::{self, Dialog, Part};
use crate::ui::file_panel::{human_size, local_time, mode_text};
use crate::ui::theme::Theme;

pub enum Kind {
    Rename {
        dir: String,
        old: String,
        name: String,
    },
    Delete {
        dir: String,
        name: String,
        is_dir: bool,
    },
    NewFolder {
        dir: String,
        name: String,
    },
    NewFile {
        dir: String,
        name: String,
    },
    Permissions {
        dir: String,
        name: String,
        mode: u32,
        text: String,
    },
    Properties {
        dir: String,
        entry: Entry,
    },
}

/// A dialog on screen: what it is about, and the operation's state.
pub struct OpDialog {
    pub kind: Kind,
    /// Why the last try failed.
    pub error: Option<String>,
    /// The operation is running.
    pub busy: bool,
    /// The name field takes the keyboard when the dialog opens.
    focus: bool,
}

/// What the user did with a dialog.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Open,
    Cancel,
    Run(FileOp),
}

impl OpDialog {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            error: None,
            busy: false,
            focus: true,
        }
    }

    /// The folder the operation changes (listed again afterwards).
    pub fn dir(&self) -> &str {
        match &self.kind {
            Kind::Rename { dir, .. }
            | Kind::Delete { dir, .. }
            | Kind::NewFolder { dir, .. }
            | Kind::NewFile { dir, .. }
            | Kind::Permissions { dir, .. }
            | Kind::Properties { dir, .. } => dir,
        }
    }

    /// The operation for the dialog as filled in, or why it can't run yet.
    pub fn op(&self) -> Result<Option<FileOp>, &'static str> {
        let named = |name: &str| name_problem(name).map_or(Ok(()), Err);
        Ok(Some(match &self.kind {
            Kind::Rename { dir, old, name } => {
                named(name)?;
                FileOp::Rename {
                    from: join(dir, old),
                    to: join(dir, name.trim()),
                }
            }
            Kind::Delete { dir, name, .. } => FileOp::Delete {
                path: join(dir, name),
            },
            Kind::NewFolder { dir, name } => {
                named(name)?;
                FileOp::NewFolder {
                    path: join(dir, name.trim()),
                }
            }
            Kind::NewFile { dir, name } => {
                named(name)?;
                FileOp::NewFile {
                    path: join(dir, name.trim()),
                }
            }
            Kind::Permissions {
                dir, name, text, ..
            } => FileOp::Chmod {
                path: join(dir, name),
                mode: parse_octal(text).ok_or("Type 3 or 4 octal digits, like 644")?,
            },
            Kind::Properties { .. } => return Ok(None),
        }))
    }
}

/// The checkboxes of one class (owner, group, others) as bits `shift` up.
fn bits_row(ui: &mut egui::Ui, label: &str, mode: &mut u32, shift: u32) -> bool {
    let mut changed = false;
    ui.label(label);
    for (bit, what) in [(4, "Read"), (2, "Write"), (1, "Execute")] {
        let mask = bit << shift;
        let mut on = *mode & mask != 0;
        if ui.checkbox(&mut on, what).changed() {
            *mode = if on { *mode | mask } else { *mode & !mask };
            changed = true;
        }
    }
    ui.end_row();
    changed
}

/// Draws the dialog; Enter confirms, Escape cancels.
pub fn show(ctx: &egui::Context, dlg: &mut OpDialog, theme: &Theme) -> Outcome {
    use egui_phosphor::regular as ph;
    let problem = dlg.op().err();
    let focus = std::mem::take(&mut dlg.focus);
    let (title, confirm, danger, glyph) = match &dlg.kind {
        Kind::Rename { old, .. } => (
            format!("Rename \u{201c}{old}\u{201d}"),
            "Rename",
            false,
            ph::PENCIL_SIMPLE,
        ),
        Kind::Delete { name, is_dir, .. } => (
            if *is_dir {
                format!("Delete the folder \u{201c}{name}\u{201d}?")
            } else {
                format!("Delete \u{201c}{name}\u{201d}?")
            },
            "Delete",
            true,
            ph::TRASH,
        ),
        Kind::NewFolder { .. } => ("New folder".to_owned(), "Create", false, ph::FOLDER_PLUS),
        Kind::NewFile { .. } => ("New empty file".to_owned(), "Create", false, ph::FILE_PLUS),
        Kind::Permissions { name, .. } => (
            format!("Permissions of \u{201c}{name}\u{201d}"),
            "Apply",
            false,
            ph::LOCK_SIMPLE,
        ),
        Kind::Properties { entry, .. } => (entry.name.clone(), "Close", false, ph::INFO),
    };
    let subtitle = match &dlg.kind {
        Kind::Delete { dir, name, .. } => join(dir, name),
        Kind::Rename { dir, .. }
        | Kind::NewFolder { dir, .. }
        | Kind::NewFile { dir, .. }
        | Kind::Permissions { dir, .. } => format!("in {dir}"),
        Kind::Properties { .. } => String::new(),
    };
    let properties = matches!(dlg.kind, Kind::Properties { .. });
    let busy = dlg.busy;
    let can = problem.is_none() && !busy;
    let icon_color = if danger {
        theme.danger
    } else {
        theme.accent_fg_hex()
    };
    let mut clicked = dialog::Actions::default();
    let shown = Dialog::new("file-op", title, theme)
        .width(380.0)
        .subtitle(subtitle)
        .danger(danger)
        .icon(dialog::glyph(glyph, icon_color.color(), theme))
        .show(ctx, |ui, part| match part {
            Part::Body => body(ui, dlg, problem, focus, theme),
            Part::Footer => {
                if busy {
                    ui.spinner();
                    dialog::note(ui, "Working\u{2026}", theme);
                }
                let cancel = (!properties).then_some("Cancel");
                let kind = if danger {
                    dialog::Kind::Danger
                } else {
                    dialog::Kind::Primary
                };
                clicked = dialog::actions(ui, cancel, confirm, kind, can, theme);
            }
        });
    if (clicked.primary || shown.enter) && can {
        return match dlg.op() {
            Ok(Some(op)) => Outcome::Run(op),
            _ => Outcome::Cancel,
        };
    }
    if clicked.cancel || shown.close {
        return Outcome::Cancel;
    }
    Outcome::Open
}

fn body(ui: &mut egui::Ui, dlg: &mut OpDialog, problem: Option<&str>, focus: bool, theme: &Theme) {
    let busy = dlg.busy;
    match &mut dlg.kind {
        Kind::Rename { name, .. } | Kind::NewFolder { name, .. } | Kind::NewFile { name, .. } => {
            let edit = dialog::labeled(ui, "Name", theme, |ui| {
                ui.add_enabled(
                    !busy,
                    egui::TextEdit::singleline(name).desired_width(f32::INFINITY),
                )
            });
            // The name field takes the keyboard on opening, and again if it lost it
            // (Enter on an empty name).
            if focus || !busy && ui.memory(|m| m.focused().is_none()) {
                edit.request_focus();
            }
        }
        Kind::Delete { is_dir, .. } => {
            dialog::note(
                ui,
                if *is_dir {
                    "Everything in it is deleted too. This can't be undone."
                } else {
                    "This can't be undone."
                },
                theme,
            );
        }
        Kind::Permissions { mode, text, .. } => {
            egui::Grid::new("climinal-chmod")
                .num_columns(4)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    let mut changed = false;
                    changed |= bits_row(ui, "Owner", mode, 6);
                    changed |= bits_row(ui, "Group", mode, 3);
                    changed |= bits_row(ui, "Others", mode, 0);
                    if changed {
                        *text = octal(*mode);
                    }
                });
            ui.horizontal(|ui| {
                ui.label("Octal");
                let edit = ui.add(egui::TextEdit::singleline(text).desired_width(60.0));
                if edit.changed()
                    && let Some(m) = parse_octal(text)
                {
                    *mode = m;
                }
                ui.label(
                    egui::RichText::new(mode_text(EntryKind::File, Some(*mode))[1..].to_owned())
                        .monospace()
                        .color(theme.dialog_text_dim.color()),
                );
            });
        }
        Kind::Properties { dir, entry } => properties(ui, dir, entry, theme),
    }
    if let Some(e) = &dlg.error {
        dialog::error(ui, e.as_str(), theme);
    } else if let Some(p) = problem
        && !untouched(&dlg.kind)
    {
        dialog::note(ui, p, theme);
    }
}

fn properties(ui: &mut egui::Ui, dir: &str, entry: &Entry, theme: &Theme) {
    let kind = match entry.kind {
        EntryKind::Dir => "Folder",
        EntryKind::File => "File",
        EntryKind::Symlink => "Symbolic link",
        EntryKind::Other => "Special file",
    };
    let size = if entry.kind == EntryKind::Dir {
        "\u{2014}".to_owned()
    } else {
        format!("{} ({} bytes)", human_size(entry.size), entry.size)
    };
    let perms = entry.mode.map_or_else(
        || "\u{2014}".to_owned(),
        |m| format!("{} ({})", &mode_text(entry.kind, Some(m))[1..], octal(m)),
    );
    let rows = [
        ("Type", kind.to_owned()),
        ("Location", dir.to_owned()),
        ("Size", size),
        (
            "Modified",
            entry
                .modified
                .map(local_time)
                .unwrap_or_else(|| "\u{2014}".into()),
        ),
        ("Permissions", perms),
        (
            "Owner",
            entry.owner.clone().unwrap_or_else(|| "\u{2014}".into()),
        ),
        (
            "Group",
            entry.group.clone().unwrap_or_else(|| "\u{2014}".into()),
        ),
    ];
    egui::Grid::new("climinal-properties")
        .num_columns(2)
        .spacing([16.0, 6.0])
        .show(ui, |ui| {
            for (k, v) in rows {
                ui.label(egui::RichText::new(k).color(theme.dialog_text_dim.color()));
                ui.add(egui::Label::new(v).selectable(true));
                ui.end_row();
            }
        });
}
/// A name field nobody has typed in yet doesn't nag ("Type a name").
fn untouched(kind: &Kind) -> bool {
    matches!(kind, Kind::NewFolder { name, .. } | Kind::NewFile { name, .. } if name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialogs_build_their_operation() {
        let rename = OpDialog::new(Kind::Rename {
            dir: "/srv".into(),
            old: "a.txt".into(),
            name: " b.txt ".into(),
        });
        assert_eq!(
            rename.op(),
            Ok(Some(FileOp::Rename {
                from: "/srv/a.txt".into(),
                to: "/srv/b.txt".into()
            }))
        );
        let bad = OpDialog::new(Kind::NewFolder {
            dir: "/".into(),
            name: "a/b".into(),
        });
        assert!(bad.op().is_err());
        let chmod = OpDialog::new(Kind::Permissions {
            dir: "/srv".into(),
            name: "run.sh".into(),
            mode: 0o644,
            text: "755".into(),
        });
        assert_eq!(
            chmod.op(),
            Ok(Some(FileOp::Chmod {
                path: "/srv/run.sh".into(),
                mode: 0o755
            }))
        );
        let props = OpDialog::new(Kind::Properties {
            dir: "/".into(),
            entry: Entry {
                name: "x".into(),
                kind: EntryKind::File,
                size: 1,
                modified: None,
                mode: None,
                owner: None,
                group: None,
            },
        });
        assert_eq!(props.op(), Ok(None));
        assert_eq!(chmod.dir(), "/srv");
    }

    fn frame(
        ctx: &egui::Context,
        dlg: &mut OpDialog,
        events: Vec<egui::Event>,
    ) -> (Outcome, Vec<egui::epaint::ClippedShape>) {
        let theme = Theme::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            events,
            ..Default::default()
        };
        let mut outcome = Outcome::Open;
        let mut out = ctx.run_ui(input, |ui| outcome = show(ui.ctx(), dlg, &theme));
        out.textures_delta.clear();
        (outcome, out.shapes)
    }

    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// Every text drawn, with where.
    fn texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, egui::Rect)> {
        fn walk(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(t) => out.push((
                    t.galley.text().to_owned(),
                    egui::Rect::from_min_size(t.pos, t.galley.size()),
                )),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        shapes.iter().for_each(|c| walk(&c.shape, &mut out));
        out
    }

    fn text_at(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Option<egui::Rect> {
        texts(shapes)
            .into_iter()
            .find(|(t, _)| t == needle)
            .map(|(_, r)| r)
    }

    #[test]
    fn typing_a_name_and_enter_runs_it() {
        let ctx = egui::Context::default();
        let mut dlg = OpDialog::new(Kind::NewFolder {
            dir: "/srv".into(),
            name: String::new(),
        });
        // Nothing typed yet: Enter does nothing (and the field has the keyboard).
        assert_eq!(frame(&ctx, &mut dlg, vec![]).0, Outcome::Open);
        assert_eq!(
            frame(&ctx, &mut dlg, vec![key(egui::Key::Enter)]).0,
            Outcome::Open
        );
        frame(&ctx, &mut dlg, vec![]);
        let typed = frame(&ctx, &mut dlg, vec![egui::Event::Text("new dir".into())]);
        assert_eq!(typed.0, Outcome::Open);
        assert_eq!(
            frame(&ctx, &mut dlg, vec![key(egui::Key::Enter)]).0,
            Outcome::Run(FileOp::NewFolder {
                path: "/srv/new dir".into()
            })
        );
        // While it runs, Enter and Escape wait; its error shows.
        dlg.busy = true;
        assert_eq!(
            frame(&ctx, &mut dlg, vec![key(egui::Key::Enter)]).0,
            Outcome::Open
        );
        dlg.busy = false;
        dlg.error = Some("/srv/new dir: Permission denied".into());
        let (_, shapes) = frame(&ctx, &mut dlg, vec![]);
        assert!(text_at(&shapes, "/srv/new dir: Permission denied").is_some());
        assert_eq!(
            frame(&ctx, &mut dlg, vec![key(egui::Key::Escape)]).0,
            Outcome::Cancel
        );
    }

    #[test]
    fn permission_boxes_and_octal_stay_in_step() {
        let ctx = egui::Context::default();
        let mut dlg = OpDialog::new(Kind::Permissions {
            dir: "/srv".into(),
            name: "run.sh".into(),
            mode: 0o644,
            text: "644".into(),
        });
        frame(&ctx, &mut dlg, vec![]); // A modal's first frame only measures it.
        let (_, shapes) = frame(&ctx, &mut dlg, vec![]);
        // The third "Execute" box is the owner's (rows: owner, group, others; drawn in order).
        let execute: Vec<_> = texts(&shapes)
            .into_iter()
            .filter(|(t, _)| t == "Execute")
            .map(|(_, r)| r)
            .collect();
        assert_eq!(execute.len(), 3);
        let at = execute[0].center();
        let press = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            &ctx,
            &mut dlg,
            vec![egui::Event::PointerMoved(at), press(true)],
        );
        frame(&ctx, &mut dlg, vec![press(false)]);
        let Kind::Permissions { mode, text, .. } = &dlg.kind else {
            unreachable!()
        };
        assert_eq!((*mode, text.as_str()), (0o744, "744"));
        assert_eq!(
            frame(&ctx, &mut dlg, vec![key(egui::Key::Enter)]).0,
            Outcome::Run(FileOp::Chmod {
                path: "/srv/run.sh".into(),
                mode: 0o744
            })
        );
    }

    #[test]
    fn deleting_asks_first_and_says_what_goes() {
        let ctx = egui::Context::default();
        let mut dlg = OpDialog::new(Kind::Delete {
            dir: "/srv".into(),
            name: "logs".into(),
            is_dir: true,
        });
        frame(&ctx, &mut dlg, vec![]); // A modal's first frame only measures it.
        let (outcome, shapes) = frame(&ctx, &mut dlg, vec![]);
        assert_eq!(outcome, Outcome::Open);
        assert!(text_at(&shapes, "Delete the folder \u{201c}logs\u{201d}?").is_some());
        assert!(
            text_at(
                &shapes,
                "Everything in it is deleted too. This can't be undone."
            )
            .is_some()
        );
        assert_eq!(
            frame(&ctx, &mut dlg, vec![key(egui::Key::Enter)]).0,
            Outcome::Run(FileOp::Delete {
                path: "/srv/logs".into()
            })
        );
    }
}
