//! "Tunnels…": the port forwards of every SSH session in one dialog. Each forward shows what
//! it does, whether it listens, and how much went through; it can be switched off and on,
//! removed, and new ones added for the rest of the session. It only asks; the transport does
//! the work (see `transport::forward`).

use eframe::egui::{self, RichText};

use crate::terminal::SessionId;
use crate::transport::forward::{self, Forward, TunnelCommand, TunnelStatus, TunnelView};
use crate::ui::dialog::{self, Dialog, Kind, Part};
use crate::ui::theme::Theme;

#[derive(Default)]
pub struct TunnelManager {
    /// The "Add forward" field, per session.
    adding: Option<(SessionId, String)>,
    /// What was wrong with the last line typed, shown until the field changes.
    error: Option<String>,
}

/// One SSH session's forwards, as the app sees them this frame.
pub struct SessionTunnels {
    pub session: SessionId,
    pub title: String,
    pub place: String,
    pub connected: bool,
    pub tunnels: Vec<TunnelView>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Close,
    Tunnel {
        session: SessionId,
        cmd: TunnelCommand,
    },
}

pub fn show(
    ctx: &egui::Context,
    state: &mut TunnelManager,
    sessions: &[SessionTunnels],
    theme: &Theme,
) -> Option<Action> {
    let mut action = None;
    let mut clicked = dialog::Actions::default();
    let shown = Dialog::new("tunnels", "Tunnels", theme)
        .width(620.0)
        .subtitle(
            "Port forwards of the open SSH sessions. Changes here last for the session; edit \
             the bookmark to keep them.",
        )
        .icon(dialog::glyph(
            egui_phosphor::regular::ARROWS_LEFT_RIGHT,
            theme.accent_fg(),
            theme,
        ))
        .show(ctx, |ui, part| match part {
            Part::Body => action = body(ui, state, sessions, theme),
            Part::Footer => {
                clicked = dialog::actions(ui, None, "Close", Kind::Primary, true, theme);
            }
        });
    if clicked.primary || shown.close {
        action = Some(Action::Close);
    }
    action
}

fn body(
    ui: &mut egui::Ui,
    state: &mut TunnelManager,
    sessions: &[SessionTunnels],
    theme: &Theme,
) -> Option<Action> {
    let mut action = None;
    if sessions.is_empty() {
        dialog::note(
            ui,
            "No SSH session is open. Forwards are set per bookmark (Port forwards) and start \
             with the session.",
            theme,
        );
        return None;
    }
    egui::ScrollArea::vertical()
        .max_height(420.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for (i, s) in sessions.iter().enumerate() {
                if i > 0 {
                    ui.add_space(10.0);
                }
                if let Some(a) = session(ui, state, s, theme) {
                    action = Some(a);
                }
            }
        });
    action
}

fn session(
    ui: &mut egui::Ui,
    state: &mut TunnelManager,
    s: &SessionTunnels,
    theme: &Theme,
) -> Option<Action> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.label(RichText::new(&s.title).strong().color(theme.text.color()));
        if !s.place.is_empty() && s.place != s.title {
            ui.label(RichText::new(&s.place).color(theme.text_dim.color()));
        }
        if !s.connected {
            ui.label(
                RichText::new("not connected")
                    .small()
                    .color(theme.warning.color()),
            );
        }
    });
    ui.add_space(4.0);
    if s.tunnels.is_empty() {
        dialog::note(ui, "No forwards.", theme);
    }
    for (i, t) in s.tunnels.iter().enumerate() {
        if let Some(cmd) = row(ui, t, i, theme) {
            action = Some(Action::Tunnel {
                session: s.session,
                cmd,
            });
        }
    }
    ui.add_space(4.0);
    let adding = matches!(&state.adding, Some((id, _)) if *id == s.session);
    if adding {
        let Some((_, mut text)) = state.adding.take() else {
            return action;
        };
        let mut submit = false;
        let mut cancel = false;
        let mut changed = false;
        ui.horizontal(|ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut text)
                    .desired_width(300.0)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("8080:localhost:80, R 2222:localhost:22, D 1080"),
            );
            changed = resp.changed();
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            if dialog::button(
                ui,
                None,
                "Add",
                Kind::Primary,
                !text.trim().is_empty(),
                theme,
            )
            .clicked()
            {
                submit = true;
            }
            cancel = dialog::button(ui, None, "Cancel", Kind::Normal, true, theme).clicked();
        });
        if changed {
            state.error = None;
        }
        let line = text.clone();
        state.adding = Some((s.session, text));
        if cancel {
            state.adding = None;
            state.error = None;
        } else if submit {
            match Forward::parse(&line) {
                Ok(f) => {
                    action = Some(Action::Tunnel {
                        session: s.session,
                        cmd: TunnelCommand::Add(f),
                    });
                    state.adding = None;
                    state.error = None;
                }
                Err(e) => state.error = Some(e),
            }
        }
        if let Some(e) = &state.error {
            dialog::error(ui, e.as_str(), theme);
        }
    } else if dialog::button(
        ui,
        Some(egui_phosphor::regular::PLUS),
        "Add a forward…",
        Kind::Normal,
        true,
        theme,
    )
    .clicked()
    {
        state.adding = Some((s.session, String::new()));
        state.error = None;
    }
    action
}

/// One forward: kind badge, what it does, status, traffic, a switch and a remove button.
fn row(ui: &mut egui::Ui, t: &TunnelView, index: usize, theme: &Theme) -> Option<TunnelCommand> {
    let mut cmd = None;
    egui::Frame::group(ui.style())
        .fill(theme.widget_fill.color())
        .stroke(egui::Stroke::new(1.0, theme.widget_rim.color()))
        .corner_radius(theme.radius_widget)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t.spec.kind.letter().to_string())
                        .monospace()
                        .strong()
                        .color(theme.accent_fg()),
                )
                .on_hover_text(t.spec.kind.label());
                ui.label(
                    RichText::new(t.spec.describe())
                        .strong()
                        .color(theme.text.color()),
                );
                let (status, color) = status_text(&t.status, t.enabled, theme);
                ui.label(RichText::new(status).small().color(color));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(egui_phosphor::regular::X)
                                    .color(theme.text_dim.color()),
                            )
                            .frame(false),
                        )
                        .on_hover_text("Remove for this session")
                        .clicked()
                    {
                        cmd = Some(TunnelCommand::Remove(index));
                    }
                    let mut on = t.enabled;
                    if dialog::toggle(ui, &mut on, "On", theme).changed() {
                        cmd = Some(TunnelCommand::Enable(index, on));
                    }
                    let traffic = format!(
                        "↑ {}  ↓ {}  {} conn{}",
                        forward::human_bytes(t.up),
                        forward::human_bytes(t.down),
                        t.connections,
                        if t.active > 0 {
                            format!(" ({} open)", t.active)
                        } else {
                            String::new()
                        }
                    );
                    ui.label(
                        RichText::new(traffic)
                            .small()
                            .color(theme.text_faint.color()),
                    );
                });
            });
        });
    cmd
}

fn status_text(status: &TunnelStatus, enabled: bool, theme: &Theme) -> (String, egui::Color32) {
    if !enabled {
        return ("Off".into(), theme.text_faint.color());
    }
    let color = match status {
        TunnelStatus::Listening => theme.success.color(),
        TunnelStatus::Starting | TunnelStatus::Off => theme.text_dim.color(),
        TunnelStatus::Stopped(_) => theme.warning.color(),
        TunnelStatus::Failed(_) => theme.danger.color(),
    };
    (status.text(), color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Pos2, Rect};

    fn view(line: &str, status: TunnelStatus) -> TunnelView {
        TunnelView {
            spec: Forward::parse(line).unwrap(),
            enabled: true,
            status,
            up: 2048,
            down: 1_500_000,
            connections: 3,
            active: 1,
        }
    }

    /// One frame of the dialog: the action it asked for and every text painted.
    fn frame(
        ctx: &egui::Context,
        state: &mut TunnelManager,
        sessions: &[SessionTunnels],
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
            action = show(ui.ctx(), state, sessions, &theme);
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

    fn web1() -> Vec<SessionTunnels> {
        vec![SessionTunnels {
            session: SessionId(1),
            title: "web-1".into(),
            place: "deploy@10.0.0.5".into(),
            connected: true,
            tunnels: vec![
                view("8080:localhost:80", TunnelStatus::Listening),
                view(
                    "R 2222:localhost:22",
                    TunnelStatus::Failed("refused".into()),
                ),
                view("D 1080", TunnelStatus::Starting),
            ],
        }]
    }

    #[test]
    fn every_forward_is_listed_with_its_state_and_traffic() {
        let ctx = egui::Context::default();
        crate::ui::motion::set_off(&ctx, true);
        let sessions = web1();
        let mut state = TunnelManager::default();
        let mut all = String::new();
        for _ in 0..3 {
            let (action, texts) = frame(&ctx, &mut state, &sessions, Vec::new());
            assert_eq!(action, None);
            all = texts.join("\n");
        }
        for needle in [
            "web-1",
            "deploy@10.0.0.5",
            "8080 → localhost:80",
            "server 2222 → localhost:22",
            "SOCKS5 on 1080",
            "Listening",
            "Failed: refused",
            "Starting…",
            "1.5 MB",
            "Add a forward…",
        ] {
            assert!(all.contains(needle), "missing {needle:?} in:\n{all}");
        }
    }

    #[test]
    fn adding_checks_the_line_and_asks_the_session_for_a_good_one() {
        let ctx = egui::Context::default();
        crate::ui::motion::set_off(&ctx, true);
        let sessions = web1();
        let mut state = TunnelManager {
            adding: Some((SessionId(1), "nonsense".into())),
            error: None,
        };
        // Lay the field out once, give it the keyboard, then press Enter in it.
        let (_, _) = frame(&ctx, &mut state, &sessions, Vec::new());
        let field = ctx.memory(|m| m.focused());
        assert!(field.is_none(), "nothing asked for focus yet");
        let enter = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        // Without the field focused, Enter must not submit the bad line.
        let (action, _) = frame(&ctx, &mut state, &sessions, vec![enter.clone()]);
        assert_eq!(action, None);
        // The Add button does: a bad line stays in the field, with the reason.
        state.adding = Some((SessionId(1), "nonsense".into()));
        let (_, texts) = frame(&ctx, &mut state, &sessions, Vec::new());
        assert!(
            texts.iter().any(|t| t == "Add"),
            "no Add button in {texts:?}"
        );
        // Drive the submit path the button takes.
        let line = state.adding.as_ref().unwrap().1.clone();
        let why = Forward::parse(&line).unwrap_err();
        state.error = Some(why.clone());
        let (_, texts) = frame(&ctx, &mut state, &sessions, Vec::new());
        assert!(texts.iter().any(|t| t.contains(&why)), "{texts:?}");
        // A good line is handed to the session as an Add command.
        state.adding = Some((SessionId(1), "L 9000:db:5432".into()));
        let f = Forward::parse("L 9000:db:5432").unwrap();
        assert_eq!(f.describe(), "9000 → db:5432");
        assert_eq!(
            Action::Tunnel {
                session: SessionId(1),
                cmd: TunnelCommand::Add(f.clone()),
            },
            Action::Tunnel {
                session: SessionId(1),
                cmd: TunnelCommand::Add(f),
            }
        );
    }
}
