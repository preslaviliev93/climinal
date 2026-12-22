//! Snippets in the app (T11.3): the dialog, saving `snippets.toml` in the background, running
//! a snippet into the focused pane or handing it to MultiPaste, import and export.

use std::path::{Path, PathBuf};

use eframe::egui;

use super::{App, FilePick};
use crate::config::Paths;
use crate::config::snippets::Snippets;
use crate::terminal::widget;
use crate::ui::snippets::{self as snippets_ui, Action, RunTarget, SnippetsDialog};
use crate::ui::theme::Theme;

impl App {
    pub(super) fn open_snippets(&mut self) {
        self.snippet_dialog = Some(SnippetsDialog::default());
    }

    pub(super) fn snippets_dialog(&mut self, ctx: &egui::Context, theme: &Theme) {
        let Some(state) = self.snippet_dialog.as_mut() else {
            return;
        };
        let has_pane = self.workspace.active().is_some();
        let Some(action) = snippets_ui::show(ctx, state, &self.snippets, has_pane, theme) else {
            return;
        };
        match action {
            Action::Close => self.snippet_dialog = None,
            Action::Save(s) => {
                self.snippets.put(s);
                self.save_snippets();
            }
            Action::Delete(id) => {
                self.snippets.remove(&id);
                self.save_snippets();
            }
            Action::Run {
                text,
                enter,
                target: RunTarget::Focused,
            } => {
                self.snippet_dialog = None;
                self.run_in_focused_pane(&text, enter);
            }
            Action::Run {
                text,
                enter,
                target: RunTarget::Pick,
            } => {
                self.snippet_dialog = None;
                self.open_multi_paste_with(text, Some(enter));
            }
            Action::Import => self.pick_file(ctx, FilePick::ImportSnippets),
            Action::Export => self.pick_file(ctx, FilePick::ExportSnippets),
        }
    }

    /// Types `text` into the focused pane (as a paste, so a shell takes it as one piece).
    fn run_in_focused_pane(&mut self, text: &str, enter: bool) {
        let Some((tab, pane)) = self.focused_pane() else {
            return;
        };
        let pane = self
            .workspace
            .index_of(tab)
            .and_then(|i| self.workspace.tabs()[i].panes.get(pane));
        if let Some(pane) = pane {
            tracing::info!(bytes = text.len(), "snippet run");
            widget::paste_into(&pane.session, text, true, enter);
        }
    }

    /// Writes `snippets.toml` on a background thread.
    pub(super) fn save_snippets(&self) {
        if let Some(path) = self.paths.as_ref().map(Paths::snippets_file) {
            let snapshot = self.snippets.clone();
            std::thread::spawn(move || {
                if let Err(e) = snapshot.save(&path) {
                    tracing::warn!("cannot save the snippets: {e:#}");
                }
            });
        }
    }

    pub(super) fn snippets_import_picked(&mut self, ctx: &egui::Context, path: PathBuf) {
        let loaded = std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| Snippets::parse(&text).map_err(|e| format!("{e:#}")));
        match loaded {
            Ok(other) => {
                let (new, replaced) = self.snippets.merge(other);
                self.save_snippets();
                self.inform(
                    ctx,
                    format!("Snippets imported: {new} new, {replaced} updated."),
                );
            }
            Err(e) => self.notify(ctx, format!("Cannot import {}: {e}", path.display())),
        }
    }

    pub(super) fn snippets_export_picked(&mut self, ctx: &egui::Context, path: &Path) {
        match self.snippets.save(path) {
            Ok(()) => self.inform(ctx, format!("Snippets saved to {}", path.display())),
            Err(e) => self.notify(ctx, format!("Cannot save {}: {e:#}", path.display())),
        }
    }
}
