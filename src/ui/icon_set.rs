//! Bookmark and folder icons: any Phosphor icon by name (`phosphor:hard-drives`) or an image
//! copied into the `icons/` folder (`file:<name>.png`); a curated list for the chooser; and a cache
//! that loads those images on a worker thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Vec2};
use egui_phosphor::regular as ph;
use sha2::{Digest, Sha256};

pub const PHOSPHOR: &str = "phosphor:";
pub const FILE: &str = "file:";

/// Custom images are stored at this size (square, transparent around).
pub const IMAGE_SIZE: u32 = 64;
/// Bigger files are refused before they are read.
const MAX_IMPORT_BYTES: u64 = 20 * 1024 * 1024;
/// Stored icons are small; anything bigger in `icons/` isn't ours.
const MAX_STORED_BYTES: u64 = 1024 * 1024;

/// Shown first in the chooser: things people connect to.
pub const CURATED: &[&str] = &[
    "hard-drives",
    "hard-drive",
    "desktop-tower",
    "desktop",
    "laptop",
    "monitor",
    "database",
    "share-network",
    "network",
    "wifi-high",
    "cell-tower",
    "broadcast",
    "cloud",
    "cloud-arrow-up",
    "cube",
    "package",
    "stack",
    "cpu",
    "circuitry",
    "memory",
    "terminal-window",
    "terminal",
    "code",
    "git-branch",
    "linux-logo",
    "windows-logo",
    "apple-logo",
    "android-logo",
    "lock",
    "shield",
    "shield-check",
    "key",
    "globe",
    "globe-hemisphere-west",
    "house",
    "buildings",
    "factory",
    "briefcase",
    "flask",
    "test-tube",
    "bug",
    "wrench",
    "gear",
    "rocket",
    "lightning",
    "fire",
    "chart-line",
    "printer",
    "camera",
    "video-camera",
    "phone",
    "envelope",
    "game-controller",
    "users",
    "user",
    "star",
    "heart",
    "flag",
    "bookmark-simple",
    "folder",
    "archive",
    "plugs",
    "thermometer",
    "car",
];

/// Every Phosphor icon as (kebab-case name, glyph), in the crate's (alphabetical) order.
pub fn all() -> &'static [(String, &'static str)] {
    static ALL: OnceLock<Vec<(String, &'static str)>> = OnceLock::new();
    ALL.get_or_init(|| {
        ph::ICONS
            .iter()
            .map(|(name, glyph)| (name.to_ascii_lowercase().replace('_', "-"), *glyph))
            .collect()
    })
}

/// The glyph of a Phosphor icon by its kebab-case name.
pub fn glyph(name: &str) -> Option<&'static str> {
    static BY_NAME: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    BY_NAME
        .get_or_init(|| all().iter().map(|(n, g)| (n.as_str(), *g)).collect())
        .get(name.trim())
        .copied()
}

/// What an icon setting names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon<'a> {
    Glyph(&'static str),
    /// An image in `icons/`.
    File(&'a str),
}

/// `phosphor:<name>` or `file:<name>`; None for anything else (the default icon is used).
pub fn parse(spec: &str) -> Option<Icon<'_>> {
    let spec = spec.trim();
    if let Some(name) = spec.strip_prefix(PHOSPHOR) {
        return glyph(name).map(Icon::Glyph);
    }
    let name = spec.strip_prefix(FILE)?;
    valid_file_name(name).then_some(Icon::File(name))
}

/// A plain file name in `icons/`: a bookmarks file from elsewhere can't point outside it.
pub fn valid_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

/// `#rrggbb` → colour.
pub fn parse_color(hex: &str) -> Option<Color32> {
    let hex = hex.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some(Color32::from_rgb(byte(0)?, byte(2)?, byte(4)?))
}

/// Colour → `#rrggbb`.
pub fn color_hex(c: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

/// Reads an image (PNG, JPEG or ICO), fits it into [`IMAGE_SIZE`]² (centred, transparent
/// around), stores it in `dir` as `<name>-<hash>.png` and returns that file name. The copy is
/// what bookmarks use, so the original can be deleted. Slow: call it on a worker thread.
pub fn import(src: &Path, dir: &Path) -> Result<String, String> {
    let size = std::fs::metadata(src)
        .map_err(|e| format!("Cannot read {}: {e}", src.display()))?
        .len();
    if size > MAX_IMPORT_BYTES {
        return Err("That image is too big (over 20 MB).".to_owned());
    }
    let bytes = std::fs::read(src).map_err(|e| format!("Cannot read {}: {e}", src.display()))?;
    let png = to_icon_png(&bytes)?;
    let hash: String = Sha256::digest(&png)[..4]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let stem: String = src
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(
            |c| match c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                true => c.to_ascii_lowercase(),
                false => '-',
            },
        )
        .take(32)
        .collect();
    let stem = stem.trim_matches('-');
    let name = match stem {
        "" => format!("icon-{hash}.png"),
        stem => format!("{stem}-{hash}.png"),
    };
    std::fs::create_dir_all(dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let path = dir.join(&name);
    if !path.is_file() {
        crate::config::write_atomic(&path, &png).map_err(|e| format!("{e:#}"))?;
    }
    tracing::info!(icon = %name, "custom icon imported");
    Ok(name)
}

/// Decodes `bytes` (size-limited, so a crafted file can't exhaust memory) and makes the stored
/// PNG.
fn to_icon_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    if reader.format().is_none() {
        return Err("Not a PNG, JPEG or ICO image.".to_owned());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|e| format!("Cannot read the image: {e}"))?;
    let fitted = image.resize(
        IMAGE_SIZE,
        IMAGE_SIZE,
        image::imageops::FilterType::Lanczos3,
    );
    let mut square = image::RgbaImage::new(IMAGE_SIZE, IMAGE_SIZE);
    let x = (IMAGE_SIZE - fitted.width()) / 2;
    let y = (IMAGE_SIZE - fitted.height()) / 2;
    image::imageops::overlay(&mut square, &fitted.to_rgba8(), x.into(), y.into());
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(square)
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| format!("Cannot convert the image: {e}"))?;
    Ok(png)
}

/// Reads a stored icon (worker thread).
fn load(path: &Path) -> Option<egui::ColorImage> {
    let size = std::fs::metadata(path).ok()?.len();
    if size > MAX_STORED_BYTES {
        tracing::warn!(path = %path.display(), "icon file too big, ignored");
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(512);
    limits.max_image_height = Some(512);
    reader.limits(limits);
    match reader.decode() {
        Ok(image) => {
            let rgba = image.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            Some(egui::ColorImage::from_rgba_unmultiplied(size, &rgba))
        }
        Err(e) => {
            tracing::warn!(path = %path.display(), "cannot read icon: {e}");
            None
        }
    }
}

enum Slot {
    Loading,
    Ready(egui::TextureHandle),
    Failed,
}

/// Textures of custom icons, loaded on first use on a worker thread (the icon's default glyph
/// shows until then).
pub struct IconCache {
    dir: Option<PathBuf>,
    slots: RefCell<HashMap<String, Slot>>,
    tx: mpsc::Sender<(String, Option<egui::ColorImage>)>,
    rx: mpsc::Receiver<(String, Option<egui::ColorImage>)>,
}

impl IconCache {
    /// `dir` is the `icons/` folder (None: custom icons are never shown).
    pub fn new(dir: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            dir,
            slots: RefCell::default(),
            tx,
            rx,
        }
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Takes in loaded images. Call once a frame.
    pub fn poll(&self, ctx: &egui::Context) {
        while let Ok((name, image)) = self.rx.try_recv() {
            let slot = match image {
                Some(image) => Slot::Ready(ctx.load_texture(
                    format!("icon:{name}"),
                    image,
                    egui::TextureOptions::LINEAR,
                )),
                None => Slot::Failed,
            };
            self.slots.borrow_mut().insert(name, slot);
        }
    }

    /// The texture of `icons/<name>`, or None while it loads (or if it can't be read).
    pub fn texture(&self, ctx: &egui::Context, name: &str) -> Option<egui::TextureId> {
        if let Some(slot) = self.slots.borrow().get(name) {
            return match slot {
                Slot::Ready(t) => Some(t.id()),
                Slot::Loading | Slot::Failed => None,
            };
        }
        let dir = self.dir.as_ref()?;
        if !valid_file_name(name) {
            return None;
        }
        let path = dir.join(name);
        let (tx, ctx2, name2) = (self.tx.clone(), ctx.clone(), name.to_owned());
        let spawned = std::thread::Builder::new()
            .name("icon load".into())
            .spawn(move || {
                let _ = tx.send((name2, load(&path)));
                ctx2.request_repaint();
            });
        let slot = match spawned {
            Ok(_) => Slot::Loading,
            Err(_) => Slot::Failed,
        };
        self.slots.borrow_mut().insert(name.to_owned(), slot);
        None
    }

    /// What to draw for an icon setting: an image, or a glyph (`fallback` when the setting names
    /// nothing usable or its image isn't loaded yet).
    pub fn resolve(
        &self,
        ctx: &egui::Context,
        spec: Option<&str>,
        fallback: &'static str,
    ) -> Drawn {
        match spec.and_then(parse) {
            Some(Icon::Glyph(g)) => Drawn::Glyph(g),
            Some(Icon::File(name)) => match self.texture(ctx, name) {
                Some(t) => Drawn::Image(t),
                None => Drawn::Glyph(fallback),
            },
            None => Drawn::Glyph(fallback),
        }
    }
}

/// An icon ready to paint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Drawn {
    Glyph(&'static str),
    Image(egui::TextureId),
}

impl Drawn {
    /// Paints the icon centred on `center`, `size` points tall. Images keep their own colours.
    pub fn paint(self, painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
        match self {
            Drawn::Glyph(g) => {
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    g,
                    FontId::proportional(size),
                    color,
                );
            }
            Drawn::Image(t) => {
                let rect = Rect::from_center_size(center, Vec2::splat(size));
                let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                painter.image(t, rect, uv, Color32::WHITE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_settings() {
        for name in CURATED {
            assert!(glyph(name).is_some(), "{name} is not a Phosphor icon");
        }
        assert!(all().len() > 1000);
        assert_eq!(glyph("hard-drives"), Some(ph::HARD_DRIVES));
        assert_eq!(
            parse("phosphor:linux-logo"),
            Some(Icon::Glyph(ph::LINUX_LOGO))
        );
        assert_eq!(
            parse(" file:web-1a2b.png "),
            Some(Icon::File("web-1a2b.png"))
        );
        for bad in [
            "phosphor:no-such-icon",
            "file:../secret.png",
            "file:C:\\x.png",
            "file:.hidden",
            "file:",
            "hard-drives",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        assert_eq!(
            parse_color("#5ec8ff"),
            Some(Color32::from_rgb(0x5e, 0xc8, 0xff))
        );
        assert_eq!(parse_color("5ec8ff"), None);
        assert_eq!(parse_color("#5ec8f"), None);
        assert_eq!(color_hex(Color32::from_rgb(1, 2, 255)), "#0102ff");
    }

    fn write_image(path: &Path, w: u32, h: u32, format: image::ImageFormat) {
        let img = image::RgbaImage::from_fn(w, h, |x, _| {
            image::Rgba([(x * 255 / w.max(1)) as u8, 80, 200, 255])
        });
        let img = image::DynamicImage::ImageRgba8(img);
        match format {
            image::ImageFormat::Jpeg => img.to_rgb8().save_with_format(path, format).unwrap(),
            _ => img.save_with_format(path, format).unwrap(),
        }
    }

    #[test]
    fn imported_images_are_copied_and_survive_the_original() {
        let src_dir = tempfile::tempdir().unwrap();
        let icons = tempfile::tempdir().unwrap();
        let mut names = Vec::new();
        for (file, w, h, format) in [
            ("Wide Logo.png", 300, 100, image::ImageFormat::Png),
            ("photo.jpg", 50, 80, image::ImageFormat::Jpeg),
            ("app.ico", 32, 32, image::ImageFormat::Ico),
        ] {
            let src = src_dir.path().join(file);
            write_image(&src, w, h, format);
            let name = import(&src, icons.path()).unwrap();
            std::fs::remove_file(&src).unwrap();
            let stored = load(&icons.path().join(&name)).expect(&name);
            assert_eq!(stored.resolution(), [IMAGE_SIZE as usize; 2], "{name}");
            assert!(parse(&format!("file:{name}")).is_some(), "{name}");
            names.push(name);
        }
        assert!(names[0].starts_with("wide-logo-"), "{}", names[0]);
        // The wide image is centred: transparent above, opaque in the middle.
        let wide = load(&icons.path().join(&names[0])).unwrap();
        assert_eq!(wide.pixels()[0].a(), 0);
        assert_eq!(wide.pixels()[32 * 64 + 32].a(), 255);

        let junk = src_dir.path().join("notes.png");
        std::fs::write(&junk, b"not an image").unwrap();
        assert!(import(&junk, icons.path()).is_err());
        assert!(import(&src_dir.path().join("missing.png"), icons.path()).is_err());
    }
}
