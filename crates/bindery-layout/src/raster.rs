//! Pdfium-backed PDF rasterization.
//!
//! Phase 1: render every page at a fixed DPI to PNG. Embedded image
//! extraction (design §6.2 step 2) is deferred to Phase 2.

use std::path::{Path, PathBuf};

use bindery_ir::layout::BBox;
use pdfium_render::prelude::*;
use thiserror::Error;
use tracing::debug;

#[derive(Debug, Error)]
pub enum RasterError {
    #[error("failed to load pdfium library: {0}")]
    Bind(String),
    #[error("failed to open PDF {path}: {message}")]
    OpenPdf { path: PathBuf, message: String },
    #[error("failed to render page {page_num}: {message}")]
    Render { page_num: u32, message: String },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("image error: {0}")]
    Image(#[from] image::ImageError),
}

#[derive(Debug)]
pub struct RasterizedPdf {
    pub pages: Vec<RasterizedPage>,
    pub embedded_title: Option<String>,
    pub embedded_author: Option<String>,
}

#[derive(Debug)]
pub struct RasterizedPage {
    pub absolute_path: PathBuf,
    pub width_px: u32,
    pub height_px: u32,
    /// Bounding boxes of embedded image objects on this page, in pixel
    /// coordinates of the rasterized image (origin top-left).
    pub figure_bboxes: Vec<BBox>,
    /// PDF embedded text layer broken into segments, with each segment's
    /// bbox already converted to image-pixel coordinates. Empty when the
    /// PDF has no text layer for this page.
    pub pdf_text_segments: Vec<PdfTextSegment>,
}

/// A run of text from the PDF's embedded text layer with its position in
/// the rasterized image's pixel coordinates (origin top-left).
#[derive(Debug, Clone)]
pub struct PdfTextSegment {
    pub bbox: BBox,
    pub text: String,
}

/// Rasterize every page of the PDF at `dpi` into `pages_dir/p{NNN}.png`.
///
/// If `max_pages` is `Some(n)`, only the first `n` pages are rasterized.
pub fn render_pages_to_pngs(
    pdf_path: &Path,
    pages_dir: &Path,
    dpi: u32,
    pdfium_lib_dir: Option<&Path>,
    max_pages: Option<u32>,
) -> Result<RasterizedPdf, RasterError> {
    let pdfium = bind_pdfium(pdfium_lib_dir)?;
    let document = pdfium
        .load_pdf_from_file(pdf_path, None)
        .map_err(|e| RasterError::OpenPdf {
            path: pdf_path.to_path_buf(),
            message: e.to_string(),
        })?;

    let scale = dpi as f32 / 72.0;
    let render_config = PdfRenderConfig::new().scale_page_by_factor(scale);

    let total_pages = document.pages().len() as u32;
    let cap = max_pages.unwrap_or(u32::MAX) as usize;
    let to_render = (total_pages as usize).min(cap);
    tracing::info!(total_pages, to_render, "opened PDF");

    let mut out = Vec::with_capacity(to_render);
    for (idx, page) in document.pages().iter().take(cap).enumerate() {
        let page_num = (idx + 1) as u32;
        if page_num % 25 == 0 || page_num == 1 {
            tracing::info!(page_num, total = to_render, "rasterizing");
        }
        let bitmap = page
            .render_with_config(&render_config)
            .map_err(|e| RasterError::Render {
                page_num,
                message: e.to_string(),
            })?;
        let image = bitmap.as_image();
        let (w, h) = (image.width(), image.height());
        let png_path = pages_dir.join(format!("p{:03}.png", page_num));
        image.save(&png_path)?;
        let figure_bboxes = collect_image_bboxes(&page, w, h, scale);
        let pdf_text_segments = collect_pdf_text_segments(&page, h, scale);
        debug!(
            page_num,
            path = %png_path.display(),
            w,
            h,
            figures = figure_bboxes.len(),
            text_segments = pdf_text_segments.len(),
            "rasterized page"
        );
        out.push(RasterizedPage {
            absolute_path: png_path,
            width_px: w,
            height_px: h,
            figure_bboxes,
            pdf_text_segments,
        });
    }

    let meta = document.metadata();
    let embedded_title = meta_tag(&meta, PdfDocumentMetadataTagType::Title);
    let embedded_author = meta_tag(&meta, PdfDocumentMetadataTagType::Author);

    Ok(RasterizedPdf {
        pages: out,
        embedded_title,
        embedded_author,
    })
}

/// Enumerate embedded image objects on a page and return their bounding
/// boxes in rasterized pixel coordinates.
///
/// Skips images that are too small (< 30 px on a side) and those that fill
/// most of the page (>= 80% area), to avoid emitting the page-fill scan as
/// a "figure". Coordinate conversion: PDF native is points (origin
/// bottom-left); rasterized image is pixels (origin top-left).
fn collect_image_bboxes(page: &PdfPage<'_>, w: u32, h: u32, scale: f32) -> Vec<BBox> {
    let page_h_pt = page.height().value;
    let mut out = Vec::new();
    let page_area = u64::from(w) * u64::from(h);
    for obj in page.objects().iter() {
        if obj.as_image_object().is_none() {
            continue;
        }
        let Ok(quad) = obj.bounds() else { continue };
        let left_pt = quad.left().value.min(quad.right().value);
        let right_pt = quad.left().value.max(quad.right().value);
        let bottom_pt = quad.bottom().value.min(quad.top().value);
        let top_pt = quad.bottom().value.max(quad.top().value);

        let x_min = (left_pt * scale).floor().max(0.0) as u32;
        let x_max = ((right_pt * scale).ceil() as u32).min(w);
        // PDF y grows upward; image y grows downward.
        let y_min = (((page_h_pt - top_pt) * scale).floor().max(0.0)) as u32;
        let y_max = ((((page_h_pt - bottom_pt) * scale).ceil()) as u32).min(h);

        if x_max <= x_min + 30 || y_max <= y_min + 30 {
            continue;
        }
        let bbox = BBox { x_min, y_min, x_max, y_max };
        if bbox.area() * 100 >= page_area * 80 {
            // page-fill background scan; skip
            continue;
        }
        out.push(bbox);
    }
    // Drop images fully contained inside another image (duplicates / shadows).
    let mut dedup: Vec<BBox> = Vec::with_capacity(out.len());
    for b in &out {
        let contained = dedup.iter().any(|outer| {
            outer.x_min <= b.x_min
                && outer.y_min <= b.y_min
                && outer.x_max >= b.x_max
                && outer.y_max >= b.y_max
                && (outer != b)
        });
        if !contained {
            dedup.push(*b);
        }
    }
    dedup
}

/// Extract the embedded text layer of every page (or up to `max_pages`).
///
/// Returns `(page_num, text)` for each page. Pages without an embedded text
/// layer come back as empty strings. This is the `pdfium-render` text
/// extractor (whatever PDF parser pdfium uses), not OCR — so it is the
/// closest thing to "ground truth" we can get for born-digital PDFs.
pub fn extract_embedded_text(
    pdf_path: &Path,
    pdfium_lib_dir: Option<&Path>,
    max_pages: Option<u32>,
) -> Result<Vec<(u32, String)>, RasterError> {
    let pdfium = bind_pdfium(pdfium_lib_dir)?;
    let document = pdfium
        .load_pdf_from_file(pdf_path, None)
        .map_err(|e| RasterError::OpenPdf {
            path: pdf_path.to_path_buf(),
            message: e.to_string(),
        })?;
    let cap = max_pages.unwrap_or(u32::MAX) as usize;
    let mut out = Vec::new();
    for (idx, page) in document.pages().iter().take(cap).enumerate() {
        let page_num = (idx + 1) as u32;
        let text = page
            .text()
            .map(|t| t.all())
            .unwrap_or_default();
        out.push((page_num, text));
    }
    Ok(out)
}

/// Iterate the PDF's embedded text segments for this page, converting
/// each segment's bbox from PDF-points (origin bottom-left) into image
/// pixels (origin top-left). Empty Vec when no text layer is present.
fn collect_pdf_text_segments(
    page: &PdfPage<'_>,
    page_height_px: u32,
    scale: f32,
) -> Vec<PdfTextSegment> {
    let mut out = Vec::new();
    let Ok(text) = page.text() else { return out };
    for seg in text.segments().iter() {
        let bounds = seg.bounds();
        let left_pt = bounds.left().value;
        let right_pt = bounds.right().value;
        let bottom_pt = bounds.bottom().value;
        let top_pt = bounds.top().value;
        // PDF y grows up; image y grows down.
        let x_min = (left_pt * scale).floor().max(0.0) as u32;
        let x_max = ((right_pt * scale).ceil() as u32).min(page_height_px.saturating_mul(10));
        let y_min_f = (page_height_px as f32) - (top_pt * scale);
        let y_max_f = (page_height_px as f32) - (bottom_pt * scale);
        let y_min = y_min_f.floor().max(0.0) as u32;
        let y_max = y_max_f.ceil().max(0.0) as u32;
        if x_max <= x_min || y_max <= y_min {
            continue;
        }
        let s = seg.text();
        if s.trim().is_empty() {
            continue;
        }
        out.push(PdfTextSegment {
            bbox: BBox { x_min, y_min, x_max, y_max },
            text: s,
        });
    }
    out
}

fn bind_pdfium(lib_dir: Option<&Path>) -> Result<Pdfium, RasterError> {
    let bindings = if let Some(dir) = lib_dir {
        let candidate = Pdfium::pdfium_platform_library_name_at_path(dir);
        Pdfium::bind_to_library(candidate)
    } else {
        let here = Pdfium::pdfium_platform_library_name_at_path("./");
        Pdfium::bind_to_library(here).or_else(|_| Pdfium::bind_to_system_library())
    }
    .map_err(|e| RasterError::Bind(e.to_string()))?;
    Ok(Pdfium::new(bindings))
}

fn meta_tag(
    meta: &PdfMetadata<'_>,
    tag: PdfDocumentMetadataTagType,
) -> Option<String> {
    let value = meta.get(tag)?.value().to_string();
    if value.is_empty() { None } else { Some(value) }
}
