//! The transfer list at the bottom of the file panel (T8.4): one row per download or upload
//! with a progress bar, bytes, speed and time left, and its buttons (cancel, retry, show in
//! folder). The jobs run elsewhere ([`crate::transfer::queue`]); this only draws them.

use std::sync::atomic::Ordering;
use std::time::Duration;

use eframe::egui::{self, FontId, Pos2, Rect, Sense, Vec2};
use egui_phosphor::regular as ph;

use crate::transfer::queue::{Job, JobState, Spec};
use crate::ui::file_panel::human_size;
use crate::ui::glass;
use crate::ui::theme::Theme;

const ROW_H: f32 = 40.0;
const HEADER_H: f32 = 26.0;
/// Rows shown without scrolling.
const VISIBLE_ROWS: f32 = 3.5;

/// A job and its measured speed (bytes a second), if known yet.
pub struct Row<'a> {
    pub job: &'a Job,
    pub rate: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferAction {
    Cancel(u64),
    Retry(u64),
    /// Open Explorer at what a finished download wrote.
    Show(u64),
    ClearFinished,
}

/// The height the list wants for `rows` jobs (0: nothing to show).
pub fn height(rows: usize) -> f32 {
    if rows == 0 {
        0.0
    } else {
        HEADER_H + ROW_H * (rows as f32).min(VISIBLE_ROWS) + 6.0
    }
}

/// `45 s`, `3:05`, `1:02:03`.
pub fn duration_text(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    }
}

/// What a row says under the name, and whether it is an error.
pub fn status_text(job: &Job, rate: Option<f64>) -> (String, bool) {
    let p = &job.progress;
    let (bytes, total) = (
        p.bytes.load(Ordering::Relaxed),
        p.total.load(Ordering::Relaxed),
    );
    let (files, count, skipped) = (
        p.files.load(Ordering::Relaxed),
        p.file_count.load(Ordering::Relaxed),
        p.skipped.load(Ordering::Relaxed),
    );
    let skipped_note = if skipped > 0 {
        format!(" · {skipped} skipped")
    } else {
        String::new()
    };
    match job.state() {
        JobState::Queued => ("Waiting for a free slot".into(), false),
        JobState::Preparing => ("Looking at the files…".into(), false),
        JobState::Asking => ("Waiting for your answer".into(), false),
        JobState::Running => {
            let mut t = format!("{} of {}", human_size(bytes), human_size(total));
            if let Some(rate) = rate.filter(|r| *r > 0.0) {
                t.push_str(&format!(" · {}/s", human_size(rate as u64)));
                let left = total.saturating_sub(bytes) as f64 / rate;
                if left.is_finite() {
                    t.push_str(&format!(
                        " · {} left",
                        duration_text(Duration::from_secs_f64(left.min(1e7)))
                    ));
                }
            }
            if count > 1 {
                t.push_str(&format!(" · file {} of {count}", (files + 1).min(count)));
            }
            (t, false)
        }
        JobState::Done => {
            let mut t = format!("Done · {}", human_size(bytes));
            if let Some(took) = job.elapsed() {
                t.push_str(&format!(" in {}", duration_text(took)));
            }
            if count > 1 {
                t.push_str(&format!(" · {files} files"));
            }
            t.push_str(&skipped_note);
            (t, false)
        }
        JobState::Cancelled => ("Cancelled".into(), false),
        JobState::Failed(e) => (e, true),
    }
}

/// Draws the list into `rect`.
pub fn show(ui: &mut egui::Ui, rect: Rect, rows: &[Row<'_>], theme: &Theme) -> Vec<TransferAction> {
    let mut actions = Vec::new();
    let inner = rect.shrink2(Vec2::new(10.0, 0.0));
    ui.painter().hline(
        inner.x_range(),
        rect.top() + 0.5,
        egui::Stroke::new(1.0, theme.widget_rim.color()),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
        ui.horizontal(|ui| {
            ui.set_height(HEADER_H);
            let running = rows.iter().filter(|r| !r.job.state().finished()).count();
            let title = if running > 0 {
                format!("{}  Transfers ({running} running)", ph::ARROWS_DOWN_UP)
            } else {
                format!("{}  Transfers", ph::ARROWS_DOWN_UP)
            };
            ui.label(
                egui::RichText::new(title)
                    .small()
                    .color(theme.text_dim.color()),
            );
            if rows.iter().any(|r| r.job.state().finished()) {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if glass::icon_button(ui, ph::BROOM, "Clear finished transfers", theme)
                        .clicked()
                    {
                        actions.push(TransferAction::ClearFinished);
                    }
                });
            }
        });
        egui::ScrollArea::vertical()
            .id_salt("climinal-transfers")
            .auto_shrink([false, false])
            .show_rows(ui, ROW_H, rows.len(), |ui, range| {
                for row in &rows[range] {
                    actions.extend(job_row(ui, row, theme));
                }
            });
    });
    actions
}

fn job_row(ui: &mut egui::Ui, row: &Row<'_>, theme: &Theme) -> Option<TransferAction> {
    let job = row.job;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::hover());
    let state = job.state();
    let mut action = None;
    // Buttons on the right.
    let mut right = rect.right();
    let mut button = |ui: &mut egui::Ui, icon: &str, tip: &str| {
        let r = Rect::from_min_size(
            Pos2::new(right - 26.0, rect.top() + 3.0),
            Vec2::new(26.0, 24.0),
        );
        right -= 28.0;
        ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| {
            glass::icon_button(ui, icon, tip, theme)
        })
        .inner
        .clicked()
    };
    if !state.finished() {
        if button(ui, ph::X, "Cancel") {
            action = Some(TransferAction::Cancel(job.id));
        }
    } else {
        if matches!(state, JobState::Failed(_) | JobState::Cancelled)
            && button(ui, ph::ARROW_CLOCKWISE, "Try again")
        {
            action = Some(TransferAction::Retry(job.id));
        }
        if state == JobState::Done
            && matches!(job.spec, Spec::Download { .. })
            && button(ui, ph::FOLDER_OPEN, "Show in folder")
        {
            action = Some(TransferAction::Show(job.id));
        }
    }
    let painter = ui.painter_at(rect);
    let (icon, tip) = match job.spec {
        Spec::Download { .. } => (ph::DOWNLOAD_SIMPLE, "Download"),
        Spec::Upload { .. } => (ph::UPLOAD_SIMPLE, "Upload"),
    };
    let color = match state {
        JobState::Failed(_) => theme.danger.color(),
        JobState::Done => theme.success.color(),
        _ => theme.accent.color(),
    };
    painter.text(
        Pos2::new(rect.left() + 9.0, rect.top() + 14.0),
        egui::Align2::CENTER_CENTER,
        icon,
        FontId::proportional(14.0),
        color,
    );
    let text_left = rect.left() + 24.0;
    let width = (right - text_left - 4.0).max(10.0);
    let name = ui.painter().layout(
        job.spec.name(),
        FontId::proportional(13.0),
        theme.text.color(),
        f32::INFINITY,
    );
    let name = if name.size().x > width {
        elide(
            ui,
            &job.spec.name(),
            FontId::proportional(13.0),
            theme,
            width,
        )
    } else {
        name
    };
    painter.galley(
        Pos2::new(text_left, rect.top() + 4.0),
        name,
        theme.text.color(),
    );
    let (status, is_error) = status_text(job, row.rate);
    let status_color = if is_error {
        theme.danger.color()
    } else {
        theme.text_faint.color()
    };
    let mut job_text = egui::text::LayoutJob::simple_singleline(
        status.clone(),
        FontId::proportional(11.0),
        status_color,
    );
    job_text.wrap = egui::text::TextWrapping::truncate_at_width(rect.right() - text_left - 4.0);
    let galley = ui.painter().layout_job(job_text);
    let status_rect = Rect::from_min_size(Pos2::new(text_left, rect.top() + 21.0), galley.size());
    painter.galley(status_rect.min, galley, status_color);
    if is_error {
        // The whole message, for when it is cut short.
        ui.interact(
            status_rect,
            ui.scope_id().with(("transfer-error", job.id)),
            Sense::hover(),
        )
        .on_hover_text(status);
    }
    // The bar: bytes copied of the total.
    if matches!(state, JobState::Running | JobState::Asking | JobState::Done) {
        let total = job.progress.total.load(Ordering::Relaxed);
        let bytes = job.progress.bytes.load(Ordering::Relaxed);
        let share = if total == 0 {
            if state == JobState::Done { 1.0 } else { 0.0 }
        } else {
            (bytes as f32 / total as f32).clamp(0.0, 1.0)
        };
        let track = Rect::from_min_max(
            Pos2::new(text_left, rect.bottom() - 5.0),
            Pos2::new(rect.right() - 4.0, rect.bottom() - 2.0),
        );
        painter.rect_filled(track, 1.5, theme.widget_hover.color());
        let mut fill = track;
        fill.set_width(track.width() * share);
        painter.rect_filled(fill, 1.5, color);
    }
    ui.interact(
        rect,
        ui.scope_id().with(("transfer", job.id)),
        Sense::hover(),
    )
    .on_hover_text(tip);
    action
}

fn elide(
    ui: &egui::Ui,
    text: &str,
    font: FontId,
    theme: &Theme,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job =
        egui::text::LayoutJob::simple_singleline(text.to_owned(), font, theme.text.color());
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    ui.painter().layout_job(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_naturally() {
        assert_eq!(duration_text(Duration::from_secs(45)), "45 s");
        assert_eq!(duration_text(Duration::from_secs(185)), "3:05");
        assert_eq!(duration_text(Duration::from_secs(3723)), "1:02:03");
    }

    #[test]
    fn the_list_takes_no_room_without_transfers() {
        assert_eq!(height(0), 0.0);
        assert!(height(10) < height(1) * 4.0, "long lists scroll");
    }
}
