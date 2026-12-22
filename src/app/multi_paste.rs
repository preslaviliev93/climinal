//! MultiPaste in the app: open the dialog (text from the clipboard, panes ticked as MultiExec
//! would type into them), then paste into the chosen panes one by one, waiting between them if
//! asked, without holding up the UI.

use std::collections::VecDeque;
use std::time::Duration;

use eframe::egui;

use super::App;
use crate::terminal::widget;
use crate::ui::multi_paste::{MultiPaste, Outcome, PaneRow, PasteOptions, TabGroup};
use crate::ui::theme::Theme;
use crate::workspace::PaneId;

/// A paste on its way to several panes.
pub(super) struct PasteRun {
    text: String,
    options: PasteOptions,
    queue: VecDeque<PaneId>,
    /// When the next pane gets it (egui time, seconds).
    next_at: f64,
}

impl App {
    pub(super) fn open_multi_paste(&mut self) {
        let text = clipboard_text().unwrap_or_default();
        self.open_multi_paste_with(text, None);
    }

    /// The MultiPaste dialog with `text` in it; `enter` overrides the saved "Enter after" choice
    /// (a snippet brings its own).
    pub(super) fn open_multi_paste_with(&mut self, text: String, enter: Option<bool>) {
        let active = self.workspace.active_index();
        let groups = self
            .workspace
            .tabs()
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let in_active = Some(i) == active;
                let panes = t
                    .panes
                    .ids()
                    .into_iter()
                    .filter_map(|id| {
                        let p = t.panes.get(id)?;
                        // Ticked: where MultiExec would type, or else the active tab's panes.
                        let checked = if self.multi_exec.on {
                            self.multi_exec.receives(id, in_active)
                        } else {
                            in_active
                        };
                        Some(PaneRow {
                            pane: id,
                            icon: p.icon,
                            title: p.title().to_owned(),
                            checked,
                        })
                    })
                    .collect();
                TabGroup {
                    title: t.title().to_owned(),
                    panes,
                }
            })
            .collect();
        let mut options = self.paste_options.clone();
        if let Some(enter) = enter {
            options.enter = enter;
        }
        self.multi_paste = Some(MultiPaste::new(text, groups, options));
    }

    pub(super) fn multi_paste_dialog(&mut self, ctx: &egui::Context, theme: &Theme) {
        if std::mem::take(&mut self.term_view.multi_paste_requested) {
            self.open_multi_paste();
        }
        let Some(dialog) = self.multi_paste.as_mut() else {
            return;
        };
        match dialog.show(ctx, theme) {
            Outcome::Open => {}
            Outcome::Cancel => self.multi_paste = None,
            Outcome::Paste => {
                let Some(dialog) = self.multi_paste.take() else {
                    return;
                };
                let queue: VecDeque<PaneId> = dialog.chosen().into();
                tracing::info!(panes = queue.len(), "multi-paste");
                self.paste_options = dialog.options.clone();
                self.paste_run = Some(PasteRun {
                    text: dialog.text,
                    options: dialog.options,
                    queue,
                    next_at: 0.0,
                });
            }
        }
    }

    /// Pastes into the next pane(s) of a running MultiPaste whose time has come.
    pub(super) fn run_pastes(&mut self, ctx: &egui::Context) {
        let Some(run) = self.paste_run.as_mut() else {
            return;
        };
        let now = ctx.input(|i| i.time);
        let delay = f64::from(run.options.delay_ms) / 1000.0;
        while now >= run.next_at {
            let Some(target) = run.queue.pop_front() else {
                break;
            };
            // A pane closed meanwhile is skipped.
            let pane = self
                .workspace
                .tabs()
                .iter()
                .find_map(|t| t.panes.get(target));
            if let Some(pane) = pane {
                widget::paste_into(
                    &pane.session,
                    &run.text,
                    run.options.bracketed,
                    run.options.enter,
                );
                run.next_at = now + delay;
                if delay > 0.0 {
                    break;
                }
            }
        }
        if run.queue.is_empty() {
            self.paste_run = None;
        } else {
            ctx.request_repaint_after(Duration::from_secs_f64((run.next_at - now).max(0.0)));
        }
    }
}

/// The clipboard's text (CF_UNICODETEXT), if it has any. Doesn't wait: if another program has
/// the clipboard open right now, there is no text.
#[allow(unsafe_code)]
fn clipboard_text() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: plain Win32 clipboard calls. The handle from GetClipboardData stays valid while
    // the clipboard is open; the locked memory is read only within its GlobalSize and up to the
    // first NUL, then unlocked before the clipboard is closed.
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let text = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                return None;
            }
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let max = GlobalSize(handle) / 2;
            let mut len = 0;
            while len < max && *ptr.add(len) != 0 {
                len += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            GlobalUnlock(handle);
            Some(text)
        })();
        CloseClipboard();
        text
    }
}
