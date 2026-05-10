//! Render region overlays onto page images for debugging.
//! See `docs/design.md` §11.3.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use bindery_ir::layout::{LayoutDocument, Region, RegionType};
use image::{Rgba, RgbaImage};
use tracing::info;

pub fn render(layout_dir: &Path, out_dir: &Path) -> Result<()> {
    let layout_path = layout_dir.join("layout.json");
    let raw = fs::read_to_string(&layout_path)
        .with_context(|| format!("reading {}", layout_path.display()))?;
    let layout: LayoutDocument = serde_json::from_str(&raw)
        .context("parsing layout.json")?;

    fs::create_dir_all(out_dir)?;

    for page in &layout.pages {
        let img_path: PathBuf = if page.image_path.is_absolute() {
            page.image_path.clone()
        } else {
            layout_dir.join(&page.image_path)
        };
        let mut img = image::open(&img_path)
            .with_context(|| format!("opening {}", img_path.display()))?
            .to_rgba8();

        for region in &page.regions {
            draw_region(&mut img, region);
        }

        let out_path = out_dir.join(format!("p{:03}.overlay.png", page.page_num));
        img.save(&out_path)?;
        info!(path = %out_path.display(), "wrote overlay");
    }

    Ok(())
}

fn draw_region(img: &mut RgbaImage, region: &Region) {
    let [r, g, b] = region_color(&region.region_type);
    let stroke = Rgba([r, g, b, 255]);
    let fill = Rgba([r, g, b, 48]);
    let bb = region.bbox;
    let (w, h) = img.dimensions();
    let x0 = bb.x_min.min(w.saturating_sub(1));
    let y0 = bb.y_min.min(h.saturating_sub(1));
    let x1 = bb.x_max.min(w.saturating_sub(1));
    let y1 = bb.y_max.min(h.saturating_sub(1));

    // translucent fill
    for y in y0..y1 {
        for x in x0..x1 {
            blend_pixel(img, x, y, fill);
        }
    }
    // 2px border
    for x in x0..x1 {
        for dy in 0..2 {
            put(img, x, y0.saturating_add(dy), stroke);
            put(img, x, y1.saturating_sub(dy), stroke);
        }
    }
    for y in y0..y1 {
        for dx in 0..2 {
            put(img, x0.saturating_add(dx), y, stroke);
            put(img, x1.saturating_sub(dx), y, stroke);
        }
    }
}

fn put(img: &mut RgbaImage, x: u32, y: u32, c: Rgba<u8>) {
    let (w, h) = img.dimensions();
    if x < w && y < h {
        img.put_pixel(x, y, c);
    }
}

fn blend_pixel(img: &mut RgbaImage, x: u32, y: u32, fill: Rgba<u8>) {
    let (w, h) = img.dimensions();
    if x >= w || y >= h {
        return;
    }
    let dst = img.get_pixel(x, y);
    let a = fill.0[3] as u16;
    let inv = 255 - a;
    let mix = |s: u8, d: u8| -> u8 {
        ((s as u16 * a + d as u16 * inv) / 255) as u8
    };
    img.put_pixel(
        x,
        y,
        Rgba([
            mix(fill.0[0], dst.0[0]),
            mix(fill.0[1], dst.0[1]),
            mix(fill.0[2], dst.0[2]),
            255,
        ]),
    );
}

pub fn region_color(rt: &RegionType) -> [u8; 3] {
    match rt {
        RegionType::Heading { .. } => [220, 50, 50],
        RegionType::Paragraph => [50, 100, 220],
        RegionType::Figure => [220, 180, 50],
        RegionType::Caption { .. } => [180, 130, 50],
        RegionType::Table => [120, 50, 180],
        RegionType::Footnote => [80, 180, 80],
        RegionType::Header => [150, 150, 150],
        RegionType::Footer => [150, 150, 150],
        RegionType::PageNumber => [200, 200, 200],
        RegionType::Unknown => [100, 100, 100],
    }
}
