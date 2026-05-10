//! Stage 1: PDF rasterization + page-layout analysis. See `docs/design.md` §6.

pub mod analyzer;
pub mod raster;
pub mod reading_order;

use std::fs;
use std::path::{Path, PathBuf};

use bindery_ir::layout::{
    BBox, LayoutDocument, LayoutPage, Region, RegionId, RegionMetadata, RegionType,
};
use bindery_ir::metadata::SourceMetadata;
use thiserror::Error;
use tracing::{info, warn};

pub use analyzer::{LayoutAnalyzer, TesseractLayoutAnalyzer};
pub use raster::{
    PdfTextSegment, RasterError, extract_embedded_text, render_pages_to_pngs,
};

#[derive(Debug, Error)]
pub enum LayoutError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("image error: {0}")]
    Image(#[from] image::ImageError),
    #[error("rasterization error: {0}")]
    Raster(#[from] raster::RasterError),
    #[error("analyzer error: {0}")]
    Analyzer(String),
}

pub type Result<T, E = LayoutError> = std::result::Result<T, E>;

/// User-facing options for Stage 1.
#[derive(Debug, Clone)]
pub struct LayoutOptions {
    pub pdf_path: PathBuf,
    pub out_dir: PathBuf,
    pub dpi: u32,
    /// Optional override directory holding `pdfium.dll` / `libpdfium.so` /
    /// `libpdfium.dylib`. If `None`, the default search (current dir, then
    /// system) is used.
    pub pdfium_lib_dir: Option<PathBuf>,
    /// Cap on the number of pages processed; useful for iteration on large PDFs.
    pub max_pages: Option<u32>,
}

/// Run Stage 1: rasterize the PDF and analyze each page layout.
pub fn run<A: LayoutAnalyzer>(
    opts: &LayoutOptions,
    analyzer: &A,
) -> Result<LayoutDocument> {
    fs::create_dir_all(&opts.out_dir)?;
    let pages_dir = opts.out_dir.join("pages");
    fs::create_dir_all(&pages_dir)?;

    info!(pdf = %opts.pdf_path.display(), dpi = opts.dpi, "rasterizing PDF");
    let rasterized = render_pages_to_pngs(
        &opts.pdf_path,
        &pages_dir,
        opts.dpi,
        opts.pdfium_lib_dir.as_deref(),
        opts.max_pages,
    )?;
    info!(page_count = rasterized.pages.len(), "rasterized");

    let mut layout_pages: Vec<LayoutPage> = Vec::with_capacity(rasterized.pages.len());
    let total = rasterized.pages.len();
    for (idx, raster_page) in rasterized.pages.iter().enumerate() {
        let page_num = (idx + 1) as u32;
        let page_image = image::open(&raster_page.absolute_path)?;
        let text_regions = analyzer
            .analyze(&page_image, page_num)
            .map_err(|e| LayoutError::Analyzer(e.to_string()))?;
        let text_regions = enrich_with_pdf_text(text_regions, &raster_page.pdf_text_segments);
        let regions = merge_text_and_figures(text_regions, &raster_page.figure_bboxes, page_num);
        if regions.is_empty() {
            warn!(page_num, "analyzer returned no regions");
        }
        let figure_count = regions
            .iter()
            .filter(|r| matches!(r.region_type, RegionType::Figure))
            .count();
        if page_num % 10 == 0 || page_num == 1 || idx + 1 == total {
            info!(
                page_num,
                total,
                regions = regions.len(),
                figures = figure_count,
                "analyzed"
            );
        }
        let reading_order = reading_order::compute(&regions);
        let rel_path = relative_to(&opts.out_dir, &raster_page.absolute_path);
        layout_pages.push(LayoutPage {
            page_num,
            image_path: rel_path,
            width_px: raster_page.width_px,
            height_px: raster_page.height_px,
            dpi: opts.dpi,
            regions,
            reading_order,
        });
    }

    let metadata = SourceMetadata {
        source_path: opts.pdf_path.clone(),
        page_count: layout_pages.len() as u32,
        embedded_title: rasterized.embedded_title,
        embedded_author: rasterized.embedded_author,
        embedded_creation_date: None,
    };
    let doc = LayoutDocument {
        source_pdf: opts.pdf_path.clone(),
        metadata,
        pages: layout_pages,
    };

    let layout_json = opts.out_dir.join("layout.json");
    fs::write(
        &layout_json,
        serde_json::to_string_pretty(&doc).expect("serialize"),
    )?;
    info!(path = %layout_json.display(), "wrote layout.json");
    Ok(doc)
}

/// Attach PDF native text to each text region by gathering segments whose
/// bbox is mostly inside the region's bbox, sorted in reading order
/// (y-asc, then x-asc) and joined with single spaces. Regions without any
/// matching segment keep `pdf_native_text = None`.
fn enrich_with_pdf_text(
    mut regions: Vec<Region>,
    segments: &[PdfTextSegment],
) -> Vec<Region> {
    if segments.is_empty() {
        return regions;
    }
    for region in &mut regions {
        if region.pdf_native_text.is_some() {
            continue;
        }
        let mut hits: Vec<&PdfTextSegment> = segments
            .iter()
            .filter(|seg| segment_inside_region(&seg.bbox, &region.bbox))
            .collect();
        if hits.is_empty() {
            continue;
        }
        hits.sort_by_key(|s| (s.bbox.y_min, s.bbox.x_min));
        let mut joined = String::new();
        for s in hits {
            let chunk = s.text.trim();
            if chunk.is_empty() {
                continue;
            }
            if !joined.is_empty() && !joined.ends_with(char::is_whitespace) {
                joined.push(' ');
            }
            joined.push_str(chunk);
        }
        if !joined.trim().is_empty() {
            region.pdf_native_text = Some(joined);
        }
    }
    regions
}

fn segment_inside_region(seg: &BBox, region: &BBox) -> bool {
    let area = seg.area();
    if area == 0 {
        return false;
    }
    intersection_area(seg, region) * 2 > area
}

/// Combine the analyzer's text regions with figure bboxes from PDF object
/// enumeration. A text region whose center sits inside a figure (>50% area
/// overlap) is dropped, so OCR'd captions/labels printed on top of an
/// embedded image don't pollute the running text.
fn merge_text_and_figures(
    text_regions: Vec<Region>,
    figure_bboxes: &[BBox],
    page_num: u32,
) -> Vec<Region> {
    let kept_text: Vec<Region> = text_regions
        .into_iter()
        .filter(|t| !overlaps_majority(&t.bbox, figure_bboxes))
        .collect();

    let next_id_start = kept_text.len() as u32;
    let figure_regions: Vec<Region> = figure_bboxes
        .iter()
        .enumerate()
        .map(|(i, bb)| Region {
            id: RegionId::new(page_num, next_id_start + i as u32),
            region_type: RegionType::Figure,
            bbox: *bb,
            confidence: 1.0,
            metadata: RegionMetadata::default(),
            pdf_native_text: None,
        })
        .collect();

    let mut all = kept_text;
    all.extend(figure_regions);
    all
}

fn overlaps_majority(text: &BBox, figures: &[BBox]) -> bool {
    let text_area = text.area();
    if text_area == 0 {
        return false;
    }
    figures
        .iter()
        .any(|f| intersection_area(text, f) * 2 > text_area)
}

fn intersection_area(a: &BBox, b: &BBox) -> u64 {
    let x_min = a.x_min.max(b.x_min);
    let x_max = a.x_max.min(b.x_max);
    let y_min = a.y_min.max(b.y_min);
    let y_max = a.y_max.min(b.y_max);
    if x_max <= x_min || y_max <= y_min {
        return 0;
    }
    u64::from(x_max - x_min) * u64::from(y_max - y_min)
}

fn relative_to(base: &Path, target: &Path) -> PathBuf {
    target
        .strip_prefix(base)
        .map(PathBuf::from)
        .unwrap_or_else(|_| target.to_path_buf())
}

#[allow(dead_code)]
fn _ensure_unique_ids(regions: &[Region]) {
    let mut seen = std::collections::HashSet::<&RegionId>::new();
    for r in regions {
        debug_assert!(seen.insert(&r.id), "duplicate region id: {}", r.id);
    }
}
