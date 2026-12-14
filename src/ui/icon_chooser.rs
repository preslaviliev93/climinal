//! The icon chooser: a searchable grid of Phosphor icons (a curated set first), a tint, and
//! "Custom image…". Used for bookmarks (from the editor or the sidebar) and folders.

use eframe::egui::{self, Color32, Sense, Vec2};

use crate::ui::icon_set::{self, IconCache};
use crate::ui::theme::Theme;

/// Tints offered as swatches (any other colour via the picker). These are the user's choice of
/// colour for their own icons, not UI chrome, so they don't come from the theme.
pub const TINTS: &[&str] = &[
    "#5ec8ff", "#4f8cff", "#9b7bff", "#ff6fb5", "#ff5f5f", "#ff9f43", "#ffd43b", "#5fd38d",
    "#2ec4b6", "#a0a8b8",
];

const CELL: f32 = 34.0;
const GRID_H: f32 = 238.0;

/// Whose icon it is: decides the default colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bookmark,
    Folder,
}

pub struct IconDialog {
    pub title: String,
    pub kind: Kind,
    /// `phosphor:<name>`, `file:<name>`, or None for the default.
    pub icon: Option<String>,
    /// `#rrggbb`, or None for the default colour.
    pub color: Option<String>,
    /// The default icon, shown for "Default" (and while an image loads).
    pub default_glyph: &'static str,
    /// A custom image is being copied in.
    pub importing: bool,
    pub error: Option<String>,
    filter: String,
    focus_search: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Open,
    Cancel,
    Done {
        icon: Option<String>,
        color: Option<String>,
    },
    /// "Custom image…": pick a file, then [`IconDialog::imported`].
    PickImage,
}

impl IconDialog {
    pub fn new(
        title: impl Into<String>,
        kind: Kind,
        icon: Option<String>,
        color: Option<String>,
        default_glyph: &'static str,
    ) -> Self {
        Self {
            title: title.into(),
            kind,
            icon,
            color,
            default_glyph,
            importing: false,
            error: None,
            filter: String::new(),
            focus_search: true,
        }
    }

    /// The result of importing a picked image.
    pub fn imported(&mut self, result: Result<String, String>) {
        self.importing = false;
        match result {
            Ok(name) => {
                self.icon = Some(format!("{}{name}", icon_set::FILE));
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn default_color(&self, theme: &Theme) -> Color32 {
        match self.kind {
            Kind::Bookmark => theme.text_dim.color(),
            Kind::Folder => theme.accent.color(),
        }
    }

    /// The icons the grid shows: matches of the search, or the curated set and then the rest.
    fn listed(&self) -> Vec<(&'static str, &'static str)> {
        let all = icon_set::all();
        let words: Vec<String> = self
            .filter
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        if words.is_empty() {
            let curated = icon_set::CURATED
                .iter()
                .filter_map(|n| icon_set::glyph(n).map(|g| (*n, g)));
            let rest = all
                .iter()
                .filter(|(n, _)| !icon_set::CURATED.contains(&n.as_str()))
                .map(|(n, g)| (n.as_str(), *g));
            curated.chain(rest).collect()
        } else {
            all.iter()
                .filter(|(n, _)| words.iter().all(|w| n.contains(w.as_str())))
                .map(|(n, g)| (n.as_str(), *g))
                .collect()
        }
    }
}

pub fn show(ctx: &egui::Context, d: &mut IconDialog, cache: &IconCache, theme: &Theme) -> Outcome {
    let mut out = Outcome::Open;
    let default_color = d.default_color(theme);
    // Opaque: it often sits on the bookmark editor, which would show through the glass.
    let frame = egui::Frame::popup(&ctx.global_style()).fill(theme.dialog_fill.color().to_opaque());
    let modal = egui::Modal::new(egui::Id::unique("climinal-icon-chooser"))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(440.0);
            ui.heading(&d.title);
            ui.add_space(6.0);

            // Preview, default / custom image, tint.
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(48.0), Sense::hover());
                ui.painter()
                    .rect_filled(rect, theme.radius_widget, theme.widget_fill.color());
                let color = d
                    .color
                    .as_deref()
                    .and_then(icon_set::parse_color)
                    .unwrap_or(default_color);
                cache
                    .resolve(ctx, d.icon.as_deref(), d.default_glyph)
                    .paint(ui.painter(), rect.center(), 30.0, color);
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(d.icon.is_some(), egui::Button::new("Default icon"))
                            .clicked()
                        {
                            d.icon = None;
                        }
                        let can_import = !d.importing && cache.dir().is_some();
                        if ui
                            .add_enabled(can_import, egui::Button::new("Custom image…"))
                            .on_hover_text(
                                "PNG, JPEG or ICO. A 64 px copy is kept, so the original can be \
                             moved or deleted.",
                            )
                            .clicked()
                        {
                            out = Outcome::PickImage;
                        }
                        if d.importing {
                            ui.spinner();
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        tint_row(ui, d, default_color, theme);
                    });
                });
            });
            if let Some(e) = &d.error {
                ui.label(egui::RichText::new(e).color(theme.danger.color()).small());
            }
            if matches!(
                d.icon.as_deref().and_then(icon_set::parse),
                Some(icon_set::Icon::File(_))
            ) {
                ui.label(
                    egui::RichText::new("Images keep their own colours; the tint is for icons.")
                        .small()
                        .color(theme.text_faint.color()),
                );
            }

            ui.add_space(6.0);
            let search = ui.add(
                egui::TextEdit::singleline(&mut d.filter)
                    .hint_text("Search icons: server, database, cloud…")
                    .desired_width(f32::INFINITY),
            );
            if std::mem::take(&mut d.focus_search) {
                search.request_focus();
            }
            ui.add_space(4.0);
            let listed = d.listed();
            if listed.is_empty() {
                ui.allocate_ui(Vec2::new(ui.available_width(), GRID_H), |ui| {
                    ui.label(
                        egui::RichText::new("No icon matches.").color(theme.text_faint.color()),
                    );
                });
            } else if grid(ui, d, &listed, theme) {
                out = Outcome::Done {
                    icon: d.icon.clone(),
                    color: d.color.clone(),
                };
            }

            ui.add_space(8.0);
            let (enter, escape) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::Enter),
                    i.key_pressed(egui::Key::Escape),
                )
            });
            ui.horizontal(|ui| {
                if ui.button("OK").clicked() || enter {
                    out = Outcome::Done {
                        icon: d.icon.clone(),
                        color: d.color.clone(),
                    };
                }
                if ui.button("Cancel").clicked() || escape {
                    out = Outcome::Cancel;
                }
            });
        });
    if modal.should_close() && out == Outcome::Open {
        out = Outcome::Cancel;
    }
    out
}

/// "Auto", the swatches and a free colour picker.
fn tint_row(ui: &mut egui::Ui, d: &mut IconDialog, default_color: Color32, theme: &Theme) {
    ui.label(egui::RichText::new("Tint").color(theme.text_dim.color()));
    if ui
        .selectable_label(d.color.is_none(), "Auto")
        .on_hover_text("The theme's colour")
        .clicked()
    {
        d.color = None;
    }
    for hex in TINTS {
        let Some(c) = icon_set::parse_color(hex) else {
            continue;
        };
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
        let on = d
            .color
            .as_deref()
            .is_some_and(|h| h.eq_ignore_ascii_case(hex));
        ui.painter().circle_filled(rect.center(), 6.5, c);
        if on || resp.hovered() {
            ui.painter().circle_stroke(
                rect.center(),
                8.0,
                egui::Stroke::new(1.5, theme.text.color()),
            );
        }
        if resp.on_hover_text(*hex).clicked() {
            d.color = Some((*hex).to_owned());
        }
    }
    let mut c = d
        .color
        .as_deref()
        .and_then(icon_set::parse_color)
        .unwrap_or(default_color);
    if egui::color_picker::color_edit_button_srgba(ui, &mut c, egui::color_picker::Alpha::Opaque)
        .on_hover_text("Any colour")
        .changed()
    {
        d.color = Some(icon_set::color_hex(c));
    }
}

/// The icon grid (only visible rows are laid out). True when an icon was double-clicked.
fn grid(
    ui: &mut egui::Ui,
    d: &mut IconDialog,
    listed: &[(&'static str, &'static str)],
    theme: &Theme,
) -> bool {
    let per_row = ((ui.available_width() / CELL).floor() as usize).max(1);
    let rows = listed.len().div_ceil(per_row);
    let mut chosen = false;
    egui::ScrollArea::vertical()
        .max_height(GRID_H)
        .min_scrolled_height(GRID_H)
        .auto_shrink([false, false])
        .show_rows(ui, CELL, rows, |ui, range| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            for row in range {
                ui.horizontal(|ui| {
                    let cells = listed.iter().skip(row * per_row).take(per_row);
                    for (name, glyph) in cells {
                        let spec = format!("{}{name}", icon_set::PHOSPHOR);
                        let on = d.icon.as_deref() == Some(spec.as_str());
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::splat(CELL), Sense::click());
                        let fill = if on {
                            Some(theme.widget_active.color())
                        } else if resp.hovered() {
                            Some(theme.widget_hover.color())
                        } else {
                            None
                        };
                        if let Some(fill) = fill {
                            ui.painter()
                                .rect_filled(rect.shrink(1.0), theme.radius_widget, fill);
                        }
                        if on {
                            ui.painter().rect_stroke(
                                rect.shrink(1.0),
                                theme.radius_widget,
                                egui::Stroke::new(1.0, theme.accent.color()),
                                egui::StrokeKind::Inside,
                            );
                        }
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            *glyph,
                            theme.icon_font(theme.size.icon_large),
                            theme.text.color(),
                        );
                        let resp = resp.on_hover_text(*name);
                        if resp.clicked() {
                            d.icon = Some(spec.clone());
                        }
                        if resp.double_clicked() {
                            d.icon = Some(spec);
                            chosen = true;
                        }
                    }
                });
            }
        });
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_and_search() {
        let mut d = IconDialog::new("t", Kind::Bookmark, None, None, "x");
        let all = d.listed();
        assert_eq!(all.len(), icon_set::all().len());
        assert_eq!(all[0].0, icon_set::CURATED[0]);
        d.filter = "Hard DRIVE".into();
        let found: Vec<_> = d.listed().iter().map(|(n, _)| *n).collect();
        assert!(
            found.contains(&"hard-drives") && found.contains(&"hard-drive"),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .all(|n| n.contains("hard") && n.contains("drive"))
        );
        d.filter = "zzzz".into();
        assert!(d.listed().is_empty());
        d.imported(Ok("logo-1234.png".into()));
        assert_eq!(d.icon.as_deref(), Some("file:logo-1234.png"));
        d.imported(Err("bad".into()));
        assert_eq!(d.error.as_deref(), Some("bad"));
        assert_eq!(d.icon.as_deref(), Some("file:logo-1234.png"));
    }

    /// Headless: clicking an icon in the grid, a swatch, then OK returns them.
    #[test]
    fn clicking_picks_an_icon_and_a_tint() {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let cache = IconCache::new(None);
        let mut d = IconDialog::new("Icon", Kind::Bookmark, None, None, "x");
        let mut events: Vec<egui::Event> = Vec::new();
        let mut last = Outcome::Open;
        for frame in 0..12 {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(1000.0, 800.0),
                )),
                ..Default::default()
            };
            input.events = std::mem::take(&mut events);
            let mut output = ctx.run_ui(input, |ui| {
                last = show(ui.ctx(), &mut d, &cache, &theme);
            });
            output.textures_delta.clear();
            // Find the grid's first cell and the first swatch from what was drawn.
            if frame == 2 {
                let p = find_text(&output.shapes, icon_set::glyph("hard-drives").unwrap())
                    .expect("grid cell drawn");
                events = click(p);
            }
            if frame == 5 {
                let p = swatch(&output.shapes, 3).expect("swatch drawn");
                events = click(p);
            }
            if frame == 8 {
                events = vec![egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }];
            }
            if frame == 9 {
                break;
            }
        }
        assert_eq!(
            last,
            Outcome::Done {
                icon: Some("phosphor:hard-drives".into()),
                color: Some(TINTS[3].into()),
            }
        );
    }

    fn click(p: egui::Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(p),
            egui::Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            },
            egui::Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            },
        ]
    }

    fn shapes(clipped: &[egui::epaint::ClippedShape]) -> Vec<&egui::Shape> {
        fn walk<'a>(s: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
            match s {
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                s => out.push(s),
            }
        }
        let mut out = Vec::new();
        for c in clipped {
            walk(&c.shape, &mut out);
        }
        out
    }

    fn find_text(clipped: &[egui::epaint::ClippedShape], text: &str) -> Option<egui::Pos2> {
        shapes(clipped).into_iter().find_map(|s| match s {
            egui::Shape::Text(t) if t.galley.text() == text => {
                Some(t.pos + t.galley.rect.center().to_vec2())
            }
            _ => None,
        })
    }

    /// The centre of the n-th tint swatch (colours may be faded while the dialog appears).
    fn swatch(clipped: &[egui::epaint::ClippedShape], n: usize) -> Option<egui::Pos2> {
        shapes(clipped)
            .into_iter()
            .filter_map(|s| match s {
                egui::Shape::Circle(c) if c.radius == 6.5 => Some(c.center),
                _ => None,
            })
            .nth(n)
    }
}
