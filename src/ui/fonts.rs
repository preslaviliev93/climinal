//! Fonts. The terminal font (`font_family` setting): the monospaced families installed on the
//! system, and loading one; both read font files, so they run off the UI thread. The UI font:
//! Windows' own, read once at start-up.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use eframe::egui::epaint::text::VariationCoords;
use eframe::egui::{FontData, FontDefinitions, FontFamily};
use fontique::{Collection, CollectionOptions, FontInfo, FontStyle};
use skrifa::MetadataProvider;
use skrifa::instance::{LocationRef, Size};

/// The UI font's name in egui's font definitions.
const UI_FONT: &str = "climinal-ui";

/// The UI font Windows uses itself: Segoe UI Variable (Windows 11) at its regular weight and
/// "Text" optical size, else Segoe UI (Windows 10). None: neither is installed, and egui's
/// bundled font stays. Read on first use and kept, so reinstalling the fonts (a new terminal
/// font) doesn't read it again; the file is about 2 MB and cached by Windows.
pub fn ui_font() -> Option<Arc<FontData>> {
    static FONT: OnceLock<Option<Arc<FontData>>> = OnceLock::new();
    FONT.get_or_init(|| {
        let started = std::time::Instant::now();
        let dir = std::path::PathBuf::from(std::env::var_os("WINDIR")?).join("Fonts");
        let found = load_ui_font(&dir);
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        match &found {
            Some((file, _)) => tracing::info!(file, ms, "UI font"),
            None => tracing::info!("no Segoe UI font found, using the bundled UI font"),
        }
        found.map(|(_, data)| Arc::new(data))
    })
    .clone()
}

/// The first usable UI font in `dir`, and its file name.
fn load_ui_font(dir: &Path) -> Option<(&'static str, FontData)> {
    // Segoe UI Variable: wght 300–700, opsz 5–36, defaults 400 and 10.5 ("Text"). Set anyway, so
    // a future file with other defaults still gives the regular Text face.
    let variable = VariationCoords::new([("wght", 400.0), ("opsz", 10.5)]);
    [("SegUIVar.ttf", Some(variable)), ("segoeui.ttf", None)]
        .into_iter()
        .find_map(|(file, coords)| {
            let bytes = std::fs::read(dir.join(file)).ok()?;
            // A damaged file is skipped rather than handed to egui.
            skrifa::FontRef::new(&bytes).ok()?;
            let mut data = FontData::from_owned(bytes);
            if let Some(coords) = coords {
                data.tweak.coords = coords;
            }
            Some((file, data))
        })
}

/// Puts the UI font ([`ui_font`]) ahead of egui's bundled one in the proportional family. The
/// bundled font and the icon font stay behind it for the characters it lacks.
pub fn install_ui_font(fonts: &mut FontDefinitions) {
    if let Some(data) = ui_font() {
        add_ui_font(fonts, data);
    }
}

fn add_ui_font(fonts: &mut FontDefinitions, data: Arc<FontData>) {
    fonts.font_data.insert(UI_FONT.into(), data);
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, UI_FONT.into());
}

/// The font climinal brings along (always available, also as the fallback).
pub const BUNDLED: &str = "JetBrains Mono";

/// Whether `name` means the bundled font (empty does too).
pub fn is_bundled(name: &str) -> bool {
    let name = name.trim();
    name.is_empty() || name.eq_ignore_ascii_case(BUNDLED)
}

fn system_fonts() -> Collection {
    Collection::new(CollectionOptions {
        shared: false,
        system_fonts: true,
    })
}

fn face_data(font: &FontInfo) -> Option<FontData> {
    let (blob, _) = font.load(None)?.into_raw_parts();
    Some(FontData::from_blob(blob, font.index()))
}

fn is_monospace(font: &FontInfo) -> bool {
    let Some(blob) = font.load(None) else {
        return false;
    };
    skrifa::FontRef::from_index(blob.as_ref(), font.index()).is_ok_and(|f| {
        f.metrics(Size::unscaled(), LocationRef::default())
            .is_monospace
    })
}

/// The installed monospaced families, sorted, without the bundled one. Reads every font file's
/// header: about a second on a typical system.
pub fn monospace_families() -> Vec<String> {
    let started = std::time::Instant::now();
    let mut fonts = system_fonts();
    let names: Vec<String> = fonts.family_names().map(str::to_owned).collect();
    let mut found: Vec<String> = names
        .into_iter()
        .filter(|name| !is_bundled(name))
        .filter(|name| {
            fonts
                .family_by_name(name)
                .and_then(|f| f.default_font().cloned())
                .is_some_and(|f| is_monospace(&f))
        })
        .collect();
    found.sort_by_key(|n| n.to_lowercase());
    found.dedup();
    tracing::info!(
        count = found.len(),
        ms = started.elapsed().as_millis() as u64,
        "found monospaced fonts"
    );
    found
}

/// The upright face of `family` closest to `weight` (400 regular, 700 bold).
fn closest(faces: &[FontInfo], weight: f32) -> Option<&FontInfo> {
    faces
        .iter()
        .filter(|f| f.style() == FontStyle::Normal)
        .min_by(|a, b| {
            let d = |f: &FontInfo| (f.weight().value() - weight).abs();
            d(a).total_cmp(&d(b))
        })
}

/// `family`'s regular face and its bold one (None when it has no heavier face than regular).
/// Err: not installed, or unreadable.
pub fn load_family(family: &str) -> Result<(FontData, Option<FontData>), String> {
    let mut fonts = system_fonts();
    let info = fonts
        .family_by_name(family)
        .ok_or_else(|| format!("The font “{family}” isn't installed."))?;
    let faces = info.fonts();
    let regular = closest(faces, 400.0)
        .or_else(|| info.default_font())
        .ok_or_else(|| format!("The font “{family}” has no usable face."))?;
    let bold = closest(faces, 700.0).filter(|b| b.weight().value() >= 600.0);
    let regular_data =
        face_data(regular).ok_or_else(|| format!("Cannot read the font “{family}”."))?;
    Ok((regular_data, bold.and_then(face_data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every Windows has Segoe UI; Windows 11 has Segoe UI Variable, whose axes must take the
    /// weight and optical size we set.
    #[cfg(windows)]
    #[test]
    fn the_ui_font_is_windows_own() {
        let dir = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap()).join("Fonts");
        let (file, data) = load_ui_font(&dir).expect("Segoe UI is on every Windows");
        if file == "SegUIVar.ttf" {
            let axes = data.variation_axes();
            for (tag, value) in [(b"wght", 400.0), (b"opsz", 10.5)] {
                let tag = eframe::egui::epaint::text::Tag::new(tag);
                let axis = axes.iter().find(|a| a.tag == tag);
                let axis = axis.unwrap_or_else(|| panic!("no {tag} axis in {axes:?}"));
                assert!(axis.range.contains(value), "{tag} {value} outside {axes:?}");
            }
            assert!(!data.tweak.coords.as_ref().is_empty());
        } else {
            assert_eq!(file, "segoeui.ttf");
            assert!(data.tweak.coords.as_ref().is_empty());
        }
        assert_eq!(ui_font().map(|d| d.bytes().len()), Some(data.bytes().len()));
    }

    #[test]
    fn without_a_usable_segoe_the_bundled_font_stays() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_ui_font(dir.path()).is_none());
        std::fs::write(dir.path().join("SegUIVar.ttf"), b"not a font").unwrap();
        assert!(
            load_ui_font(dir.path()).is_none(),
            "a damaged file is skipped"
        );
    }

    /// Windows 10 has Segoe UI but not Segoe UI Variable (here: a damaged copy of it).
    #[cfg(windows)]
    #[test]
    fn windows_10_gets_segoe_ui() {
        let fonts = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap()).join("Fonts");
        let dir = tempfile::tempdir().unwrap();
        std::fs::copy(fonts.join("segoeui.ttf"), dir.path().join("segoeui.ttf")).unwrap();
        std::fs::write(dir.path().join("SegUIVar.ttf"), b"not a font").unwrap();
        let (file, data) = load_ui_font(dir.path()).unwrap();
        assert_eq!(file, "segoeui.ttf");
        assert!(
            data.tweak.coords.as_ref().is_empty(),
            "a static font has no axes to set"
        );
    }

    #[test]
    fn the_ui_font_goes_ahead_of_the_bundled_one() {
        let mut fonts = FontDefinitions::default();
        let before = fonts.families[&FontFamily::Proportional].clone();
        let data = FontData::from_static(include_bytes!(
            "../../assets/fonts/JetBrainsMonoNL-Regular.ttf"
        ));
        add_ui_font(&mut fonts, Arc::new(data));
        let after = &fonts.families[&FontFamily::Proportional];
        assert_eq!(after[0], UI_FONT);
        assert_eq!(
            after[1..],
            before[..],
            "the bundled fonts stay as fallbacks"
        );
        assert!(fonts.font_data.contains_key(UI_FONT));
    }

    #[test]
    fn the_bundled_name_is_recognised() {
        assert!(is_bundled(""));
        assert!(is_bundled(" jetbrains mono "));
        assert!(!is_bundled("Consolas"));
    }

    /// Windows always has Consolas (and Courier New); Arial is not monospaced.
    #[cfg(windows)]
    #[test]
    fn windows_monospaced_fonts_are_found_and_load() {
        let found = monospace_families();
        assert!(found.iter().any(|f| f == "Consolas"), "{found:?}");
        assert!(!found.iter().any(|f| f == "Arial"), "{found:?}");
        let (regular, bold) = load_family("Consolas").unwrap();
        assert!(regular.bytes().len() > 10_000);
        assert!(bold.is_some(), "Consolas has a bold face");
        assert!(load_family("No Such Font 123").is_err());
    }
}
