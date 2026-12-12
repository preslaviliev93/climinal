//! Custom title bar for the undecorated window: drag to move, double-click to maximize,
//! min/max/close buttons, and resize handles along the window edges.

use eframe::egui::{
    self, Color32, CursorIcon, Pos2, Rect, ResizeDirection, Sense, Stroke, Vec2, ViewportCommand,
};

pub const HEIGHT: f32 = 40.0;
const BUTTON_W: f32 = 46.0;
/// Width of the invisible resize band along each window edge.
const RESIZE_BAND: f32 = 6.0;

pub struct TitlebarStyle<'a> {
    /// App icon drawn at the left end.
    pub icon: Option<&'a egui::TextureHandle>,
    pub text: Color32,
    pub hover: Color32,
    pub close_hover: Color32,
}

/// Draws the title bar across the top of `rect` and returns the rect left for the tabs and the
/// app menu (between the icon and the window buttons). Empty parts of the bar drag the window.
pub fn show(ui: &mut egui::Ui, rect: Rect, style: &TitlebarStyle<'_>) -> Rect {
    let bar = Rect::from_min_size(rect.min, Vec2::new(rect.width(), HEIGHT));
    let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));

    // Drag area first, so the buttons drawn later take priority for clicks.
    let drag = ui.interact(
        bar,
        egui::Id::unique("titlebar_drag"),
        Sense::click_and_drag(),
    );
    if drag.double_clicked() {
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if drag.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }

    let painter = ui.painter_at(bar);
    let mut x = bar.left() + 12.0;
    if let Some(icon) = style.icon {
        let r = Rect::from_center_size(Pos2::new(x + 9.0, bar.center().y), Vec2::splat(18.0));
        painter.image(
            icon.id(),
            r,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        x += 18.0 + 10.0;
    }

    // Window buttons, right to left.
    let mut right = bar.right();
    let mut button = |kind: Button| {
        let r = Rect::from_min_max(
            Pos2::new(right - BUTTON_W, bar.top()),
            Pos2::new(right, bar.bottom()),
        );
        right -= BUTTON_W;
        let resp = ui.interact(
            r,
            egui::Id::unique(("titlebar_btn", kind as u8)),
            Sense::click(),
        );
        if resp.hovered() {
            let fill = if kind == Button::Close {
                style.close_hover
            } else {
                style.hover
            };
            ui.painter().rect_filled(r, 0.0, fill);
        }
        let color = if resp.hovered() && kind == Button::Close {
            Color32::WHITE
        } else {
            style.text
        };
        paint_icon(ui.painter(), r.center(), kind, maximized, color);
        resp.clicked()
    };
    if button(Button::Close) {
        ui.ctx().send_viewport_cmd(ViewportCommand::Close);
    }
    if button(Button::Maximize) {
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    }
    if button(Button::Minimize) {
        ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
    }

    Rect::from_min_max(Pos2::new(x, bar.top()), Pos2::new(right, bar.bottom()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    Minimize,
    Maximize,
    Close,
}

fn paint_icon(p: &egui::Painter, c: Pos2, kind: Button, maximized: bool, color: Color32) {
    let s = Stroke::new(1.0, color);
    let h = 5.0;
    match kind {
        Button::Minimize => {
            p.line_segment([c + Vec2::new(-h, 0.0), c + Vec2::new(h, 0.0)], s);
        }
        Button::Maximize if maximized => {
            // "Restore": two overlapping squares.
            let back = Rect::from_center_size(c + Vec2::new(1.5, -1.5), Vec2::splat(8.0));
            let front = Rect::from_center_size(c + Vec2::new(-1.0, 1.0), Vec2::splat(8.0));
            p.line_segment([back.left_top(), back.right_top()], s);
            p.line_segment([back.right_top(), back.right_bottom()], s);
            p.rect_stroke(front, 1.0, s, egui::StrokeKind::Inside);
        }
        Button::Maximize => {
            let r = Rect::from_center_size(c, Vec2::splat(10.0));
            p.rect_stroke(r, 1.0, s, egui::StrokeKind::Inside);
        }
        Button::Close => {
            p.line_segment([c + Vec2::new(-h, -h), c + Vec2::new(h, h)], s);
            p.line_segment([c + Vec2::new(-h, h), c + Vec2::new(h, -h)], s);
        }
    }
}

/// Resize handles for the undecorated window. Call before drawing other content.
pub fn resize_edges(ctx: &egui::Context) {
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    if maximized {
        return;
    }
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let r = ctx.viewport_rect();
    let (l, rgt) = (
        pos.x - r.left() < RESIZE_BAND,
        r.right() - pos.x < RESIZE_BAND,
    );
    let (t, b) = (
        pos.y - r.top() < RESIZE_BAND,
        r.bottom() - pos.y < RESIZE_BAND,
    );
    let dir = match (l, rgt, t, b) {
        (true, _, true, _) => ResizeDirection::NorthWest,
        (_, true, true, _) => ResizeDirection::NorthEast,
        (true, _, _, true) => ResizeDirection::SouthWest,
        (_, true, _, true) => ResizeDirection::SouthEast,
        (true, ..) => ResizeDirection::West,
        (_, true, ..) => ResizeDirection::East,
        (_, _, true, _) => ResizeDirection::North,
        (_, _, _, true) => ResizeDirection::South,
        _ => return,
    };
    ctx.set_cursor_icon(match dir {
        ResizeDirection::North | ResizeDirection::South => CursorIcon::ResizeVertical,
        ResizeDirection::East | ResizeDirection::West => CursorIcon::ResizeHorizontal,
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::ResizeNwSe,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::ResizeNeSw,
    });
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
    }
}
