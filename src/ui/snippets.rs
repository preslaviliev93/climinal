//! The Snippets dialog (T11.3): saved commands in folders, searched by typing, run into the
//! focused pane or into chosen panes (through the MultiPaste dialog), edited, imported and
//! exported. A snippet with `{placeholders}` asks for them first. It only asks; the app does
//! the work.

use eframe::egui::{self, RichText};

use crate::config::snippets::{self, Snippet, Snippets};
use crate::ui::dialog::{self, Dialog, Kind, Part};
use crate::ui::theme::Theme;

#[derive(Default)]
pub struct SnippetsDialog {
    pub query: String,
    /// The snippet shown on the right (its id).
    selected: Option<String>,
    /// A snippet being made or changed.
    draft: Option<Draft>,
    /// Placeholder values being asked for before a run.
    fill: Option<Fill>,
    confirm_delete: Option<String>,
    /// The search field takes the keyboard on the first frame.
    started: bool,
    /// Run this snippet (its id) as soon as the dialog shows (the command palette, T11.5).
    pending_run: Option<String>,
}

impl SnippetsDialog {
    /// A dialog that runs `id` into the focused pane at once (asking for placeholders first).
    pub fn for_run(id: String) -> Self {
        Self {
            selected: Some(id.clone()),
            pending_run: Some(id),
            ..Default::default()
        }
    }
}

struct Draft {
    /// None: a new snippet.
    id: Option<String>,
    name: String,
    folder: String,
    text: String,
    enter: bool,
}

impl Draft {
    fn of(s: &Snippet) -> Self {
        Self {
            id: Some(s.id.clone()),
            name: s.name.clone(),
            folder: s.folder.clone(),
            text: s.text.clone(),
            enter: s.enter,
        }
    }

    fn ready(&self) -> bool {
        !self.name.trim().is_empty() && !self.text.trim().is_empty()
    }

    fn snippet(&self) -> Snippet {
        let mut s = Snippet::new(self.name.trim(), self.text.as_str());
        if let Some(id) = &self.id {
            s.id = id.clone();
        }
        s.folder = self.folder.trim().trim_matches('/').to_owned();
        s.enter = self.enter;
        s
    }
}

struct Fill {
    id: String,
    values: Vec<(String, String)>,
    target: RunTarget,
}

/// Where a snippet runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunTarget {
    /// The focused pane, at once.
    Focused,
    /// The MultiPaste dialog, to tick panes.
    Pick,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Close,
    /// Add or replace this snippet.
    Save(Snippet),
    Delete(String),
    /// Type `text` (placeholders filled in) where `target` says.
    Run {
        text: String,
        enter: bool,
        target: RunTarget,
    },
    Import,
    Export,
}

const LIST_WIDTH: f32 = 240.0;
const LIST_HEIGHT: f32 = 380.0;

/// One frame of the dialog. `has_pane`: a terminal pane is open to run into.
pub fn show(
    ctx: &egui::Context,
    state: &mut SnippetsDialog,
    snippets: &Snippets,
    has_pane: bool,
    theme: &Theme,
) -> Option<Action> {
    if let Some(id) = state.pending_run.take()
        && let Some(a) = run(state, snippets, &id, RunTarget::Focused)
    {
        return Some(a);
    }
    let mut action = None;
    let mut clicked = dialog::Actions::default();
    let (title, subtitle) = match (&state.draft, &state.fill) {
        (Some(d), _) if d.id.is_none() => ("New snippet", String::new()),
        (Some(_), _) => ("Edit snippet", String::new()),
        (None, Some(f)) => (
            "Run snippet",
            snippets
                .get(&f.id)
                .map(|s| s.name.clone())
                .unwrap_or_default(),
        ),
        (None, None) => (
            "Snippets",
            "Saved commands. {placeholders} in the text are asked for when a snippet runs."
                .to_owned(),
        ),
    };
    let draft_ready = state.draft.as_ref().is_some_and(Draft::ready);
    let mode_draft = state.draft.is_some();
    let mode_fill = state.fill.is_some();
    let shown = Dialog::new("snippets", title, theme)
        .width(700.0)
        .subtitle(subtitle)
        .icon(dialog::glyph(
            egui_phosphor::regular::TERMINAL,
            theme.accent_fg(),
            theme,
        ))
        .show(ctx, |ui, part| match part {
            Part::Body => {
                if let Some(draft) = state.draft.as_mut() {
                    draft_form(ui, draft, snippets, theme);
                } else if let Some(fill) = state.fill.as_mut() {
                    fill_form(ui, fill, snippets, has_pane, theme);
                } else {
                    action = list(ui, state, snippets, has_pane, theme);
                }
            }
            Part::Footer => {
                clicked = if mode_draft {
                    dialog::actions(
                        ui,
                        Some("Cancel"),
                        "Save",
                        Kind::Primary,
                        draft_ready,
                        theme,
                    )
                } else if mode_fill {
                    let ok = has_pane
                        || state
                            .fill
                            .as_ref()
                            .is_some_and(|f| f.target == RunTarget::Pick);
                    dialog::actions(ui, Some("Cancel"), "Run", Kind::Primary, ok, theme)
                } else {
                    dialog::actions(ui, None, "Close", Kind::Primary, true, theme)
                }
            }
        });
    if let Some(draft) = state.draft.as_ref() {
        if (clicked.primary || shown.enter) && draft.ready() {
            let s = draft.snippet();
            state.selected = Some(s.id.clone());
            action = Some(Action::Save(s));
            state.draft = None;
        } else if clicked.cancel || shown.close {
            state.draft = None;
        }
    } else if let Some(fill) = state.fill.as_ref() {
        if clicked.primary || shown.enter {
            if let Some(s) = snippets.get(&fill.id) {
                action = Some(Action::Run {
                    text: snippets::fill(&s.text, &fill.values),
                    enter: s.enter,
                    target: fill.target,
                });
            }
            state.fill = None;
        } else if clicked.cancel || shown.close {
            state.fill = None;
        }
    } else if shown.close && state.confirm_delete.take().is_none() || clicked.primary {
        action = Some(Action::Close);
    } else if shown.enter
        && action.is_none()
        && let Some(id) = state.selected.clone()
        && has_pane
    {
        action = run(state, snippets, &id, RunTarget::Focused);
    }
    action
}

/// Starts running `id`: asks for its placeholders, or runs it at once when it has none.
fn run(
    state: &mut SnippetsDialog,
    snippets: &Snippets,
    id: &str,
    target: RunTarget,
) -> Option<Action> {
    let s = snippets.get(id)?;
    let names = s.placeholders();
    if names.is_empty() {
        return Some(Action::Run {
            text: s.text.clone(),
            enter: s.enter,
            target,
        });
    }
    state.fill = Some(Fill {
        id: id.to_owned(),
        values: names.into_iter().map(|n| (n, String::new())).collect(),
        target,
    });
    None
}

fn list(
    ui: &mut egui::Ui,
    state: &mut SnippetsDialog,
    snippets: &Snippets,
    has_pane: bool,
    theme: &Theme,
) -> Option<Action> {
    let mut action = None;
    ui.horizontal(|ui| {
        let field = ui.add(
            egui::TextEdit::singleline(&mut state.query)
                .desired_width(LIST_WIDTH)
                .hint_text("Search"),
        );
        if !state.started {
            field.request_focus();
            state.started = true;
        }
        let plus = egui_phosphor::regular::PLUS;
        if dialog::button(ui, Some(plus), "New snippet…", Kind::Normal, true, theme).clicked() {
            state.draft = Some(Draft {
                id: None,
                name: String::new(),
                folder: state
                    .selected
                    .as_deref()
                    .and_then(|id| snippets.get(id))
                    .map(|s| s.folder.clone())
                    .unwrap_or_default(),
                text: String::new(),
                enter: true,
            });
        }
        let import = egui_phosphor::regular::DOWNLOAD_SIMPLE;
        if dialog::button(ui, Some(import), "Import…", Kind::Normal, true, theme).clicked() {
            action = Some(Action::Import);
        }
        let export = egui_phosphor::regular::UPLOAD_SIMPLE;
        let any = !snippets.snippets.is_empty();
        if dialog::button(ui, Some(export), "Export…", Kind::Normal, any, theme).clicked() {
            action = Some(Action::Export);
        }
    });
    ui.add_space(6.0);
    let query = state.query.trim().to_lowercase();
    let visible: Vec<&Snippet> = snippets
        .snippets
        .iter()
        .filter(|s| {
            query.is_empty()
                || s.name.to_lowercase().contains(&query)
                || s.folder.to_lowercase().contains(&query)
                || s.text.to_lowercase().contains(&query)
        })
        .collect();
    // Up/Down in the search field move the selection.
    if !visible.is_empty() {
        let (down, up) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowUp),
            )
        });
        if down || up {
            let at = state
                .selected
                .as_deref()
                .and_then(|id| visible.iter().position(|s| s.id == id));
            let next = match (at, down) {
                (None, _) => 0,
                (Some(i), true) => (i + 1).min(visible.len() - 1),
                (Some(i), false) => i.saturating_sub(1),
            };
            state.selected = Some(visible[next].id.clone());
        }
    }
    if state
        .selected
        .as_deref()
        .is_some_and(|id| snippets.get(id).is_none())
    {
        state.selected = None;
    }
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(LIST_WIDTH, LIST_HEIGHT),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("snippet-list")
                    .max_height(LIST_HEIGHT)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(LIST_WIDTH - 12.0);
                        if visible.is_empty() {
                            let text = if snippets.snippets.is_empty() {
                                "No snippets yet. Make one with “New snippet…”."
                            } else {
                                "Nothing matches."
                            };
                            dialog::note(ui, text, theme);
                        }
                        let mut folder: Option<&str> = None;
                        for s in &visible {
                            if folder != Some(s.folder.as_str()) {
                                folder = Some(s.folder.as_str());
                                if !s.folder.is_empty() {
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(s.folder.to_uppercase())
                                            .small()
                                            .color(theme.text_faint.color()),
                                    );
                                }
                            }
                            let picked = state.selected.as_deref() == Some(s.id.as_str());
                            let row = ui.selectable_label(picked, &s.name);
                            if row.clicked() {
                                state.selected = Some(s.id.clone());
                                state.confirm_delete = None;
                            }
                            if row.double_clicked() && has_pane {
                                action = run(state, snippets, &s.id, RunTarget::Focused);
                            }
                        }
                    });
            },
        );
        ui.add_space(12.0);
        ui.vertical(|ui| {
            ui.set_width(ui.available_width());
            match state.selected.clone().and_then(|id| snippets.get(&id)) {
                Some(s) => {
                    if let Some(a) = details(ui, state, s, has_pane, snippets, theme) {
                        action = Some(a);
                    }
                }
                None => {
                    dialog::note(
                        ui,
                        "Pick a snippet to see it, run it or change it. Double-click runs it \
                         in the focused pane.",
                        theme,
                    );
                }
            }
        });
    });
    action
}

fn details(
    ui: &mut egui::Ui,
    state: &mut SnippetsDialog,
    s: &Snippet,
    has_pane: bool,
    snippets: &Snippets,
    theme: &Theme,
) -> Option<Action> {
    let mut action = None;
    ui.label(RichText::new(&s.name).strong().color(theme.text.color()));
    if !s.folder.is_empty() {
        ui.label(
            RichText::new(&s.folder)
                .small()
                .color(theme.text_faint.color()),
        );
    }
    ui.add_space(4.0);
    egui::Frame::group(ui.style())
        .fill(theme.widget_fill.color())
        .stroke(egui::Stroke::new(1.0, theme.widget_rim.color()))
        .corner_radius(theme.radius_widget)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical()
                .id_salt("snippet-text")
                .max_height(200.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&s.text).monospace().color(theme.text.color()),
                        )
                        .wrap(),
                    );
                });
        });
    let names = s.placeholders();
    let how = match (names.is_empty(), s.enter) {
        (true, true) => "Typed, then Enter.".to_owned(),
        (true, false) => "Typed without Enter.".to_owned(),
        (false, true) => format!("Asks for {}, then Enter.", names.join(", ")),
        (false, false) => format!("Asks for {}; no Enter.", names.join(", ")),
    };
    ui.label(RichText::new(how).small().color(theme.text_dim.color()));
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        let play = egui_phosphor::regular::PLAY;
        let run_here = dialog::button(ui, Some(play), "Run", Kind::Primary, has_pane, theme);
        let run_here = if has_pane {
            run_here.on_hover_text("Into the focused pane (Enter)")
        } else {
            run_here.on_hover_text("Open a session first")
        };
        if run_here.clicked() {
            action = run(state, snippets, &s.id, RunTarget::Focused);
        }
        let many = egui_phosphor::regular::SQUARES_FOUR;
        if dialog::button(ui, Some(many), "Run in panes…", Kind::Normal, true, theme)
            .on_hover_text("Choose the panes, as for MultiPaste")
            .clicked()
        {
            action = run(state, snippets, &s.id, RunTarget::Pick);
        }
        let pencil = egui_phosphor::regular::PENCIL_SIMPLE;
        if dialog::button(ui, Some(pencil), "Edit", Kind::Normal, true, theme).clicked() {
            state.draft = Some(Draft::of(s));
        }
        let trash = egui_phosphor::regular::TRASH;
        if dialog::button(ui, Some(trash), "Delete", Kind::Danger, true, theme).clicked() {
            state.confirm_delete = Some(s.id.clone());
        }
    });
    if state.confirm_delete.as_deref() == Some(s.id.as_str()) {
        ui.horizontal(|ui| {
            ui.colored_label(theme.danger.color(), "Delete this snippet?");
            if dialog::button(ui, None, "Delete", Kind::Danger, true, theme).clicked() {
                action = Some(Action::Delete(s.id.clone()));
                state.confirm_delete = None;
                state.selected = None;
            }
            if dialog::button(ui, None, "Keep", Kind::Normal, true, theme).clicked() {
                state.confirm_delete = None;
            }
        });
    }
    action
}

fn draft_form(ui: &mut egui::Ui, draft: &mut Draft, snippets: &Snippets, theme: &Theme) {
    let width = ui.available_width();
    dialog::labeled(ui, "Name", theme, |ui| {
        let field = ui.add(
            egui::TextEdit::singleline(&mut draft.name)
                .desired_width(width)
                .hint_text("Restart nginx"),
        );
        if draft.id.is_none() && draft.name.is_empty() && draft.text.is_empty() {
            field.request_focus();
        }
    });
    dialog::labeled(ui, "Folder", theme, |ui| {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut draft.folder)
                    .desired_width(width - 130.0)
                    .hint_text("Optional, like Servers/Web"),
            );
            let folders = snippets.folders();
            if !folders.is_empty() {
                dialog::dropdown("snippet-folder", theme)
                    .selected_text("Existing…")
                    .width(120.0)
                    .show_ui(ui, |ui| {
                        for f in folders {
                            if ui.selectable_label(draft.folder == f, &f).clicked() {
                                draft.folder = f;
                            }
                        }
                    });
            }
        });
    });
    dialog::labeled(ui, "Command", theme, |ui| {
        ui.add(
            egui::TextEdit::multiline(&mut draft.text)
                .desired_rows(6)
                .desired_width(width)
                .font(egui::TextStyle::Monospace)
                .hint_text("sudo systemctl restart {service}"),
        );
    });
    let names = snippets::placeholders(&draft.text);
    if !names.is_empty() {
        dialog::note(
            ui,
            format!("Asked for when it runs: {}", names.join(", ")),
            theme,
        );
    }
    dialog::toggle_row(
        ui,
        &mut draft.enter,
        "Press Enter after the text",
        "Off, the command waits in the prompt for you to finish it",
        theme,
    );
}

fn fill_form(
    ui: &mut egui::Ui,
    fill: &mut Fill,
    snippets: &Snippets,
    has_pane: bool,
    theme: &Theme,
) {
    let width = ui.available_width();
    let Some(s) = snippets.get(&fill.id) else {
        dialog::error(ui, "This snippet is gone.", theme);
        return;
    };
    for (i, (name, value)) in fill.values.iter_mut().enumerate() {
        dialog::labeled(ui, name.as_str(), theme, |ui| {
            let field = ui.add(egui::TextEdit::singleline(value).desired_width(width));
            if i == 0 && value.is_empty() && !field.has_focus() && !field.lost_focus() {
                field.request_focus();
            }
        });
    }
    ui.add_space(4.0);
    dialog::section(ui, "Preview", theme);
    ui.add(
        egui::Label::new(
            RichText::new(snippets::fill(&s.text, &fill.values))
                .monospace()
                .color(theme.text_dim.color()),
        )
        .wrap(),
    );
    ui.add_space(8.0);
    dialog::segmented(
        ui,
        "snippet-target",
        &mut fill.target,
        &[
            (RunTarget::Focused, "Focused pane"),
            (RunTarget::Pick, "Choose panes…"),
        ],
        width.min(320.0),
        theme,
    );
    if !has_pane && fill.target == RunTarget::Focused {
        dialog::warning(ui, "No pane is open to run into.", theme);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Pos2, Rect};

    fn frame(
        ctx: &egui::Context,
        state: &mut SnippetsDialog,
        snippets: &Snippets,
        events: Vec<egui::Event>,
    ) -> (Option<Action>, Vec<String>) {
        let theme = Theme::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 800.0))),
            events,
            ..Default::default()
        };
        let mut action = None;
        let mut out = ctx.run_ui(input, |ui| {
            action = show(ui.ctx(), state, snippets, true, &theme);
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
        (action, texts)
    }

    /// The dialog's window needs a frame to be measured before anything is painted in it.
    fn warm(ctx: &egui::Context, state: &mut SnippetsDialog, snippets: &Snippets) {
        for _ in 0..2 {
            let (action, _) = frame(ctx, state, snippets, Vec::new());
            assert_eq!(action, None);
        }
    }

    fn enter() -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }
    }

    fn sample() -> (Snippets, Snippet, Snippet) {
        let mut list = Snippets::default();
        let mut restart = Snippet::new("Restart service", "sudo systemctl restart {service}");
        restart.folder = "Servers".into();
        let mut copy = Snippet::new("Copy to host", "scp {file} {user}@{host}:/tmp/");
        copy.enter = false;
        list.put(restart.clone());
        list.put(copy.clone());
        (list, restart, copy)
    }

    #[test]
    fn a_snippet_with_two_placeholders_asks_for_both_then_runs_filled_in() {
        let ctx = egui::Context::default();
        crate::ui::motion::set_off(&ctx, true);
        let (list, _restart, copy) = sample();
        let mut state = SnippetsDialog::default();
        warm(&ctx, &mut state, &list);
        let (action, texts) = frame(&ctx, &mut state, &list, Vec::new());
        assert_eq!(action, None);
        assert!(texts.iter().any(|t| t == "SERVERS"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "Copy to host"), "{texts:?}");

        // Run asks for file, user and host, in the order they appear.
        state.selected = Some(copy.id.clone());
        assert_eq!(run(&mut state, &list, &copy.id, RunTarget::Focused), None);
        let fill = state.fill.as_ref().unwrap();
        let names: Vec<&str> = fill.values.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["file", "user", "host"]);
        warm(&ctx, &mut state, &list);
        let (action, texts) = frame(&ctx, &mut state, &list, Vec::new());
        assert_eq!(action, None);
        for label in ["file", "user", "host", "Run snippet", "Copy to host"] {
            assert!(
                texts.iter().any(|t| t == label),
                "missing {label}: {texts:?}"
            );
        }
        // Filled in and Enter: the text runs without Enter after it (as saved), where asked.
        for (name, value) in state.fill.as_mut().unwrap().values.iter_mut() {
            *value = format!("<{name}>");
        }
        state.fill.as_mut().unwrap().target = RunTarget::Pick;
        let (action, _) = frame(&ctx, &mut state, &list, vec![enter()]);
        assert_eq!(
            action,
            Some(Action::Run {
                text: "scp <file> <user>@<host>:/tmp/".into(),
                enter: false,
                target: RunTarget::Pick,
            })
        );
        assert!(state.fill.is_none());
    }

    #[test]
    fn search_narrows_the_list_and_enter_runs_the_selected_one_in_the_focused_pane() {
        let ctx = egui::Context::default();
        crate::ui::motion::set_off(&ctx, true);
        let (mut list, restart, copy) = sample();
        let plain = Snippet::new("Uptime", "uptime");
        list.put(plain.clone());
        let mut state = SnippetsDialog {
            query: "upt".into(),
            ..Default::default()
        };
        warm(&ctx, &mut state, &list);
        let (_, texts) = frame(&ctx, &mut state, &list, Vec::new());
        assert!(texts.iter().any(|t| t == "Uptime"), "{texts:?}");
        assert!(!texts.iter().any(|t| t == "Copy to host"), "{texts:?}");
        assert!(!texts.iter().any(|t| t == &restart.name), "{texts:?}");
        // Down arrow picks the first visible row; Enter runs it at once (no placeholders).
        state.selected = None;
        let down = egui::Event::Key {
            key: egui::Key::ArrowDown,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        let (_, _) = frame(&ctx, &mut state, &list, vec![down]);
        assert_eq!(state.selected.as_deref(), Some(plain.id.as_str()));
        let (action, _) = frame(&ctx, &mut state, &list, vec![enter()]);
        assert_eq!(
            action,
            Some(Action::Run {
                text: "uptime".into(),
                enter: true,
                target: RunTarget::Focused,
            })
        );
        // Editing keeps the id; saving yields the changed snippet.
        state.draft = Some(Draft::of(&copy));
        state.draft.as_mut().unwrap().name = "Copy".into();
        warm(&ctx, &mut state, &list);
        let (action, _) = frame(&ctx, &mut state, &list, vec![enter()]);
        match action {
            Some(Action::Save(s)) => {
                assert_eq!((s.id.as_str(), s.name.as_str()), (copy.id.as_str(), "Copy"));
                assert_eq!(s.text, copy.text);
            }
            other => panic!("{other:?}"),
        }
    }
}
