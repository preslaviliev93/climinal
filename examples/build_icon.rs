//! Renders the app icon from its SVG masters into PNGs and a multi-size .ico.
//!
//!     cargo run --example build_icon
//!
//! Sizes up to 24 px use `climinal-small.svg` (a simplified, bolder drawing); larger sizes use
//! `climinal.svg`. Outputs go to `assets/icon/` and are committed, so normal builds don't need this.

use std::path::Path;

use resvg::{tiny_skia, usvg};

const ICO_SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];
const SMALL_MAX: u32 = 24;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icon");
    let big = load(&dir.join("climinal.svg"))?;
    let small = load(&dir.join("climinal-small.svg"))?;

    let mut ico = ico::IconDir::new(ico::ResourceType::Icon);
    for size in ICO_SIZES {
        let tree = if size <= SMALL_MAX { &small } else { &big };
        let rgba = render(tree, size);
        let image = ico::IconImage::from_rgba_data(size, size, rgba);
        ico.add_entry(ico::IconDirEntry::encode(&image)?);
        println!("ico layer {size}x{size}");
    }
    ico.write(std::fs::File::create(dir.join("climinal.ico"))?)?;

    for size in [16, 24, 32, 48, 256, 512] {
        let tree = if size <= SMALL_MAX { &small } else { &big };
        save_png(
            &dir.join(format!("climinal-{size}.png")),
            size,
            &render(tree, size),
        )?;
    }
    println!("wrote {}", dir.display());
    Ok(())
}

fn load(path: &Path) -> Result<usvg::Tree, Box<dyn std::error::Error>> {
    let data = std::fs::read(path)?;
    Ok(usvg::Tree::from_data(
        &data,
        &usvg::Options::default(),
        &usvg::Resolvers::default(),
    )?)
}

/// Renders to straight (non-premultiplied) RGBA, which both PNG and ICO expect.
fn render(tree: &usvg::Tree, size: u32) -> Vec<u8> {
    let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("non-zero size");
    let scale = size as f32 / tree.size().width();
    resvg::render(
        tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect()
}

fn save_png(path: &Path, size: u32, rgba: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let image = ico::IconImage::from_rgba_data(size, size, rgba.to_vec());
    image.write_png(std::fs::File::create(path)?)?;
    Ok(())
}
