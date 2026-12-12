//! The file panel's dialogs (T8.6): rename, delete, new folder, new file, permissions and
//! properties. Each says what it will do; the app runs the operation in the background
//! ([`crate::transfer::ops`]) and shows its error here, or closes the dialog and lists the
//! folder again.

use eframe::egui;

use crate::transfer::ops::{FileOp, name_problem, octal, parse_octal};
use crate::transfer::{Entry, EntryKind, join};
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
    let mut outcome = Outcome::Open;
    let (enter, esc) = ctx.input(|i| {
        (
            i.key_pressed(egui::Key::Enter),
            i.key_pressed(egui::Key::Escape),
        )
    });
    let problem = dlg.op().err();
    let focus = std::mem::take(&mut dlg.focus);
    egui::Modal::new(egui::Id::unique("climinal-file-op")).show(ctx, |ui| {
        ui.set_width(380.0);
        let (heading, confirm, danger) = match &dlg.kind {
            Kind::Rename { old, .. } => (format!("Rename \u{201c}{old}\u{201d}"), "Rename", false),
            Kind::Delete { name, is_dir, .. } => (
                if *is_dir {
                    format!("Delete the folder \u{201c}{name}\u{201d}?")
                } else {
                    format!("Delete \u{201c}{name}\u{201d}?")
                },
                "Delete",
                true,
            ),
            Kind::NewFolder { .. } => ("New folder".to_owned(), "Create", false),
            Kind::NewFile { .. } => ("New empty file".to_owned(), "Create", false),
            Kind::Permissions { name, .. } => (
                format!("Permissions of \u{201c}{name}\u{201d}"),
                "Apply",
                false,
            ),
            Kind::Properties { entry, .. } => (entry.name.clone(), "Close", false),
        };
        ui.heading(heading);
        ui.add_space(4.0);
        let busy = dlg.busy;
        match &mut dlg.kind {
            Kind::Rename { name, .. }
            | Kind::NewFolder { name, .. }
            | Kind::NewFile { name, .. } => {
                let edit = ui.add_enabled(
                    !busy,
                    egui::TextEdit::singleline(name)
                        .hint_text("Name")
                        .desired_width(f32::INFINITY),
                );
                // The name field takes the keyboard on opening, and again if it lost it
                // (Enter on an empty name).
                if focus || !busy && ui.memory(|m| m.focused().is_none()) {
                    edit.request_focus();
                }
            }
            Kind::Delete { dir, name, is_dir } => {
                ui.label(
                    egui::RichText::new(join(dir, name))
                        .monospace()
                        .color(theme.text_dim.color()),
                );
                ui.label(if *is_dir {
                    "Everything in it is deleted too. This can't be undone."
                } else {
                    "This can't be undone."
                });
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
                        egui::RichText::new(
                            mode_text(EntryKind::File, Some(*mode))[1..].to_owned(),
                        )
                        .monospace()
                        .color(theme.text_dim.color()),
                    );
                });
            }
            Kind::Properties { dir, entry } => {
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
                    ("Location", dir.clone()),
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
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        for (k, v) in rows {
                            ui.label(egui::RichText::new(k).color(theme.text_dim.color()));
                            ui.add(egui::Label::new(v).selectable(true));
                            ui.end_row();
                        }
                    });
            }
        }
        ui.add_space(6.0);
        if let Some(e) = &dlg.error {
            ui.label(egui::RichText::new(e).color(theme.danger.color()));
        } else if let Some(p) = problem
            && !untouched(&dlg.kind)
        {
            ui.label(egui::RichText::new(p).color(theme.text_faint.color()));
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if busy {
                ui.spinner();
                ui.label("Working\u{2026}");
                return;
            }
            let mut button = egui::Button::new(confirm);
            if danger {
                button = button.fill(theme.danger.color().gamma_multiply(0.6));
            }
            let can = problem.is_none();
            if ui.add_enabled(can, button).clicked() || (enter && can) {
                outcome = match dlg.op() {
                    Ok(Some(op)) => Outcome::Run(op),
                    _ => Outcome::Cancel,
                };
            }
            if !matches!(dlg.kind, Kind::Properties { .. }) && ui.button("Cancel").clicked() {
                outcome = Outcome::Cancel;
            }
            if esc {
                outcome = Outcome::Cancel;
            }
        });
    });
    outcome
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
