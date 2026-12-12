//! The terminal font (`font_family` setting): the monospaced families installed on the system,
//! and loading one. Both read font files, so they run off the UI thread.

use eframe::egui::FontData;
use fontique::{Collection, CollectionOptions, FontInfo, FontStyle};
use skrifa::MetadataProvider;
use skrifa::instance::{LocationRef, Size};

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
