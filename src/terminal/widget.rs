//! Paints a terminal session's grid with egui.
//!
//! Each frame: lock the `Term` briefly to copy the visible cells out, unlock, then lay out and
//! paint. Text is laid out one line at a time as a `LayoutJob` with one section per style run. In
//! a monospace font every glyph advances exactly one cell, so the runs stay on the grid. Characters
//! whose advance differs (wide CJK, emoji, glyphs from fallback fonts) are placed individually at
//! their column so they can't shift the rest of the line.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::Point;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{ClearMode, Color, CursorShape, Handler, NamedColor};
use eframe::egui::{
    self, Align, Button, Color32, CursorIcon, Event, EventFilter, FontData, FontDefinitions,
    FontFamily, FontId, IMEPurpose, ImeEvent, Key, Modifiers, Popup, Pos2, Rect, Response,
    RichText, Sense, SetOpenCommand, Stroke, StrokeKind, TextFormat, Vec2, ViewportCommand,
    output::IMEOutput, text::LayoutJob,
};

use super::colors::{ColorScheme, dim};
use super::{Session, SessionId, input, pointer, selection};
use crate::transport::TermSize;
use crate::ui::theme::Theme;

pub const FONT_REGULAR: &str = "climinal-mono";
pub const FONT_BOLD: &str = "climinal-mono-bold";
/// Inner padding between the terminal panel edge and the grid.
const PADDING: f32 = 8.0;

/// Registers the bundled terminal fonts (JetBrains Mono NL, OFL).
pub fn install_fonts(fonts: &mut FontDefinitions) {
    fonts.font_data.insert(
        FONT_REGULAR.into(),
        FontData::from_static(include_bytes!(
            "../../assets/fonts/JetBrainsMonoNL-Regular.ttf"
        ))
        .into(),
    );
    fonts.font_data.insert(
        FONT_BOLD.into(),
        FontData::from_static(include_bytes!(
            "../../assets/fonts/JetBrainsMonoNL-Bold.ttf"
        ))
        .into(),
    );
    // Characters these fonts lack (CJK, emoji, symbols) are found lazily among the Windows fonts
    // by eframe's system font provider (memory-mapped, loaded on first use).
    for name in [FONT_REGULAR, FONT_BOLD] {
        fonts
            .families
            .insert(FontFamily::Name(name.into()), vec![name.to_owned()]);
    }
}

/// Puts a font of the user's (the `font_family` setting) ahead of the bundled one, which stays
/// behind it for the characters it lacks. `bold`: its bold face, if it has one (else egui draws
/// the regular one).
pub fn install_mono_font(fonts: &mut FontDefinitions, regular: FontData, bold: Option<FontData>) {
    const USER_REGULAR: &str = "climinal-user-mono";
    const USER_BOLD: &str = "climinal-user-mono-bold";
    let bold_name = if bold.is_some() {
        USER_BOLD
    } else {
        USER_REGULAR
    };
    fonts.font_data.insert(USER_REGULAR.into(), regular.into());
    if let Some(bold) = bold {
        fonts.font_data.insert(USER_BOLD.into(), bold.into());
    }
    for (family, user) in [(FONT_REGULAR, USER_REGULAR), (FONT_BOLD, bold_name)] {
        fonts
            .families
            .entry(FontFamily::Name(family.into()))
            .or_default()
            .insert(0, user.to_owned());
    }
}

/// How long the cursor is on, then off, while blinking.
const BLINK: std::time::Duration = std::time::Duration::from_millis(530);
/// Quiet (no typing, no output) for this long, a blinking cursor stops and stays on: an idle
/// window costs no repaints.
const BLINK_FOR: std::time::Duration = std::time::Duration::from_secs(10);

/// Whether a blinking cursor shows now, `idle` after the last key or output; asks for the
/// repaint that turns it over.
fn blink_visible(ctx: &egui::Context, idle: std::time::Duration) -> bool {
    if idle >= BLINK_FOR {
        return true;
    }
    let phase = idle.as_secs_f64() / BLINK.as_secs_f64();
    let next = BLINK.mul_f64(1.0 - phase.fract());
    ctx.request_repaint_after(next.min(BLINK_FOR - idle));
    (phase as u64).is_multiple_of(2)
}

/// Size of one cell in points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CellMetrics {
    pub width: f32,
    pub height: f32,
}

/// One cell copied out of the grid, with colours already resolved.
#[derive(Clone)]
struct CellView {
    text: String,
    fg: Color32,
    bg: Option<Color32>,
    flags: Flags,
    selected: bool,
}

/// Behaviour settings for the terminal widget (from `settings.toml`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalOptions {
    /// Copy the selection to the clipboard as soon as the mouse button is released.
    pub copy_on_select: bool,
    /// Right-click pastes (Shift+right-click opens the menu) instead of opening the menu.
    pub right_click_paste: bool,
    /// Ask before pasting several lines into a program without bracketed paste.
    pub confirm_multiline_paste: bool,
}

impl Default for TerminalOptions {
    fn default() -> Self {
        Self {
            copy_on_select: false,
            right_click_paste: false,
            confirm_multiline_paste: true,
        }
    }
}

pub struct TerminalView {
    pub font_size: f32,
    pub options: TerminalOptions,
    /// Shortcuts shown in the right-click menu (the app's copy and paste keybindings).
    pub copy_shortcut: String,
    pub paste_shortcut: String,
    /// What was typed into the focused terminal since the app last took it (for MultiExec).
    pub typed: Vec<Keystroke>,
    /// "Paste to multiple…" was picked in a terminal's menu (the app opens the dialog).
    pub multi_paste_requested: bool,
    /// The app's MultiPaste shortcut, shown in that menu.
    pub multi_paste_shortcut: String,
    /// When a key was last typed into a terminal (restarts a blinking cursor).
    last_typed: Option<std::time::Instant>,
}

/// Keyboard input before it is encoded: MultiExec sends it to other sessions, each encoding it
/// for its own modes (application cursor keys and the like). Pastes are not keystrokes.
#[derive(Debug, Clone, PartialEq)]
pub enum Keystroke {
    Key(Key, Modifiers),
    /// Typed text; `alt`: sent with an ESC prefix (Alt as meta).
    Text {
        text: String,
        alt: bool,
    },
    /// Bytes that don't depend on modes (IME text, Ctrl+C as an interrupt, Ctrl+X).
    Bytes(Vec<u8>),
}

/// Pastes `text` into `session` for MultiPaste: CR line ends, wrapped in bracketed-paste
/// markers if `bracketed` and the program asked for them, then Enter if `enter`.
pub fn paste_into(session: &Session, text: &str, bracketed: bool, enter: bool) {
    let mut mode = *session.term.lock().mode();
    if !bracketed {
        mode.remove(TermMode::BRACKETED_PASTE);
    }
    let mut bytes = input::paste_bytes(text, mode);
    if enter {
        bytes.push(b'\r');
    }
    if !bytes.is_empty() {
        session.term.lock().selection = None;
        session.send_input(&bytes);
    }
}

/// Sends keystrokes typed elsewhere (MultiExec) to `session`, encoded for its modes.
pub fn send_keystrokes(session: &Session, strokes: &[Keystroke]) {
    let mode = *session.term.lock().mode();
    let mut out = Vec::new();
    for s in strokes {
        match s {
            Keystroke::Key(key, mods) => {
                out.extend(input::key_bytes(*key, *mods, mode).unwrap_or_default())
            }
            Keystroke::Text { text, alt } => out.extend(input::text_bytes(text, *alt)),
            Keystroke::Bytes(b) => out.extend_from_slice(b),
        }
    }
    if !out.is_empty() {
        session.term.lock().selection = None;
        session.send_input(&out);
    }
}

impl TerminalView {
    pub fn new(font_size: f32) -> Self {
        Self {
            font_size,
            options: TerminalOptions::default(),
            copy_shortcut: "Ctrl+Shift+C".into(),
            paste_shortcut: "Ctrl+Shift+V".into(),
            typed: Vec::new(),
            multi_paste_requested: false,
            multi_paste_shortcut: String::new(),
            last_typed: None,
        }
    }

    fn font(&self, bold: bool) -> FontId {
        FontId::new(
            self.font_size,
            FontFamily::Name(if bold { FONT_BOLD } else { FONT_REGULAR }.into()),
        )
    }

    pub fn metrics(&self, ctx: &egui::Context) -> CellMetrics {
        let font = self.font(false);
        let (w, h) = ctx.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        CellMetrics {
            width: w,
            // Snap rows to whole physical pixels so lines don't blur or drift vertically.
            height: (h * ctx.pixels_per_point()).round() / ctx.pixels_per_point(),
        }
    }

    /// Grid size that fits `rect`.
    pub fn grid_size_for(&self, ctx: &egui::Context, rect: Rect) -> TermSize {
        let m = self.metrics(ctx);
        let cols = ((rect.width() - 2.0 * PADDING) / m.width).floor().max(2.0) as u16;
        let rows = ((rect.height() - 2.0 * PADDING) / m.height)
            .floor()
            .max(1.0) as u16;
        let ppp = ctx.pixels_per_point();
        TermSize {
            cols,
            rows,
            cell_width: (m.width * ppp).round() as u16,
            cell_height: (m.height * ppp).round() as u16,
        }
    }

    /// The egui id of a session's terminal widget (stable while panes move around).
    /// Gives the keyboard back to this session's terminal on its next frame (after a dialog).
    pub fn refocus(ctx: &egui::Context, session: SessionId) {
        ctx.data_mut(|d| d.insert_temp(Self::id_for(session).with("refocus"), true));
    }

    pub fn id_for(session: SessionId) -> egui::Id {
        egui::Id::unique(("climinal-terminal", session.0))
    }

    /// Paints the session into `rect` and, while it has keyboard focus, sends it the keyboard
    /// input of this frame. `window_focused`: whether the OS window is active (hollow cursor if not).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        session: &mut Session,
        theme: &Theme,
        scheme: &ColorScheme,
        window_focused: bool,
    ) -> Response {
        let ctx = ui.ctx().clone();
        let id = Self::id_for(session.id);
        let response = ui.interact(rect, id, Sense::click_and_drag());
        // Focus also comes back after the paste dialog closes (a modal takes it while open).
        let refocus = ctx.data_mut(|d| d.remove_temp::<bool>(id.with("refocus")).is_some());
        if refocus || response.clicked() || response.drag_started() || response.secondary_clicked()
        {
            response.request_focus();
        }
        let pending_id = id.with("pending-paste");
        let pending: Option<String> = ctx.data(|d| d.get_temp(pending_id));
        // Widget focus only: keyboard events reach us only while the window is focused anyway.
        let has_focus = ui.memory(|m| m.has_focus(id));
        if has_focus {
            // Tab, arrows and Esc belong to the terminal, not to egui's focus navigation.
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                )
            });
            if pending.is_none() {
                let typed = send_keyboard_input(ui, id, session, &self.options);
                if !typed.is_empty() {
                    self.last_typed = Some(std::time::Instant::now());
                }
                self.typed.extend(typed);
            }
        }
        if let Some(wait) = session.resize(self.grid_size_for(&ctx, rect)) {
            ctx.request_repaint_after(wait);
        }
        let m = self.metrics(&ctx);
        let origin = rect.min + Vec2::splat(PADDING);
        let geo = pointer::GridGeometry {
            origin,
            cell: m,
            cols: usize::from(session.size().cols),
            rows: usize::from(session.size().rows),
        };
        pointer::handle(ui, id, rect, geo, session, &self.options);

        let painter = ui.painter_at(rect);
        painter.rect_filled(
            rect,
            theme.panel_radius(),
            theme.terminal_background_for(scheme.background),
        );
        crate::ui::glass::edge(&painter, rect, theme);
        let (lines, cursor) = snapshot(session, scheme);
        let selection_fill = theme.accent.color().gamma_multiply(0.35);

        for (row, cells) in lines.iter().enumerate() {
            let y = origin.y + row as f32 * m.height;
            paint_backgrounds(&painter, cells, origin.x, y, m);
            paint_selection(&painter, cells, origin.x, y, m, selection_fill);
            self.paint_text(&ctx, &painter, cells, origin.x, y, m);
        }
        hover_link(ui, &response, session, geo, &painter, theme);
        if let Some(c) = cursor {
            let focused = has_focus && window_focused;
            let idle = [session.quiet_for(), self.last_typed.map(|t| t.elapsed())]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(BLINK_FOR);
            if !(c.blinking && focused) || blink_visible(&ctx, idle) {
                self.paint_cursor(&ctx, &painter, &lines, c, origin, m, scheme, focused);
            }
            if has_focus {
                // Lets an IME (CJK input) show its composition window at the cursor.
                let cursor_rect = Rect::from_min_size(
                    origin + Vec2::new(c.col as f32 * m.width, c.row as f32 * m.height),
                    Vec2::new(m.width, m.height),
                );
                ui.output_mut(|o| {
                    o.ime = Some(IMEOutput {
                        purpose: IMEPurpose::Terminal,
                        rect,
                        cursor_rect,
                        should_interrupt_composition: false,
                    })
                });
            }
        }
        pointer::scrollbar(ui, id, rect, session, theme);
        self.context_menu(ui, &response, session, scheme);
        if let Some(text) = pending {
            paste_confirmation(&ctx, id, session, text, theme);
        }
        response
    }

    /// Right-click menu (only when the program isn't using the mouse, or with Shift held).
    /// With `right_click_paste`, a plain right-click pastes instead.
    fn context_menu(
        &mut self,
        ui: &egui::Ui,
        response: &Response,
        session: &mut Session,
        scheme: &ColorScheme,
    ) {
        let shift = ui.input(|i| i.modifiers.shift);
        let reporting = session.term.lock().mode().intersects(TermMode::MOUSE_MODE);
        let mut open = None;
        if response.secondary_clicked() && (!reporting || shift) {
            if self.options.right_click_paste && !shift {
                ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste);
            } else {
                open = Some(SetOpenCommand::Bool(true));
            }
        } else if response.clicked() {
            open = Some(SetOpenCommand::Bool(false));
        }
        Popup::menu(response)
            .open_memory(open)
            .at_pointer_fixed()
            .show(|ui| {
                ui.set_min_width(180.0);
                let has_selection = selection::text(&session.term.lock()).is_some();
                let copy = Button::new("Copy").shortcut_text(&self.copy_shortcut);
                if ui.add_enabled(has_selection, copy).clicked() {
                    copy_selection(ui.ctx(), session, false);
                }
                let rich = Button::new("Copy with colours");
                if ui
                    .add_enabled(has_selection, rich)
                    .on_hover_text("As HTML, for Word, Outlook, Teams…; plain text alongside")
                    .clicked()
                {
                    copy_selection_html(ui.ctx(), session, scheme);
                }
                let paste = Button::new("Paste").shortcut_text(&self.paste_shortcut);
                if ui.add(paste).clicked() {
                    ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste);
                }
                let multi =
                    Button::new("Paste to multiple…").shortcut_text(&self.multi_paste_shortcut);
                if ui.add(multi).clicked() {
                    self.multi_paste_requested = true;
                }
                ui.separator();
                if ui.button("Select all").clicked() {
                    selection::select_all(&mut session.term.lock());
                }
                if ui.button("Clear scrollback").clicked() {
                    session.term.lock().clear_screen(ClearMode::Saved);
                }
            });
    }

    fn paint_text(
        &self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        cells: &[CellView],
        x0: f32,
        y: f32,
        m: CellMetrics,
    ) {
        let mut job = LayoutJob::default();
        job.wrap.max_width = f32::INFINITY;
        let mut job_start: Option<usize> = None;
        let flush = |job: &mut LayoutJob, start: &mut Option<usize>| {
            if let Some(col) = start.take()
                && !job.sections.is_empty()
            {
                let galley = ctx.fonts_mut(|f| f.layout_job(std::mem::take(job)));
                painter.galley(
                    Pos2::new(x0 + col as f32 * m.width, y),
                    galley,
                    Color32::WHITE,
                );
            }
            *job = LayoutJob::default();
            job.wrap.max_width = f32::INFINITY;
        };

        let mut col = 0;
        while col < cells.len() {
            let cell = &cells[col];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                col += 1;
                continue;
            }
            if let Some((rects, alpha)) = single_char(&cell.text).and_then(block_element) {
                // Drawn as pixel-snapped rects: font glyphs leave seams between neighbours.
                flush(&mut job, &mut job_start);
                let color = cell.fg.gamma_multiply(alpha);
                let ppp = ctx.pixels_per_point();
                let snap = |v: f32| (v * ppp).round() / ppp;
                let cx = x0 + col as f32 * m.width;
                for (l, t, r, b) in rects {
                    let rect = Rect::from_min_max(
                        Pos2::new(snap(cx + l * m.width), snap(y + t * m.height)),
                        Pos2::new(snap(cx + r * m.width), snap(y + b * m.height)),
                    );
                    painter.rect_filled(rect, 0.0, color);
                }
                col += 1;
                continue;
            }
            let bold = cell.flags.contains(Flags::BOLD);
            let font = self.font(bold);
            let format = text_format(font.clone(), cell, m.height);
            let span = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            if is_on_grid(ctx, &font, &cell.text, m.width * span as f32) {
                if job_start.is_none() {
                    job_start = Some(col);
                }
                job.append(&cell.text, 0.0, format);
            } else {
                // Off-grid glyph: finish the current run and place this one by itself.
                flush(&mut job, &mut job_start);
                let mut single = LayoutJob::default();
                single.append(&cell.text, 0.0, format);
                let galley = ctx.fonts_mut(|f| f.layout_job(single));
                let cell_w = m.width * span as f32;
                let dx = ((cell_w - galley.size().x) / 2.0).max(0.0);
                painter.galley(
                    Pos2::new(x0 + col as f32 * m.width + dx, y),
                    galley,
                    Color32::WHITE,
                );
            }
            col += span;
        }
        flush(&mut job, &mut job_start);
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_cursor(
        &self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        lines: &[Vec<CellView>],
        cursor: CursorView,
        origin: Pos2,
        m: CellMetrics,
        scheme: &ColorScheme,
        focused: bool,
    ) {
        let Some(cell) = lines.get(cursor.row).and_then(|l| l.get(cursor.col)) else {
            return;
        };
        let span = if cell.flags.contains(Flags::WIDE_CHAR) {
            2.0
        } else {
            1.0
        };
        let r = Rect::from_min_size(
            origin + Vec2::new(cursor.col as f32 * m.width, cursor.row as f32 * m.height),
            Vec2::new(m.width * span, m.height),
        );
        let color = scheme.cursor;
        match (cursor.shape, focused) {
            (CursorShape::Hidden, _) => {}
            (CursorShape::Block, true) => {
                painter.rect_filled(r, 1.0, color);
                // Redraw the character on top in the background colour so it stays readable.
                let font = self.font(cell.flags.contains(Flags::BOLD));
                let mut job = LayoutJob::default();
                job.append(&cell.text, 0.0, TextFormat::simple(font, scheme.background));
                let galley = ctx.fonts_mut(|f| f.layout_job(job));
                painter.galley(r.min, galley, Color32::WHITE);
            }
            (CursorShape::Beam, _) => {
                painter.rect_filled(
                    Rect::from_min_size(r.min, Vec2::new(2.0, r.height())),
                    0.0,
                    color,
                );
            }
            (CursorShape::Underline, _) => {
                painter.rect_filled(
                    Rect::from_min_max(Pos2::new(r.left(), r.bottom() - 2.0), r.max),
                    0.0,
                    color,
                );
            }
            // Unfocused (or explicitly hollow): outline only.
            _ => {
                painter.rect_stroke(
                    r.shrink(0.5),
                    1.0,
                    Stroke::new(1.0, color),
                    StrokeKind::Inside,
                );
            }
        }
    }
}

fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

/// Unicode block elements (U+2580–U+259F) as rects in cell units (left, top, right, bottom),
/// plus the alpha for the shade characters.
/// A rect in cell units: (left, top, right, bottom).
type CellRect = (f32, f32, f32, f32);

fn block_element(c: char) -> Option<(Vec<CellRect>, f32)> {
    const UL: (f32, f32, f32, f32) = (0.0, 0.0, 0.5, 0.5);
    const UR: (f32, f32, f32, f32) = (0.5, 0.0, 1.0, 0.5);
    const LL: (f32, f32, f32, f32) = (0.0, 0.5, 0.5, 1.0);
    const LR: (f32, f32, f32, f32) = (0.5, 0.5, 1.0, 1.0);
    const FULL: (f32, f32, f32, f32) = (0.0, 0.0, 1.0, 1.0);
    let rects = match c as u32 {
        0x2580 => vec![(0.0, 0.0, 1.0, 0.5)],
        // Lower one eighth ..= lower seven eighths, then the full block.
        n @ 0x2581..=0x2588 => vec![(0.0, 1.0 - (n - 0x2580) as f32 / 8.0, 1.0, 1.0)],
        // Left seven eighths ..= left one eighth.
        n @ 0x2589..=0x258F => vec![(0.0, 0.0, (0x2590 - n) as f32 / 8.0, 1.0)],
        0x2590 => vec![(0.5, 0.0, 1.0, 1.0)],
        0x2591 => return Some((vec![FULL], 0.25)),
        0x2592 => return Some((vec![FULL], 0.5)),
        0x2593 => return Some((vec![FULL], 0.75)),
        0x2594 => vec![(0.0, 0.0, 1.0, 0.125)],
        0x2595 => vec![(0.875, 0.0, 1.0, 1.0)],
        0x2596 => vec![LL],
        0x2597 => vec![LR],
        0x2598 => vec![UL],
        0x2599 => vec![UL, LL, LR],
        0x259A => vec![UL, LR],
        0x259B => vec![UL, UR, LL],
        0x259C => vec![UL, UR, LR],
        0x259D => vec![UR],
        0x259E => vec![UR, LL],
        0x259F => vec![UR, LL, LR],
        _ => return None,
    };
    Some((rects, 1.0))
}

/// Copies the selection to the clipboard (and clears it if `clear`). False if nothing is selected.
/// The app's copy shortcut (Ctrl+Shift+C by default) calls this with `clear` false.
pub fn copy_selection(ctx: &egui::Context, session: &Session, clear: bool) -> bool {
    let mut term = session.term.lock();
    let Some(text) = selection::text(&term) else {
        return false;
    };
    ctx.copy_text(text);
    if clear {
        term.selection = None;
    }
    true
}

/// Copies the selection as HTML with its colours, and as plain text for programs that take no
/// HTML (T11.8). False if nothing is selected. The clipboard is written here, on the UI thread,
/// as egui's own copy is; it takes a moment at most.
pub fn copy_selection_html(ctx: &egui::Context, session: &Session, scheme: &ColorScheme) -> bool {
    let term = session.term.lock();
    let Some((html, plain)) = selection::html(&term, scheme) else {
        return false;
    };
    drop(term);
    let written = arboard::Clipboard::new().and_then(|mut c| c.set_html(html, Some(plain.clone())));
    if let Err(e) = written {
        tracing::warn!("cannot copy as HTML, copying plain text: {e}");
        ctx.copy_text(plain);
    }
    true
}

/// True if pasting `text` needs a confirmation first: it has line breaks (each may run a command)
/// and the program hasn't turned on bracketed paste.
fn paste_needs_confirmation(text: &str, mode: TermMode, opts: &TerminalOptions) -> bool {
    opts.confirm_multiline_paste && !mode.contains(TermMode::BRACKETED_PASTE) && text.contains('\n')
}

/// Asks "Paste N lines?" for a pending multi-line paste; Enter pastes, Esc cancels.
fn paste_confirmation(
    ctx: &egui::Context,
    id: egui::Id,
    session: &mut Session,
    text: String,
    theme: &Theme,
) {
    use crate::ui::dialog::{self, Dialog, Kind, Part};
    let pending_id = id.with("pending-paste");
    let lines = text.lines().count();
    let preview: String = text.lines().take(12).collect::<Vec<_>>().join("\n");
    let mut clicked = dialog::Actions::default();
    let shown = Dialog::new(
        id.with("paste-confirm"),
        format!("Paste {lines} lines?"),
        theme,
    )
    .width(480.0)
    .icon(dialog::glyph(
        egui_phosphor::regular::CLIPBOARD_TEXT,
        theme.warning.color(),
        theme,
    ))
    .show(ctx, |ui, part| match part {
        Part::Body => {
            dialog::note(
                ui,
                "The program in this terminal doesn't use bracketed paste, so every line \
                     break may run a command.",
                theme,
            );
            egui::Frame::new()
                .fill(theme.inset_fill.color())
                .corner_radius(theme.widget_radius())
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .max_height(180.0)
                        .show(ui, |ui| ui.label(RichText::new(&preview).monospace()));
                });
            if lines > 12 {
                dialog::note(ui, format!("… and {} more", lines - 12), theme);
            }
        }
        Part::Footer => {
            clicked = dialog::actions(ui, Some("Cancel"), "Paste", Kind::Primary, true, theme);
        }
    });
    let decision = if clicked.primary || shown.enter {
        Some(true)
    } else if clicked.cancel || shown.close {
        Some(false)
    } else {
        None
    };
    if let Some(paste) = decision {
        ctx.data_mut(|d| d.remove::<String>(pending_id));
        if paste {
            let mode = *session.term.lock().mode();
            session.send_input(&input::paste_bytes(&text, mode));
        }
        ctx.data_mut(|d| d.insert_temp(id.with("refocus"), true));
        ctx.request_repaint();
    }
}

/// Encodes this frame's keyboard events and sends them to the session in one write.
/// Sends this frame's keyboard input to `session`; returns the keystrokes (not pastes) it sent.
fn send_keyboard_input(
    ui: &egui::Ui,
    id: egui::Id,
    session: &Session,
    opts: &TerminalOptions,
) -> Vec<Keystroke> {
    let (events, mut mods) = ui.input(|i| (i.events.clone(), i.modifiers));
    let mut typed = Vec::new();
    if events.is_empty() {
        return typed;
    }
    let ctx = ui.ctx();
    let mode = *session.term.lock().mode();
    let mut out = Vec::new();
    for ev in &events {
        match ev {
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => {
                mods = *modifiers;
                if let Some(bytes) = input::key_bytes(*key, *modifiers, mode) {
                    out.extend(bytes);
                    typed.push(Keystroke::Key(*key, *modifiers));
                }
            }
            Event::Text(text) => {
                let alt = mods.alt && !mods.ctrl;
                out.extend(input::text_bytes(text, alt));
                typed.push(Keystroke::Text {
                    text: text.clone(),
                    alt,
                });
            }
            Event::Ime(ImeEvent::Commit(text)) => {
                out.extend_from_slice(text.as_bytes());
                typed.push(Keystroke::Bytes(text.as_bytes().to_vec()));
            }
            // egui turns the platform clipboard shortcuts into these events, without a Key event:
            // Ctrl+C / Ctrl+Insert → Copy, Ctrl+X / Shift+Delete → Cut, Ctrl+V / Shift+Insert → Paste.
            // Ctrl+C copies (and deselects) when something is selected, else it interrupts.
            Event::Copy => {
                if !copy_selection(ctx, session, true) {
                    out.push(0x03);
                    typed.push(Keystroke::Bytes(vec![0x03]));
                }
            }
            Event::Cut if mods.shift => {
                out.extend(
                    input::key_bytes(Key::Delete, Modifiers::SHIFT, mode).unwrap_or_default(),
                );
                typed.push(Keystroke::Key(Key::Delete, Modifiers::SHIFT));
            }
            Event::Cut => {
                out.push(0x18);
                typed.push(Keystroke::Bytes(vec![0x18]));
            }
            Event::Paste(text) if paste_needs_confirmation(text, mode, opts) => {
                ctx.data_mut(|d| d.insert_temp(id.with("pending-paste"), text.clone()));
                break;
            }
            Event::Paste(text) => out.extend(input::paste_bytes(text, mode)),
            _ => {}
        }
    }
    if !out.is_empty() {
        // Typing replaces the selection's meaning (the text under it is about to change).
        session.term.lock().selection = None;
        session.send_input(&out);
    }
    typed
}

/// While Ctrl is held over a link: underline it and show the hand cursor.
fn hover_link(
    ui: &egui::Ui,
    response: &Response,
    session: &Session,
    geo: pointer::GridGeometry,
    painter: &egui::Painter,
    theme: &Theme,
) {
    let (ctrl, pos) = ui.input(|i| (i.modifiers.ctrl, i.pointer.hover_pos()));
    let Some(pos) = pos.filter(|_| ctrl && response.hovered()) else {
        return;
    };
    let term = session.term.lock();
    if term.mode().intersects(TermMode::MOUSE_MODE) && !ui.input(|i| i.modifiers.shift) {
        return;
    }
    let offset = term.grid().display_offset() as i32;
    let (point, _) = geo.point_at(pos, offset as usize);
    let Some(link) = selection::link_at(&term, point) else {
        return;
    };
    drop(term);
    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    let stroke = Stroke::new(1.0, theme.accent_fg());
    let last_col = geo.cols.saturating_sub(1);
    for line in link.start.line.0..=link.end.line.0 {
        let row = line + offset;
        if row < 0 || row as usize >= geo.rows {
            continue;
        }
        let from = if line == link.start.line.0 {
            link.start.column.0
        } else {
            0
        };
        let to = if line == link.end.line.0 {
            link.end.column.0
        } else {
            last_col
        };
        let y = geo.origin.y + (row as f32 + 1.0) * geo.cell.height - 1.0;
        painter.hline(
            geo.origin.x + from as f32 * geo.cell.width
                ..=geo.origin.x + (to + 1) as f32 * geo.cell.width,
            y,
            stroke,
        );
    }
}

/// Highlights selected cells, one rect per run.
fn paint_selection(
    painter: &egui::Painter,
    cells: &[CellView],
    x0: f32,
    y: f32,
    m: CellMetrics,
    fill: Color32,
) {
    let mut col = 0;
    while col < cells.len() {
        if !cells[col].selected {
            col += 1;
            continue;
        }
        let start = col;
        while col < cells.len() && cells[col].selected {
            col += 1;
        }
        painter.rect_filled(
            Rect::from_min_max(
                Pos2::new(x0 + start as f32 * m.width, y),
                Pos2::new(x0 + col as f32 * m.width, y + m.height),
            ),
            0.0,
            fill,
        );
    }
}

/// True if `text` advances exactly `cell_span` in `font`, i.e. it can sit inside a run.
fn is_on_grid(ctx: &egui::Context, font: &FontId, text: &str, cell_span: f32) -> bool {
    let mut chars = text.chars();
    let Some(c) = chars.next() else {
        return true;
    };
    if c.is_ascii() && chars.as_str().is_empty() {
        return true;
    }
    if !chars.as_str().is_empty() {
        // Combining marks: render separately so they can't shift the run.
        return false;
    }
    let w = ctx.fonts_mut(|f| f.glyph_width(font, c));
    (w - cell_span).abs() < 0.01
}

fn text_format(font: FontId, cell: &CellView, line_height: f32) -> TextFormat {
    let underline = cell.flags.intersects(Flags::ALL_UNDERLINES);
    TextFormat {
        font_id: font,
        color: cell.fg,
        italics: cell.flags.contains(Flags::ITALIC),
        underline: if underline {
            Stroke::new(1.0, cell.fg)
        } else {
            Stroke::NONE
        },
        strikethrough: if cell.flags.contains(Flags::STRIKEOUT) {
            Stroke::new(1.0, cell.fg)
        } else {
            Stroke::NONE
        },
        line_height: Some(line_height),
        valign: Align::Center,
        ..Default::default()
    }
}

/// Paints non-default backgrounds, merging neighbouring cells of the same colour into one rect
/// (no hairline seams between cells).
fn paint_backgrounds(painter: &egui::Painter, cells: &[CellView], x0: f32, y: f32, m: CellMetrics) {
    let mut col = 0;
    while col < cells.len() {
        let Some(bg) = cells[col].bg else {
            col += 1;
            continue;
        };
        let start = col;
        while col < cells.len() && cells[col].bg == Some(bg) {
            col += 1;
        }
        let r = Rect::from_min_max(
            Pos2::new(x0 + start as f32 * m.width, y),
            Pos2::new(x0 + col as f32 * m.width, y + m.height),
        );
        painter.rect_filled(r, 0.0, bg);
    }
}

#[derive(Clone, Copy)]
struct CursorView {
    row: usize,
    col: usize,
    shape: CursorShape,
    blinking: bool,
}

/// Copies the visible cells out of the terminal, so the lock is held only for this.
fn snapshot(session: &Session, scheme: &ColorScheme) -> (Vec<Vec<CellView>>, Option<CursorView>) {
    let term = session.term.lock();
    let content = term.renderable_content();
    let rows = term.screen_lines();
    let cols = term.columns();
    let offset = content.display_offset as i32;
    let blank = CellView {
        text: " ".into(),
        fg: scheme.foreground,
        bg: None,
        flags: Flags::empty(),
        selected: false,
    };
    let mut lines = vec![vec![blank; cols]; rows];
    let colors = content.colors;
    let selection = content.selection;

    for indexed in content.display_iter {
        let row = indexed.point.line.0 + offset;
        let col = indexed.point.column.0;
        if row < 0 || row as usize >= rows || col >= cols {
            continue;
        }
        let cell = indexed.cell;
        let mut fg = scheme.resolve(cell.fg, colors);
        let mut bg = match cell.bg {
            Color::Named(NamedColor::Background) => None,
            other => Some(scheme.resolve(other, colors)),
        };
        if cell.flags.contains(Flags::DIM) {
            fg = dim(fg);
        }
        if cell.flags.contains(Flags::INVERSE) {
            let old_bg = bg.unwrap_or(scheme.background);
            bg = Some(fg);
            fg = old_bg;
        }
        if cell.flags.contains(Flags::HIDDEN) {
            fg = bg.unwrap_or(scheme.background);
        }
        let mut text = String::with_capacity(4);
        text.push(if cell.c == '\0' { ' ' } else { cell.c });
        if let Some(extra) = cell.zerowidth() {
            text.extend(extra);
        }
        lines[row as usize][col] = CellView {
            text,
            fg,
            bg,
            flags: cell.flags,
            selected: false,
        };
    }
    // Blank cells past the end of the output can be selected too (whole-line selections).
    if let Some(sel) = selection {
        for (row, cells) in lines.iter_mut().enumerate() {
            for (col, cell) in cells.iter_mut().enumerate() {
                let p = Point::new(
                    alacritty_terminal::index::Line(row as i32 - offset),
                    alacritty_terminal::index::Column(col),
                );
                cell.selected = sel.contains(p);
            }
        }
    }

    let cursor = {
        let p = content.cursor.point;
        let row = p.line.0 + offset;
        (row >= 0 && (row as usize) < rows && p.column.0 < cols).then_some(CursorView {
            row: row as usize,
            col: p.column.0,
            shape: content.cursor.shape,
            blinking: term.cursor_style().blinking,
        })
    };
    (lines, cursor)
}

#[cfg(test)]
mod tests {
    /// T6.5: a multi-line script goes into the chosen sessions only, each the way its program
    /// wants it (bracketed where the shell asked for it), Enter added when asked.
    #[test]
    fn multi_paste_reaches_the_chosen_sessions_only() {
        use crate::transport::Sink;
        let script = "cd /tmp\r\nls -la\necho done";
        let sessions: Vec<_> = (0..4)
            .map(|_| Session::for_test(TermSize::new(80, 24)))
            .collect();
        // The second shell supports bracketed paste.
        sessions[1].1.feed(b"\x1b[?2004h");
        for (s, _, _) in &sessions[..3] {
            paste_into(s, script, true, true);
        }
        let got: Vec<Vec<u8>> = sessions.iter().map(|(_, _, out)| out.take()).collect();
        assert_eq!(got[0], b"cd /tmp\rls -la\recho done\r");
        assert_eq!(got[1], b"\x1b[200~cd /tmp\rls -la\recho done\x1b[201~\r");
        assert_eq!(got[2], got[0]);
        assert!(got[3].is_empty(), "the fourth wasn't chosen");
        // Bracketed paste off: plain text even where the shell asked for it; no Enter.
        paste_into(&sessions[1].0, "a\nb", false, false);
        assert_eq!(sessions[1].2.take(), b"a\rb");
    }

    #[test]
    fn keystrokes_are_encoded_for_each_terminal() {
        use crate::transport::Sink;
        let (plain, _, plain_out) = Session::for_test(TermSize::new(80, 24));
        let (app_keys, sink, app_out) = Session::for_test(TermSize::new(80, 24));
        // A program (vim, less) turned on application cursor keys there.
        sink.feed(b"\x1b[?1h");
        let typed = [
            Keystroke::Text {
                text: "ls".into(),
                alt: false,
            },
            Keystroke::Key(Key::ArrowUp, Modifiers::NONE),
            Keystroke::Text {
                text: "b".into(),
                alt: true,
            },
            Keystroke::Key(Key::Enter, Modifiers::NONE),
            Keystroke::Bytes(vec![0x03]),
        ];
        send_keystrokes(&plain, &typed);
        send_keystrokes(&app_keys, &typed);
        assert_eq!(plain_out.take(), b"ls\x1b[A\x1bb\r\x03");
        assert_eq!(app_out.take(), b"ls\x1bOA\x1bb\r\x03");
        send_keystrokes(&plain, &[]);
        assert!(plain_out.take().is_empty());
    }

    use super::*;

    #[test]
    fn block_elements_cover_the_right_part_of_the_cell() {
        assert_eq!(block_element('█'), Some((vec![(0.0, 0.0, 1.0, 1.0)], 1.0)));
        assert_eq!(block_element('▀'), Some((vec![(0.0, 0.0, 1.0, 0.5)], 1.0)));
        assert_eq!(block_element('▄'), Some((vec![(0.0, 0.5, 1.0, 1.0)], 1.0)));
        assert_eq!(
            block_element('▁'),
            Some((vec![(0.0, 0.875, 1.0, 1.0)], 1.0))
        );
        assert_eq!(block_element('▌'), Some((vec![(0.0, 0.0, 0.5, 1.0)], 1.0)));
        assert_eq!(
            block_element('▏'),
            Some((vec![(0.0, 0.0, 0.125, 1.0)], 1.0))
        );
        assert_eq!(
            block_element('▉'),
            Some((vec![(0.0, 0.0, 0.875, 1.0)], 1.0))
        );
        assert_eq!(block_element('▒').map(|b| b.1), Some(0.5));
        assert_eq!(block_element('▟').map(|b| b.0.len()), Some(3));
        assert_eq!(block_element('a'), None);
        assert_eq!(block_element('─'), None);
    }

    /// T1.6: rendering cost doesn't grow with the scrollback. Paints a real session with 10 000
    /// lines of history at many scroll offsets (layout + tessellation). Run in release:
    /// `cargo test --release render_with_10k_scrollback -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing test, run in release"]
    fn render_with_10k_scrollback() {
        use super::super::{SessionOptions, SessionState};
        use crate::transport::local::ShellCommand;
        use alacritty_terminal::grid::Scroll;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("lines.txt");
        let text: String = (1..=10_000)
            .map(|i| {
                format!(
                    "\x1b[3{}mline {i}\x1b[0m of the scrollback test, with some text\r\n",
                    i % 8
                )
            })
            .collect();
        std::fs::write(&file, text).unwrap();
        let cmd = ShellCommand::new("cmd.exe")
            .arg("/c")
            .arg(format!("type {}", file.display()));
        let mut session = Session::spawn_local(
            &cmd,
            "cmd",
            SessionOptions {
                size: TermSize::new(120, 40),
                scrollback: 10_000,
                osc52_clipboard: false,
                repaint: None,
            },
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while !matches!(session.state, SessionState::Exited(_)) && Instant::now() < deadline {
            session.poll_events();
            std::thread::sleep(Duration::from_millis(50));
        }
        let history = session.term.lock().grid().history_size();
        assert!(history >= 9_900, "history {history}");

        let ctx = egui::Context::default();
        let mut fonts = FontDefinitions::default();
        install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        let theme = Theme::glass_dark();
        let scheme = ColorScheme::DEFAULT_DARK;
        let mut view = TerminalView::new(14.0);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 760.0));
        let mut frame = |session: &mut Session| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                view.show(ui, screen, session, &theme, &scheme, true);
            });
            out.textures_delta.clear();
            ctx.tessellate(out.shapes, out.pixels_per_point)
        };
        // Warm up (font atlas, glyph cache).
        for _ in 0..5 {
            frame(&mut session);
        }
        let mut times = Vec::new();
        for step in 0..200 {
            session
                .term
                .lock()
                .scroll_display(Scroll::Delta(if step < 100 { 97 } else { -97 }));
            let t = Instant::now();
            let prims = frame(&mut session);
            times.push(t.elapsed());
            assert!(!prims.is_empty());
        }
        times.sort();
        let median = times[times.len() / 2];
        let worst = *times.last().unwrap();
        println!("render with {history} lines of history: median {median:?}, worst {worst:?}");
        assert!(median < Duration::from_millis(8), "median {median:?}");
    }

    /// T1.6: the widget's pointer path, frame by frame through egui: clicks are only reported
    /// when the program asked for mouse events, the wheel scrolls the scrollback / sends wheel
    /// buttons / sends arrow keys depending on the mode, and Shift bypasses mouse reporting.
    #[test]
    fn pointer_events_follow_the_terminal_modes() {
        use crate::transport::Sink;
        use egui::{MouseWheelSource, MouseWheelUnit, PointerButton, TouchPhase};

        let (mut s, sink, written) = Session::for_test(TermSize::new(80, 24));
        let ctx = egui::Context::default();
        let mut fonts = FontDefinitions::default();
        install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        let (theme, scheme) = (Theme::glass_dark(), ColorScheme::DEFAULT_DARK);
        let mut view = TerminalView::new(14.0);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        let mut frame = |s: &mut Session, events: Vec<Event>| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                view.show(ui, screen, s, &theme, &scheme, true);
            });
            out.textures_delta.clear();
        };
        frame(&mut s, vec![]);
        let m = TerminalView::new(14.0).metrics(&ctx);
        let cell = |col: usize, row: usize| {
            Pos2::new(
                PADDING + (col as f32 + 0.5) * m.width,
                PADDING + (row as f32 + 0.5) * m.height,
            )
        };
        let press = |p: Pos2, pressed: bool, modifiers: Modifiers| Event::PointerButton {
            pos: p,
            button: PointerButton::Primary,
            pressed,
            modifiers,
        };
        let wheel = |notches: f32, modifiers: Modifiers| Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: Vec2::new(0.0, notches),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers,
        };
        let offset = |s: &Session| s.term.lock().grid().display_offset();
        let (p, q) = (cell(4, 9), cell(7, 9));
        let none = Modifiers::NONE;

        // Plain shell: clicks stay local, the wheel scrolls the scrollback (3 lines a notch).
        for i in 0..100 {
            sink.feed(format!("line {i}\r\n").as_bytes());
        }
        written.take();
        frame(&mut s, vec![Event::PointerMoved(p), press(p, true, none)]);
        frame(&mut s, vec![press(p, false, none)]);
        assert!(written.take().is_empty());
        frame(&mut s, vec![wheel(2.0, none)]);
        assert_eq!(offset(&s), 6);
        frame(&mut s, vec![wheel(-1.0, none)]);
        assert_eq!(offset(&s), 3);
        s.send_input(b"x"); // typing jumps back to the newest output
        assert_eq!(offset(&s), 0);
        written.take();

        // Mouse reporting (1002 drag + 1006 SGR): press, drag, release and wheel are reported.
        sink.feed(b"\x1b[?1002h\x1b[?1006h");
        frame(&mut s, vec![Event::PointerMoved(p), press(p, true, none)]);
        assert_eq!(written.take(), b"\x1b[<0;5;10M");
        frame(&mut s, vec![Event::PointerMoved(q)]);
        assert_eq!(written.take(), b"\x1b[<32;8;10M");
        frame(&mut s, vec![press(q, false, none)]);
        assert_eq!(written.take(), b"\x1b[<0;8;10m");
        frame(&mut s, vec![Event::PointerMoved(p), wheel(1.0, none)]);
        assert_eq!(written.take(), b"\x1b[<64;5;10M".repeat(3));
        assert_eq!(offset(&s), 0);
        // Shift bypasses reporting: no click report, and Shift+wheel scrolls the scrollback.
        frame(&mut s, vec![press(p, true, Modifiers::SHIFT)]);
        frame(&mut s, vec![press(p, false, Modifiers::SHIFT)]);
        frame(&mut s, vec![wheel(1.0, Modifiers::SHIFT)]);
        assert!(written.take().is_empty());
        assert_eq!(offset(&s), 3);

        // Alternate screen without mouse reporting (less, man): the wheel sends arrow keys.
        sink.feed(b"\x1b[?1002l\x1b[?1006l\x1b[?1049h");
        frame(&mut s, vec![wheel(-1.0, none)]);
        assert_eq!(written.take(), b"\x1b[B".repeat(3));
    }

    /// T1.7: drag / double-click / triple-click select, the selection stays on its text while
    /// the view scrolls and new output arrives, copies have no trailing padding, Ctrl+C copies
    /// only when something is selected, and multi-line pastes without bracketed paste wait for
    /// a confirmation.
    #[test]
    fn selection_copy_and_paste() {
        use crate::transport::Sink;
        use egui::{MouseWheelSource, MouseWheelUnit, OutputCommand, PointerButton, TouchPhase};

        let (mut s, sink, written) = Session::for_test(TermSize::new(80, 24));
        let ctx = egui::Context::default();
        let mut fonts = FontDefinitions::default();
        install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        let (theme, scheme) = (Theme::glass_dark(), ColorScheme::DEFAULT_DARK);
        let mut view = TerminalView::new(14.0);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        let copied = std::cell::RefCell::new(Vec::new());
        let opened = std::cell::RefCell::new(Vec::new());
        // The app's shortcuts run first, as in the app (Ctrl+Shift+C / Ctrl+Shift+V).
        let (keymap, _) = crate::keymap::Keymap::from_settings(&Default::default());
        let mut frame = |s: &mut Session, mut events: Vec<Event>, modifiers: Modifiers| {
            events.insert(0, Event::ModifiersChanged(modifiers));
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                for action in keymap.take(ui.ctx()) {
                    if action == crate::keymap::Action::Copy {
                        copy_selection(ui.ctx(), s, false);
                    }
                }
                view.show(ui, screen, s, &theme, &scheme, true);
            });
            out.textures_delta.clear();
            for c in out.platform_output.commands {
                match c {
                    OutputCommand::CopyText(t) => copied.borrow_mut().push(t),
                    OutputCommand::OpenUrl(u) => opened.borrow_mut().push(u.url),
                    _ => {}
                }
            }
        };
        let m = TerminalView::new(14.0).metrics(&ctx);
        let cell = |col: usize, row: usize| {
            Pos2::new(
                PADDING + (col as f32 + 0.3) * m.width, // left half of the cell
                PADDING + (row as f32 + 0.5) * m.height,
            )
        };
        let button = |p: Pos2, pressed: bool| Event::PointerButton {
            pos: p,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let none = Modifiers::NONE;
        let selected = |s: &Session| selection::text(&s.term.lock());

        for i in 0..40 {
            sink.feed(format!("line {i:02} alpha beta   \r\n").as_bytes());
        }
        frame(&mut s, vec![], none);
        // The screen shows the last lines, then the empty line after the final newline.
        let first = 41 - usize::from(s.size().rows);
        let sel = format!("alpha beta\nline {:02} alpha beta", first + 1);

        // Drag from `alpha` on row 0 to past the end of row 1: no trailing spaces in the copy.
        frame(
            &mut s,
            vec![Event::PointerMoved(cell(8, 0)), button(cell(8, 0), true)],
            none,
        );
        frame(&mut s, vec![Event::PointerMoved(cell(60, 1))], none);
        frame(&mut s, vec![button(cell(60, 1), false)], none);
        assert_eq!(selected(&s).as_deref(), Some(sel.as_str()));

        // The selection stays on the same text while the view scrolls back and forth...
        let wheel = |notches: f32| Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: Vec2::new(0.0, notches),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers: none,
        };
        frame(
            &mut s,
            vec![Event::PointerMoved(cell(5, 5)), wheel(3.0)],
            none,
        );
        assert_eq!(s.term.lock().grid().display_offset(), 9);
        assert_eq!(selected(&s).as_deref(), Some(sel.as_str()));
        frame(&mut s, vec![wheel(-3.0)], none);
        // ...and while new output pushes it up into the scrollback.
        sink.feed(b"more output\r\nand more\r\n");
        frame(&mut s, vec![], none);
        assert_eq!(selected(&s).as_deref(), Some(sel.as_str()));

        // Ctrl+C with a selection copies it (and deselects) instead of interrupting.
        written.take();
        frame(&mut s, vec![Event::Copy], Modifiers::CTRL);
        assert_eq!(copied.borrow_mut().pop().as_deref(), Some(sel.as_str()));
        assert!(written.take().is_empty());
        assert_eq!(selected(&s), None);
        // Without one, it's the interrupt character.
        frame(&mut s, vec![Event::Copy], Modifiers::CTRL);
        assert_eq!(written.take(), b"\x03");

        // Double click selects a word, a third click the whole line.
        let p = cell(15, 3); // `beta` on row 3
        frame(
            &mut s,
            vec![Event::PointerMoved(p), button(p, true), button(p, false)],
            none,
        );
        frame(&mut s, vec![button(p, true), button(p, false)], none);
        assert_eq!(selected(&s).as_deref(), Some("beta"));
        frame(&mut s, vec![button(p, true), button(p, false)], none);
        let line = selected(&s).unwrap();
        assert!(
            line.starts_with("line ") && line.trim_end().ends_with("alpha beta"),
            "{line:?}"
        );
        // Ctrl+Shift+C copies and keeps the selection.
        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        let key_c = Event::Key {
            key: Key::C,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: ctrl_shift,
        };
        frame(&mut s, vec![key_c], ctrl_shift);
        assert_eq!(copied.borrow_mut().pop(), Some(line));
        assert!(selected(&s).is_some());
        assert!(written.take().is_empty());

        // Multi-line paste without bracketed paste waits for a confirmation; Enter pastes.
        frame(&mut s, vec![Event::Paste("echo a\necho b".into())], none);
        assert!(written.take().is_empty());
        let enter = Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: none,
        };
        frame(&mut s, vec![enter.clone()], none);
        assert_eq!(written.take(), b"echo a\recho b");
        // Single lines paste at once; Esc cancels a pending paste.
        frame(&mut s, vec![], none);
        frame(&mut s, vec![Event::Paste("one line".into())], none);
        assert_eq!(written.take(), b"one line");
        frame(
            &mut s,
            vec![Event::Paste("rm -rf a\nrm -rf b".into())],
            none,
        );
        let esc = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: none,
        };
        frame(&mut s, vec![esc], none);
        frame(&mut s, vec![enter], none);
        assert_eq!(written.take(), b"\r", "cancelled paste must not be sent");
        // With bracketed paste on, no question: the program handles it.
        sink.feed(b"\x1b[?2004h");
        frame(&mut s, vec![Event::Paste("a\nb".into())], none);
        assert_eq!(written.take(), b"\x1b[200~a\rb\x1b[201~");

        // Ctrl+click on a URL opens it; a plain click doesn't.
        sink.feed(b"\x1b[2J\x1b[Hsee https://example.com/t17 here");
        let url = cell(10, 0);
        let ctrl_click = |pressed| Event::PointerButton {
            pos: url,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::CTRL,
        };
        frame(
            &mut s,
            vec![
                Event::PointerMoved(url),
                button(url, true),
                button(url, false),
            ],
            none,
        );
        assert!(opened.borrow().is_empty());
        frame(
            &mut s,
            vec![ctrl_click(true), ctrl_click(false)],
            Modifiers::CTRL,
        );
        assert_eq!(*opened.borrow(), ["https://example.com/t17"]);
    }
}
