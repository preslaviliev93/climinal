//! Choosing icons for bookmarks and folders: the chooser dialog and importing custom images.

use std::sync::mpsc;

use eframe::egui;

use super::{App, FilePick};
use crate::config::bookmarks::{Change, FolderIcon, folder_name};
use crate::ui::icon_chooser::{self, IconDialog, Kind, Outcome};
use crate::ui::icon_set;
use crate::ui::sidebar;
use crate::ui::theme::Theme;

/// Whose icon the chooser is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconTarget {
    /// The bookmark in the open editor (saved with it).
    Editor,
    /// A bookmark, changed at once.
    Bookmark(String),
    Folder(String),
}

pub struct IconState {
    target: IconTarget,
    dialog: IconDialog,
    /// A custom image being copied into `icons/`.
    import: Option<mpsc::Receiver<Result<String, String>>>,
}

impl App {
    pub(super) fn open_icon_dialog(&mut self, target: IconTarget) {
        let dialog = match &target {
            IconTarget::Editor => {
                let Some(state) = self.bookmark_editor.as_ref() else {
                    return;
                };
                let b = state.editor.draft();
                IconDialog::new(
                    title_for(&b.name),
                    Kind::Bookmark,
                    b.icon.clone(),
                    b.icon_color.clone(),
                    sidebar::kind_icon(b),
                )
            }
            IconTarget::Bookmark(id) => {
                let Some(b) = self.bookmark(id) else {
                    return;
                };
                IconDialog::new(
                    title_for(&b.name),
                    Kind::Bookmark,
                    b.icon.clone(),
                    b.icon_color.clone(),
                    sidebar::kind_icon(&b),
                )
            }
            IconTarget::Folder(path) => {
                let current = self
                    .bookmarks
                    .as_ref()
                    .and_then(|s| s.contents().folder_icons.get(path).cloned())
                    .unwrap_or_default();
                IconDialog::new(
                    title_for(folder_name(path)),
                    Kind::Folder,
                    current.icon,
                    current.color,
                    egui_phosphor::regular::FOLDER,
                )
            }
        };
        self.icon_dialog = Some(IconState {
            target,
            dialog,
            import: None,
        });
    }

    /// Draws the chooser (on top of the editor) and applies what it returns.
    pub(super) fn icon_chooser(&mut self, ctx: &egui::Context, theme: &Theme) {
        let Some(state) = self.icon_dialog.as_mut() else {
            return;
        };
        if let Some(rx) = &state.import {
            match rx.try_recv() {
                Ok(result) => {
                    state.dialog.imported(result);
                    state.import = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    state
                        .dialog
                        .imported(Err("The image could not be copied.".to_owned()));
                    state.import = None;
                }
            }
        }
        match icon_chooser::show(ctx, &mut state.dialog, &self.icons, theme) {
            Outcome::Open => {}
            Outcome::Cancel => self.icon_dialog = None,
            Outcome::PickImage => self.pick_file(ctx, FilePick::IconImage),
            Outcome::Done { icon, color } => {
                let target = state.target.clone();
                self.icon_dialog = None;
                match target {
                    IconTarget::Editor => {
                        if let Some(ed) = self.bookmark_editor.as_mut() {
                            ed.editor.set_icon(icon, color);
                        }
                    }
                    IconTarget::Bookmark(id) => {
                        if let Some(mut b) = self.bookmark(&id) {
                            b.icon = icon;
                            b.icon_color = color;
                            self.change_bookmarks(ctx, Change::Update(b));
                        }
                    }
                    IconTarget::Folder(folder) => {
                        self.change_bookmarks(
                            ctx,
                            Change::FolderIcon {
                                folder,
                                icon: FolderIcon { icon, color },
                            },
                        );
                    }
                }
            }
        }
    }

    /// An image picked with "Custom image…": copied into `icons/` on a worker thread.
    pub(super) fn icon_image_picked(&mut self, ctx: &egui::Context, path: std::path::PathBuf) {
        let Some(state) = self.icon_dialog.as_mut() else {
            return;
        };
        let Some(dir) = self.icons.dir().map(std::path::Path::to_path_buf) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("icon import".into())
            .spawn(move || {
                let _ = tx.send(icon_set::import(&path, &dir));
                repaint.request_repaint();
            });
        match spawned {
            Ok(_) => {
                state.dialog.importing = true;
                state.dialog.error = None;
                state.import = Some(rx);
            }
            Err(e) => state.dialog.error = Some(format!("Cannot copy the image: {e}")),
        }
    }

    /// Is the chooser open over the bookmark editor?
    pub(super) fn icon_dialog_covers_editor(&self) -> bool {
        self.icon_dialog
            .as_ref()
            .is_some_and(|s| s.target == IconTarget::Editor)
    }
}

fn title_for(name: &str) -> String {
    match name.trim() {
        "" => "Icon".to_owned(),
        name => format!("Icon for \u{201c}{name}\u{201d}"),
    }
}
