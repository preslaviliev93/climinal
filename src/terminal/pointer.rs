//! Mouse wheel, mouse reporting and the scrollbar of the terminal widget.
//!
//! Wheel: with mouse reporting on → wheel buttons to the program; in the alternate screen with
//! "alternate scroll" (less, man, vim) → arrow keys; otherwise → scrollback. Shift+wheel always
//! scrolls the scrollback, and Shift+click is never reported (it's for local selection, T1.7).

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::SelectionType;
use alacritty_terminal::term::TermMode;
use eframe::egui::{
    self, Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, Rect, Response, Sense, Vec2,
};

use super::Session;
use super::input::{self, MouseAction, MouseButton};
use super::selection;
use super::widget::{CellMetrics, TerminalOptions};
use crate::ui::theme::Theme;

/// Lines per wheel notch (the Windows default).
const WHEEL_LINES: f32 = 3.0;
/// How long the scrollbar stays visible after scrolling.
const SCROLLBAR_LINGER: f64 = 1.2;
const SCROLLBAR_WIDTH: f32 = 6.0;
const SCROLLBAR_MARGIN: f32 = 3.0;
/// Clicks closer together than this (seconds, same cell) count as double/triple clicks.
const MULTI_CLICK: f64 = 0.4;

/// Per-widget pointer state, kept in egui's temporary memory under the widget id.
#[derive(Clone, Default)]
struct PointerState {
    /// Fractional wheel lines not applied yet (touchpads send small deltas).
    wheel_accum: f32,
    /// Button the program was told is held down.
    reported_button: Option<MouseButton>,
    /// Last cell a motion report was sent for.
    last_cell: Option<(usize, usize)>,
    /// When the scrollback was last scrolled (for the scrollbar's visibility).
    last_scroll: Option<f64>,
    /// Thumb grab offset while the scrollbar thumb is dragged.
    thumb_grab: Option<f32>,
    /// The scrollbar's rect while it was visible last frame: clicks there aren't reported.
    scrollbar: Option<Rect>,
    /// Last pointer position seen in a move event (kept after the pointer is reported gone).
    last_pos: Option<Pos2>,
    /// A primary-button selection drag is in progress.
    selecting: bool,
    /// 1 = single, 2 = double (word), 3 = triple (line) click.
    click_count: u8,
    /// Time and cell of the last primary press, for click counting.
    last_click: Option<(f64, (usize, usize))>,
}

/// Where the grid sits inside the widget.
#[derive(Clone, Copy)]
pub struct GridGeometry {
    pub origin: Pos2,
    pub cell: CellMetrics,
    pub cols: usize,
    pub rows: usize,
}

impl GridGeometry {
    /// The cell under `pos`, clamped to the grid.
    fn cell_at(&self, pos: Pos2) -> (usize, usize) {
        let col = ((pos.x - self.origin.x) / self.cell.width).floor().max(0.0) as usize;
        let row = ((pos.y - self.origin.y) / self.cell.height)
            .floor()
            .max(0.0) as usize;
        (
            col.min(self.cols.saturating_sub(1)),
            row.min(self.rows.saturating_sub(1)),
        )
    }

    /// The grid point under `pos` (scrollback-aware) and which half of the cell it's in.
    pub fn point_at(&self, pos: Pos2, display_offset: usize) -> (Point, Side) {
        let (col, row) = self.cell_at(pos);
        let x_in_cell = (pos.x - self.origin.x) / self.cell.width - col as f32;
        let side = if x_in_cell < 0.5 {
            Side::Left
        } else {
            Side::Right
        };
        let line = Line(row as i32 - display_offset as i32);
        (Point::new(line, Column(col)), side)
    }
}

fn to_button(b: PointerButton) -> Option<MouseButton> {
    match b {
        PointerButton::Primary => Some(MouseButton::Left),
        PointerButton::Middle => Some(MouseButton::Middle),
        PointerButton::Secondary => Some(MouseButton::Right),
        _ => None,
    }
}

/// Handles this frame's pointer events for the terminal in `rect`.
pub fn handle(
    ui: &egui::Ui,
    id: egui::Id,
    rect: Rect,
    geo: GridGeometry,
    session: &mut Session,
    opts: &TerminalOptions,
) {
    let ctx = ui.ctx();
    let mut st: PointerState = ctx.data(|d| d.get_temp(id)).unwrap_or_default();
    let (events, hover) = ui.input(|i| (i.events.clone(), i.pointer.hover_pos()));
    if events.is_empty() && !st.selecting {
        return;
    }
    let now = ui.input(|i| i.time);
    let mode = *session.term.lock().mode();
    let avoid = st.scrollbar;
    // Not under a menu, dialog or other window floating above the terminal.
    let layer = ui.layer_id();
    let on_top = |p: Pos2| ctx.layer_id_at(p).is_none_or(|l| l == layer);
    let over = |p: Pos2| rect.contains(p) && !avoid.is_some_and(|a| a.contains(p)) && on_top(p);
    let reporting = |mods: Modifiers| mode.intersects(TermMode::MOUSE_MODE) && !mods.shift;
    let mut out = Vec::new();

    for ev in &events {
        if let Event::PointerMoved(p) = *ev {
            st.last_pos = Some(p);
        }
        // Wheel messages only reach the window under the cursor, so the last seen position is a
        // safe fallback when winit has already reported the pointer as gone.
        let hover = hover.or(st.last_pos);
        match *ev {
            Event::MouseWheel {
                unit,
                delta,
                modifiers,
                ..
            } if hover.is_some_and(|p| rect.contains(p) && on_top(p)) => {
                st.wheel_accum += match unit {
                    MouseWheelUnit::Line => delta.y * WHEEL_LINES,
                    MouseWheelUnit::Point => delta.y / geo.cell.height,
                    MouseWheelUnit::Page => delta.y * geo.rows as f32,
                };
                let lines = st.wheel_accum.trunc();
                st.wheel_accum -= lines;
                if lines == 0.0 {
                    continue;
                }
                // Positive = content moves down = look further back.
                let up = lines > 0.0;
                let count = lines.abs() as usize;
                if reporting(modifiers) {
                    let (col, row) = geo.cell_at(hover.unwrap_or(rect.min));
                    let b = if up {
                        MouseButton::WheelUp
                    } else {
                        MouseButton::WheelDown
                    };
                    for _ in 0..count {
                        out.extend(
                            input::mouse_report(b, MouseAction::Press, col, row, modifiers, mode)
                                .unwrap_or_default(),
                        );
                    }
                } else if !modifiers.shift
                    && mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
                {
                    let key = if up { Key::ArrowUp } else { Key::ArrowDown };
                    for _ in 0..count {
                        out.extend(
                            input::key_bytes(key, Modifiers::NONE, mode).unwrap_or_default(),
                        );
                    }
                } else {
                    let delta = if up { count as i32 } else { -(count as i32) };
                    session.term.lock().scroll_display(Scroll::Delta(delta));
                    st.last_scroll = Some(ui.input(|i| i.time));
                    ctx.request_repaint();
                }
            }
            // Selection (when the program doesn't want the mouse, or with Shift held).
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers,
            } if !reporting(modifiers) && over(pos) => {
                let mut term = session.term.lock();
                let (point, side) = geo.point_at(pos, term.grid().display_offset());
                if modifiers.ctrl
                    && let Some(link) = selection::link_at(&term, point)
                {
                    ctx.open_url(egui::OpenUrl::new_tab(link.uri));
                    continue;
                }
                let cell = geo.cell_at(pos);
                st.click_count = match st.last_click {
                    Some((t, c)) if now - t < MULTI_CLICK && c == cell => st.click_count % 3 + 1,
                    _ => 1,
                };
                st.last_click = Some((now, cell));
                let ty = match st.click_count {
                    2 => SelectionType::Semantic,
                    3 => SelectionType::Lines,
                    _ if modifiers.alt => SelectionType::Block,
                    _ => SelectionType::Simple,
                };
                selection::start(&mut term, ty, point, side);
                st.selecting = true;
                ctx.request_repaint();
            }
            Event::PointerButton {
                button: PointerButton::Primary,
                pressed: false,
                ..
            } if st.selecting => {
                st.selecting = false;
                if opts.copy_on_select
                    && let Some(text) = selection::text(&session.term.lock())
                {
                    ctx.copy_text(text);
                }
            }
            Event::PointerMoved(pos) if st.selecting => {
                let mut term = session.term.lock();
                let (point, side) = geo.point_at(pos, term.grid().display_offset());
                selection::update(&mut term, point, side);
                ctx.request_repaint();
            }
            Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers,
            } if reporting(modifiers) => {
                let Some(b) = to_button(button) else { continue };
                let (col, row) = geo.cell_at(pos);
                if pressed && over(pos) && st.reported_button.is_none() {
                    st.reported_button = Some(b);
                    st.last_cell = Some((col, row));
                    out.extend(
                        input::mouse_report(b, MouseAction::Press, col, row, modifiers, mode)
                            .unwrap_or_default(),
                    );
                } else if !pressed && st.reported_button == Some(b) {
                    st.reported_button = None;
                    out.extend(
                        input::mouse_report(b, MouseAction::Release, col, row, modifiers, mode)
                            .unwrap_or_default(),
                    );
                }
            }
            Event::PointerMoved(pos)
                if mode.intersects(TermMode::MOUSE_MOTION | TermMode::MOUSE_DRAG) =>
            {
                // While a button is held the drag is reported even outside the widget.
                if st.reported_button.is_none() && !over(pos) {
                    continue;
                }
                let cell = geo.cell_at(pos);
                if st.last_cell == Some(cell) {
                    continue;
                }
                st.last_cell = Some(cell);
                let b = st.reported_button.unwrap_or(MouseButton::None);
                let mods = ui.input(|i| i.modifiers);
                out.extend(
                    input::mouse_report(b, MouseAction::Motion, cell.0, cell.1, mods, mode)
                        .unwrap_or_default(),
                );
            }
            _ => {}
        }
    }
    // A program that turns mouse reporting off mid-press must not keep a stuck button.
    if !mode.intersects(TermMode::MOUSE_MODE) {
        st.reported_button = None;
    }
    // Dragging a selection past the top or bottom edge scrolls, faster the further out.
    if st.selecting
        && let Some(pos) = ui.input(|i| i.pointer.latest_pos()).or(st.last_pos)
    {
        let grid_bottom = geo.origin.y + geo.rows as f32 * geo.cell.height;
        let outside = if pos.y < geo.origin.y {
            ((geo.origin.y - pos.y) / geo.cell.height).ceil()
        } else if pos.y > grid_bottom {
            -((pos.y - grid_bottom) / geo.cell.height).ceil()
        } else {
            0.0
        };
        if outside != 0.0 {
            let lines = outside.clamp(-5.0, 5.0) as i32;
            let mut term = session.term.lock();
            term.scroll_display(Scroll::Delta(lines));
            let clamped = Pos2::new(pos.x, pos.y.clamp(geo.origin.y, grid_bottom - 1.0));
            let (point, side) = geo.point_at(clamped, term.grid().display_offset());
            selection::update(&mut term, point, side);
            st.last_scroll = Some(now);
            ctx.request_repaint_after(std::time::Duration::from_millis(40));
        }
    }
    ctx.data_mut(|d| d.insert_temp(id, st));
    if !out.is_empty() {
        session.send_input(&out);
    }
}

/// The scrollbar track for a terminal in `rect`.
pub fn scrollbar_track(rect: Rect) -> Rect {
    Rect::from_min_max(
        Pos2::new(
            rect.right() - SCROLLBAR_MARGIN - SCROLLBAR_WIDTH,
            rect.top() + SCROLLBAR_MARGIN * 2.0,
        ),
        Pos2::new(
            rect.right() - SCROLLBAR_MARGIN,
            rect.bottom() - SCROLLBAR_MARGIN * 2.0,
        ),
    )
}

/// Thin glass scrollbar over the right edge. Shown while scrolled back, right after scrolling,
/// or when the pointer is near the edge; hidden (and not interactive) otherwise. Returns its
/// rect while it's visible.
pub fn scrollbar(
    ui: &mut egui::Ui,
    id: egui::Id,
    rect: Rect,
    session: &Session,
    theme: &Theme,
) -> Option<Rect> {
    let (history, offset, screen) = {
        let term = session.term.lock();
        let g = term.grid();
        (g.history_size(), g.display_offset(), g.screen_lines())
    };
    let ctx = ui.ctx().clone();
    let mut st: PointerState = ctx.data(|d| d.get_temp(id)).unwrap_or_default();
    st.scrollbar = None;
    if history == 0 {
        ctx.data_mut(|d| d.insert_temp(id, st));
        return None;
    }
    let track = scrollbar_track(rect);
    let hot_zone = Rect::from_min_max(Pos2::new(track.left() - 12.0, rect.top()), rect.max);
    let now = ui.input(|i| i.time);
    let near = ui
        .input(|i| i.pointer.hover_pos())
        .is_some_and(|p| hot_zone.contains(p));
    let since_scroll = st.last_scroll.map_or(f64::INFINITY, |t| now - t);
    let visible = near || offset > 0 || st.thumb_grab.is_some() || since_scroll < SCROLLBAR_LINGER;
    if since_scroll < SCROLLBAR_LINGER {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(
            SCROLLBAR_LINGER - since_scroll,
        ));
    }
    let alpha = crate::ui::motion::animate(&ctx, id.with("scrollbar-fade"), visible, 0.15);
    if alpha <= 0.0 {
        ctx.data_mut(|d| d.insert_temp(id, st));
        return None;
    }

    let total = (history + screen) as f32;
    let thumb_h = (track.height() * screen as f32 / total)
        .max(24.0)
        .min(track.height());
    let free = track.height() - thumb_h;
    // offset 0 = newest output = thumb at the bottom.
    let thumb_top = track.top() + free * (1.0 - offset as f32 / history as f32);
    let thumb = Rect::from_min_size(
        Pos2::new(track.left(), thumb_top),
        Vec2::new(track.width(), thumb_h),
    );

    let resp: Response = ui.interact(
        track.expand(3.0),
        id.with("scrollbar"),
        Sense::click_and_drag(),
    );
    let set_offset = |target: f32| {
        let target = target.round().clamp(0.0, history as f32) as i32;
        let mut term = session.term.lock();
        let current = term.grid().display_offset() as i32;
        term.scroll_display(Scroll::Delta(target - current));
    };
    let offset_for_thumb_top = |top: f32| {
        if free <= 0.0 {
            0.0
        } else {
            (1.0 - (top - track.top()) / free) * history as f32
        }
    };
    if resp.drag_started()
        && let Some(p) = resp.interact_pointer_pos()
    {
        st.thumb_grab = Some(if thumb.contains(p) {
            p.y - thumb.top()
        } else {
            thumb_h / 2.0
        });
    }
    if let (Some(grab), Some(p)) = (st.thumb_grab, resp.interact_pointer_pos())
        && resp.dragged()
    {
        set_offset(offset_for_thumb_top(p.y - grab));
    }
    if resp.drag_stopped() {
        st.thumb_grab = None;
    }
    if resp.clicked()
        && let Some(p) = resp.interact_pointer_pos()
        && !thumb.contains(p)
    {
        // Page towards the click.
        let page = screen as f32;
        let delta = if p.y < thumb.top() { page } else { -page };
        set_offset(offset as f32 + delta);
    }
    if resp.dragged() || resp.clicked() {
        st.last_scroll = Some(now);
    }
    st.scrollbar = Some(track.expand(3.0));
    ctx.data_mut(|d| d.insert_temp(id, st));

    let hot = resp.hovered() || resp.dragged();
    let color = if hot {
        theme.text_dim
    } else {
        theme.text_faint
    }
    .color();
    ui.painter().rect_filled(
        thumb,
        SCROLLBAR_WIDTH / 2.0,
        color.gamma_multiply(alpha * 0.8),
    );
    Some(track.expand(3.0))
}
