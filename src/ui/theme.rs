//! Theme tokens. All UI colours, radii, opacities and shadows come from a [`Theme`]; UI code never
//! hard-codes colours. Built-in presets plus user themes from `<config>/themes/*.toml`.

use std::path::Path;

use eframe::egui::{self, Color32, CornerRadius, FontId, Shadow, Stroke, TextStyle, Visuals};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A colour stored as `#RRGGBB` or `#RRGGBBAA` in theme files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hex(pub Color32);

/// WCAG 2 contrast ratio of two opaque colours (1:1 to 21:1).
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let lum = |c: Color32| {
        let lin = [c.r(), c.g(), c.b()].map(|v| {
            let v = f32::from(v) / 255.0;
            if v <= 0.039_28 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2]
    };
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `top` (premultiplied, as egui blends) over an opaque `bottom`.
pub fn over(top: Color32, bottom: Color32) -> Color32 {
    let a = f32::from(top.a()) / 255.0;
    let ch = |t: u8, b: u8| (f32::from(t) + f32::from(b) * (1.0 - a)).round() as u8;
    Color32::from_rgb(
        ch(top.r(), bottom.r()),
        ch(top.g(), bottom.g()),
        ch(top.b(), bottom.b()),
    )
}

impl Hex {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self(Color32::from_rgb(r, g, b))
    }
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self(Color32::from_rgba_premultiplied(
            premul(r, a),
            premul(g, a),
            premul(b, a),
            a,
        ))
    }
    pub fn color(self) -> Color32 {
        self.0
    }
}

const fn premul(c: u8, a: u8) -> u8 {
    ((c as u16 * a as u16 + 127) / 255) as u8
}

impl Serialize for Hex {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let [r, g, b, a] = self.0.to_srgba_unmultiplied();
        let text = if a == 255 {
            format!("#{r:02x}{g:02x}{b:02x}")
        } else {
            format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
        };
        s.serialize_str(&text)
    }
}

impl<'de> Deserialize<'de> for Hex {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        parse_hex(&text).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "invalid colour {text:?}, expected #RRGGBB or #RRGGBBAA"
            ))
        })
    }
}

pub fn parse_hex(text: &str) -> Option<Hex> {
    let h = text.strip_prefix('#')?;
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        6 => Some(Hex::rgb(byte(0)?, byte(2)?, byte(4)?)),
        8 => Some(Hex::rgba(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Theme {
    pub name: String,
    pub dark: bool,
    /// Designed to sit on the OS glass backdrop. Without a backdrop it falls back to a solid twin.
    pub glass: bool,

    /// Window background when there is no glass.
    pub window_bg: Hex,
    /// Tint painted over the OS glass so text stays readable on any wallpaper.
    pub glass_tint: Hex,
    /// The scene painted behind the glass in place of the desktop (the default; see
    /// `Settings::behind_glass`): a ground and four soft colour blobs, as in the mockup.
    pub scene_ground: Hex,
    pub scene_blobs: [Hex; 4],

    pub panel_fill: Hex,
    pub panel_rim: Hex,
    /// The light "specular" edge along the top of glass panels.
    pub panel_highlight: Hex,
    pub panel_shadow: Hex,
    /// Dialogs and popups float over content, so they need more opacity than panels.
    pub dialog_fill: Hex,
    /// A dialog that is a window of its own over a glass window: its tint over the blur of the
    /// app behind it. Lighter than `dialog_fill`, so the glass shows.
    pub dialog_glass: Hex,
    /// Laid over the window while a dialog is open, to set the dialog apart.
    pub scrim: Hex,
    /// Wells sunk into a surface: a segmented control's track, a dialog's footer band.
    pub inset_fill: Hex,
    /// A control raised out of a well: the selected segment.
    pub raised_fill: Hex,

    pub widget_fill: Hex,
    pub widget_hover: Hex,
    pub widget_active: Hex,
    pub widget_rim: Hex,

    pub text: Hex,
    pub text_dim: Hex,
    pub text_faint: Hex,
    /// Secondary text inside dialogs (labels, notes, placeholders). Dialogs are near-opaque, so
    /// it can sit further from `text` than `text_dim`, which must hold up on bare glass.
    pub dialog_text_dim: Hex,

    /// Fills in the accent colour: the primary button, a switch's track, a focused field's rim.
    pub accent: Hex,
    /// The accent for icons, links and thin lines, which must stand out from the ground like text.
    /// None: `accent` (a light theme's bright fill needs a darker teal for these).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_text: Option<Hex>,
    /// Text and icons on an accent fill (the primary button, a switch's knob).
    pub on_accent: Hex,
    pub success: Hex,
    pub warning: Hex,
    pub danger: Hex,

    pub terminal_bg: Hex,
    pub terminal_fg: Hex,
    /// 0.0 = fully see-through, 1.0 = opaque. Applied on top of `terminal_bg`'s own alpha.
    pub terminal_bg_opacity: f32,
    /// The terminal's green and yellow (normal and bright) with the Automatic colour scheme:
    /// the prompt and the path. None: the default scheme's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_green: Option<Hex>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_yellow: Option<Hex>,

    pub radius_panel: u8,
    pub radius_widget: u8,
    pub radius_dialog: u8,
    pub shadow_blur: u8,

    /// Text and icon sizes, in points: the only font sizes the UI uses (`[size]` in theme files).
    pub size: TypeScale,
}

/// The UI's type scale. Every label, field, button and icon takes one of these, so text of the
/// same role has the same size everywhere. egui's own text styles are mapped onto it too
/// ([`Theme::apply`]).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypeScale {
    /// Panel headers, card and dialog titles.
    pub title: f32,
    /// Names, fields, buttons, tabs, menus: most text.
    pub body: f32,
    /// Secondary text: addresses, notes, column headers, hints, errors under a field.
    pub caption: f32,
    /// Badges, status lines and upper-case section labels.
    pub small: f32,
    /// A glyph drawn as a badge on another icon.
    pub icon_tiny: f32,
    /// Carets, close crosses and icons beside caption text.
    pub icon_small: f32,
    /// Icons beside body text: panes, files, transfers, tab bar buttons.
    pub icon: f32,
    /// Tab icons and toolbar buttons.
    pub icon_medium: f32,
    /// Icon choices in the icon chooser.
    pub icon_large: f32,
}

impl Default for TypeScale {
    fn default() -> Self {
        Self {
            title: 16.0,
            body: 13.0,
            caption: 12.0,
            small: 11.0,
            icon_tiny: 9.0,
            icon_small: 12.0,
            icon: 14.0,
            icon_medium: 16.0,
            icon_large: 19.0,
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Theme::aurora(true)
    }
}

/// The colours a scene theme ([`Theme::scene_theme`]) puts on the mockup's glass: the theme
/// mockups' values exactly (owner's choice, 2026-12-15).
struct Scene {
    /// The desk behind the glass.
    ground: Hex,
    blobs: [Hex; 4],
    /// The window's tint over the scene.
    tint: Hex,
    /// The side panels' fill: the scene's colour, faintly.
    panel: Hex,
    /// The terminal's background (opaque; the theme's opacity applies).
    term: Hex,
    accent: Hex,
    /// A light theme's accent for icons and links (a dark theme uses `accent`).
    accent_text: Hex,
    /// The terminal's green and yellow with the Automatic scheme: the prompt and the path.
    green: Hex,
    yellow: Hex,
}

impl Scene {
    const NONE: [Hex; 4] = [Hex::rgba(0, 0, 0, 0); 4];
}

impl Theme {
    // The colours are neutral graphite (dark) and warm white (light), with a teal accent. Every
    // text colour stays at least 4.5:1 on panels, dialogs and the bare glass even with a white
    // window (dark themes) or a black one (light themes) behind the glass: see
    // `text_is_readable_on_every_ground` and the measured Acrylic values there.
    pub fn glass_dark() -> Self {
        Self {
            name: "glass-dark".into(),
            dark: true,
            glass: true,
            window_bg: Hex::rgb(24, 24, 27),
            // The mockup's colours exactly (owner's choice, 2026-12-14).
            glass_tint: Hex::rgba(28, 28, 30, 107),
            // No colours behind the glass: the mockup's ground alone (aurora has its scene).
            scene_ground: Hex::rgb(24, 24, 26),
            scene_blobs: Scene::NONE,
            panel_fill: Hex::rgba(255, 255, 255, 13),
            panel_rim: Hex::rgba(255, 255, 255, 36),
            panel_highlight: Hex::rgba(255, 255, 255, 77),
            panel_shadow: Hex::rgba(0, 0, 0, 70),
            dialog_fill: Hex::rgba(34, 34, 38, 240),
            dialog_glass: Hex::rgba(46, 46, 50, 97),
            scrim: Hex::rgba(0, 0, 0, 56),
            inset_fill: Hex::rgba(0, 0, 0, 46),
            raised_fill: Hex::rgba(255, 255, 255, 43),
            widget_fill: Hex::rgba(255, 255, 255, 18),
            widget_hover: Hex::rgba(255, 255, 255, 30),
            widget_active: Hex::rgba(255, 255, 255, 40),
            widget_rim: Hex::rgba(255, 255, 255, 41),
            text: Hex::rgb(244, 244, 245),
            text_dim: Hex::rgb(185, 185, 192),
            text_faint: Hex::rgb(185, 185, 192),
            dialog_text_dim: Hex::rgb(185, 185, 192),
            accent: Hex::rgb(61, 217, 193),
            accent_text: None,
            on_accent: Hex::rgb(20, 20, 22),
            success: Hex::rgb(94, 224, 168),
            warning: Hex::rgb(255, 201, 94),
            danger: Hex::rgb(255, 198, 198),
            terminal_bg: Hex::rgb(14, 14, 16),
            terminal_fg: Hex::rgb(244, 244, 245),
            terminal_bg_opacity: 0.66,
            terminal_green: None,
            terminal_yellow: None,
            radius_panel: 12,
            radius_widget: 8,
            radius_dialog: 16,
            shadow_blur: 18,
            size: TypeScale::default(),
        }
    }

    pub fn glass_light() -> Self {
        Self {
            name: "glass-light".into(),
            dark: false,
            glass: true,
            window_bg: Hex::rgb(243, 242, 240),
            // The mockup's colours exactly (owner's choice, 2026-12-14).
            glass_tint: Hex::rgba(255, 255, 255, 107),
            // Brighter than the mockup's desk (236, 232, 226): with no colours on it, that
            // warm grey reads as dull (aurora-light keeps the mockup's).
            scene_ground: Hex::rgb(247, 246, 244),
            scene_blobs: Scene::NONE,
            panel_fill: Hex::rgba(255, 255, 255, 102),
            panel_rim: Hex::rgba(0, 0, 0, 26),
            panel_highlight: Hex::rgba(255, 255, 255, 242),
            panel_shadow: Hex::rgba(0, 0, 0, 40),
            dialog_fill: Hex::rgba(250, 250, 249, 242),
            dialog_glass: Hex::rgba(255, 255, 255, 128),
            scrim: Hex::rgba(255, 255, 255, 31),
            inset_fill: Hex::rgba(0, 0, 0, 15),
            raised_fill: Hex::rgb(255, 255, 255),
            widget_fill: Hex::rgba(255, 255, 255, 158),
            widget_hover: Hex::rgba(255, 255, 255, 200),
            widget_active: Hex::rgba(232, 232, 234, 220),
            widget_rim: Hex::rgba(0, 0, 0, 33),
            text: Hex::rgb(28, 28, 30),
            text_dim: Hex::rgb(85, 85, 92),
            text_faint: Hex::rgb(85, 85, 92),
            dialog_text_dim: Hex::rgb(85, 85, 92),
            accent: Hex::rgb(61, 217, 193),
            accent_text: Some(Hex::rgb(11, 107, 94)),
            on_accent: Hex::rgb(20, 20, 22),
            success: Hex::rgb(14, 127, 85),
            warning: Hex::rgb(138, 90, 0),
            danger: Hex::rgb(140, 16, 28),
            terminal_bg: Hex::rgb(255, 255, 255),
            terminal_fg: Hex::rgb(28, 28, 30),
            terminal_bg_opacity: 0.72,
            terminal_green: None,
            terminal_yellow: None,
            radius_panel: 12,
            radius_widget: 8,
            radius_dialog: 16,
            shadow_blur: 18,
            size: TypeScale::default(),
        }
    }

    pub fn solid_dark() -> Self {
        Self {
            name: "solid-dark".into(),
            glass: false,
            panel_fill: Hex::rgb(30, 30, 33),
            panel_rim: Hex::rgb(46, 46, 50),
            panel_highlight: Hex::rgb(58, 58, 63),
            dialog_fill: Hex::rgb(32, 32, 36),
            dialog_glass: Hex::rgb(32, 32, 36),
            widget_fill: Hex::rgb(40, 40, 44),
            widget_hover: Hex::rgb(50, 50, 55),
            widget_active: Hex::rgb(62, 62, 68),
            widget_rim: Hex::rgb(58, 58, 63),
            raised_fill: Hex::rgb(58, 58, 64),
            terminal_bg_opacity: 1.0,
            ..Self::glass_dark()
        }
    }

    pub fn solid_light() -> Self {
        Self {
            name: "solid-light".into(),
            glass: false,
            panel_fill: Hex::rgb(251, 250, 248),
            panel_rim: Hex::rgb(222, 221, 218),
            panel_highlight: Hex::rgb(255, 255, 255),
            dialog_fill: Hex::rgb(255, 255, 255),
            dialog_glass: Hex::rgb(255, 255, 255),
            widget_fill: Hex::rgb(242, 241, 239),
            widget_hover: Hex::rgb(232, 231, 228),
            widget_active: Hex::rgb(220, 219, 216),
            widget_rim: Hex::rgb(208, 207, 204),
            raised_fill: Hex::rgb(255, 255, 255),
            terminal_bg_opacity: 1.0,
            ..Self::glass_light()
        }
    }
    /// A glass theme with colours of its own on the mockup's dark or light glass: the scene
    /// behind the glass, the window tint, the side panels, the terminal and the accent.
    fn scene_theme(name: &str, dark: bool, s: Scene) -> Self {
        let base = if dark {
            Self::glass_dark()
        } else {
            Self::glass_light()
        };
        Self {
            name: name.into(),
            scene_ground: s.ground,
            scene_blobs: s.blobs,
            glass_tint: s.tint,
            panel_fill: s.panel,
            terminal_bg: s.term,
            accent: s.accent,
            // A dark theme's bright accent reads as text as it is; a light one needs it darker.
            accent_text: (!dark).then_some(s.accent_text),
            terminal_green: Some(s.green),
            terminal_yellow: Some(s.yellow),
            ..base
        }
    }

    /// The default: the mockup's orange, pink, teal and purple light; teal accent.
    pub fn aurora(dark: bool) -> Self {
        let s = if dark {
            Scene {
                ground: Hex::rgb(24, 24, 26),
                blobs: [
                    Hex::rgb(255, 138, 61),
                    Hex::rgb(255, 79, 123),
                    Hex::rgb(33, 201, 166),
                    Hex::rgb(194, 91, 240),
                ],
                tint: Hex::rgba(28, 28, 30, 107),
                panel: Hex::rgba(61, 217, 193, 23),
                term: Hex::rgb(14, 14, 16),
                accent: Hex::rgb(61, 217, 193),
                accent_text: Hex::rgb(11, 107, 94),
                green: Hex::rgb(94, 224, 168),
                yellow: Hex::rgb(255, 201, 94),
            }
        } else {
            Scene {
                ground: Hex::rgb(236, 232, 226),
                blobs: [
                    Hex::rgb(255, 178, 122),
                    Hex::rgb(255, 143, 171),
                    Hex::rgb(126, 227, 200),
                    Hex::rgb(217, 163, 245),
                ],
                tint: Hex::rgba(255, 255, 255, 107),
                panel: Hex::rgba(214, 246, 238, 128),
                term: Hex::rgb(255, 255, 255),
                accent: Hex::rgb(61, 217, 193),
                accent_text: Hex::rgb(11, 107, 94),
                green: Hex::rgb(14, 127, 85),
                yellow: Hex::rgb(138, 90, 0),
            }
        };
        Self::scene_theme(if dark { "aurora-dark" } else { "aurora-light" }, dark, s)
    }

    /// Amber, coral and rose light; orange accent.
    pub fn sunset(dark: bool) -> Self {
        let s = if dark {
            Scene {
                ground: Hex::rgb(25, 23, 22),
                blobs: [
                    Hex::rgb(255, 176, 59),
                    Hex::rgb(255, 107, 87),
                    Hex::rgb(232, 72, 120),
                    Hex::rgb(255, 214, 102),
                ],
                tint: Hex::rgba(30, 26, 24, 107),
                panel: Hex::rgba(255, 159, 67, 26),
                term: Hex::rgb(16, 14, 13),
                accent: Hex::rgb(255, 159, 67),
                accent_text: Hex::rgb(150, 72, 0),
                green: Hex::rgb(255, 201, 94),
                yellow: Hex::rgb(255, 138, 107),
            }
        } else {
            Scene {
                ground: Hex::rgb(240, 233, 226),
                blobs: [
                    Hex::rgb(255, 200, 140),
                    Hex::rgb(255, 165, 145),
                    Hex::rgb(244, 155, 185),
                    Hex::rgb(255, 226, 150),
                ],
                tint: Hex::rgba(255, 252, 248, 107),
                panel: Hex::rgba(255, 230, 205, 128),
                term: Hex::rgb(255, 255, 255),
                accent: Hex::rgb(255, 159, 67),
                accent_text: Hex::rgb(150, 72, 0),
                green: Hex::rgb(150, 72, 0),
                yellow: Hex::rgb(178, 58, 42),
            }
        };
        Self::scene_theme(if dark { "sunset-dark" } else { "sunset-light" }, dark, s)
    }

    /// Violet, pink and peach light; violet accent.
    pub fn orchid(dark: bool) -> Self {
        let s = if dark {
            Scene {
                ground: Hex::rgb(24, 22, 26),
                blobs: [
                    Hex::rgb(199, 125, 255),
                    Hex::rgb(255, 95, 170),
                    Hex::rgb(232, 121, 249),
                    Hex::rgb(255, 150, 120),
                ],
                tint: Hex::rgba(28, 26, 32, 107),
                panel: Hex::rgba(236, 130, 236, 26),
                term: Hex::rgb(14, 12, 16),
                accent: Hex::rgb(214, 140, 255),
                accent_text: Hex::rgb(122, 47, 181),
                green: Hex::rgb(233, 168, 255),
                yellow: Hex::rgb(255, 155, 200),
            }
        } else {
            Scene {
                ground: Hex::rgb(238, 233, 240),
                blobs: [
                    Hex::rgb(225, 192, 255),
                    Hex::rgb(255, 172, 206),
                    Hex::rgb(240, 184, 250),
                    Hex::rgb(255, 202, 182),
                ],
                tint: Hex::rgba(255, 252, 255, 107),
                panel: Hex::rgba(248, 222, 248, 128),
                term: Hex::rgb(255, 255, 255),
                accent: Hex::rgb(214, 140, 255),
                accent_text: Hex::rgb(122, 47, 181),
                green: Hex::rgb(122, 47, 181),
                yellow: Hex::rgb(176, 48, 110),
            }
        };
        Self::scene_theme(if dark { "orchid-dark" } else { "orchid-light" }, dark, s)
    }

    pub fn builtin() -> Vec<Theme> {
        vec![
            Self::aurora(true),
            Self::aurora(false),
            Self::sunset(true),
            Self::sunset(false),
            Self::orchid(true),
            Self::orchid(false),
            Self::glass_dark(),
            Self::glass_light(),
            Self::solid_dark(),
            Self::solid_light(),
        ]
    }

    /// The theme as the settings adjust it: `glass` scales the glass tint's alpha (1.0 = as
    /// drawn, 0.0 = clear, at most 2.0) on glass themes; `terminal_opacity` replaces the
    /// terminal background's opacity where the theme is see-through (solid themes stay opaque).
    pub fn adjusted(mut self, glass: f32, terminal_opacity: Option<f32>) -> Self {
        if self.glass {
            let [r, g, b, a] = self.glass_tint.0.to_srgba_unmultiplied();
            let a = (f32::from(a) * glass.clamp(0.0, 2.0)).round().min(255.0) as u8;
            self.glass_tint = Hex::rgba(r, g, b, a);
            if let Some(o) = terminal_opacity {
                self.terminal_bg_opacity = o.clamp(0.0, 1.0);
            }
        }
        self
    }

    /// Terminal background with the opacity setting applied.
    /// Least contrast an icon or other graphic needs against its panel (WCAG's 3:1).
    pub const ICON_CONTRAST: f32 = 3.0;

    /// What an icon in a panel sits on: the panel fill over the window's chrome. For glass that
    /// is the tint over the theme's own scene ground (the real desktop may differ).
    pub fn panel_ground(&self) -> Color32 {
        let chrome = if self.glass {
            over(self.glass_tint.color(), self.scene_ground.color())
        } else {
            self.window_bg.color()
        };
        over(self.panel_fill.color(), chrome)
    }

    /// A tint as this theme draws it. A light theme darkens a colour too pale for its panel,
    /// hue and saturation kept, until it reaches [`Self::ICON_CONTRAST`]; a dark theme draws
    /// colours as they are. The user's own colour is kept in the file either way.
    pub fn readable_icon(&self, c: Color32) -> Color32 {
        if self.dark {
            return c;
        }
        let ground = self.panel_ground();
        let mut shown = c;
        let mut f = 1.0_f32;
        while contrast_ratio(shown, ground) < Self::ICON_CONTRAST && f > 0.05 {
            f -= 0.02;
            let scale = |v: u8| (f32::from(v) * f).round() as u8;
            shown = Color32::from_rgb(scale(c.r()), scale(c.g()), scale(c.b()));
        }
        shown
    }

    pub fn terminal_background(&self) -> Color32 {
        self.terminal_bg
            .color()
            .gamma_multiply(self.terminal_bg_opacity.clamp(0.0, 1.0))
    }

    /// Background for a terminal drawn with a colour scheme whose own background is
    /// `scheme_bg`, at the theme's opacity. (The `auto` scheme takes the theme's terminal
    /// colours, so it gives [`Theme::terminal_background`].) A scheme of the other darkness
    /// (a dark scheme on a light theme) is drawn nearly opaque: see-through, its dark would mix
    /// with the light ground into grey.
    pub fn terminal_background_for(&self, scheme_bg: Color32) -> Color32 {
        let bg = scheme_bg.to_opaque();
        let mut opacity = self.terminal_bg_opacity.clamp(0.0, 1.0);
        if is_dark(bg) != self.dark {
            opacity = opacity.max(MISMATCHED_SCHEME_OPACITY);
        }
        bg.gamma_multiply(opacity)
    }

    /// The accent for icons, links and thin lines (`accent_text`, else `accent`).
    pub fn accent_fg(&self) -> Color32 {
        self.accent_fg_hex().color()
    }

    pub fn accent_fg_hex(&self) -> Hex {
        self.accent_text.unwrap_or(self.accent)
    }

    /// The UI font at the scale's `title` size (and so on below).
    pub fn title_font(&self) -> FontId {
        FontId::proportional(self.size.title)
    }

    pub fn body_font(&self) -> FontId {
        FontId::proportional(self.size.body)
    }

    pub fn caption_font(&self) -> FontId {
        FontId::proportional(self.size.caption)
    }

    pub fn small_font(&self) -> FontId {
        FontId::proportional(self.size.small)
    }

    /// An icon glyph (the icon font sits in the proportional family) at `size`, one of the
    /// scale's `icon_*` sizes.
    pub fn icon_font(&self, size: f32) -> FontId {
        FontId::proportional(size)
    }

    /// egui's own text styles on our scale: `.small()` text and small buttons are captions,
    /// headings titles, monospace text body-sized.
    fn text_styles(&self) -> std::collections::BTreeMap<TextStyle, FontId> {
        [
            (TextStyle::Small, self.caption_font()),
            (TextStyle::Body, self.body_font()),
            (TextStyle::Button, self.body_font()),
            (TextStyle::Heading, self.title_font()),
            (TextStyle::Monospace, FontId::monospace(self.size.body)),
        ]
        .into()
    }

    pub fn panel_radius(&self) -> CornerRadius {
        CornerRadius::same(self.radius_panel)
    }

    pub fn widget_radius(&self) -> CornerRadius {
        CornerRadius::same(self.radius_widget)
    }

    pub fn panel_shadow(&self) -> Shadow {
        Shadow {
            offset: [0, 6],
            blur: self.shadow_blur,
            spread: 0,
            color: self.panel_shadow.color(),
        }
    }

    pub fn dialog_radius(&self) -> CornerRadius {
        CornerRadius::same(self.radius_dialog)
    }

    /// A dialog floats higher than a panel: a deeper, softer shadow of the same colour.
    pub fn dialog_shadow(&self) -> Shadow {
        Shadow {
            offset: [0, 16],
            blur: self.shadow_blur.saturating_mul(2).saturating_add(12),
            spread: 0,
            color: {
                let [r, g, b, a] = self.panel_shadow.0.to_srgba_unmultiplied();
                Color32::from_rgba_unmultiplied(r, g, b, (f32::from(a) * 1.6).min(255.0) as u8)
            },
        }
    }

    /// Applies the theme to egui's own widgets (buttons, text edits, menus, windows…).
    pub fn apply(&self, ctx: &egui::Context) {
        let mut v = if self.dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };
        v.dark_mode = self.dark;
        v.override_text_color = Some(self.text.color());
        // Placeholders and other weak text: dim text, which is checked for contrast (egui's
        // default, text at 60 % alpha, isn't).
        v.weak_text_color = Some(self.text_dim.color());
        v.hyperlink_color = self.accent_fg();
        v.selection.bg_fill = self.accent.color().gamma_multiply(0.35);
        v.selection.stroke = Stroke::new(1.0, self.accent_fg());
        v.panel_fill = self.panel_fill.color();
        v.window_fill = self.dialog_fill.color();
        v.window_stroke = Stroke::new(1.0, self.panel_rim.color());
        v.window_corner_radius = self.panel_radius();
        v.window_shadow = self.panel_shadow();
        v.popup_shadow = self.panel_shadow();
        v.menu_corner_radius = self.widget_radius();
        // Text fields: the same translucent fill as buttons, as in the dialogs' design.
        v.extreme_bg_color = self.widget_fill.color();
        v.faint_bg_color = self.widget_fill.color();
        v.warn_fg_color = self.warning.color();
        v.error_fg_color = self.danger.color();

        let w = &mut v.widgets;
        for (state, fill) in [
            (&mut w.noninteractive, self.panel_fill),
            (&mut w.inactive, self.widget_fill),
            (&mut w.hovered, self.widget_hover),
            (&mut w.active, self.widget_active),
            (&mut w.open, self.widget_active),
        ] {
            state.bg_fill = fill.color();
            state.weak_bg_fill = fill.color();
            state.corner_radius = self.widget_radius();
            state.bg_stroke = Stroke::new(1.0, self.widget_rim.color());
            state.fg_stroke = Stroke::new(1.0, self.text.color());
        }
        w.noninteractive.bg_stroke = Stroke::new(1.0, self.panel_rim.color());
        w.noninteractive.fg_stroke = Stroke::new(1.0, self.text_dim.color());
        w.hovered.bg_stroke = Stroke::new(1.0, self.accent.color().gamma_multiply(0.6));

        // egui keeps a dark and a light style and by default follows Windows' mode; pin it to
        // ours, or a Windows mode switch would bring back egui's stock look.
        let mode = if self.dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        };
        ctx.set_theme(mode);
        ctx.set_visuals_of(mode, v);
        // Sizes in both of egui's styles: they don't depend on light or dark.
        let text_styles = self.text_styles();
        ctx.all_styles_mut(|style| style.text_styles.clone_from(&text_styles));
        // The window's own light/dark mode (which tints the OS glass) is set by the app, which
        // has the window handle: see `backdrop::set_dark_mode`.
    }
}

/// How opaque a terminal is drawn when its colour scheme is of the other darkness than the theme.
const MISMATCHED_SCHEME_OPACITY: f32 = 0.92;

/// Whether a colour reads as dark (relative luminance below the middle).
fn is_dark(c: Color32) -> bool {
    let l = 0.2126 * f32::from(c.r()) + 0.7152 * f32::from(c.g()) + 0.0722 * f32::from(c.b());
    l < 128.0
}

/// All themes available to the user: built-ins plus `themes/*.toml` from the config dir.
#[derive(Debug, Clone)]
pub struct ThemeRegistry {
    themes: Vec<Theme>,
}

impl ThemeRegistry {
    pub fn load(themes_dir: Option<&Path>) -> Self {
        let mut themes = Theme::builtin();
        if let Some(dir) = themes_dir
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            for path in entries.flatten().map(|e| e.path()) {
                if path.extension().is_some_and(|e| e == "toml") {
                    match load_theme_file(&path) {
                        Ok(t) => {
                            themes.retain(|x| x.name != t.name);
                            themes.push(t);
                        }
                        Err(e) => tracing::warn!(path = %path.display(), "invalid theme: {e:#}"),
                    }
                }
            }
        }
        Self { themes }
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.themes.iter().map(|t| t.name.as_str())
    }

    pub fn get(&self, name: &str) -> Option<&Theme> {
        self.themes.iter().find(|t| t.name == name)
    }

    /// The theme to actually use: a built-in glass theme without a glass backdrop becomes the solid
    /// theme of its darkness (`solid-dark` / `solid-light`); a custom one, a copy of itself marked
    /// non-glass.
    pub fn resolve(&self, name: &str, have_glass: bool) -> Theme {
        let theme = self.get(name).cloned().unwrap_or_else(|| {
            tracing::warn!(name, "unknown theme, using aurora-dark");
            Theme::aurora(true)
        });
        if !theme.glass || have_glass {
            return theme;
        }
        let builtin = Theme::builtin().iter().any(|t| t.name == theme.name);
        if builtin
            && let Some(twin) = self.get(if theme.dark {
                "solid-dark"
            } else {
                "solid-light"
            })
        {
            return twin.clone();
        }
        Theme {
            glass: false,
            terminal_bg_opacity: 1.0,
            ..theme
        }
    }
}

fn load_theme_file(path: &Path) -> anyhow::Result<Theme> {
    let text = std::fs::read_to_string(path)?;
    let mut theme: Theme = toml::from_str(&text)?;
    if theme.name == Theme::default().name {
        // No name given: use the file name, so it doesn't replace glass-dark by accident.
        theme.name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "custom".into());
    }
    Ok(theme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        for t in Theme::builtin() {
            let text = toml::to_string(&t).unwrap();
            let back: Theme = toml::from_str(&text).unwrap();
            assert_eq!(back, t, "{}", t.name);
        }
        assert_eq!(parse_hex("#5ec8ff"), Some(Hex::rgb(0x5e, 0xc8, 0xff)));
        assert_eq!(parse_hex("#ffffff0e"), Some(Hex::rgba(255, 255, 255, 14)));
        assert_eq!(parse_hex("5ec8ff"), None);
        assert_eq!(parse_hex("#5ec8f"), None);
    }

    #[test]
    fn terminal_background_follows_a_mismatched_scheme() {
        use crate::terminal::colors::ColorScheme;
        let dark = ColorScheme::DEFAULT_DARK.background;
        let light = ColorScheme::DEFAULT_LIGHT.background;
        for t in Theme::builtin() {
            // The matching scheme keeps the theme's own (see-through) background...
            let matching = t.terminal_bg.color();
            assert_eq!(
                t.terminal_background_for(matching),
                t.terminal_background(),
                "{}",
                t.name
            );
            // ...the other one brings its own, nearly opaque: see-through, it would go grey.
            let other = if t.dark { light } else { dark };
            let bg = t.terminal_background_for(other);
            assert_eq!(is_dark(bg.to_opaque()), !t.dark, "{}", t.name);
            assert!(bg.a() >= 234, "{}: {}", t.name, bg.a());
            assert!(bg.a() >= t.terminal_background().a(), "{}", t.name);
        }
    }

    #[test]
    fn settings_adjust_the_glass_and_terminal() {
        let base = Theme::glass_dark();
        let clear = base.clone().adjusted(0.0, Some(0.4));
        assert_eq!(clear.glass_tint.0.a(), 0);
        assert!((clear.terminal_bg_opacity - 0.4).abs() < f32::EPSILON);
        let half = base.clone().adjusted(0.5, None);
        assert_eq!(half.glass_tint.0.a(), 54);
        let dense = base.clone().adjusted(2.0, None);
        assert_eq!(dense.glass_tint.0.a(), 214, "twice the tint");
        assert_eq!(dense.terminal_bg_opacity, base.terminal_bg_opacity);
        assert_eq!(base.clone().adjusted(1.0, None), base);
        // A solid theme is opaque whatever the settings say.
        let solid = Theme::solid_dark().adjusted(0.0, Some(0.2));
        assert_eq!(solid, Theme::solid_dark());
    }

    #[test]
    fn glass_falls_back_to_solid_twin() {
        let reg = ThemeRegistry::load(None);
        assert_eq!(reg.resolve("glass-dark", true).name, "glass-dark");
        assert_eq!(reg.resolve("glass-dark", false).name, "solid-dark");
        assert_eq!(reg.resolve("glass-light", false).name, "solid-light");
        assert_eq!(reg.resolve("solid-light", true).name, "solid-light");
        assert_eq!(reg.resolve("aurora-dark", false).name, "solid-dark");
        assert_eq!(reg.resolve("sunset-light", false).name, "solid-light");
        assert_eq!(reg.resolve("nope", true).name, "aurora-dark");
    }

    #[test]
    fn custom_theme_files_load_and_partial_fields_default() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("ocean.toml"),
            "accent = \"#00ffaa\"\nglass = false\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("broken.toml"), "accent = \"not a colour\"").unwrap();
        let reg = ThemeRegistry::load(Some(dir.path()));
        let ocean = reg.get("ocean").expect("custom theme loaded");
        assert_eq!(ocean.accent, Hex::rgb(0, 255, 170));
        assert_eq!(ocean.text, Theme::glass_dark().text);
        assert!(reg.get("broken").is_none());
        assert_eq!(reg.names().count(), Theme::builtin().len() + 1);
    }

    /// What Windows 11's Acrylic shows under the window's own tint, from screen captures of
    /// climinal over a black and over a white full-screen window (2026-12-14, build 26300; the
    /// tint worked back out of the captured title bar). Grey levels: dark Acrylic, light Acrylic.
    const DARK_ACRYLIC: [f32; 2] = [54.0, 146.0];
    const LIGHT_ACRYLIC: [f32; 2] = [136.0, 227.0];

    /// `top` (premultiplied, as egui blends) over an opaque `bottom`.
    fn over(top: Color32, bottom: [f32; 3]) -> [f32; 3] {
        let a = f32::from(top.a()) / 255.0;
        let t = [top.r(), top.g(), top.b()].map(f32::from);
        [0, 1, 2].map(|i| t[i] + bottom[i] * (1.0 - a))
    }

    fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
        let lum = |c: [f32; 3]| {
            let lin = c.map(|v| {
                let v = v / 255.0;
                if v <= 0.039_28 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2]
        };
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    fn rgb(h: Hex) -> [f32; 3] {
        let [r, g, b, _] = h.0.to_srgba_unmultiplied();
        [r, g, b].map(f32::from)
    }

    /// Every text colour is at least 4.5:1 wherever it is drawn: the bare glass (title bar),
    /// panels (over their own shadow, as drawn) and dialogs; text also on every button and field
    /// fill, and dim text (placeholders) on a resting field. Hovered and pressed widgets draw
    /// `text`. The light themes' green and amber are the mockup's own and get 3.5:1; they are
    /// always drawn next to an icon (â— and âš ).
    ///
    /// Glass themes are checked over the desktop they are made for: a dark one behind the dark
    /// theme (the darkest Acrylic), a light one behind the light theme (the brightest). The
    /// owner chose the mockup's colours exactly (2026-12-14), which do not hold 4.5:1 over the
    /// opposite: a white window behind glass-dark brings its grey labels to 2.3..3.6:1, a black
    /// one behind glass-light to 3.7..4.2:1. The glass tint setting darkens or lightens the glass
    /// for those desktops.
    #[test]
    fn text_is_readable_on_every_ground() {
        for t in Theme::builtin() {
            let backdrops: Vec<[f32; 3]> = match (t.glass, t.dark) {
                // The measured Acrylic, and the theme's own scene ground that is painted over it.
                (true, true) => vec![[DARK_ACRYLIC[0]; 3], rgb(t.scene_ground)],
                (true, false) => vec![[LIGHT_ACRYLIC[1]; 3], rgb(t.scene_ground)],
                (false, _) => vec![rgb(t.window_bg)],
            };
            let least = |name: &str| {
                if !t.dark && (name.starts_with("success") || name.starts_with("warning")) {
                    3.5
                } else {
                    4.5
                }
            };
            for backdrop in backdrops {
                let chrome = if t.glass {
                    over(t.glass_tint.color(), backdrop)
                } else {
                    backdrop
                };
                // Only a solid panel has an outer shadow under its fill.
                let under = if t.glass {
                    chrome
                } else {
                    over(t.panel_shadow.color(), chrome)
                };
                let panel = over(t.panel_fill.color(), under);
                let dialog = over(t.dialog_fill.color(), chrome);
                // A dialog window blurs the app behind it, which is no brighter or darker than
                // the desktop extremes.
                let dialog_window = if t.glass {
                    over(t.dialog_glass.color(), backdrop)
                } else {
                    dialog
                };
                let grounds = [
                    ("glass", chrome),
                    ("panel", panel),
                    ("dialog", dialog),
                    ("dialog window", dialog_window),
                ];
                let widgets = [
                    ("widget", t.widget_fill),
                    ("hovered widget", t.widget_hover),
                    ("pressed widget", t.widget_active),
                ]
                .map(|(name, fill)| (name, over(fill.color(), panel)));
                let texts = [
                    ("text", t.text, 3),
                    ("text_dim", t.text_dim, 1),
                    ("text_faint", t.text_faint, 0),
                    ("accent text", t.accent_fg_hex(), 0),
                    ("success", t.success, 0),
                    ("warning", t.warning, 0),
                    ("danger", t.danger, 0),
                ];
                for (name, colour, on_widgets) in texts {
                    let extra = &widgets[..on_widgets];
                    for (ground, bg) in grounds.iter().chain(extra) {
                        let r = contrast(rgb(colour), *bg);
                        assert!(
                            r >= least(name),
                            "{}: {name} on {ground} over {backdrop:?} is {r:.2}:1",
                            t.name
                        );
                    }
                }
                // A dialog's footer band and a segmented control's track are sunk into the
                // dialog; a selected segment is raised out of the track.
                for dialog in [dialog, dialog_window] {
                    let well = over(t.inset_fill.color(), dialog);
                    let segment = over(t.raised_fill.color(), well);
                    for (name, colour, bg) in [
                        ("text on a well", t.text, well),
                        ("text_dim on a well", t.text_dim, well),
                        ("dialog_text_dim on a dialog", t.dialog_text_dim, dialog),
                        ("dialog_text_dim on a well", t.dialog_text_dim, well),
                        (
                            "dialog_text_dim on a field",
                            t.dialog_text_dim,
                            over(t.widget_fill.color(), dialog),
                        ),
                        ("text on a selected segment", t.text, segment),
                        ("danger on a well", t.danger, well),
                        ("success on a well", t.success, well),
                        ("on_accent on accent", t.on_accent, rgb(t.accent)),
                    ] {
                        let r = contrast(rgb(colour), bg);
                        assert!(
                            r >= least(name),
                            "{}: {name} over {backdrop:?} is {r:.2}:1",
                            t.name
                        );
                    }
                }
                let term = over(t.terminal_background(), chrome);
                assert!(contrast(rgb(t.terminal_fg), term) >= 7.0, "{}", t.name);
            }
        }
    }

    /// The tokens stay neutral: no colour of the window, panels, dialogs or terminal leans
    /// blue (the owner's choice, T10.3). Accent and status colours are exempt.
    #[test]
    fn surfaces_are_neutral_not_navy() {
        for t in Theme::builtin() {
            for (name, h) in [
                ("window_bg", t.window_bg),
                ("glass_tint", t.glass_tint),
                ("dialog_fill", t.dialog_fill),
                ("dialog_glass", t.dialog_glass),
                ("terminal_bg", t.terminal_bg),
                ("text", t.text),
                ("text_dim", t.text_dim),
                ("text_faint", t.text_faint),
                ("dialog_text_dim", t.dialog_text_dim),
            ] {
                let [r, g, b] = rgb(h);
                assert!(
                    b - r.min(g) <= 8.0,
                    "{}: {name} {:?} leans blue",
                    t.name,
                    rgb(h)
                );
            }
            // A scene theme tints its panels with its colour (orange, green, orchid), never
            // with blue: blue stays below the larger of red and green.
            let [r, g, b] = rgb(t.panel_fill);
            assert!(
                b - r.max(g) <= 8.0,
                "{}: panel_fill {:?} leans blue",
                t.name,
                [r, g, b]
            );
        }
    }

    /// egui's own styles take the scale: `.small()` text (drop-downs, notes) is caption-sized,
    /// not egui's 9 pt.
    #[test]
    fn egui_text_styles_follow_the_type_scale() {
        let ctx = egui::Context::default();
        let theme = Theme::glass_dark();
        theme.apply(&ctx);
        let styles = ctx.global_style().text_styles.clone();
        let size = |s: TextStyle| styles[&s].size;
        assert_eq!(size(TextStyle::Small), theme.size.caption);
        assert_eq!(size(TextStyle::Body), theme.size.body);
        assert_eq!(size(TextStyle::Button), theme.size.body);
        assert_eq!(size(TextStyle::Heading), theme.size.title);
        assert_eq!(
            styles[&TextStyle::Monospace].family,
            egui::FontFamily::Monospace
        );
        // Both of egui's styles, so a Windows light/dark switch keeps the sizes.
        let light = ctx.style_of(egui::Theme::Light);
        assert_eq!(
            light.text_styles[&TextStyle::Small].size,
            theme.size.caption
        );
    }

    #[test]
    fn a_theme_file_can_change_part_of_the_scale() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("big.toml"),
            "name = \"big\"\n[size]\nbody = 15.0\n",
        )
        .unwrap();
        let reg = ThemeRegistry::load(Some(dir.path()));
        let big = reg.get("big").unwrap();
        assert_eq!(big.size.body, 15.0);
        assert_eq!(big.size.caption, TypeScale::default().caption);
    }

    #[test]
    fn switching_theme_restyles_egui_at_runtime() {
        let ctx = egui::Context::default();
        Theme::glass_dark().apply(&ctx);
        assert!(ctx.global_style().visuals.dark_mode);
        let light = Theme::solid_light();
        light.apply(&ctx);
        let v = ctx.global_style().visuals.clone();
        assert!(!v.dark_mode);
        assert_eq!(v.panel_fill, light.panel_fill.color());
        assert_eq!(v.override_text_color, Some(light.text.color()));
    }
    #[test]
    fn icon_tints_read_on_every_panel_and_light_themes_only_darken_them() {
        for t in Theme::builtin() {
            let ground = t.panel_ground();
            for hex in crate::ui::icon_chooser::TINTS {
                let c = crate::ui::icon_set::parse_color(hex).unwrap();
                let shown = t.readable_icon(c);
                let r = contrast_ratio(shown, ground);
                assert!(
                    r >= Theme::ICON_CONTRAST,
                    "{}: tint {hex} shown as {shown:?} is {r:.2}:1 on {ground:?}",
                    t.name
                );
                if t.dark {
                    assert_eq!(shown, c, "{}: dark themes keep the tint", t.name);
                } else {
                    let (was, is) = (egui::ecolor::Hsva::from(c), egui::ecolor::Hsva::from(shown));
                    assert!(is.v <= was.v, "{}: {hex} only gets darker", t.name);
                    if was.s > 0.2 {
                        let d = (is.h - was.h).abs().min(1.0 - (is.h - was.h).abs());
                        assert!(
                            d < 0.02,
                            "{}: {hex} keeps its hue ({} vs {})",
                            t.name,
                            was.h,
                            is.h
                        );
                    }
                }
            }
            // The default icon colour and the folder count's text on its pill.
            let r = contrast_ratio(t.accent_fg(), ground);
            assert!(
                r >= Theme::ICON_CONTRAST,
                "{}: accent icons are {r:.2}:1",
                t.name
            );
            let pill = super::over(t.widget_fill.color(), ground);
            let r = contrast_ratio(t.text_dim.color(), pill);
            assert!(r >= 4.5, "{}: the folder count is {r:.2}:1", t.name);
        }
        // A dark user colour on a light panel is already readable and stays as it is.
        let light = Theme::aurora(false);
        let navy_ish = Color32::from_rgb(40, 40, 120);
        assert_eq!(light.readable_icon(navy_ish), navy_ish);
    }
}
