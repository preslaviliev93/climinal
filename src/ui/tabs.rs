//! The tab bar inside the title bar. Each tab is a glass pill with an icon, a title, a bell
//! indicator and a state dot. It has a close button and can be dragged to reorder.
//! Middle-click closes, double-click renames, and right-click opens a menu. When the tabs don't
//! fit, they shrink to a minimum width and the bar scrolls (wheel or arrows), keeping the active
//! tab in view.
//!
//! The bar only draws and reports [`TabAction`]s; the app applies them to the workspace.

use eframe::egui::{
    self, Align2, Color32, CursorIcon, Event, Key, Pos2, Rect, Sense, Stroke, StrokeKind, TextEdit,
    Vec2, text::LayoutJob,
};
use egui_phosphor::regular as icons;

use super::motion;
use super::theme::Theme;
use crate::workspace::{Side, TabState};

pub const TAB_HEIGHT: f32 = 30.0;
const MIN_TAB: f32 = 110.0;
const MAX_TAB: f32 = 210.0;
const GAP: f32 = 4.0;
const PLUS_W: f32 = 30.0;
/// The "⌄" next to "+" that lists the installed shells.
const CARET_W: f32 = 18.0;
const ARROW_W: f32 = 20.0;
const HOVER_ANIM_SECS: f32 = 0.12;
/// The activity dot: its radius and the gap after the title.
pub const ACTIVITY_R: f32 = 2.5;
const ACTIVITY_GAP: f32 = 8.0;
/// The tooltip line of an unencrypted (Telnet) tab.
pub const UNENCRYPTED: &str =
    "Not encrypted (Telnet): anyone on the network can read what you type, passwords included.";

/// One tab as the bar shows it.
pub struct TabView<'a> {
    /// Stable id (survives reordering).
    pub id: u64,
    pub icon: &'a str,
    /// A bookmark's tint for the icon (None: the text colour).
    pub icon_color: Option<Color32>,
    /// A bookmark's custom image, drawn instead of `icon`.
    pub image: Option<egui::TextureId>,
    /// A bookmark's tab colour (T11.8): a mark along the top and a tint.
    pub color: Option<Color32>,
    pub title: &'a str,
    /// The connection is not encrypted (Telnet): a warning badge on the icon.
    pub unencrypted: bool,
    pub bell: bool,
    /// A pane printed output while the tab was in the background: a dot after the title.
    pub activity: bool,
    pub state: TabState,
}

/// A shell in the "+" menu.
pub struct ShellEntry<'a> {
    pub icon: &'a str,
    pub name: &'a str,
    /// The `default_shell`, which "+" opens.
    pub default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabAction {
    Select(usize),
    Close(usize),
    CloseOthers(usize),
    Duplicate(usize),
    /// New title; empty = back to the program's title.
    Rename(usize, String),
    Move {
        from: usize,
        to: usize,
    },
    /// "+": the default shell.
    New,
    /// A shell picked from the "⌄" menu (index into the entries).
    NewShell(usize),
    /// The shell menu was opened: a good moment to look for newly installed shells.
    ShellMenuOpened,
    /// Save what the tab is connected to as a bookmark.
    SaveAsBookmark(usize),
    /// Split the tab's focused pane, the copy on that side.
    Split(usize, Side),
}

/// Kept between frames in egui's temp data.
#[derive(Clone, Default)]
struct BarState {
    scroll: f32,
    /// Tab being renamed and the text typed so far.
    renaming: Option<(u64, String)>,
    /// The rename field must take the keyboard on its first frame.
    focus_rename: bool,
    /// Last active tab, to scroll a newly activated tab into view once.
    last_active: Option<u64>,
    /// The bar has been drawn: tabs that come later grow in (the first set doesn't).
    drawn: bool,
}

/// Lays out and draws the bar in `rect`. `active` indexes `tabs`; `shells` is `None` while
/// they're still being detected.
pub fn show(
    ui: &mut egui::Ui,
    rect: Rect,
    tabs: &[TabView<'_>],
    active: Option<usize>,
    shells: Option<&[ShellEntry<'_>]>,
    theme: &Theme,
) -> Vec<TabAction> {
    let bar_id = egui::Id::unique("climinal-tab-bar");
    let mut st: BarState = ui.ctx().data(|d| d.get_temp(bar_id)).unwrap_or_default();
    let mut actions = Vec::new();
    let y = rect.center().y - TAB_HEIGHT / 2.0;

    // Widths: share the space, between MIN_TAB and MAX_TAB; scroll when even MIN_TAB won't fit.
    let n = tabs.len();
    let room = (rect.width() - PLUS_W - CARET_W - GAP).max(0.0);
    let tab_w = if n == 0 {
        MAX_TAB
    } else {
        (room / n as f32 - GAP).clamp(MIN_TAB, MAX_TAB)
    };
    let step = tab_w + GAP;
    let total = n as f32 * step;
    let overflow = total > room + 0.5;
    let strip = if overflow {
        Rect::from_min_max(
            Pos2::new(rect.left() + ARROW_W, rect.top()),
            Pos2::new(
                rect.right() - PLUS_W - CARET_W - GAP - ARROW_W,
                rect.bottom(),
            ),
        )
    } else {
        Rect::from_min_max(rect.min, Pos2::new(rect.left() + total, rect.bottom()))
    };
    let max_scroll = (total - strip.width()).max(0.0);

    // A newly active tab scrolls into view.
    let active_id = active.and_then(|i| tabs.get(i)).map(|t| t.id);
    if active_id != st.last_active {
        if let Some(i) = active {
            let left = i as f32 * step;
            if left < st.scroll {
                st.scroll = left;
            } else if left + tab_w > st.scroll + strip.width() {
                st.scroll = left + tab_w - strip.width();
            }
        }
        st.last_active = active_id;
    }
    // The wheel over the bar scrolls it.
    if overflow && ui.rect_contains_pointer(rect) {
        let delta: f32 = ui.input(|i| {
            i.events
                .iter()
                .map(|e| match e {
                    Event::MouseWheel { delta, unit, .. } => {
                        let d = if delta.x != 0.0 { delta.x } else { delta.y };
                        match unit {
                            egui::MouseWheelUnit::Point => d,
                            _ => d * 40.0,
                        }
                    }
                    _ => 0.0,
                })
                .sum()
        });
        st.scroll -= delta;
    }
    st.scroll = st.scroll.clamp(0.0, max_scroll);

    let painter = ui.painter_at(strip.expand2(Vec2::new(0.0, 2.0)));
    let dragged = tabs
        .iter()
        .position(|t| ui.ctx().is_being_dragged(tab_id(t.id)));
    // A tab that appears grows to its width; the ones there when the bar first draws don't.
    let grown: Vec<f32> = tabs
        .iter()
        .map(|t| {
            let id = tab_id(t.id).with("appear");
            if st.drawn {
                motion::appear(ui.ctx(), id, motion::SECS)
            } else {
                motion::settle(ui.ctx(), id);
                1.0
            }
        })
        .collect();
    st.drawn = true;
    let mut left = strip.left() - st.scroll;
    for (i, tab) in tabs.iter().enumerate() {
        let w = tab_w * grown[i];
        let r = Rect::from_min_size(Pos2::new(left, y), Vec2::new(w, TAB_HEIGHT));
        left += w + GAP;
        let visible = r.intersect(strip);
        if visible.width() <= 1.0 {
            continue;
        }
        let resp = ui.interact(visible, tab_id(tab.id), Sense::click_and_drag());
        let is_active = active == Some(i);
        let renaming = st.renaming.as_ref().is_some_and(|(id, _)| *id == tab.id);

        // Close button: on the active tab and on hover. Registered after the tab so it wins.
        let close_r =
            Rect::from_center_size(Pos2::new(r.right() - 15.0, r.center().y), Vec2::splat(20.0));
        let show_close = !renaming
            && (is_active || resp.hovered() || ui.rect_contains_pointer(close_r))
            && strip.contains_rect(close_r);
        let close = show_close.then(|| {
            ui.interact(
                close_r,
                egui::Id::unique(("climinal-tab-close", tab.id)),
                Sense::click(),
            )
        });

        if close.as_ref().is_some_and(|c| c.clicked()) || resp.middle_clicked() {
            actions.push(TabAction::Close(i));
        } else if resp.double_clicked() {
            st.renaming = Some((tab.id, tab.title.to_owned()));
            st.focus_rename = true;
        } else if resp.clicked() || resp.drag_started() {
            actions.push(TabAction::Select(i));
        }
        // Live reordering: the dragged tab swaps places as the pointer crosses a neighbour.
        if resp.dragged()
            && let Some(p) = ui.ctx().pointer_interact_pos()
        {
            let slot = ((p.x - strip.left() + st.scroll) / step).floor();
            let to = (slot.max(0.0) as usize).min(n - 1);
            if to != i {
                actions.push(TabAction::Move { from: i, to });
            }
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        resp.context_menu(|ui| {
            ui.set_min_width(160.0);
            if ui.button("Rename").clicked() {
                st.renaming = Some((tab.id, tab.title.to_owned()));
                st.focus_rename = true;
            }
            if ui.button("Open again").clicked() {
                actions.push(TabAction::Duplicate(i));
            }
            if ui.button("Split right").clicked() {
                actions.push(TabAction::Split(i, Side::Right));
            }
            if ui.button("Split down").clicked() {
                actions.push(TabAction::Split(i, Side::Down));
            }
            if ui.button("Save as bookmark").clicked() {
                actions.push(TabAction::SaveAsBookmark(i));
            }
            ui.separator();
            if ui.button("Close").clicked() {
                actions.push(TabAction::Close(i));
            }
            if ui
                .add_enabled(n > 1, egui::Button::new("Close others"))
                .clicked()
            {
                actions.push(TabAction::CloseOthers(i));
            }
        });

        let hover = crate::ui::motion::animate(
            ui.ctx(),
            resp.id,
            resp.hovered() || is_active,
            HOVER_ANIM_SECS,
        );
        paint_tab(
            ui,
            &painter,
            r,
            tab,
            TabLook {
                active: is_active,
                hover,
                dragged: dragged == Some(i),
                close_hovered: close.as_ref().is_some_and(|c| c.hovered()),
                show_close,
                renaming,
            },
            theme,
        );

        if renaming {
            rename_field(ui, r, tab, i, &mut st, &mut actions);
        } else if !resp.dragged() {
            if tab.unencrypted {
                resp.on_hover_text(format!("{}\n{UNENCRYPTED}", tab.title));
            } else {
                resp.on_hover_text(tab.title);
            }
        }
    }

    // Scroll arrows when the tabs overflow.
    if overflow {
        let arrow = |ui: &mut egui::Ui, r: Rect, icon: &str, id: &str, enabled: bool| {
            let resp = ui.interact(
                r,
                egui::Id::unique(("climinal-tab-arrow", id)),
                Sense::click(),
            );
            let color = if !enabled {
                theme.text_faint.color().gamma_multiply(0.5)
            } else if resp.hovered() {
                theme.text.color()
            } else {
                theme.text_dim.color()
            };
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                icon,
                theme.icon_font(theme.size.icon),
                color,
            );
            enabled && resp.clicked()
        };
        let lr = Rect::from_min_size(Pos2::new(rect.left(), y), Vec2::new(ARROW_W, TAB_HEIGHT));
        let rr = Rect::from_min_size(Pos2::new(strip.right(), y), Vec2::new(ARROW_W, TAB_HEIGHT));
        if arrow(ui, lr, icons::CARET_LEFT, "left", st.scroll > 0.0) {
            st.scroll = (st.scroll - step).max(0.0);
        }
        if arrow(ui, rr, icons::CARET_RIGHT, "right", st.scroll < max_scroll) {
            st.scroll = (st.scroll + step).min(max_scroll);
        }
    }

    // New tab, right after the tabs (or at the end of the bar when they overflow).
    let plus_left = if overflow {
        rect.right() - PLUS_W - CARET_W
    } else {
        strip.right() + GAP
    };
    let plus = Rect::from_min_size(
        Pos2::new(plus_left, rect.center().y - PLUS_W / 2.0),
        Vec2::splat(PLUS_W),
    );
    let resp = ui.interact(plus, egui::Id::unique("climinal-tab-new"), Sense::click());
    let hover = crate::ui::motion::animate(ui.ctx(), resp.id, resp.hovered(), HOVER_ANIM_SECS);
    ui.painter().rect_filled(
        plus.shrink(2.0),
        theme.widget_radius(),
        Color32::TRANSPARENT.lerp_to_gamma(theme.widget_hover.color(), hover),
    );
    ui.painter().text(
        plus.center(),
        Align2::CENTER_CENTER,
        icons::PLUS,
        theme.icon_font(theme.size.icon_medium),
        theme
            .text_dim
            .color()
            .lerp_to_gamma(theme.text.color(), hover),
    );
    let menu_on_plus = egui::Popup::context_menu(&resp);
    let resp_secondary = resp.secondary_clicked();
    if resp.on_hover_text("New tab").clicked() {
        actions.push(TabAction::New);
    }
    let caret = Rect::from_min_size(
        Pos2::new(plus.right(), plus.top()),
        Vec2::new(CARET_W, PLUS_W),
    );
    let caret_resp = ui.interact(
        caret,
        egui::Id::unique("climinal-tab-shells"),
        Sense::click(),
    );
    // A control, like "+": text_dim keeps it legible (text_faint is under 3:1 on glass).
    let caret_color = if caret_resp.hovered() {
        theme.text.color()
    } else {
        theme.text_dim.color()
    };
    ui.painter().text(
        caret.center(),
        Align2::CENTER_CENTER,
        icons::CARET_DOWN,
        theme.icon_font(theme.size.icon_small),
        caret_color,
    );
    let caret_resp = caret_resp.on_hover_text("Open a shell");
    if caret_resp.clicked() || resp_secondary {
        actions.push(TabAction::ShellMenuOpened);
    }
    let shell_menu = |ui: &mut egui::Ui, actions: &mut Vec<TabAction>| {
        ui.set_min_width(230.0);
        match shells {
            None => {
                ui.add_enabled(false, egui::Label::new("Looking for shells…"));
            }
            Some([]) => {
                ui.add_enabled(false, egui::Label::new("No shells found"));
            }
            Some(list) => {
                for (i, shell) in list.iter().enumerate() {
                    let mut button = egui::Button::new(format!("{}   {}", shell.icon, shell.name));
                    if shell.default {
                        button = button.shortcut_text("default");
                    }
                    if ui.add(button).clicked() {
                        actions.push(TabAction::NewShell(i));
                    }
                }
            }
        }
    };
    egui::Popup::menu(&caret_resp).show(|ui| shell_menu(ui, &mut actions));
    menu_on_plus.show(|ui| shell_menu(ui, &mut actions));

    ui.ctx().data_mut(|d| d.insert_temp(bar_id, st));
    actions
}

/// The egui id of a tab (also its drag id).
pub fn tab_id(id: u64) -> egui::Id {
    egui::Id::unique(("climinal-tab", id))
}

struct TabLook {
    active: bool,
    hover: f32,
    dragged: bool,
    close_hovered: bool,
    show_close: bool,
    renaming: bool,
}

fn paint_tab(
    ui: &egui::Ui,
    p: &egui::Painter,
    r: Rect,
    tab: &TabView<'_>,
    look: TabLook,
    theme: &Theme,
) {
    let radius = theme.widget_radius();
    let fill = if look.dragged {
        theme.widget_active.color()
    } else if look.active {
        theme.widget_hover.color()
    } else {
        Color32::TRANSPARENT.lerp_to_gamma(theme.widget_fill.color(), look.hover)
    };
    p.rect_filled(r, radius, fill);
    if let Some(c) = tab.color {
        let alpha = if look.active { 0.22 } else { 0.12 };
        p.rect_filled(r, radius, c.gamma_multiply(alpha));
        let inset = f32::from(theme.radius_widget);
        let mark = Rect::from_min_max(
            Pos2::new(r.left() + inset, r.top() + 1.0),
            Pos2::new(r.right() - inset, r.top() + 3.0),
        );
        p.rect_filled(mark, 1.0, c);
    }
    if look.active || look.dragged {
        p.rect_stroke(
            r,
            radius,
            Stroke::new(1.0, theme.widget_rim.color()),
            StrokeKind::Inside,
        );
        let inset = f32::from(theme.radius_widget);
        p.line_segment(
            [
                Pos2::new(r.left() + inset, r.top() + 0.5),
                Pos2::new(r.right() - inset, r.top() + 0.5),
            ],
            Stroke::new(1.0, theme.panel_highlight.color()),
        );
    }
    if look.active {
        // The accent mark runs the tab's full width, inside its rounded corners.
        let inset = f32::from(theme.radius_widget);
        let underline = Rect::from_center_size(
            Pos2::new(r.center().x, r.bottom() - 2.0),
            Vec2::new((r.width() - 2.0 * inset).max(0.0), 2.0),
        );
        p.rect_filled(underline, 1.0, theme.accent.color());
    }

    // Icon (a ringing bell while the tab has an unseen bell), with the state dot as a badge.
    let exited = matches!(tab.state, TabState::Exited | TabState::Error);
    let text_color = if exited {
        theme.text_faint.color()
    } else if look.active {
        theme.text.color()
    } else {
        theme.text_dim.color()
    };
    let icon_c = Pos2::new(r.left() + 20.0, r.center().y);
    if tab.bell {
        p.text(
            icon_c,
            Align2::CENTER_CENTER,
            icons::BELL_RINGING,
            theme.icon_font(theme.size.icon_medium),
            theme.warning.color(),
        );
    } else if let Some(image) = tab.image {
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let tint = if exited {
            Color32::WHITE.gamma_multiply(0.5)
        } else {
            Color32::WHITE
        };
        p.image(
            image,
            Rect::from_center_size(icon_c, Vec2::splat(theme.size.icon_medium)),
            uv,
            tint,
        );
    } else {
        let color = match tab.icon_color {
            Some(c) if exited => c.gamma_multiply(0.5),
            Some(c) => c,
            None => text_color,
        };
        p.text(
            icon_c,
            Align2::CENTER_CENTER,
            tab.icon,
            theme.icon_font(theme.size.icon_medium),
            color,
        );
    }
    let dot = match tab.state {
        TabState::Running => None,
        TabState::Connecting => Some(theme.warning.color()),
        TabState::Disconnected => Some(theme.danger.color()),
        TabState::Exited => Some(theme.text_faint.color()),
        TabState::Error => Some(theme.danger.color()),
    };
    if tab.unencrypted {
        // An open padlock on the icon's lower left; the state dot keeps the right.
        let c = icon_c + Vec2::new(-6.0, 5.0);
        p.circle_filled(
            c,
            5.0,
            fill.to_opaque().lerp_to_gamma(theme.window_bg.color(), 0.5),
        );
        p.text(
            c,
            Align2::CENTER_CENTER,
            icons::LOCK_SIMPLE_OPEN,
            theme.icon_font(theme.size.icon_tiny),
            theme.warning.color(),
        );
    }
    if let Some(color) = dot {
        let c = icon_c + Vec2::new(6.0, 6.0);
        p.circle_filled(
            c,
            3.5,
            fill.to_opaque().lerp_to_gamma(theme.window_bg.color(), 0.5),
        );
        p.circle_filled(c, 2.5, color);
    }

    if !look.renaming {
        let right = if look.show_close { 30.0 } else { 10.0 };
        let max_w = (r.width() - 34.0 - right).max(8.0);
        let mut job = LayoutJob::single_section(
            if exited {
                format!("{} (exited)", tab.title)
            } else {
                tab.title.to_owned()
            },
            egui::TextFormat::simple(theme.body_font(), text_color),
        );
        job.wrap = egui::text::TextWrapping {
            max_width: max_w,
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        };
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        let title_w = galley.size().x;
        p.galley(
            Pos2::new(r.left() + 34.0, r.center().y - galley.size().y / 2.0),
            galley,
            text_color,
        );
        if tab.activity && !tab.bell {
            // New output while the tab was in the background.
            let x = r.left() + 34.0 + title_w + ACTIVITY_GAP;
            if x + ACTIVITY_R < r.right() - right + 6.0 {
                p.circle_filled(Pos2::new(x, r.center().y), ACTIVITY_R, theme.accent_fg());
            }
        }
    }

    if look.show_close {
        let c = Pos2::new(r.right() - 15.0, r.center().y);
        if look.close_hovered {
            p.circle_filled(c, 9.0, theme.widget_active.color());
        }
        let color = if look.close_hovered {
            theme.text.color()
        } else {
            theme.text_dim.color()
        };
        p.text(
            c,
            Align2::CENTER_CENTER,
            icons::X,
            theme.icon_font(theme.size.icon_small),
            color,
        );
    }
}

/// Inline rename: Enter or clicking elsewhere commits, Esc cancels.
fn rename_field(
    ui: &mut egui::Ui,
    r: Rect,
    tab: &TabView<'_>,
    index: usize,
    st: &mut BarState,
    actions: &mut Vec<TabAction>,
) {
    let Some((_, text)) = st.renaming.as_mut() else {
        return;
    };
    let field = Rect::from_min_max(
        Pos2::new(r.left() + 32.0, r.top() + 4.0),
        Pos2::new(r.right() - 8.0, r.bottom() - 4.0),
    );
    let edit = ui.put(
        field,
        TextEdit::singleline(text)
            .id(egui::Id::unique(("climinal-tab-rename", tab.id)))
            .font(egui::TextStyle::Body)
            .margin(Vec2::new(4.0, 2.0)),
    );
    if st.focus_rename {
        // Start with the whole title selected, so typing replaces it.
        edit.request_focus();
        let mut state = egui::text_edit::TextEditState::load(ui.ctx(), edit.id).unwrap_or_default();
        let all = egui::text_selection::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(text.chars().count()),
        );
        state.cursor.set_char_range(Some(all));
        state.store(ui.ctx(), edit.id);
        st.focus_rename = false;
        return;
    }
    let cancel = ui.input(|i| i.key_pressed(Key::Escape));
    if cancel {
        st.renaming = None;
    } else if edit.lost_focus() {
        actions.push(TabAction::Rename(index, text.trim().to_owned()));
        st.renaming = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Modifiers, PointerButton, RawInput};

    struct Harness {
        ctx: egui::Context,
        theme: Theme,
        rect: Rect,
    }

    impl Harness {
        fn new(width: f32) -> Self {
            let ctx = egui::Context::default();
            let mut fonts = egui::FontDefinitions::default();
            egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
            ctx.set_fonts(fonts);
            // The tests click where a tab will be; a tab growing in would move that.
            motion::set_off(&ctx, true);
            Self {
                ctx,
                theme: Theme::glass_dark(),
                rect: Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(width, 40.0)),
            }
        }

        fn frame(&self, tabs: &[TabView<'_>], active: usize, events: Vec<Event>) -> Vec<TabAction> {
            let mut actions = Vec::new();
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(2000.0, 300.0))),
                events,
                ..Default::default()
            };
            let mut out = self.ctx.run_ui(input, |ui| {
                actions = show(ui, self.rect, tabs, Some(active), Some(&[]), &self.theme);
            });
            out.textures_delta.clear();
            actions
        }
    }

    fn views(titles: &[String]) -> Vec<TabView<'_>> {
        titles
            .iter()
            .enumerate()
            .map(|(i, t)| TabView {
                id: i as u64 + 100,
                icon: icons::TERMINAL,
                icon_color: None,
                color: None,
                image: None,
                title: t,
                unencrypted: false,
                bell: false,
                activity: false,
                state: TabState::Running,
            })
            .collect()
    }

    fn click(pos: Pos2, button: PointerButton) -> Vec<Event> {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos,
                button,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ]
    }

    /// Centre of tab `i` when tabs are `w` wide and unscrolled.
    fn tab_center(i: usize, w: f32) -> Pos2 {
        Pos2::new(i as f32 * (w + GAP) + w / 2.0 - 20.0, 20.0)
    }

    /// How many open padlocks a frame paints.
    fn padlocks(h: &Harness, tabs: &[TabView<'_>]) -> usize {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(2000.0, 300.0))),
            ..Default::default()
        };
        let mut out = h.ctx.run_ui(input, |ui| {
            show(ui, h.rect, tabs, Some(0), Some(&[]), &h.theme);
        });
        out.textures_delta.clear();
        out.shapes
            .iter()
            .filter(|c| match &c.shape {
                egui::Shape::Text(t) => t.galley.text() == icons::LOCK_SIMPLE_OPEN,
                _ => false,
            })
            .count()
    }

    #[test]
    fn only_telnet_tabs_show_the_open_padlock() {
        let h = Harness::new(800.0);
        let titles = ["local".to_owned(), "switch".to_owned(), "ssh".to_owned()];
        let mut tabs = views(&titles);
        assert_eq!(padlocks(&h, &tabs), 0);
        tabs[1].unencrypted = true;
        assert_eq!(padlocks(&h, &tabs), 1);
    }

    #[test]
    fn clicks_select_close_and_open_tabs() {
        let h = Harness::new(1000.0);
        let titles: Vec<String> = (0..3).map(|i| format!("tab {i}")).collect();
        let tabs = views(&titles);
        h.frame(&tabs, 0, vec![]);
        assert_eq!(
            h.frame(
                &tabs,
                0,
                click(tab_center(2, MAX_TAB), PointerButton::Primary)
            ),
            [TabAction::Select(2)]
        );
        assert_eq!(
            h.frame(
                &tabs,
                2,
                click(tab_center(1, MAX_TAB), PointerButton::Middle)
            ),
            [TabAction::Close(1)]
        );
        // The active tab's close button.
        let x = Pos2::new(2.0 * (MAX_TAB + GAP) + MAX_TAB - 15.0, 20.0);
        h.frame(&tabs, 2, vec![Event::PointerMoved(x)]);
        assert_eq!(
            h.frame(&tabs, 2, click(x, PointerButton::Primary)),
            [TabAction::Close(2)]
        );
        // "+" sits right after the last tab.
        let plus = Pos2::new(3.0 * (MAX_TAB + GAP) + GAP + PLUS_W / 2.0, 20.0);
        assert_eq!(
            h.frame(&tabs, 2, click(plus, PointerButton::Primary)),
            [TabAction::New]
        );
    }

    #[test]
    fn dragging_a_tab_reorders_it() {
        let h = Harness::new(1000.0);
        let titles: Vec<String> = (0..4).map(|i| format!("tab {i}")).collect();
        let tabs = views(&titles);
        h.frame(&tabs, 0, vec![]);
        let start = tab_center(0, MAX_TAB);
        let press = Event::PointerButton {
            pos: start,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        };
        h.frame(&tabs, 0, vec![Event::PointerMoved(start), press]);
        let mut moves = Vec::new();
        for step in 1..=10 {
            let p = start + Vec2::new(step as f32 * 30.0, 0.0);
            moves.extend(h.frame(&tabs, 0, vec![Event::PointerMoved(p)]));
        }
        // 300 px to the right of tab 0's centre lands in slot 1.
        assert!(
            moves.contains(&TabAction::Move { from: 0, to: 1 }),
            "{moves:?}"
        );
    }

    #[test]
    fn many_tabs_shrink_then_scroll_to_the_active_one() {
        let h = Harness::new(900.0);
        // Five tabs fit at full width minus a bit: they shrink but don't overflow.
        let titles: Vec<String> = (0..5)
            .map(|i| format!("a fairly long tab title {i}"))
            .collect();
        let tabs = views(&titles);
        let w = ((900.0 - PLUS_W - CARET_W - GAP) / 5.0 - GAP).clamp(MIN_TAB, MAX_TAB);
        assert!(w < MAX_TAB);
        h.frame(&tabs, 0, vec![]);
        assert_eq!(
            h.frame(&tabs, 0, click(tab_center(4, w), PointerButton::Primary)),
            [TabAction::Select(4)]
        );

        // Twelve tabs overflow: activating the last one scrolls it into view, so a click on the
        // strip's right end hits it (and not tab 6 or 7, which would be there unscrolled).
        let titles: Vec<String> = (0..12).map(|i| format!("tab {i}")).collect();
        let tabs = views(&titles);
        h.frame(&tabs, 11, vec![]);
        h.frame(&tabs, 11, vec![]);
        let strip_right = 900.0 - PLUS_W - CARET_W - GAP - ARROW_W;
        let p = Pos2::new(strip_right - MIN_TAB / 2.0, 20.0);
        assert_eq!(
            h.frame(&tabs, 11, click(p, PointerButton::Primary)),
            [TabAction::Select(11)]
        );
        // The left arrow scrolls back towards the first tab.
        for _ in 0..12 {
            h.frame(
                &tabs,
                11,
                click(Pos2::new(ARROW_W / 2.0, 20.0), PointerButton::Primary),
            );
        }
        let first = Pos2::new(ARROW_W + MIN_TAB / 2.0 - 20.0, 20.0);
        assert_eq!(
            h.frame(&tabs, 11, click(first, PointerButton::Primary)),
            [TabAction::Select(0)]
        );
    }

    #[test]
    fn double_click_renames() {
        let h = Harness::new(1000.0);
        let titles = vec!["one".to_owned(), "two".to_owned()];
        let tabs = views(&titles);
        h.frame(&tabs, 0, vec![]);
        let p = tab_center(1, MAX_TAB);
        h.frame(&tabs, 0, click(p, PointerButton::Primary));
        h.frame(&tabs, 0, click(p, PointerButton::Primary));
        h.frame(&tabs, 0, vec![]); // the field takes focus
        // The old title starts selected, so typing replaces it.
        let mut events = vec![Event::Text("logs".into())];
        events.push(Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
        let actions = h.frame(&tabs, 0, events);
        assert_eq!(actions, [TabAction::Rename(1, "logs".into())]);
    }

    /// T2.1 acceptance: 12 real shells in a workspace; every frame switches to another tab and
    /// draws the bar plus the newly active terminal (which resizes to the panel on its first
    /// frame). `cargo test --release twelve_tabs_switch -- --ignored --nocapture`
    #[test]
    #[ignore = "timing test, run in release"]
    fn twelve_tabs_switch_instantly() {
        use crate::terminal::colors::ColorScheme;
        use crate::terminal::widget::{TerminalView, install_fonts};
        use crate::terminal::{Session, SessionOptions};
        use crate::transport::TermSize;
        use crate::transport::local::ShellCommand;
        use crate::workspace::{Origin, Pane, Tab, Workspace};
        use std::time::{Duration, Instant};

        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
        install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        let theme = Theme::glass_dark();
        let scheme = ColorScheme::DEFAULT_DARK;
        let mut view = TerminalView::new(14.0);
        let mut ws: Workspace = Workspace::default();
        for i in 0..12 {
            let cmd = ShellCommand::new("cmd.exe").arg("/k").arg(format!(
                "title shell {i} & dir /s C:\\Windows\\System32\\drivers"
            ));
            let opts = SessionOptions {
                size: TermSize::new(80, 24),
                scrollback: 10_000,
                osc52_clipboard: false,
                repaint: None,
            };
            let session = Session::spawn_local(&cmd, "cmd", opts).unwrap();
            ws.insert(
                None,
                Tab::new(Pane::new(
                    session,
                    Origin::Local(crate::transport::shells::custom(cmd, &Default::default())),
                    icons::TERMINAL,
                )),
            );
        }
        std::thread::sleep(Duration::from_secs(3));
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 700.0));
        let bar = Rect::from_min_max(Pos2::new(40.0, 0.0), Pos2::new(900.0, 40.0));
        let term = Rect::from_min_max(Pos2::new(260.0, 40.0), Pos2::new(1090.0, 690.0));
        let mut frame = |ws: &mut Workspace| {
            for tab in ws.tabs_mut() {
                tab.pane_mut().session.poll_events();
            }
            let input = RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let views: Vec<TabView<'_>> = ws
                    .tabs()
                    .iter()
                    .map(|t| TabView {
                        id: t.id.0,
                        icon: t.pane().icon,
                        icon_color: None,
                        color: None,
                        image: None,
                        title: t.title(),
                        unencrypted: false,
                        bell: t.bell,
                        activity: t.activity,
                        state: t.state(),
                    })
                    .collect();
                show(ui, bar, &views, ws.active_index(), None, &theme);
                let tab = ws.active_mut().unwrap();
                view.show(ui, term, &mut tab.pane_mut().session, &theme, &scheme, true);
            });
            out.textures_delta.clear();
            ctx.tessellate(out.shapes, out.pixels_per_point)
        };
        for _ in 0..5 {
            frame(&mut ws);
        }
        let mut times = Vec::new();
        for round in 0..5 {
            for i in 0..12 {
                ws.select((i * 5 + round) % 12);
                let t = Instant::now();
                assert!(!frame(&mut ws).is_empty());
                times.push(t.elapsed());
            }
        }
        assert!(
            ws.tabs().iter().any(|t| t.title() == "shell 3"),
            "titles come from OSC"
        );
        times.sort();
        let median = times[times.len() / 2];
        let worst = *times.last().unwrap();
        println!("switching between 12 tabs: median {median:?}, worst {worst:?} per frame");
        assert!(worst < Duration::from_millis(16), "worst {worst:?}");
    }
    /// Every shape a frame paints, flattened.
    fn shapes(h: &Harness, tabs: &[TabView<'_>], active: usize) -> Vec<egui::Shape> {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(2000.0, 300.0))),
            ..Default::default()
        };
        let mut out = h.ctx.run_ui(input, |ui| {
            show(ui, h.rect, tabs, Some(active), Some(&[]), &h.theme);
        });
        out.textures_delta.clear();
        fn walk(shape: egui::Shape, flat: &mut Vec<egui::Shape>) {
            match shape {
                egui::Shape::Vec(v) => v.into_iter().for_each(|s| walk(s, flat)),
                s => flat.push(s),
            }
        }
        let mut flat = Vec::new();
        out.shapes
            .into_iter()
            .for_each(|c| walk(c.shape, &mut flat));
        flat
    }

    #[test]
    fn the_active_mark_spans_the_tab_and_new_output_shows_a_dot() {
        let h = Harness::new(800.0);
        let titles = ["one".to_owned(), "two".to_owned()];
        let mut tabs = views(&titles);
        let painted = shapes(&h, &tabs, 0);
        let accent = h.theme.accent.color();
        let marks: Vec<Rect> = painted
            .iter()
            .filter_map(|s| match s {
                egui::Shape::Rect(r) if r.fill == accent && r.rect.height() <= 2.0 => Some(r.rect),
                _ => None,
            })
            .collect();
        assert_eq!(marks.len(), 1, "one mark, under the active tab");
        let tab = painted
            .iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r) if r.fill == h.theme.widget_hover.color() => Some(r.rect),
                _ => None,
            })
            .expect("the active tab's fill");
        let inset = f32::from(h.theme.radius_widget);
        assert!(
            (marks[0].width() - (tab.width() - 2.0 * inset)).abs() < 0.5,
            "mark {:?} under tab {tab:?}",
            marks[0]
        );
        assert!(
            (marks[0].center().x - tab.center().x).abs() < 0.5,
            "centred"
        );

        let dots = |painted: &[egui::Shape]| {
            painted
                .iter()
                .filter(|s| {
                    matches!(s, egui::Shape::Circle(c)
                        if c.radius == ACTIVITY_R && c.fill == h.theme.accent_fg())
                })
                .count()
        };
        assert_eq!(dots(&painted), 0);
        tabs[1].activity = true;
        assert_eq!(
            dots(&shapes(&h, &tabs, 0)),
            1,
            "new output in a background tab"
        );
        tabs[1].bell = true;
        assert_eq!(
            dots(&shapes(&h, &tabs, 0)),
            0,
            "the bell says more than the dot"
        );
    }
    #[test]
    fn a_new_tab_grows_in_and_the_first_set_does_not() {
        let h = Harness::new(800.0);
        motion::set_off(&h.ctx, false);
        let tab = |id: u64, title: &'static str| TabView {
            id,
            icon: icons::TERMINAL,
            icon_color: None,
            color: None,
            image: None,
            title,
            unencrypted: false,
            bell: false,
            activity: false,
            state: TabState::Running,
        };
        // Where "three"'s title is drawn says how wide the tabs before it are.
        let title_x = |tabs: &[TabView<'_>], time: f64| -> f32 {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(2000.0, 300.0))),
                time: Some(time),
                ..Default::default()
            };
            let mut out = h.ctx.run_ui(input, |ui| {
                show(ui, h.rect, tabs, Some(0), Some(&[]), &h.theme);
            });
            out.textures_delta.clear();
            out.shapes
                .iter()
                .find_map(|c| match &c.shape {
                    egui::Shape::Text(t) if t.galley.text() == "three" => Some(t.pos.x),
                    _ => None,
                })
                .expect("three is drawn")
        };
        let two = [tab(1, "one"), tab(3, "three")];
        let settled = title_x(&two, 0.0);
        assert_eq!(title_x(&two, 0.02), settled, "the first set doesn't move");
        let three = [tab(1, "one"), tab(2, "two"), tab(3, "three")];
        let mut t = 0.04;
        let mut last = title_x(&three, t);
        let full = {
            let h2 = Harness::new(800.0);
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(2000.0, 300.0))),
                ..Default::default()
            };
            let mut out = h2.ctx.run_ui(input, |ui| {
                show(ui, h2.rect, &three, Some(0), Some(&[]), &h2.theme);
            });
            out.textures_delta.clear();
            out.shapes
                .iter()
                .find_map(|c| match &c.shape {
                    egui::Shape::Text(s) if s.galley.text() == "three" => Some(s.pos.x),
                    _ => None,
                })
                .unwrap()
        };
        assert!(
            last < full - 20.0,
            "a new tab starts narrow: {last} vs {full}"
        );
        for _ in 0..60 {
            t += 0.02;
            let x = title_x(&three, t);
            assert!(x >= last - 0.01, "grows only: {x} after {last}");
            last = x;
        }
        assert!(
            (last - full).abs() < 0.5,
            "ends at full width: {last} vs {full}"
        );
    }
}
