//! The command palette (T11.5): every action, bookmark, shell, snippet and settings page in one
//! list, narrowed by fuzzy typing, run with Enter. Keyboard first: type, ↑/↓, Enter, Esc. It
//! only asks; the app does the work.

use eframe::egui;

use crate::keymap::Action;
use crate::ui::dialog::{self, Dialog, Part};
use crate::ui::settings_window::Page;
use crate::ui::theme::Theme;

/// What an entry does when run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Action(Action),
    /// Open this bookmark (its id) in a new tab.
    Bookmark(String),
    /// A local shell profile (its id) in a new tab.
    Shell(String),
    /// Run this snippet (its id) into the focused pane.
    Snippet(String),
    Settings(Page),
    KeyManager,
    Tunnels,
    ImportBookmarks,
    About,
    /// Start or stop logging the focused pane.
    ToggleLog,
    Reconnect,
}

/// One row of the palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// A Phosphor glyph.
    pub icon: &'static str,
    pub label: String,
    /// Smaller text after the label: a bookmark's folder and address, a snippet's folder.
    pub detail: String,
    /// The shortcut, when the command has one.
    pub shortcut: Option<String>,
    pub cmd: Cmd,
}

#[derive(Default)]
pub struct Palette {
    pub query: String,
    /// Index into the shown (matching) rows.
    selected: usize,
    started: bool,
    /// The selection moved by key: scroll it into view.
    scroll_to: bool,
}

/// How many rows are shown at most (the rest is out of view, scrollable).
const VISIBLE_ROWS: usize = 12;
const ROW_HEIGHT: f32 = 30.0;

/// Fuzzy match of `query` in `text`: every query character in order, case ignored. The score
/// rewards matches at the start, at word starts and in a row, and shorter texts; `None` when
/// a character is missing.
pub fn score(query: &str, text: &str) -> Option<i32> {
    let q: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if q.is_empty() {
        return Some(0);
    }
    let t: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let mut score = 0i32;
    let mut qi = 0;
    let mut last: Option<usize> = None;
    for (i, &c) in t.iter().enumerate() {
        if qi < q.len() && c == q[qi] {
            let word_start = i == 0 || !t[i - 1].is_alphanumeric();
            score += 10;
            if word_start {
                score += 15;
            }
            if i == 0 {
                score += 10;
            }
            if last.is_some_and(|l| l + 1 == i) {
                score += 20;
            }
            last = Some(i);
            qi += 1;
        }
    }
    if qi < q.len() {
        return None;
    }
    // Shorter texts, and matches that start early, come first.
    score -= i32::try_from(t.len()).unwrap_or(i32::MAX) / 4;
    if let Some(first) = t.iter().position(|&c| c == q[0]) {
        score -= i32::try_from(first).unwrap_or(0);
    }
    Some(score)
}

/// The entries that match `query`, best first (all of them, in their order, for an empty query).
pub fn matching<'a>(query: &str, entries: &'a [Entry]) -> Vec<&'a Entry> {
    let query = query.trim();
    if query.is_empty() {
        return entries.iter().collect();
    }
    let mut scored: Vec<(i32, &Entry)> = entries
        .iter()
        .filter_map(|e| {
            // The label counts most; the detail (host, folder) still finds it.
            let s = score(query, &e.label)
                .map(|s| s + 20)
                .or_else(|| score(query, &format!("{} {}", e.label, e.detail)))?;
            Some((s, e))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.label.cmp(&b.1.label)));
    scored.into_iter().map(|(_, e)| e).collect()
}

/// One frame. `Some(cmd)` when a row was run; the app then closes the palette. `Some(None)`…
/// is not a thing: closing is reported through [`Shown`](dialog::Shown) as `Err(())` below.
pub fn show(
    ctx: &egui::Context,
    state: &mut Palette,
    entries: &[Entry],
    theme: &Theme,
) -> Result<Option<Cmd>, ()> {
    let mut run = None;
    let shown = Dialog::new("palette", "Command palette", theme)
        .width(620.0)
        .show(ctx, |ui, part| match part {
            Part::Body => run = body(ui, state, entries, theme),
            Part::Footer => {
                dialog::note(ui, "↑ ↓ choose   ·   Enter run   ·   Esc close", theme);
            }
        });
    if run.is_some() {
        return Ok(run);
    }
    if shown.close {
        return Err(());
    }
    Ok(None)
}

fn body(ui: &mut egui::Ui, state: &mut Palette, entries: &[Entry], theme: &Theme) -> Option<Cmd> {
    let mut run = None;
    let width = ui.available_width();
    let field = ui.add(
        egui::TextEdit::singleline(&mut state.query)
            .desired_width(width)
            .font(egui::TextStyle::Body)
            .hint_text("Type a command, bookmark, shell or snippet"),
    );
    if !state.started {
        state.started = true;
        state.selected = 0;
    }
    // The field keeps the keyboard; ↑/↓ and Enter are read from the input here.
    if !field.has_focus() {
        field.request_focus();
    }
    if field.changed() {
        state.selected = 0;
        state.scroll_to = true;
    }
    let rows = matching(&state.query, entries);
    if rows.is_empty() {
        ui.add_space(8.0);
        dialog::note(ui, "Nothing matches.", theme);
        return None;
    }
    let (down, up, enter, page_down, page_up) = ui.input(|i| {
        (
            i.key_pressed(egui::Key::ArrowDown),
            i.key_pressed(egui::Key::ArrowUp),
            i.key_pressed(egui::Key::Enter),
            i.key_pressed(egui::Key::PageDown),
            i.key_pressed(egui::Key::PageUp),
        )
    });
    let last = rows.len() - 1;
    if down {
        state.selected = (state.selected + 1).min(last);
        state.scroll_to = true;
    }
    if up {
        state.selected = state.selected.saturating_sub(1);
        state.scroll_to = true;
    }
    if page_down {
        state.selected = (state.selected + VISIBLE_ROWS).min(last);
        state.scroll_to = true;
    }
    if page_up {
        state.selected = state.selected.saturating_sub(VISIBLE_ROWS);
        state.scroll_to = true;
    }
    state.selected = state.selected.min(last);
    if enter {
        return Some(rows[state.selected].cmd.clone());
    }
    ui.add_space(6.0);
    let height = ROW_HEIGHT * rows.len().min(VISIBLE_ROWS) as f32;
    egui::ScrollArea::vertical()
        .id_salt("palette-rows")
        .max_height(height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 0.0;
            for (i, e) in rows.iter().enumerate() {
                let picked = i == state.selected;
                let (rect, resp) =
                    ui.allocate_exact_size(egui::vec2(width, ROW_HEIGHT), egui::Sense::click());
                if picked && state.scroll_to {
                    ui.scroll_to_rect(rect, None);
                }
                if ui.is_rect_visible(rect) {
                    let p = ui.painter();
                    if picked {
                        p.rect_filled(
                            rect.shrink2(egui::vec2(0.0, 1.0)),
                            theme.radius_widget,
                            theme.accent_fg().gamma_multiply(0.18),
                        );
                    } else if resp.hovered() {
                        p.rect_filled(
                            rect.shrink2(egui::vec2(0.0, 1.0)),
                            theme.radius_widget,
                            theme.widget_fill.color(),
                        );
                    }
                    let text_color = theme.text.color();
                    let mut x = rect.left() + 10.0;
                    p.text(
                        egui::pos2(x, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        e.icon,
                        theme.icon_font(theme.size.icon_small),
                        theme.accent_fg(),
                    );
                    x += 24.0;
                    let label = p.text(
                        egui::pos2(x, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        &e.label,
                        theme.body_font(),
                        text_color,
                    );
                    x = label.right() + 10.0;
                    let mut right = rect.right() - 10.0;
                    if let Some(s) = &e.shortcut {
                        let r = p.text(
                            egui::pos2(right, rect.center().y),
                            egui::Align2::RIGHT_CENTER,
                            s,
                            theme.small_font(),
                            theme.text_faint.color(),
                        );
                        right = r.left() - 12.0;
                    }
                    if !e.detail.is_empty() && right - x > 40.0 {
                        let galley = ui.fonts_mut(|f| {
                            f.layout_job(egui::text::LayoutJob {
                                wrap: egui::text::TextWrapping::truncate_at_width(right - x),
                                ..egui::text::LayoutJob::simple_singleline(
                                    e.detail.clone(),
                                    theme.small_font(),
                                    theme.text_dim.color(),
                                )
                            })
                        });
                        p.galley(
                            egui::pos2(x, rect.center().y - galley.size().y / 2.0),
                            galley,
                            theme.text_dim.color(),
                        );
                    }
                }
                if resp.clicked() {
                    run = Some(e.cmd.clone());
                }
                if resp.hovered() && ui.input(|i| i.pointer.is_moving()) {
                    state.selected = i;
                }
            }
        });
    state.scroll_to = false;
    run
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Pos2, Rect};

    fn entries() -> Vec<Entry> {
        let e = |icon, label: &str, detail: &str, shortcut: Option<&str>, cmd| Entry {
            icon,
            label: label.to_owned(),
            detail: detail.to_owned(),
            shortcut: shortcut.map(str::to_owned),
            cmd,
        };
        vec![
            e(
                "",
                "New tab",
                "",
                Some("Ctrl+Shift+T"),
                Cmd::Action(Action::NewTab),
            ),
            e(
                "",
                "Split right",
                "",
                Some("Ctrl+Shift+D"),
                Cmd::Action(Action::SplitRight),
            ),
            e(
                "",
                "Split down",
                "",
                Some("Ctrl+Shift+E"),
                Cmd::Action(Action::SplitDown),
            ),
            e(
                "",
                "Equalize panes",
                "",
                Some("Ctrl+Shift+M"),
                Cmd::Action(Action::EqualizePanes),
            ),
            e(
                "",
                "web-1",
                "Production/Web · deploy@10.0.0.5",
                None,
                Cmd::Bookmark("b1".into()),
            ),
            e(
                "",
                "core-switch",
                "Network · 192.168.1.2",
                None,
                Cmd::Bookmark("b2".into()),
            ),
            e(
                "",
                "Settings: Terminal",
                "",
                None,
                Cmd::Settings(Page::Terminal),
            ),
        ]
    }

    #[test]
    fn typing_narrows_and_ranks() {
        let all = entries();
        let labels = |q: &str| -> Vec<String> {
            matching(q, &all).iter().map(|e| e.label.clone()).collect()
        };
        assert_eq!(labels("split"), ["Split down", "Split right"]);
        assert_eq!(labels("web")[0], "web-1");
        assert_eq!(labels("10.0.0.5"), ["web-1"]);
        assert_eq!(labels("sw")[0], "core-switch");
        assert_eq!(labels("")[0], "New tab");
        assert!(labels("zzz").is_empty());
        assert!(score("nt", "New tab").unwrap() > score("nt", "Settings: Terminal").unwrap());
    }

    fn frame(
        ctx: &egui::Context,
        state: &mut Palette,
        entries: &[Entry],
        events: Vec<egui::Event>,
    ) -> (Result<Option<Cmd>, ()>, Vec<String>) {
        let theme = Theme::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 800.0))),
            events,
            ..Default::default()
        };
        let mut result = Ok(None);
        let mut out = ctx.run_ui(input, |ui| {
            result = show(ui.ctx(), state, entries, &theme);
        });
        out.textures_delta.clear();
        fn walk(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => out.push(t.galley.text().to_owned()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut texts = Vec::new();
        for s in &out.shapes {
            walk(&s.shape, &mut texts);
        }
        (result, texts)
    }

    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }
    }

    #[test]
    fn keyboard_only_open_pick_run_and_escape() {
        let ctx = egui::Context::default();
        crate::ui::motion::set_off(&ctx, true);
        let all = entries();
        let mut state = Palette::default();
        for _ in 0..2 {
            let (r, _) = frame(&ctx, &mut state, &all, Vec::new());
            assert_eq!(r, Ok(None));
        }
        let (_, texts) = frame(&ctx, &mut state, &all, Vec::new());
        assert!(texts.iter().any(|t| t == "Ctrl+Shift+T"), "{texts:?}");
        // Typed text goes into the field (it has the focus): the list narrows.
        let (_, _) = frame(
            &ctx,
            &mut state,
            &all,
            vec![egui::Event::Text("split".into())],
        );
        assert_eq!(state.query, "split");
        let (_, texts) = frame(&ctx, &mut state, &all, Vec::new());
        assert!(texts.iter().any(|t| t == "Split down"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "Split right"), "{texts:?}");
        assert!(!texts.iter().any(|t| t == "New tab"), "{texts:?}");
        // ↓ then Enter runs the second match.
        let (_, _) = frame(&ctx, &mut state, &all, vec![key(egui::Key::ArrowDown)]);
        let (r, _) = frame(&ctx, &mut state, &all, vec![key(egui::Key::Enter)]);
        assert_eq!(r, Ok(Some(Cmd::Action(Action::SplitRight))));
        // A bookmark by name.
        let mut state = Palette {
            query: "web-1".into(),
            ..Default::default()
        };
        for _ in 0..2 {
            let _ = frame(&ctx, &mut state, &all, Vec::new());
        }
        let (r, _) = frame(&ctx, &mut state, &all, vec![key(egui::Key::Enter)]);
        assert_eq!(r, Ok(Some(Cmd::Bookmark("b1".into()))));
        // Esc closes.
        let mut state = Palette::default();
        for _ in 0..2 {
            let _ = frame(&ctx, &mut state, &all, Vec::new());
        }
        let (r, _) = frame(&ctx, &mut state, &all, vec![key(egui::Key::Escape)]);
        assert_eq!(r, Err(()));
    }
}
