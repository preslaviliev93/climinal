//! Terminal colour schemes and mapping of alacritty colours (named / 256 / truecolor) to egui.
//!
//! Built in: climinal's own `default-dark` / `default-light`, and well-known palettes under the
//! MIT licence: Solarized (© 2011 Ethan Schoonover), Gruvbox (© Pavel Pertsev), Dracula
//! (© 2016 Dracula Theme), Nord (© 2016 Sven Greb), One Dark (© GitHub Inc., Atom) and
//! Tokyo Night (© 2018 Enkia). Users add their own as `schemes/*.toml` (see [`parse_scheme`]).

use std::borrow::Cow;
use std::path::Path;

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use eframe::egui::Color32;

/// The 16 ANSI colours plus foreground/background/cursor.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorScheme {
    pub name: Cow<'static, str>,
    pub foreground: Color32,
    pub background: Color32,
    pub cursor: Color32,
    /// black, red, green, yellow, blue, magenta, cyan, white, then the 8 bright variants.
    pub ansi: [Color32; 16],
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

impl ColorScheme {
    pub const DEFAULT_DARK: ColorScheme = ColorScheme {
        name: Cow::Borrowed("default-dark"),
        // The mockup's terminal: text #F4F4F5, prompt green #5EE0A8, folder yellow #E8C26A.
        foreground: rgb(0xf4f4f5),
        background: rgb(0x0e0e10),
        cursor: rgb(0x3dd9c1),
        ansi: [
            rgb(0x26262a),
            rgb(0xff6b6b),
            rgb(0x5ee0a8),
            rgb(0xe8c26a),
            rgb(0x5ea7ff),
            rgb(0xc792ea),
            rgb(0x5ec8ff),
            rgb(0xd0d0d6),
            rgb(0x6e6e78),
            rgb(0xff8f8f),
            rgb(0x7ff0c0),
            rgb(0xffdd8a),
            rgb(0x8cc2ff),
            rgb(0xdcb4f5),
            rgb(0x8fdcff),
            rgb(0xffffff),
        ],
    };

    pub const DEFAULT_LIGHT: ColorScheme = ColorScheme {
        name: Cow::Borrowed("default-light"),
        // The mockup's terminal: text #1C1C1E, prompt green #0E7F55, folder yellow #8A5A00.
        foreground: rgb(0x1c1c1e),
        background: rgb(0xffffff),
        cursor: rgb(0x0b6b5e),
        ansi: [
            rgb(0x202024),
            rgb(0xc8323c),
            rgb(0x0e7f55),
            rgb(0x8a5a00),
            rgb(0x1f5fbf),
            rgb(0x9b3fb5),
            rgb(0x0b7f9c),
            rgb(0xa8a8b0),
            rgb(0x6a6a72),
            rgb(0xe0444f),
            rgb(0x15b373),
            rgb(0xc98a10),
            rgb(0x3a7be0),
            rgb(0xb65fd1),
            rgb(0x1898b8),
            rgb(0x7a7a84),
        ],
    };

    /// A scheme from its colours: foreground, background, cursor, then the 16 ANSI ones.
    const fn of(name: &'static str, fg: u32, bg: u32, cursor: u32, ansi: [u32; 16]) -> Self {
        let mut colors = [Color32::BLACK; 16];
        let mut i = 0;
        while i < 16 {
            colors[i] = rgb(ansi[i]);
            i += 1;
        }
        Self {
            name: Cow::Borrowed(name),
            foreground: rgb(fg),
            background: rgb(bg),
            cursor: rgb(cursor),
            ansi: colors,
        }
    }

    /// The schemes climinal ships.
    pub fn builtin() -> Vec<ColorScheme> {
        let solarized = |name, fg, bg, cursor| {
            Self::of(
                name,
                fg,
                bg,
                cursor,
                [
                    0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5,
                    0x002b36, 0xcb4b16, 0x586e75, 0x657b83, 0x839496, 0x6c71c4, 0x93a1a1, 0xfdf6e3,
                ],
            )
        };
        vec![
            Self::DEFAULT_DARK,
            Self::DEFAULT_LIGHT,
            solarized("solarized-dark", 0x839496, 0x002b36, 0x93a1a1),
            solarized("solarized-light", 0x657b83, 0xfdf6e3, 0x586e75),
            Self::of(
                "gruvbox-dark",
                0xebdbb2,
                0x282828,
                0xebdbb2,
                [
                    0x282828, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984,
                    0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
                ],
            ),
            Self::of(
                "dracula",
                0xf8f8f2,
                0x282a36,
                0xf8f8f2,
                [
                    0x21222c, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xff79c6, 0x8be9fd, 0xf8f8f2,
                    0x6272a4, 0xff6e6e, 0x69ff94, 0xffffa5, 0xd6acff, 0xff92df, 0xa4ffff, 0xffffff,
                ],
            ),
            Self::of(
                "nord",
                0xd8dee9,
                0x2e3440,
                0xd8dee9,
                [
                    0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0,
                    0x4c566a, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
                ],
            ),
            Self::of(
                "one-dark",
                0xabb2bf,
                0x282c34,
                0x528bff,
                [
                    0x282c34, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf,
                    0x5c6370, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xffffff,
                ],
            ),
            Self::of(
                "tokyo-night",
                0xc0caf5,
                0x1a1b26,
                0xc0caf5,
                [
                    0x15161e, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6,
                    0x414868, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
                ],
            ),
        ]
    }

    /// Resolves a cell colour. `overrides` are colours the program set via OSC 4/10/11.
    pub fn resolve(&self, color: Color, overrides: &Colors) -> Color32 {
        match color {
            Color::Spec(c) => to_color32(c),
            Color::Indexed(i) => overrides[i as usize]
                .map(to_color32)
                .unwrap_or_else(|| self.indexed(i)),
            Color::Named(n) => overrides[n]
                .map(to_color32)
                .unwrap_or_else(|| self.named(n)),
        }
    }

    pub fn named(&self, n: NamedColor) -> Color32 {
        use NamedColor::*;
        match n {
            Foreground | BrightForeground => self.foreground,
            Background => self.background,
            Cursor => self.cursor,
            DimForeground => dim(self.foreground),
            DimBlack => dim(self.ansi[0]),
            DimRed => dim(self.ansi[1]),
            DimGreen => dim(self.ansi[2]),
            DimYellow => dim(self.ansi[3]),
            DimBlue => dim(self.ansi[4]),
            DimMagenta => dim(self.ansi[5]),
            DimCyan => dim(self.ansi[6]),
            DimWhite => dim(self.ansi[7]),
            other => {
                let i = other as usize;
                if i < 16 {
                    self.ansi[i]
                } else {
                    self.foreground
                }
            }
        }
    }

    /// The xterm 256-colour palette: 16 scheme colours, a 6×6×6 cube, then 24 greys.
    pub fn indexed(&self, i: u8) -> Color32 {
        match i {
            0..=15 => self.ansi[i as usize],
            16..=231 => {
                let i = i - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                Color32::from_rgb(level(i / 36), level((i / 6) % 6), level(i % 6))
            }
            232..=255 => {
                let v = 8 + (i - 232) * 10;
                Color32::from_rgb(v, v, v)
            }
        }
    }
}

fn to_color32(c: Rgb) -> Color32 {
    Color32::from_rgb(c.r, c.g, c.b)
}

/// SGR 2 "faint": two thirds of the brightness, like xterm.
pub fn dim(c: Color32) -> Color32 {
    let f = |v: u8| ((u16::from(v) * 2) / 3) as u8;
    Color32::from_rgba_premultiplied(f(c.r()), f(c.g()), f(c.b()), c.a())
}

/// Reads a scheme file: `foreground`, `background`, optional `cursor` and the tables `[normal]`
/// and `[bright]` with `black red green yellow blue magenta cyan white` (`#rrggbb`). alacritty's
/// theme files (`[colors.primary]`, `[colors.normal]`, … with `0xrrggbb`) read as they are.
/// `file_name` names it when the file doesn't (`name = "…"`).
pub fn parse_scheme(text: &str, file_name: &str) -> Result<ColorScheme, String> {
    use toml::{Table, Value};
    let root: Table = toml::from_str(text).map_err(|e| e.message().trim().to_owned())?;
    let colors = root
        .get("colors")
        .and_then(Value::as_table)
        .unwrap_or(&root);
    let primary = colors
        .get("primary")
        .and_then(Value::as_table)
        .unwrap_or(colors);
    let color = |table: &Table, path: &str, key: &str| -> Result<Color32, String> {
        let shown = if path.is_empty() {
            key.to_owned()
        } else {
            format!("{path}.{key}")
        };
        let value = table
            .get(key)
            .ok_or_else(|| format!("`{shown}` is missing"))?;
        let text = value
            .as_str()
            .ok_or_else(|| format!("`{shown}` must be a colour like \"#1e2430\""))?;
        parse_color(text).ok_or_else(|| format!("`{shown}` is not a colour: {text:?}"))
    };
    let foreground = color(primary, "", "foreground")?;
    let background = color(primary, "", "background")?;
    let cursor = match colors.get("cursor") {
        Some(Value::Table(t)) => color(t, "cursor", "cursor")?,
        Some(_) => color(colors, "", "cursor")?,
        None => foreground,
    };
    const NAMES: [&str; 8] = [
        "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
    ];
    let mut ansi = [Color32::BLACK; 16];
    for (half, table_name) in ["normal", "bright"].into_iter().enumerate() {
        let table = colors
            .get(table_name)
            .and_then(Value::as_table)
            .ok_or_else(|| format!("the `[{table_name}]` colours are missing"))?;
        for (i, name) in NAMES.into_iter().enumerate() {
            ansi[half * 8 + i] = color(table, table_name, name)?;
        }
    }
    let name = root
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(file_name);
    Ok(ColorScheme {
        name: Cow::Owned(name.to_owned()),
        foreground,
        background,
        cursor,
        ansi,
    })
}

/// `#rrggbb` or alacritty's `0xrrggbb`.
fn parse_color(text: &str) -> Option<Color32> {
    let hex = text
        .trim()
        .strip_prefix('#')
        .or_else(|| text.trim().strip_prefix("0x"))?;
    if hex.len() != 6 {
        return None;
    }
    u32::from_str_radix(hex, 16).ok().map(rgb)
}

/// All schemes: built in, then the user's `schemes/*.toml` (one with a built-in name replaces it).
#[derive(Debug, Clone)]
pub struct SchemeRegistry {
    schemes: Vec<ColorScheme>,
    /// Files that couldn't be read: "name.toml: what's wrong".
    pub problems: Vec<String>,
}

impl SchemeRegistry {
    pub fn load(dir: Option<&Path>) -> Self {
        let mut schemes = ColorScheme::builtin();
        let mut problems = Vec::new();
        let mut files: Vec<_> = dir
            .and_then(|d| std::fs::read_dir(d).ok())
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("toml"))
            })
            .collect();
        files.sort();
        for path in files {
            let file = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let stem = path
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let read = std::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|text| parse_scheme(&text, &stem));
            match read {
                Ok(s) => {
                    schemes.retain(|o| o.name != s.name);
                    schemes.push(s);
                }
                Err(e) => {
                    tracing::warn!(%file, "colour scheme not loaded: {e}");
                    problems.push(format!("{file}: {e}"));
                }
            }
        }
        Self { schemes, problems }
    }

    /// The names to offer: `auto` (follows the theme), then every scheme.
    pub fn names(&self) -> Vec<String> {
        std::iter::once("auto".to_owned())
            .chain(self.schemes.iter().map(|s| s.name.to_string()))
            .collect()
    }

    /// The scheme called `name`, if there is one (`auto` isn't).
    pub fn get(&self, name: &str) -> Option<&ColorScheme> {
        self.schemes.iter().find(|s| s.name == name.trim())
    }

    /// The scheme called `name`; `auto` (or one that doesn't exist) is the default dark or
    /// light one, following the UI theme.
    pub fn resolve(&self, name: &str, dark_ui: bool) -> ColorScheme {
        if let Some(s) = self.schemes.iter().find(|s| s.name == name.trim()) {
            return s.clone();
        }
        if !name.trim().eq_ignore_ascii_case("auto") {
            tracing::warn!(name, "unknown colour scheme, following the theme");
        }
        if dark_ui {
            ColorScheme::DEFAULT_DARK
        } else {
            ColorScheme::DEFAULT_LIGHT
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xterm_256_palette() {
        let s = ColorScheme::DEFAULT_DARK;
        assert_eq!(s.indexed(1), s.ansi[1]);
        assert_eq!(s.indexed(16), Color32::from_rgb(0, 0, 0));
        assert_eq!(s.indexed(196), Color32::from_rgb(255, 0, 0));
        assert_eq!(s.indexed(21), Color32::from_rgb(0, 0, 255));
        assert_eq!(s.indexed(231), Color32::from_rgb(255, 255, 255));
        assert_eq!(s.indexed(232), Color32::from_rgb(8, 8, 8));
        assert_eq!(s.indexed(255), Color32::from_rgb(238, 238, 238));
    }

    #[test]
    fn named_and_overridden_colours() {
        let s = ColorScheme::DEFAULT_DARK;
        let mut colors = Colors::default();
        assert_eq!(
            s.resolve(Color::Named(NamedColor::BrightRed), &colors),
            s.ansi[9]
        );
        assert_eq!(
            s.resolve(Color::Named(NamedColor::Foreground), &colors),
            s.foreground
        );
        assert_eq!(
            s.resolve(Color::Spec(Rgb { r: 1, g: 2, b: 3 }), &colors),
            Color32::from_rgb(1, 2, 3)
        );
        colors[NamedColor::Red] = Some(Rgb { r: 9, g: 9, b: 9 });
        assert_eq!(
            s.resolve(Color::Named(NamedColor::Red), &colors),
            Color32::from_rgb(9, 9, 9)
        );
        assert_eq!(
            s.resolve(Color::Indexed(1), &colors),
            Color32::from_rgb(9, 9, 9)
        );
    }

    #[test]
    fn auto_follows_the_ui() {
        let reg = SchemeRegistry::load(None);
        assert_eq!(reg.resolve("auto", true).name, "default-dark");
        assert_eq!(reg.resolve("auto", false).name, "default-light");
        assert_eq!(reg.resolve("default-light", true).name, "default-light");
        assert_eq!(reg.resolve("nord", false).name, "nord");
        // Unknown: like auto.
        assert_eq!(reg.resolve("gone", true).name, "default-dark");
        let names = reg.names();
        assert_eq!(names[0], "auto");
        assert!(names.len() >= 10, "{names:?}");
    }

    #[test]
    fn built_in_schemes_are_distinct_and_readable() {
        let all = ColorScheme::builtin();
        for s in &all {
            assert_ne!(s.foreground, s.background, "{}", s.name);
            assert_eq!(all.iter().filter(|o| o.name == s.name).count(), 1);
        }
        let solarized = all.iter().find(|s| s.name == "solarized-dark").unwrap();
        assert_eq!(solarized.background, rgb(0x002b36));
        assert_eq!(solarized.ansi[1], rgb(0xdc322f));
    }

    const OCEAN: &str = r##"
name = "Ocean"
foreground = "#c0c5ce"
background = "#2b303b"

[normal]
black = "#2b303b"
red = "#bf616a"
green = "#a3be8c"
yellow = "#ebcb8b"
blue = "#8fa1b3"
magenta = "#b48ead"
cyan = "#96b5b4"
white = "#c0c5ce"

[bright]
black = "#65737e"
red = "#bf616a"
green = "#a3be8c"
yellow = "#ebcb8b"
blue = "#8fa1b3"
magenta = "#b48ead"
cyan = "#96b5b4"
white = "#eff1f5"
"##;

    #[test]
    fn a_scheme_file_reads_in_either_layout() {
        let s = parse_scheme(OCEAN, "ocean-file").unwrap();
        assert_eq!(s.name, "Ocean");
        assert_eq!(s.background, rgb(0x2b303b));
        assert_eq!(s.cursor, s.foreground, "no cursor: the foreground");
        assert_eq!(s.ansi[8], rgb(0x65737e));
        assert_eq!(s.ansi[15], rgb(0xeff1f5));
        // alacritty's own theme files: [colors.primary] etc., 0x colours.
        let alacritty = OCEAN
            .replace("name = \"Ocean\"\n", "")
            .replace("foreground", "[colors.primary]\nforeground")
            .replace("[normal]", "[colors.normal]")
            .replace("[bright]", "[colors.bright]")
            .replace("\"#", "\"0x")
            + "\n[colors.cursor]\ncursor = \"#ff0000\"\ntext = \"#000000\"\n";
        let a = parse_scheme(&alacritty, "ocean-alacritty").unwrap();
        assert_eq!(a.name, "ocean-alacritty", "named after the file");
        assert_eq!(a.ansi, s.ansi);
        assert_eq!(a.cursor, rgb(0xff0000));
    }

    #[test]
    fn a_bad_scheme_file_says_what_is_wrong() {
        let missing = OCEAN.replace("red = \"#bf616a\"\n", "");
        let e = parse_scheme(&missing, "x").unwrap_err();
        assert!(e.contains("normal.red"), "{e}");
        let bad = OCEAN.replace("#2b303b\"\n\n[normal]", "blue\"\n\n[normal]");
        let e = parse_scheme(&bad, "x").unwrap_err();
        assert!(e.contains("background") && e.contains("blue"), "{e}");
        assert!(parse_scheme("= =", "x").is_err());
    }

    #[test]
    fn schemes_load_from_a_folder_with_their_problems() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ocean.toml"), OCEAN).unwrap();
        std::fs::write(dir.path().join("broken.toml"), "foreground = 3").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "not a scheme").unwrap();
        let reg = SchemeRegistry::load(Some(dir.path()));
        assert_eq!(reg.resolve("Ocean", true).background, rgb(0x2b303b));
        assert_eq!(reg.problems.len(), 1, "{:?}", reg.problems);
        assert!(
            reg.problems[0].starts_with("broken.toml:"),
            "{:?}",
            reg.problems
        );
        assert!(reg.names().iter().any(|n| n == "Ocean"));
        // No folder at all is fine.
        let none = SchemeRegistry::load(Some(&dir.path().join("missing")));
        assert!(none.problems.is_empty());
    }
}
