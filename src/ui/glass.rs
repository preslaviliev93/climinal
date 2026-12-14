//! Glass components: panels, buttons and tabs drawn from [`Theme`] tokens.

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Vec2};

use super::theme::Theme;

const HOVER_ANIM_SECS: f32 = 0.12;

/// A frosted panel: soft shadow, translucent fill, rim and a specular top edge.
pub fn panel(painter: &egui::Painter, rect: Rect, theme: &Theme) {
    let r = theme.panel_radius();
    if theme.glass || theme.panel_shadow.color().a() > 0 {
        painter.add(theme.panel_shadow().as_shape(rect, r));
    }
    painter.rect_filled(rect, r, theme.panel_fill.color());
    painter.rect_stroke(
        rect,
        r,
        Stroke::new(1.0, theme.panel_rim.color()),
        StrokeKind::Inside,
    );
    specular_edge(
        painter,
        rect,
        f32::from(theme.radius_panel),
        theme.panel_highlight.color(),
    );
}

/// The glass edge of a surface that has its own fill (a terminal): the panel rim and the specular
/// top line, so it reads as the same glass as the panels around it.
pub fn edge(painter: &egui::Painter, rect: Rect, theme: &Theme) {
    let r = theme.panel_radius();
    painter.rect_stroke(
        rect,
        r,
        Stroke::new(1.0, theme.panel_rim.color()),
        StrokeKind::Inside,
    );
    specular_edge(
        painter,
        rect,
        f32::from(theme.radius_panel),
        theme.panel_highlight.color().gamma_multiply(0.6),
    );
}

/// The light-catching line along the top of a glass surface, inset from the rounded corners.
fn specular_edge(painter: &egui::Painter, rect: Rect, radius: f32, color: Color32) {
    let y = rect.top() + 0.5;
    painter.line_segment(
        [
            Pos2::new(rect.left() + radius, y),
            Pos2::new(rect.right() - radius, y),
        ],
        Stroke::new(1.0, color),
    );
}

/// Blends between two colours (premultiplied), `t` in 0..=1.
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    a.lerp_to_gamma(b, t.clamp(0.0, 1.0))
}

/// A glass button with an optional leading icon (Phosphor glyph). Hovering brightens and lifts it.
pub fn button(ui: &mut egui::Ui, icon: Option<&str>, label: &str, theme: &Theme) -> Response {
    let font = theme.body_font();
    let text = match icon {
        Some(i) if !label.is_empty() => format!("{i}  {label}"),
        Some(i) => i.to_owned(),
        None => label.to_owned(),
    };
    let galley = ui.painter().layout_no_wrap(text, font, theme.text.color());
    let size = galley.size() + Vec2::new(28.0, 14.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let hover = ui
            .ctx()
            .animate_bool_with_time(resp.id, resp.hovered(), HOVER_ANIM_SECS);
        let pressed = resp.is_pointer_button_down_on();
        let fill = if pressed {
            theme.widget_active.color()
        } else {
            mix(theme.widget_fill.color(), theme.widget_hover.color(), hover)
        };
        // Lift by up to 1 px on hover; sink when pressed.
        let lift = if pressed { 0.0 } else { -hover };
        let r = rect.translate(Vec2::new(0.0, lift));
        let p = ui.painter();
        if hover > 0.0 {
            p.add(
                egui::epaint::Shadow {
                    offset: [0, 3],
                    blur: 10,
                    spread: 0,
                    color: theme.panel_shadow.color().gamma_multiply(hover),
                }
                .as_shape(r, theme.widget_radius()),
            );
        }
        p.rect_filled(r, theme.widget_radius(), fill);
        let rim = mix(
            theme.widget_rim.color(),
            theme.accent.color().gamma_multiply(0.7),
            hover,
        );
        p.rect_stroke(
            r,
            theme.widget_radius(),
            Stroke::new(1.0, rim),
            StrokeKind::Inside,
        );
        specular_edge(
            p,
            r,
            f32::from(theme.radius_widget),
            theme.panel_highlight.color().gamma_multiply(0.6),
        );
        p.galley(r.center() - galley.size() / 2.0, galley, theme.text.color());
    }
    resp
}

/// A small square icon button (title bar, toolbars). Transparent until hovered.
pub fn icon_button(ui: &mut egui::Ui, icon: &str, tooltip: &str, theme: &Theme) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let hover = ui
            .ctx()
            .animate_bool_with_time(resp.id, resp.hovered(), HOVER_ANIM_SECS);
        let p = ui.painter();
        p.rect_filled(
            rect,
            theme.widget_radius(),
            mix(Color32::TRANSPARENT, theme.widget_hover.color(), hover),
        );
        let color = mix(theme.text_dim.color(), theme.text.color(), hover);
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            icon,
            theme.icon_font(theme.size.icon_medium),
            color,
        );
    }
    resp.on_hover_text(tooltip)
}

/// A tab: icon + title, accent underline when active, hover highlight otherwise.
pub fn tab(ui: &mut egui::Ui, icon: &str, title: &str, active: bool, theme: &Theme) -> Response {
    let font = theme.body_font();
    let color = if active { theme.text } else { theme.text_dim }.color();
    let galley = ui
        .painter()
        .layout_no_wrap(format!("{icon}  {title}"), font, color);
    let size = Vec2::new((galley.size().x + 32.0).max(120.0), 30.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let hover =
            ui.ctx()
                .animate_bool_with_time(resp.id, resp.hovered() || active, HOVER_ANIM_SECS);
        let p = ui.painter();
        let base = if active {
            theme.widget_hover.color()
        } else {
            mix(Color32::TRANSPARENT, theme.widget_fill.color(), hover)
        };
        p.rect_filled(rect, theme.widget_radius(), base);
        if active {
            p.rect_stroke(
                rect,
                theme.widget_radius(),
                Stroke::new(1.0, theme.widget_rim.color()),
                StrokeKind::Inside,
            );
            specular_edge(
                p,
                rect,
                f32::from(theme.radius_widget),
                theme.panel_highlight.color(),
            );
            let underline = Rect::from_center_size(
                Pos2::new(rect.center().x, rect.bottom() - 2.0),
                Vec2::new(rect.width() * 0.4, 2.0),
            );
            p.rect_filled(underline, 1.0, theme.accent.color());
        }
        p.galley(
            Pos2::new(rect.left() + 14.0, rect.center().y - galley.size().y / 2.0),
            galley,
            color,
        );
    }
    resp
}

/// Small label in the theme's dim colour, used for section headers.
pub fn section_label(ui: &mut egui::Ui, text: &str, theme: &Theme) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::hover());
    ui.painter().text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        text.to_uppercase(),
        theme.small_font(),
        theme.text_faint.color(),
    );
}
