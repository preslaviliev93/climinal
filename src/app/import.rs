//! "Import bookmarks…": reads the chosen source on a worker thread and adds what the user ticks.

use std::path::PathBuf;
use std::sync::mpsc;

use eframe::egui;

use super::{App, FilePick};
use crate::config::bookmarks::Change;
use crate::config::import::{self, Scan};
use crate::ui::import_dialog::{self, ImportDialog, Outcome, Source};
use crate::ui::theme::Theme;

/// MobaXterm exports are small; anything bigger isn't one.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

pub struct ImportState {
    dialog: ImportDialog,
    /// (where it came from, what it held)
    scan: Option<mpsc::Receiver<(String, Result<Scan, String>)>>,
}

impl App {
    pub(super) fn open_import(&mut self) {
        self.import = Some(ImportState {
            dialog: ImportDialog::new(),
            scan: None,
        });
    }

    pub(super) fn import_dialog(&mut self, ctx: &egui::Context, theme: &Theme) {
        let Some(state) = self.import.as_mut() else {
            return;
        };
        if let Some(rx) = &state.scan {
            let result = match rx.try_recv() {
                Ok(r) => Some(r),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some((String::new(), Err("Reading failed.".to_owned())))
                }
            };
            if let Some((origin, result)) = result {
                let existing = self
                    .bookmarks
                    .as_ref()
                    .map(|s| s.contents().bookmarks.clone())
                    .unwrap_or_default();
                state.dialog.scanned(origin, result, &existing);
                state.scan = None;
            }
        }
        match import_dialog::show(ctx, &mut state.dialog, theme) {
            Outcome::Open => {}
            Outcome::Cancel => self.import = None,
            Outcome::Scan(Source::MobaXterm) => self.pick_file(ctx, FilePick::MobaXterm),
            Outcome::Scan(source) => self.start_scan(ctx, source, None),
            Outcome::Import(list) => {
                self.import = None;
                let n = list.len();
                let folder = list.first().map(|b| b.folder.clone());
                for b in list {
                    self.change_bookmarks(ctx, Change::Add(b));
                }
                if let Some(folder) = folder.filter(|f| !f.is_empty()) {
                    self.sidebar.reveal_folder(&folder);
                }
                self.inform(
                    ctx,
                    match n {
                        1 => "Imported 1 bookmark".to_owned(),
                        n => format!("Imported {n} bookmarks"),
                    },
                );
            }
        }
    }

    /// A MobaXterm file was picked.
    pub(super) fn import_file_picked(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.start_scan(ctx, Source::MobaXterm, Some(path));
    }

    fn start_scan(&mut self, ctx: &egui::Context, source: Source, file: Option<PathBuf>) {
        let Some(state) = self.import.as_mut() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("bookmark import".into())
            .spawn(move || {
                let _ = tx.send(scan(source, file));
                repaint.request_repaint();
            });
        match spawned {
            Ok(_) => {
                state.dialog.scanning = Some(source);
                state.dialog.error = None;
                state.scan = Some(rx);
            }
            Err(e) => state.dialog.error = Some(format!("Cannot start reading: {e}")),
        }
    }
}

/// Reads a source (worker thread).
fn scan(source: Source, file: Option<PathBuf>) -> (String, Result<Scan, String>) {
    match source {
        Source::SshConfig => match import::default_ssh_config() {
            Some(path) if path.is_file() => (path.display().to_string(), import::ssh_config(&path)),
            Some(path) => (
                String::new(),
                Err(format!("There is no OpenSSH config at {}.", path.display())),
            ),
            None => (String::new(), Err("No home folder found.".to_owned())),
        },
        Source::Putty => {
            let sessions = import::putty_sessions();
            if sessions.is_empty() {
                (
                    String::new(),
                    Err("No saved PuTTY sessions found.".to_owned()),
                )
            } else {
                ("PuTTY".to_owned(), Ok(import::from_putty(&sessions)))
            }
        }
        Source::MobaXterm => {
            let Some(path) = file else {
                return (String::new(), Err("No file chosen.".to_owned()));
            };
            let origin = path.display().to_string();
            let read = std::fs::metadata(&path)
                .map_err(|e| e.to_string())
                .and_then(|m| match m.len() > MAX_FILE_BYTES {
                    true => Err("the file is too big to be a sessions export".to_owned()),
                    false => std::fs::read(&path).map_err(|e| e.to_string()),
                });
            match read {
                Ok(bytes) => {
                    let scan = import::parse_mobaxterm(&String::from_utf8_lossy(&bytes));
                    if scan.found.is_empty() && scan.skipped.is_empty() {
                        (
                            origin,
                            Err("No MobaXterm sessions in that file.".to_owned()),
                        )
                    } else {
                        (origin, Ok(scan))
                    }
                }
                Err(e) => (origin.clone(), Err(format!("Cannot read {origin}: {e}"))),
            }
        }
    }
}
