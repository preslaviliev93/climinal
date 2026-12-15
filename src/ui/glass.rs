//! Glass components: panels, buttons and tabs drawn from [`Theme`] tokens.

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Vec2};

use super::theme::Theme;

const HOVER_ANIM_SECS: f32 = 0.12;

/// A frosted panel: soft shadow, translucent fill, rim and a specular top edge.
pub fn panel(painter: &egui::Painter, rect: Rect, theme: &Theme) {
    let r = theme.panel_radius();
    // No outer shadow under a glass panel: it would show through the translucent fill and grey
    // it (the mockup's panels have none). Solid panels keep theirs.
    if !theme.glass && theme.panel_shadow.color().a() > 0 {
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

/// The mockup's canvas, which the scene's layout is given in; its window sat 28 px inside it.
const SCENE_CANVAS: Vec2 = Vec2::new(1312.0, 892.0);
const SCENE_INSET: f32 = 28.0;
/// The blobs on the canvas: centre, diameter and opacity.
const SCENE_BLOBS: [(Pos2, f32, f32); 4] = [
    (Pos2::new(200.0, 180.0), 520.0, 1.0),
    (Pos2::new(1152.0, 400.0), 560.0, 1.0),
    (Pos2::new(540.0, 812.0), 480.0, 1.0),
    (Pos2::new(710.0, 370.0), 380.0, 0.8),
];
/// The blobs' CSS `blur(70px)`: the Gaussian's standard deviation.
const SCENE_BLUR: f32 = 70.0;
/// The mockup window's `backdrop-filter: saturate(170%)`.
const SCENE_SATURATE: f32 = 1.7;

/// The scene behind the glass in place of the desktop: the theme's ground with soft colour
/// blobs, laid out as in the mockup and scaled to `rect`. The glass tint goes over it.
pub fn scene(painter: &egui::Painter, rect: Rect, theme: &Theme) {
    painter.rect_filled(rect, 0.0, theme.scene_ground.color());
    let window = SCENE_CANVAS - Vec2::splat(2.0 * SCENE_INSET);
    let sx = rect.width() / window.x;
    let sy = rect.height() / window.y;
    let scale = (sx * sy).sqrt();
    let mut mesh = egui::Mesh::default();
    for ((centre, diameter, opacity), colour) in SCENE_BLOBS.iter().zip(theme.scene_blobs) {
        let centre =
            rect.min + Vec2::new((centre.x - SCENE_INSET) * sx, (centre.y - SCENE_INSET) * sy);
        let [r, g, b, own] = saturate(colour.0, SCENE_SATURATE).to_srgba_unmultiplied();
        if own == 0 {
            continue;
        }
        let opacity = opacity * f32::from(own) / 255.0;
        blob(
            &mut mesh,
            centre,
            diameter / 2.0 * scale,
            SCENE_BLUR * scale,
            |a| Color32::from_rgba_unmultiplied(r, g, b, (a * opacity * 255.0).round() as u8),
        );
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// A disc of `radius` blurred by a Gaussian of `sigma`, as rings of triangles; `colour` gives
/// the colour for a coverage from 0 to 1.
fn blob(
    mesh: &mut egui::Mesh,
    centre: Pos2,
    radius: f32,
    sigma: f32,
    colour: impl Fn(f32) -> Color32,
) {
    const RINGS: u32 = 40;
    const SEGMENTS: u32 = 72;
    let outer = radius + 3.0 * sigma;
    // The blurred edge of a disc much wider than the blur: half the complementary error function.
    let coverage = |d: f32| 0.5 * erfc((d - radius) / (sigma * std::f32::consts::SQRT_2));
    let first = mesh.vertices.len() as u32;
    mesh.colored_vertex(centre, colour(coverage(0.0)));
    for ring in 1..=RINGS {
        let d = outer * ring as f32 / RINGS as f32;
        let c = colour(coverage(d));
        for s in 0..SEGMENTS {
            let angle = std::f32::consts::TAU * s as f32 / SEGMENTS as f32;
            mesh.colored_vertex(centre + d * Vec2::angled(angle), c);
        }
    }
    let at = |ring: u32, s: u32| first + 1 + (ring - 1) * SEGMENTS + s % SEGMENTS;
    for s in 0..SEGMENTS {
        mesh.add_triangle(first, at(1, s), at(1, s + 1));
    }
    for ring in 1..RINGS {
        for s in 0..SEGMENTS {
            let (a, b) = (at(ring, s), at(ring, s + 1));
            let (c, d) = (at(ring + 1, s), at(ring + 1, s + 1));
            mesh.add_triangle(a, c, d);
            mesh.add_triangle(a, d, b);
        }
    }
}

/// The complementary error function (Abramowitz and Stegun 7.1.26, error below 1.5e-7).
fn erfc(x: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let poly = t
        * (0.254_829_6
            + t * (-0.284_496_7 + t * (1.421_413_8 + t * (-1.453_152_1 + t * 1.061_405_4))));
    let erfc = poly * (-x * x).exp();
    if x >= 0.0 { erfc } else { 2.0 - erfc }
}

/// CSS `saturate()`: the same matrix the mockup's glass applies to what is behind it.
fn saturate(c: Color32, s: f32) -> Color32 {
    let [r, g, b, a] = c.to_srgba_unmultiplied().map(f32::from);
    let ch = |kr: f32, kg: f32, kb: f32| (kr * r + kg * g + kb * b).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(
        ch(0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s),
        ch(0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s),
        ch(0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s),
        a as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scene_blob_is_solid_inside_and_fades_out_past_its_edge() {
        let coverage =
            |d: f32, r: f32, sigma: f32| 0.5 * erfc((d - r) / (sigma * std::f32::consts::SQRT_2));
        assert!(coverage(0.0, 260.0, 70.0) > 0.99);
        assert!((coverage(260.0, 260.0, 70.0) - 0.5).abs() < 1e-4);
        assert!(coverage(260.0 + 3.0 * 70.0, 260.0, 70.0) < 0.002);
    }

    #[test]
    fn saturate_matches_css() {
        let grey = Color32::from_rgb(24, 24, 26);
        let s = saturate(grey, 1.7);
        assert!(s.r().abs_diff(24) <= 1 && s.b().abs_diff(26) <= 2);
        // The mockup's orange gets more orange, and stays in range.
        let o = saturate(Color32::from_rgb(255, 138, 61), 1.7);
        assert_eq!(o.r(), 255);
        assert!(o.g() < 138 && o.b() < 61);
    }
}
