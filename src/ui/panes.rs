//! Drawing a tab's panes around their terminals: the header of each pane, the dividers between
//! them, the focus ring, and where a dragged bookmark would land. The terminals themselves are
//! drawn by the app; what the user does here comes back as [`PaneAction`]s.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2,
};
use egui_phosphor::regular as icons;

use crate::ui::theme::Theme;
use crate::workspace::TabState;
use crate::workspace::panes::{Divider, Layout, PaneId, Side};

/// Space between panes (the dividers are grabbed there).
pub const GAP: f32 = 6.0;
/// Height of a pane's header.
pub const HEADER_H: f32 = 24.0;
/// How far past the gap a divider can be grabbed.
const GRAB: f32 = 3.0;

/// What a pane's header shows.
pub struct HeaderView<'a> {
    pub icon: &'a str,
    pub icon_color: Option<Color32>,
    pub image: Option<egui::TextureId>,
    pub title: &'a str,
    /// Where the pane is: `user@host` for a remote one, the folder (OSC 7, else the start
    /// folder) for a local one. Shown after the title when it says something more.
    pub place: Option<&'a str>,
    /// The pane has the keyboard.
    pub focused: bool,
    /// The pane is shown alone (zoomed).
    pub zoomed: bool,
    /// There are other panes to zoom away from.
    pub can_zoom: bool,
    /// While MultiExec is on: whether this pane gets what is typed.
    pub receives: Option<bool>,
    pub unencrypted: bool,
    pub state: TabState,
    /// Something is wrong while the session runs (a port forward failed): a warning dot with
    /// this text as its tooltip.
    pub warning: Option<String>,
    /// The session is being logged to this file (T11.4): a record mark with it as tooltip.
    pub logging: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PaneAction {
    Focus(PaneId),
    /// "Click to connect" on a dormant pane.
    Connect(PaneId),
    Close(PaneId),
    ToggleZoom(PaneId),
    /// MultiExec: tick the pane in or out.
    ToggleReceive(PaneId),
    /// "Open again": the same session once more, in a new tab (T11.8).
    OpenAgain(PaneId),
    /// A divider was dragged: the new ratio of the split at `path`.
    Resize {
        path: Vec<bool>,
        ratio: f32,
    },
    /// A bookmark was dropped on a pane: open it next to the pane, on `side`.
    DropBookmark {
        bookmark: String,
        pane: PaneId,
        side: Side,
    },
}

/// Splits a pane's rect into its header (if shown) and the terminal below it.
pub fn layout(rect: Rect, header: bool) -> (Option<Rect>, Rect) {
    if !header || rect.height() < HEADER_H * 3.0 {
        return (None, rect);
    }
    let (top, rest) = rect.split_top_bottom_at_y(rect.top() + HEADER_H);
    (Some(top), rest.with_min_y(rest.top() + 2.0))
}

/// A pane's header: icon, title, zoom and close. Clicking it focuses the pane.
pub fn header(
    ui: &mut egui::Ui,
    pane: PaneId,
    rect: Rect,
    view: &HeaderView<'_>,
    theme: &Theme,
) -> Option<PaneAction> {
    let id = egui::Id::unique(("climinal-pane-header", pane.0));
    let resp = ui.interact(rect, id, Sense::click());
    let p = ui.painter_at(rect);
    let fill = if view.focused {
        theme.widget_active.color()
    } else {
        theme.widget_fill.color()
    };
    p.rect_filled(rect, theme.radius_widget, fill);

    let mut action = resp.clicked().then_some(PaneAction::Focus(pane));
    // Buttons from the right: close, zoom.
    let mut right = rect.right() - 4.0;
    let mut button = |icon: &str, tip: &str, which: &str| {
        let r = Rect::from_center_size(Pos2::new(right - 10.0, rect.center().y), Vec2::splat(20.0));
        right -= 22.0;
        let b = ui
            .interact(r, id.with(which), Sense::click())
            .on_hover_text(tip);
        if b.hovered() {
            p.rect_filled(r, theme.radius_widget, theme.widget_hover.color());
        }
        p.text(
            r.center(),
            Align2::CENTER_CENTER,
            icon,
            theme.icon_font(theme.size.icon_small),
            if b.hovered() {
                theme.text.color()
            } else {
                theme.text_dim.color()
            },
        );
        b.clicked()
    };
    if button(icons::X, "Close pane", "close") {
        action = Some(PaneAction::Close(pane));
    }
    if view.can_zoom {
        let (zoom_icon, zoom_tip) = if view.zoomed {
            (icons::ARROWS_IN, "Show all panes")
        } else {
            (icons::ARROWS_OUT, "Zoom this pane")
        };
        if button(zoom_icon, zoom_tip, "zoom") {
            action = Some(PaneAction::ToggleZoom(pane));
        }
    }
    if let Some(receives) = view.receives {
        let (icon, tip) = if receives {
            (
                icons::CHECK_SQUARE,
                "MultiExec: what you type goes here too. Click to leave this pane out.",
            )
        } else {
            (
                icons::SQUARE,
                "MultiExec: this pane is left out. Click to send what you type here too.",
            )
        };
        if button(icon, tip, "receive") {
            action = Some(PaneAction::ToggleReceive(pane));
        }
    }
    if button(
        icons::COPY,
        "Open again: the same session in a new tab",
        "again",
    ) {
        action = Some(PaneAction::OpenAgain(pane));
    }
    if view.receives == Some(true) && right - rect.left() > 180.0 {
        // The badge: this pane gets what is typed.
        let galley = ui.fonts_mut(|f| {
            f.layout_no_wrap(
                format!("{} MultiExec", icons::BROADCAST),
                theme.small_font(),
                theme.window_bg.color(),
            )
        });
        let pill = Rect::from_min_size(
            Pos2::new(right - galley.size().x - 14.0, rect.center().y - 8.0),
            Vec2::new(galley.size().x + 10.0, 16.0),
        );
        p.rect_filled(pill, CornerRadius::same(8), theme.warning.color());
        p.galley(
            Pos2::new(pill.left() + 5.0, pill.center().y - galley.size().y / 2.0),
            galley,
            theme.window_bg.color(),
        );
        right = pill.left() - 2.0;
    }

    let icon_c = Pos2::new(rect.left() + 14.0, rect.center().y);
    let text_color = if view.focused {
        theme.text.color()
    } else {
        theme.text_dim.color()
    };
    match view.image {
        Some(image) => {
            let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
            p.image(
                image,
                Rect::from_center_size(icon_c, Vec2::splat(theme.size.icon_small)),
                uv,
                Color32::WHITE,
            );
        }
        None => {
            p.text(
                icon_c,
                Align2::CENTER_CENTER,
                view.icon,
                theme.icon_font(theme.size.icon_small),
                view.icon_color.unwrap_or(text_color),
            );
        }
    }
    let mut x = icon_c.x + 12.0;
    if view.unencrypted {
        p.text(
            Pos2::new(x, rect.center().y),
            Align2::LEFT_CENTER,
            icons::LOCK_SIMPLE_OPEN,
            theme.icon_font(theme.size.icon_small),
            theme.warning.color(),
        );
        x += 14.0;
    }
    if let Some(path) = &view.logging {
        let r = p.text(
            Pos2::new(x, rect.center().y),
            Align2::LEFT_CENTER,
            egui_phosphor::regular::RECORD,
            theme.icon_font(theme.size.icon_small),
            theme.danger.color(),
        );
        ui.interact(r.expand(2.0), id.with("log"), Sense::hover())
            .on_hover_text(format!("Logging to {path}"));
        x += 14.0;
    }
    let dot = match view.state {
        TabState::Running => view.warning.as_ref().map(|_| theme.warning.color()),
        TabState::Connecting => Some(theme.warning.color()),
        TabState::Disconnected | TabState::Error => Some(theme.danger.color()),
        TabState::Exited => Some(theme.text_faint.color()),
    };
    if let Some(color) = dot {
        let c = Pos2::new(x + 3.0, rect.center().y);
        p.circle_filled(c, 3.0, color);
        let tip = match (&view.state, &view.warning) {
            (TabState::Running, Some(w)) => Some(w.clone()),
            (TabState::Connecting, _) => Some("Connecting…".to_owned()),
            (TabState::Disconnected, _) => Some("Disconnected".to_owned()),
            (TabState::Error, _) => Some("Ended with an error".to_owned()),
            (TabState::Exited, _) => Some("Exited".to_owned()),
            _ => None,
        };
        if let Some(tip) = tip {
            ui.interact(
                Rect::from_center_size(c, Vec2::splat(12.0)),
                id.with("dot"),
                Sense::hover(),
            )
            .on_hover_text(tip);
        }
        x += 10.0;
    }
    let title_rect = Rect::from_min_max(
        Pos2::new(x, rect.top()),
        Pos2::new(right - 2.0, rect.bottom()),
    );
    let galley = ui.fonts_mut(|f| {
        f.layout_job(egui::text::LayoutJob {
            wrap: egui::text::TextWrapping::truncate_at_width(title_rect.width().max(0.0)),
            ..egui::text::LayoutJob::simple_singleline(
                view.title.to_owned(),
                theme.caption_font(),
                text_color,
            )
        })
    });
    let title_w = galley.size().x;
    ui.painter_at(title_rect).galley(
        Pos2::new(title_rect.left(), rect.center().y - galley.size().y / 2.0),
        galley,
        text_color,
    );
    // Where it is, after the title, when that says something the title doesn't.
    let place_x = title_rect.left() + title_w + 8.0;
    if let Some(place) = view.place.filter(|p| !p.is_empty() && *p != view.title)
        && title_rect.right() - place_x > 40.0
    {
        let place_rect = Rect::from_min_max(
            Pos2::new(place_x, rect.top()),
            Pos2::new(title_rect.right(), rect.bottom()),
        );
        let galley = ui.fonts_mut(|f| {
            f.layout_job(egui::text::LayoutJob {
                wrap: egui::text::TextWrapping::truncate_at_width(place_rect.width()),
                ..egui::text::LayoutJob::simple_singleline(
                    place.to_owned(),
                    theme.small_font(),
                    theme.text_faint.color(),
                )
            })
        });
        ui.painter_at(place_rect).galley(
            Pos2::new(place_rect.left(), rect.center().y - galley.size().y / 2.0),
            galley,
            theme.text_faint.color(),
        );
    }
    action
}

/// The dividers: dragging one resizes its split (double-click makes the halves equal).
pub fn dividers(
    ui: &mut egui::Ui,
    tab: u64,
    dividers: &[Divider],
    theme: &Theme,
    out: &mut Vec<PaneAction>,
) {
    for d in dividers {
        let grab = match d.layout {
            Layout::Row => d.rect.expand2(Vec2::new(GRAB, 0.0)),
            Layout::Column => d.rect.expand2(Vec2::new(0.0, GRAB)),
        };
        let id = egui::Id::unique(("climinal-pane-divider", tab, &d.path));
        let resp = ui.interact(grab, id, Sense::click_and_drag());
        let active = resp.hovered() || resp.dragged();
        if active {
            ui.ctx().set_cursor_icon(match d.layout {
                Layout::Row => CursorIcon::ResizeHorizontal,
                Layout::Column => CursorIcon::ResizeVertical,
            });
        }
        if resp.double_clicked() {
            out.push(PaneAction::Resize {
                path: d.path.clone(),
                ratio: 0.5,
            });
        } else if resp.dragged()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            out.push(PaneAction::Resize {
                path: d.path.clone(),
                ratio: d.ratio_at(pos, GAP),
            });
        }
        let shown = crate::ui::motion::animate(ui.ctx(), id.with("hover"), active, 0.12);
        if shown > 0.0 {
            let line = match d.layout {
                Layout::Row => Rect::from_center_size(
                    d.rect.center(),
                    Vec2::new(2.0, (d.rect.height() - 16.0).max(0.0)),
                ),
                Layout::Column => Rect::from_center_size(
                    d.rect.center(),
                    Vec2::new((d.rect.width() - 16.0).max(0.0), 2.0),
                ),
            };
            ui.painter().rect_filled(
                line,
                CornerRadius::same(1),
                theme.accent_fg().gamma_multiply(shown),
            );
        }
    }
}

/// The accent border around the pane that has the keyboard (inside the MultiExec border when
/// the pane has one).
pub fn focus_ring(painter: &egui::Painter, rect: Rect, inside: bool, alpha: f32, theme: &Theme) {
    painter.rect_stroke(
        rect,
        theme.panel_radius(),
        Stroke::new(1.5, theme.accent_fg().gamma_multiply(alpha)),
        if inside {
            StrokeKind::Inside
        } else {
            StrokeKind::Outside
        },
    );
}

/// The border of a pane that gets what is typed (MultiExec).
pub fn multi_border(painter: &egui::Painter, rect: Rect, theme: &Theme) {
    painter.rect_stroke(
        rect,
        theme.panel_radius(),
        Stroke::new(2.0, theme.warning.color()),
        StrokeKind::Outside,
    );
}

/// The side of `rect` nearest to `pos`: where a bookmark dropped there opens.
pub fn drop_side(rect: Rect, pos: Pos2) -> Side {
    let fx = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
    let fy = ((pos.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
    [
        (fx, Side::Left),
        (1.0 - fx, Side::Right),
        (fy, Side::Up),
        (1.0 - fy, Side::Down),
    ]
    .into_iter()
    .min_by(|a, b| a.0.total_cmp(&b.0))
    .map(|(_, s)| s)
    .unwrap_or(Side::Right)
}

/// Shows where a dropped bookmark would open: the half of `rect` on `side`.
pub fn drop_preview(painter: &egui::Painter, rect: Rect, side: Side, theme: &Theme) {
    let half = match side {
        Side::Left => rect.split_left_right_at_fraction(0.5).0,
        Side::Right => rect.split_left_right_at_fraction(0.5).1,
        Side::Up => rect.split_top_bottom_at_fraction(0.5).0,
        Side::Down => rect.split_top_bottom_at_fraction(0.5).1,
    };
    painter.rect(
        half.shrink(2.0),
        theme.panel_radius(),
        theme.accent.color().gamma_multiply(0.18),
        Stroke::new(1.5, theme.accent_fg()),
        StrokeKind::Inside,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::panes::Panes;
    use egui::{Event, Modifiers, PointerButton, RawInput};

    #[test]
    fn drops_go_to_the_nearest_edge() {
        let r = Rect::from_min_size(Pos2::new(100.0, 100.0), Vec2::new(200.0, 100.0));
        assert_eq!(drop_side(r, Pos2::new(110.0, 150.0)), Side::Left);
        assert_eq!(drop_side(r, Pos2::new(290.0, 150.0)), Side::Right);
        assert_eq!(drop_side(r, Pos2::new(200.0, 105.0)), Side::Up);
        assert_eq!(drop_side(r, Pos2::new(200.0, 195.0)), Side::Down);
        // Outside it clamps.
        assert_eq!(drop_side(r, Pos2::new(0.0, 150.0)), Side::Left);
    }

    #[test]
    fn small_panes_have_no_header() {
        let big = Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 300.0));
        let (h, t) = layout(big, true);
        assert_eq!(h.unwrap().height(), HEADER_H);
        assert_eq!(t.top(), HEADER_H + 2.0);
        assert_eq!(layout(big, false), (None, big));
        let small = Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 50.0));
        assert_eq!(layout(small, true), (None, small));
    }

    fn run(ctx: &egui::Context, events: Vec<Event>, f: impl FnMut(&mut egui::Ui)) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, f);
        out.textures_delta.clear();
    }

    fn press(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn dragging_a_divider_resizes_and_header_buttons_act() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
        ctx.set_fonts(fonts);
        let theme = Theme::glass_dark();
        let area = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0));
        let mut panes = Panes::new('a');
        let a = panes.focus();
        panes.split(a, Side::Right, 'b');
        let divs = panes.dividers(area, GAP);
        let mid = divs[0].rect.center();

        let frame = |events: Vec<Event>| {
            let mut out = Vec::new();
            run(&ctx, events, |ui| dividers(ui, 1, &divs, &theme, &mut out));
            out
        };
        frame(vec![Event::PointerMoved(mid)]);
        frame(vec![press(mid, true)]);
        let target = Pos2::new(100.0, mid.y);
        let mut got = Vec::new();
        for x in [180.0, 140.0, target.x] {
            got = frame(vec![Event::PointerMoved(Pos2::new(x, mid.y))]);
        }
        let ratio = (target.x - GAP / 2.0) / (400.0 - GAP);
        assert_eq!(
            got,
            [PaneAction::Resize {
                path: vec![],
                ratio
            }]
        );
        frame(vec![press(target, false)]);

        // The header: a click on the title focuses, the buttons zoom and close.
        let rect = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(300.0, HEADER_H));
        let view = HeaderView {
            icon: icons::TERMINAL,
            icon_color: None,
            image: None,
            title: "a long title that does not fit in the header at all, not even close",
            place: None,
            warning: None,
            logging: None,
            focused: false,
            zoomed: false,
            can_zoom: true,
            receives: Some(true),
            unencrypted: true,
            state: TabState::Connecting,
        };
        let click = |pos: Pos2| {
            let mut got = None;
            for events in [
                vec![Event::PointerMoved(pos)],
                vec![press(pos, true)],
                vec![press(pos, false)],
            ] {
                run(&ctx, events, |ui| {
                    if let Some(a) = header(ui, a, rect, &view, &theme) {
                        got = Some(a);
                    }
                });
            }
            got
        };
        assert_eq!(click(Pos2::new(100.0, 12.0)), Some(PaneAction::Focus(a)));
        assert_eq!(click(Pos2::new(286.0, 12.0)), Some(PaneAction::Close(a)));
        assert_eq!(
            click(Pos2::new(264.0, 12.0)),
            Some(PaneAction::ToggleZoom(a))
        );
        assert_eq!(
            click(Pos2::new(242.0, 12.0)),
            Some(PaneAction::ToggleReceive(a))
        );
    }

    /// T6.2 acceptance: a 2×2 grid of a local shell, an SSH session, a Telnet session and another
    /// local shell, drawn by the real terminal widget; the window shrinks and a divider moves,
    /// and each session learns its own new size (`stty size` over SSH, NAWS over Telnet,
    /// `mode con` in cmd). Needs an SSH server that takes a key:
    /// `CLIMINAL_PANES_SSH=user@127.0.0.1:2022 CLIMINAL_PANES_KEY=<key file>
    ///  CLIMINAL_PANES_KNOWN_HOSTS=<known_hosts with its key> cargo test mixed_grid -- --ignored`
    #[test]
    #[ignore = "needs an SSH server named in CLIMINAL_PANES_SSH"]
    fn mixed_grid_resizes_live() {
        use crate::terminal::colors::ColorScheme;
        use crate::terminal::widget::{TerminalView, install_fonts};
        use crate::terminal::{Session, SessionOptions};
        use crate::transport::TermSize;
        use crate::transport::local::ShellCommand;
        use crate::transport::ssh::{SshOptions, SshTarget};
        use crate::transport::ssh_auth::{AuthMethod, AuthOptions, KeySpec};
        use crate::transport::telnet::{TelnetOptions, TelnetTarget};
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line, Point};
        use std::io::{Read, Write};
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let target = SshTarget::parse(&env("CLIMINAL_PANES_SSH"), "root").unwrap();
        let key = std::path::PathBuf::from(env("CLIMINAL_PANES_KEY"));
        let known_hosts = std::path::PathBuf::from(env("CLIMINAL_PANES_KNOWN_HOSTS"));

        // A Telnet server that asks for the window size and remembers the last one it got.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let naws: Arc<Mutex<Option<(u16, u16)>>> = Arc::default();
        let seen = Arc::clone(&naws);
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.write_all(&[255, 253, 31]).unwrap();
            s.write_all(b"telnet-ok\r\n").unwrap();
            let mut buf = [0u8; 4096];
            let mut all = Vec::new();
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
                all.extend_from_slice(&buf[..n]);
                for w in all.windows(9) {
                    if w[..3] == [255, 250, 31] && w[7..] == [255, 240] {
                        let cols = u16::from_be_bytes([w[3], w[4]]);
                        let rows = u16::from_be_bytes([w[5], w[6]]);
                        *seen.lock().unwrap() = Some((cols, rows));
                    }
                }
            }
        });

        let opts = || SessionOptions {
            size: TermSize::new(80, 24),
            scrollback: 1000,
            osc52_clipboard: false,
            repaint: None,
        };
        let cmd = |marker: &str| {
            let c = ShellCommand::new("cmd.exe")
                .arg("/k")
                .arg(format!("echo {marker}"));
            Session::spawn_local(&c, "cmd", opts()).unwrap()
        };
        let ssh = Session::spawn_ssh(
            &target,
            SshOptions {
                known_hosts,
                auth: AuthOptions {
                    order: vec![AuthMethod::Key],
                    keys: vec![KeySpec::File(key)],
                    agents: vec![],
                    saved: Default::default(),
                },
                keepalive: None,
                auto_reconnect: false,
                remote_session: None,
                forwards: Vec::new(),
                jumps: Vec::new(),
            },
            opts(),
        );
        let telnet = Session::spawn_telnet(
            &TelnetTarget {
                host: "127.0.0.1".into(),
                port,
            },
            TelnetOptions {
                auto_reconnect: false,
                login: Default::default(),
            },
            opts(),
        );
        // local | ssh
        // telnet | local
        let mut panes = Panes::new(cmd("local-a-ok"));
        let a = panes.focus();
        let b = panes.split(a, Side::Right, ssh);
        let c = panes.split(a, Side::Down, telnet);
        let d = panes.split(b, Side::Down, cmd("local-d-ok"));

        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
        install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        let theme = Theme::glass_dark();
        let scheme = ColorScheme::DEFAULT_DARK;
        let mut view = TerminalView::new(14.0);

        let text = |s: &Session| {
            let term = s.term.lock();
            let grid = term.grid();
            let mut out = String::new();
            for line in 0..grid.screen_lines() {
                for col in 0..grid.columns() {
                    out.push(grid[Point::new(Line(line as i32), Column(col))].c);
                }
                out.push('\n');
            }
            out
        };
        /// Whether the drawn panes (with their terminal rects) are where the test wants them.
        type Done<'a> = dyn Fn(&Panes<Session>, &[(PaneId, Rect)]) -> bool + 'a;
        // Draws the panes in `area` until `done` holds (or panics after 20 s).
        let mut frames = |panes: &mut Panes<Session>, area: Rect, what: &str, done: &Done<'_>| {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let mut terms = Vec::new();
                let input = RawInput {
                    screen_rect: Some(area),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    for (id, r) in panes.rects(area, GAP) {
                        let (_, term) = layout(r, true);
                        let s = panes.get_mut(id).unwrap();
                        s.poll_events();
                        view.show(ui, term, s, &theme, &scheme, true);
                        terms.push((id, term));
                    }
                });
                out.textures_delta.clear();
                if done(panes, &terms) {
                    return terms;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(50));
            }
        };

        let big = Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 900.0));
        frames(&mut panes, big, "all four sessions", &|p, _| {
            text(p.get(a).unwrap()).contains("local-a-ok")
                && text(p.get(d).unwrap()).contains("local-d-ok")
                && text(p.get(c).unwrap()).contains("telnet-ok")
                && text(p.get(b).unwrap()).contains('$')
        });

        // Each session's grid follows its own pane, and the far ends learn it.
        let mut check = |panes: &mut Panes<Session>, area: Rect, label: &str| {
            let sized = |p: &Panes<Session>, terms: &[(PaneId, Rect)]| {
                terms
                    .iter()
                    .all(|(id, r)| p.get(*id).unwrap().size() == view_size(*r))
            };
            let terms = frames(panes, area, label, &sized);
            let size_of = |id: PaneId| {
                terms
                    .iter()
                    .find(|(p, _)| *p == id)
                    .map(|(_, r)| view_size(*r))
                    .unwrap()
            };
            let (sb, sc, sa) = (size_of(b), size_of(c), size_of(a));
            panes.get(b).unwrap().send_input(b"clear; stty size\r");
            panes.get(a).unwrap().send_input(b"cls & mode con\r");
            let want_ssh = format!("{} {}", sb.rows, sb.cols);
            let want_cmd = format!("Columns:        {}", sa.cols);
            let naws = &naws;
            frames(panes, area, label, &|p, _| {
                text(p.get(b).unwrap()).contains(&want_ssh)
                    && text(p.get(a).unwrap()).contains(&want_cmd)
                    && *naws.lock().unwrap() == Some((sc.cols, sc.rows))
            });
            println!("{label}: local {sa:?}, ssh {sb:?}, telnet {sc:?}");
            (sa, sb, sc)
        };
        // `view_size` mirrors what the widget asks for.
        fn view_size(r: Rect) -> TermSize {
            VIEW.with(|v| v.borrow().1.grid_size_for(&v.borrow().0, r))
        }
        thread_local! {
            static VIEW: std::cell::RefCell<(egui::Context, TerminalView)> =
                std::cell::RefCell::new((egui::Context::default(), TerminalView::new(14.0)));
        }
        VIEW.with(|v| v.borrow_mut().0 = ctx.clone());

        let first = check(&mut panes, big, "1400×900");
        std::thread::sleep(crate::terminal::RESIZE_INTERVAL * 2);
        // The window shrinks, then the vertical divider moves left.
        let small = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 700.0));
        let second = check(&mut panes, small, "1000×700");
        assert!(second.0.cols < first.0.cols && second.1.rows < first.1.rows);
        std::thread::sleep(crate::terminal::RESIZE_INTERVAL * 2);
        panes.set_ratio(&[], 0.3);
        let third = check(&mut panes, small, "divider at 30%");
        assert!(third.0.cols < second.0.cols, "left column narrower");
        assert!(third.1.cols > second.1.cols, "right column wider");
        assert_eq!(third.2.rows, second.2.rows, "rows unchanged");
    }
    #[test]
    fn the_header_says_where_the_pane_is_unless_the_title_already_does() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
        ctx.set_fonts(fonts);
        let theme = Theme::glass_dark();
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, HEADER_H));
        let pane = Panes::new('a').focus();
        let texts = |title: &str, place: Option<&str>| -> Vec<String> {
            let view = HeaderView {
                icon: icons::TERMINAL,
                icon_color: None,
                image: None,
                title,
                place,
                warning: None,
                logging: None,
                focused: true,
                zoomed: false,
                can_zoom: false,
                receives: None,
                unencrypted: false,
                state: TabState::Running,
            };
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                header(ui, pane, rect, &view, &theme);
            });
            out.textures_delta.clear();
            out.shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect()
        };
        let t = texts("web-1", Some("deploy@10.0.0.5"));
        assert!(t.contains(&"web-1".to_owned()), "{t:?}");
        assert!(t.contains(&"deploy@10.0.0.5".to_owned()), "{t:?}");
        let t = texts("deploy@10.0.0.5", Some("deploy@10.0.0.5"));
        assert_eq!(
            t.iter().filter(|s| *s == "deploy@10.0.0.5").count(),
            1,
            "{t:?}"
        );
        let t = texts("PowerShell", Some(r"C:\work"));
        assert!(t.contains(&r"C:\work".to_owned()), "{t:?}");
        let t = texts("PowerShell", None);
        assert_eq!(
            t.iter().filter(|s| s.chars().count() > 1).count(),
            1,
            "only the title (the rest are glyphs): {t:?}"
        );
    }
}
