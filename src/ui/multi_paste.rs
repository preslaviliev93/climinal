//! MultiPaste: one text pasted into several panes, picked from a list grouped by tab.

use eframe::egui::{self, RichText};

use crate::ui::theme::Theme;
use crate::workspace::PaneId;

/// A pane that can be pasted into.
#[derive(Debug, Clone)]
pub struct PaneRow {
    pub pane: PaneId,
    pub icon: &'static str,
    pub title: String,
    pub checked: bool,
}

#[derive(Debug, Clone)]
pub struct TabGroup {
    pub title: String,
    pub panes: Vec<PaneRow>,
}

/// What to paste and how.
#[derive(Debug, Clone, PartialEq)]
pub struct PasteOptions {
    /// Wrap the text in bracketed-paste markers when the program asked for them, so a shell
    /// takes it as one paste instead of running each line as it arrives.
    pub bracketed: bool,
    /// Press Enter after the text.
    pub enter: bool,
    /// Wait this long between one pane and the next.
    pub delay_ms: u32,
}

impl Default for PasteOptions {
    fn default() -> Self {
        Self {
            bracketed: true,
            enter: false,
            delay_ms: 0,
        }
    }
}

pub struct MultiPaste {
    pub text: String,
    pub groups: Vec<TabGroup>,
    pub options: PasteOptions,
    /// The text field takes the keyboard on the first frame.
    focus_text: bool,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Open,
    Cancel,
    Paste,
}

/// Longest delay offered between panes.
pub const MAX_DELAY_MS: u32 = 10_000;

impl MultiPaste {
    pub fn new(text: String, groups: Vec<TabGroup>, options: PasteOptions) -> Self {
        Self {
            text,
            groups,
            options,
            focus_text: true,
        }
    }

    /// The ticked panes, in list order.
    pub fn chosen(&self) -> Vec<PaneId> {
        self.groups
            .iter()
            .flat_map(|g| g.panes.iter())
            .filter(|r| r.checked)
            .map(|r| r.pane)
            .collect()
    }

    pub fn show(&mut self, ctx: &egui::Context, theme: &Theme) -> Outcome {
        let mut outcome = Outcome::Open;
        // Ctrl+Enter pastes; taken before the text field sees it (it would add a line).
        let ctrl_enter = ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::Enter));
        if ctrl_enter && !self.chosen().is_empty() && !self.text.is_empty() {
            outcome = Outcome::Paste;
        }
        let modal = egui::Modal::new(egui::Id::unique("climinal-multi-paste")).frame(
            egui::Frame::popup(&ctx.global_style()).fill(theme.dialog_fill.color().to_opaque()),
        );
        let resp = modal.show(ctx, |ui| {
            ui.set_width(560.0);
            ui.heading("Paste to several panes");
            ui.add_space(4.0);
            let text = egui::TextEdit::multiline(&mut self.text)
                .font(egui::TextStyle::Monospace)
                .desired_rows(7)
                .desired_width(f32::INFINITY)
                .hint_text("Text to paste");
            let field = egui::ScrollArea::vertical()
                .id_salt("multi-paste-text")
                .max_height(170.0)
                .show(ui, |ui| ui.add(text))
                .inner;
            if std::mem::take(&mut self.focus_text) {
                field.request_focus();
            }
            let lines = self.text.lines().count();
            ui.label(
                RichText::new(match lines {
                    0 => String::new(),
                    1 => "1 line".to_owned(),
                    n => format!("{n} lines"),
                })
                .color(theme.text_faint.color()),
            );

            ui.add_space(6.0);
            ui.label(RichText::new("Paste into").color(theme.text_dim.color()));
            egui::ScrollArea::vertical()
                .id_salt("multi-paste-targets")
                .max_height(200.0)
                .show(ui, |ui| {
                    for (gi, group) in self.groups.iter_mut().enumerate() {
                        let all = group.panes.iter().all(|r| r.checked);
                        let some = group.panes.iter().any(|r| r.checked);
                        let mut on = all;
                        let tab = egui::Checkbox::new(&mut on, RichText::new(&group.title).strong())
                            .indeterminate(some && !all);
                        if ui.push_id(("group", gi), |ui| ui.add(tab)).inner.changed() {
                            for r in &mut group.panes {
                                r.checked = on;
                            }
                        }
                        ui.indent(("panes", gi), |ui| {
                            for r in &mut group.panes {
                                ui.horizontal(|ui| {
                                    ui.checkbox(&mut r.checked, "");
                                    ui.label(RichText::new(r.icon).color(theme.text_dim.color()));
                                    ui.label(&r.title);
                                });
                            }
                        });
                    }
                });

            ui.add_space(6.0);
            ui.checkbox(
                &mut self.options.bracketed,
                "Bracketed paste (when the program supports it)",
            )
            .on_hover_text(
                "A shell that knows bracketed paste takes the text as one paste instead of running each line as it arrives.",
            );
            ui.checkbox(&mut self.options.enter, "Press Enter after pasting");
            ui.horizontal(|ui| {
                ui.label("Wait between panes");
                ui.add(
                    egui::DragValue::new(&mut self.options.delay_ms)
                        .range(0..=MAX_DELAY_MS)
                        .speed(10)
                        .suffix(" ms"),
                );
            });

            ui.add_space(8.0);
            let n = self.chosen().len();
            let ready = n > 0 && !self.text.is_empty();
            ui.horizontal(|ui| {
                let label = match n {
                    1 => "Paste to 1 pane".to_owned(),
                    n => format!("Paste to {n} panes"),
                };
                let paste = ui
                    .add_enabled(ready, egui::Button::new(label))
                    .on_hover_text("Ctrl+Enter");
                if ready && paste.clicked() {
                    outcome = Outcome::Paste;
                }
                if ui.button("Cancel").clicked() {
                    outcome = Outcome::Cancel;
                }
                if !ready && n == 0 {
                    ui.label(RichText::new("Tick at least one pane.").color(theme.warning.color()));
                }
            });
        });
        if resp.should_close() && outcome == Outcome::Open {
            outcome = Outcome::Cancel;
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(title: &str, checked: bool) -> PaneRow {
        PaneRow {
            pane: PaneId::next(),
            icon: egui_phosphor::regular::TERMINAL,
            title: title.into(),
            checked,
        }
    }

    fn frame(ctx: &egui::Context, d: &mut MultiPaste, events: Vec<egui::Event>) -> Outcome {
        let mut outcome = Outcome::Open;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 800.0),
                )),
                events,
                ..Default::default()
            },
            |ui| outcome = d.show(ui.ctx(), &Theme::glass_dark()),
        );
        out.textures_delta.clear();
        outcome
    }

    fn ctrl_enter() -> Vec<egui::Event> {
        vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        }]
    }

    #[test]
    fn ctrl_enter_pastes_only_when_something_is_chosen() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
        ctx.set_fonts(fonts);
        let groups = vec![TabGroup {
            title: "tab".into(),
            panes: vec![row("a", false), row("b", false)],
        }];
        let mut d = MultiPaste::new("echo hi\n".into(), groups, PasteOptions::default());
        assert_eq!(frame(&ctx, &mut d, vec![]), Outcome::Open);
        assert_eq!(
            frame(&ctx, &mut d, ctrl_enter()),
            Outcome::Open,
            "no pane ticked"
        );
        d.groups[0].panes[1].checked = true;
        assert_eq!(frame(&ctx, &mut d, ctrl_enter()), Outcome::Paste);
        // Esc cancels.
        let esc = vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }];
        assert_eq!(frame(&ctx, &mut d, esc), Outcome::Cancel);
    }

    #[test]
    fn chosen_follows_the_ticks_in_order() {
        let groups = vec![
            TabGroup {
                title: "one".into(),
                panes: vec![row("a", true), row("b", false), row("c", true)],
            },
            TabGroup {
                title: "two".into(),
                panes: vec![row("d", true)],
            },
        ];
        let ids: Vec<PaneId> = groups
            .iter()
            .flat_map(|g| g.panes.iter().map(|r| r.pane))
            .collect();
        let d = MultiPaste::new("x".into(), groups, PasteOptions::default());
        assert_eq!(d.chosen(), [ids[0], ids[2], ids[3]]);
    }
}
