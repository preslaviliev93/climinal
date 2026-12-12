//! "Import bookmarks…": pick a source, preview what it holds, import the ticked ones into a
//! folder. Entries already in the bookmarks are marked and left out, so importing twice adds
//! nothing.

use eframe::egui::{self, RichText};

use crate::config::bookmarks::{Bookmark, BookmarkKind, normalize_folder};
use crate::config::import::{DEFAULT_FOLDER, Found, Scan, duplicates};
use crate::ui::sidebar;
use crate::ui::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    SshConfig,
    Putty,
    MobaXterm,
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Source::SshConfig => "OpenSSH config",
            Source::Putty => "PuTTY sessions",
            Source::MobaXterm => "MobaXterm file…",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Source::SshConfig => "Hosts in ~/.ssh/config (and the files it includes)",
            Source::Putty => "Sessions saved in PuTTY (read from the registry)",
            Source::MobaXterm => "A sessions export (.mxtsessions) or MobaXterm.ini",
        }
    }
}

pub struct Item {
    pub found: Found,
    pub checked: bool,
    /// Already among the bookmarks (or earlier in the list).
    pub duplicate: bool,
}

#[derive(Default)]
pub struct ImportDialog {
    pub scanning: Option<Source>,
    /// What the list came from, e.g. the file's path.
    pub origin: String,
    pub items: Vec<Item>,
    pub skipped: Vec<String>,
    pub error: Option<String>,
    /// Where the bookmarks go; "Imported" to start with.
    pub folder: String,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Open,
    Cancel,
    /// Read this source (on a worker thread), then [`ImportDialog::scanned`].
    Scan(Source),
    Import(Vec<Bookmark>),
}

impl ImportDialog {
    pub fn new() -> Self {
        Self {
            folder: DEFAULT_FOLDER.to_owned(),
            ..Default::default()
        }
    }

    /// A source was read: list what it holds, duplicates of `existing` unticked.
    pub fn scanned(&mut self, origin: String, result: Result<Scan, String>, existing: &[Bookmark]) {
        self.scanning = None;
        self.origin = origin;
        self.items.clear();
        self.skipped.clear();
        match result {
            Ok(scan) => {
                self.error = None;
                let dups = duplicates(&scan.found, existing);
                self.items = scan
                    .found
                    .into_iter()
                    .zip(dups)
                    .map(|(found, duplicate)| Item {
                        found,
                        checked: !duplicate,
                        duplicate,
                    })
                    .collect();
                self.skipped = scan.skipped;
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// The ticked bookmarks, moved from "Imported" into the chosen folder.
    pub fn chosen(&self) -> Vec<Bookmark> {
        let target = normalize_folder(&self.folder);
        self.items
            .iter()
            .filter(|i| i.checked && !i.duplicate)
            .map(|i| {
                let mut b = i.found.bookmark.clone();
                let rest = b
                    .folder
                    .strip_prefix(DEFAULT_FOLDER)
                    .unwrap_or(&b.folder)
                    .trim_start_matches('/');
                b.folder = normalize_folder(&format!("{target}/{rest}"));
                b
            })
            .collect()
    }
}

pub fn show(ctx: &egui::Context, d: &mut ImportDialog, theme: &Theme) -> Outcome {
    let mut out = Outcome::Open;
    let dim = theme.text_dim.color();
    let faint = theme.text_faint.color();
    let modal = egui::Modal::new(egui::Id::unique("climinal-import-dialog")).show(ctx, |ui| {
        ui.set_width(560.0);
        ui.heading("Import bookmarks");
        ui.add_space(4.0);
        ui.label(RichText::new("Read from:").color(dim));
        ui.horizontal(|ui| {
            for source in [Source::SshConfig, Source::Putty, Source::MobaXterm] {
                let enabled = d.scanning.is_none();
                if ui
                    .add_enabled(enabled, egui::Button::new(source.label()))
                    .on_hover_text(source.hint())
                    .clicked()
                {
                    out = Outcome::Scan(source);
                }
            }
            if d.scanning.is_some() {
                ui.spinner();
            }
        });
        if let Some(e) = &d.error {
            ui.label(RichText::new(e).color(theme.danger.color()));
        }

        if !d.origin.is_empty() && d.error.is_none() {
            ui.add_space(6.0);
            let have = d.items.iter().filter(|i| i.duplicate).count();
            let mut summary = format!("{} found in {}", d.items.len(), d.origin);
            if have > 0 {
                summary.push_str(&format!("; {have} already in your bookmarks"));
            }
            ui.label(RichText::new(summary).color(dim));
            list(ui, d, theme);
            for s in &d.skipped {
                ui.label(RichText::new(format!("Skipped: {s}")).small().color(faint));
            }
        }

        ui.add_space(8.0);
        let count = d.items.iter().filter(|i| i.checked && !i.duplicate).count();
        ui.horizontal(|ui| {
            ui.label("Into folder");
            ui.add(
                egui::TextEdit::singleline(&mut d.folder)
                    .hint_text("Top level")
                    .desired_width(200.0),
            );
            if !d.items.is_empty() {
                if ui.small_button("All").clicked() {
                    d.items.iter_mut().for_each(|i| i.checked = !i.duplicate);
                }
                if ui.small_button("None").clicked() {
                    d.items.iter_mut().for_each(|i| i.checked = false);
                }
            }
        });
        ui.add_space(8.0);
        let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
        ui.horizontal(|ui| {
            let label = match count {
                0 => "Import".to_owned(),
                1 => "Import 1 bookmark".to_owned(),
                n => format!("Import {n} bookmarks"),
            };
            if ui
                .add_enabled(count > 0, egui::Button::new(label))
                .clicked()
            {
                out = Outcome::Import(d.chosen());
            }
            if ui.button("Cancel").clicked() || escape {
                out = Outcome::Cancel;
            }
        });
    });
    if modal.should_close() && out == Outcome::Open {
        out = Outcome::Cancel;
    }
    out
}

/// The found entries: tick box, kind icon, name, address, notes.
fn list(ui: &mut egui::Ui, d: &mut ImportDialog, theme: &Theme) {
    let faint = theme.text_faint.color();
    egui::ScrollArea::vertical()
        .max_height(300.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for item in &mut d.items {
                let b = &item.found.bookmark;
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!item.duplicate, |ui| {
                        ui.checkbox(&mut item.checked, "");
                    });
                    ui.label(RichText::new(sidebar::kind_icon(b)).color(theme.text_dim.color()));
                    let name = RichText::new(&b.name);
                    ui.label(if item.duplicate {
                        name.color(faint)
                    } else {
                        name
                    });
                    let mut detail = String::new();
                    if !b.user.is_empty() {
                        detail.push_str(&b.user);
                        detail.push('@');
                    }
                    detail.push_str(&b.host);
                    if let Some(p) = b.port {
                        detail.push_str(&format!(":{p}"));
                    }
                    if b.kind == BookmarkKind::Telnet {
                        detail.push_str("  (Telnet)");
                    }
                    let rest = b
                        .folder
                        .strip_prefix(DEFAULT_FOLDER)
                        .unwrap_or("")
                        .trim_start_matches('/');
                    if !rest.is_empty() {
                        detail.push_str(&format!("  in {rest}"));
                    }
                    ui.label(RichText::new(detail).small().color(faint));
                    if item.duplicate {
                        ui.label(RichText::new("already added").small().color(faint));
                    } else if let Some(note) = &item.found.note {
                        ui.label(RichText::new(note).small().color(theme.warning.color()));
                    }
                });
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::bookmarks::{Change, Contents};

    fn found(name: &str, host: &str, folder: &str) -> Found {
        let mut b = Bookmark::new(BookmarkKind::Ssh, name);
        b.host = host.into();
        b.folder = folder.into();
        Found {
            bookmark: b,
            note: None,
        }
    }

    fn scan() -> Scan {
        Scan {
            found: vec![
                found("a", "10.0.0.1", "Imported"),
                found("b", "10.0.0.2", "Imported/Rack 1"),
                found("c", "10.0.0.3", "Imported"),
            ],
            skipped: vec!["x".into()],
        }
    }

    #[test]
    fn importing_twice_adds_nothing() {
        let mut contents = Contents::default();
        let mut d = ImportDialog::new();
        d.scanned("test".into(), Ok(scan()), &contents.bookmarks);
        assert!(d.items.iter().all(|i| i.checked && !i.duplicate));
        d.folder = " Servers / New ".into();
        let chosen = d.chosen();
        let folders: Vec<_> = chosen.iter().map(|b| b.folder.as_str()).collect();
        assert_eq!(
            folders,
            ["Servers/New", "Servers/New/Rack 1", "Servers/New"]
        );
        for b in chosen {
            contents.apply(&Change::Add(b));
        }
        // The same source again: everything is already there.
        let mut again = ImportDialog::new();
        again.scanned("test".into(), Ok(scan()), &contents.bookmarks);
        assert!(again.items.iter().all(|i| i.duplicate && !i.checked));
        assert!(again.chosen().is_empty());
        // Top level.
        let mut top = ImportDialog::new();
        top.scanned("test".into(), Ok(scan()), &[]);
        top.folder.clear();
        let folders: Vec<_> = top.chosen().iter().map(|b| b.folder.clone()).collect();
        assert_eq!(folders, ["", "Rack 1", ""]);
        // Unticked ones stay out; an error clears the list.
        top.items[0].checked = false;
        assert_eq!(top.chosen().len(), 2);
        top.scanned("x".into(), Err("nope".into()), &[]);
        assert!(top.items.is_empty() && top.error.as_deref() == Some("nope"));
    }
}
