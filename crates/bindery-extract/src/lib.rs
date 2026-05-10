//! Stage 2: tagged OCR over layout regions. See `docs/design.md` §7.
//!
//! Phase 1 scope: re-OCR each non-skipped region via Tesseract subprocess,
//! join hyphenated line breaks, drop tables/footnotes (kept as `Paragraph`
//! since Phase 1 layout never tags them differently).

pub mod ocr;
pub mod ollama;
pub mod postprocess;

use std::fs;
use std::path::{Path, PathBuf};

use bindery_ir::extracted::{
    Element, ExtractedDocument, ExtractedPage, FigureAsset, FigureAssetId,
};
use bindery_ir::layout::{BBox, LayoutDocument, LayoutPage, Region, RegionId, RegionType};
use image::GenericImageView;
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::ocr::{OcrEngine, OcrHints, PageSegmentationMode};

#[derive(Debug, Error)]
pub enum ExtractError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("image error: {0}")]
    Image(#[from] image::ImageError),
    #[error("failed to parse {what}: {source}")]
    Parse {
        what: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("OCR error: {0}")]
    Ocr(String),
}

pub type Result<T, E = ExtractError> = std::result::Result<T, E>;

#[derive(Debug)]
pub struct ExtractOptions {
    pub layout_dir: PathBuf,
    pub out_dir: PathBuf,
}

/// Run Stage 2 over the `layout.json` produced by Stage 1.
///
/// Reads `<layout_dir>/layout.json` plus the per-page PNGs it references,
/// runs OCR per region, and writes `<out_dir>/extracted.json` plus
/// `<out_dir>/figures/`.
pub fn run<E: OcrEngine>(opts: &ExtractOptions, engine: &E) -> Result<ExtractedDocument> {
    let layout_path = opts.layout_dir.join("layout.json");
    let raw = fs::read_to_string(&layout_path)?;
    let layout: LayoutDocument = serde_json::from_str(&raw).map_err(|source| {
        ExtractError::Parse { what: "layout.json", source }
    })?;
    info!(pages = layout.pages.len(), "loaded layout document");

    fs::create_dir_all(&opts.out_dir)?;
    let figures_dir = opts.out_dir.join("figures");
    fs::create_dir_all(&figures_dir)?;

    let mut figures: Vec<FigureAsset> = Vec::new();
    let mut pages: Vec<ExtractedPage> = Vec::new();

    let total = layout.pages.len();
    for (idx, layout_page) in layout.pages.iter().enumerate() {
        let mut figure_idx_in_page = 0u32;
        let mut elements = process_page(
            layout_page,
            &opts.layout_dir,
            &figures_dir,
            engine,
            &mut figures,
            &mut figure_idx_in_page,
        )?;
        let page_num = layout_page.page_num;
        if is_toc_dominated(&elements) {
            // Drop all text on TOC-dominated pages but keep any figures so
            // they still get packaged. nav.xhtml provides EPUB navigation.
            let kept: Vec<Element> = elements
                .into_iter()
                .filter(|e| matches!(e, Element::FigureRef { .. }))
                .collect();
            warn!(page_num, "page looks like TOC; dropping its text");
            elements = kept;
        }
        if page_num % 10 == 0 || page_num == 1 || idx + 1 == total {
            info!(page_num, total, elements = elements.len(), "extracted");
        }
        pages.push(ExtractedPage { page_num, elements });
    }

    let doc = ExtractedDocument {
        metadata: layout.metadata.clone(),
        pages,
        figures,
    };

    let out_json = opts.out_dir.join("extracted.json");
    fs::write(&out_json, serde_json::to_string_pretty(&doc).expect("serialize"))?;
    info!(path = %out_json.display(), "wrote extracted.json");
    Ok(doc)
}

fn process_page<E: OcrEngine>(
    page: &LayoutPage,
    layout_dir: &Path,
    figures_dir: &Path,
    engine: &E,
    figures: &mut Vec<FigureAsset>,
    figure_idx_in_page: &mut u32,
) -> Result<Vec<Element>> {
    let img_path = if page.image_path.is_absolute() {
        page.image_path.clone()
    } else {
        layout_dir.join(&page.image_path)
    };
    let page_image = image::open(&img_path)?;

    let region_index: std::collections::HashMap<&RegionId, &Region> =
        page.regions.iter().map(|r| (&r.id, r)).collect();

    let mut elements = Vec::new();
    for region_id in &page.reading_order {
        let Some(region) = region_index.get(region_id) else {
            warn!(?region_id, "reading_order references unknown region");
            continue;
        };
        match &region.region_type {
            RegionType::Header
            | RegionType::Footer
            | RegionType::PageNumber
            | RegionType::Unknown => continue,
            RegionType::Figure => {
                let id = FigureAssetId::new(page.page_num, *figure_idx_in_page);
                *figure_idx_in_page += 1;
                let crop = crop_region(&page_image, region.bbox);
                let file_name = format!("{}.png", id);
                let target = figures_dir.join(&file_name);
                crop.save(&target)?;
                let rel_path = PathBuf::from("figures").join(&file_name);
                figures.push(FigureAsset {
                    id: id.clone(),
                    file_path: rel_path,
                    original_bbox: region.bbox,
                    page_num: page.page_num,
                });
                elements.push(Element::FigureRef {
                    asset_id: id,
                    source_region: region.id.clone(),
                });
            }
            other => {
                let raw_text = if let Some(pdf_text) = region.pdf_native_text.as_deref() {
                    if !pdf_text.trim().is_empty() {
                        debug!(?region_id, "using PDF native text");
                        pdf_text.to_string()
                    } else {
                        ocr_region(&page_image, region, other, engine)?
                    }
                } else {
                    ocr_region(&page_image, region, other, engine)?
                };
                let text = postprocess::clean_text(&raw_text, other);
                if text.trim().is_empty() {
                    debug!(?region_id, "skipping empty text result");
                    continue;
                }
                elements.push(make_element(other, text, region));
            }
        }
    }
    Ok(elements)
}

fn ocr_region<E: OcrEngine>(
    page_image: &image::DynamicImage,
    region: &Region,
    rt: &RegionType,
    engine: &E,
) -> Result<String, ExtractError> {
    let crop = crop_region(page_image, region.bbox);
    let psm = psm_for(rt);
    let hints = OcrHints { region_type: rt.clone(), psm };
    let raw = engine
        .recognize(&crop, hints)
        .map_err(|e| ExtractError::Ocr(e.to_string()))?;
    Ok(raw.text)
}

fn make_element(rt: &RegionType, text: String, region: &Region) -> Element {
    match rt {
        RegionType::Heading { level_hint } => Element::Heading {
            level_hint: *level_hint,
            text,
            source_region: region.id.clone(),
        },
        RegionType::Caption { belongs_to: _ } => Element::Caption {
            text,
            belongs_to: None, // Phase 1: don't bind to figure asset yet
            source_region: region.id.clone(),
        },
        RegionType::Footnote => Element::Footnote {
            marker: postprocess::extract_footnote_marker(&text)
                .unwrap_or_else(|| "?".into()),
            text,
            source_region: region.id.clone(),
        },
        // Paragraph, Table → as Paragraph for Phase 1
        _ => Element::Paragraph {
            ends_mid_sentence: !ends_sentence(&text),
            text,
            source_region: region.id.clone(),
        },
    }
}

fn ends_sentence(s: &str) -> bool {
    matches!(s.trim_end().chars().last(), Some('.' | '!' | '?'))
}

/// A page is "TOC-dominated" if at least half of its text-bearing
/// elements look like TOC entries (label + leader run + page number).
fn is_toc_dominated(elements: &[Element]) -> bool {
    let textual: Vec<&str> = elements
        .iter()
        .filter_map(|e| match e {
            Element::Paragraph { text, .. } => Some(text.as_str()),
            Element::Heading { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    if textual.len() < 2 {
        return false;
    }
    let toc_like = textual
        .iter()
        .filter(|t| postprocess::looks_like_toc_entry(t))
        .count();
    toc_like * 2 >= textual.len()
}

fn psm_for(rt: &RegionType) -> PageSegmentationMode {
    match rt {
        RegionType::Heading { .. } => PageSegmentationMode::SingleLine,
        _ => PageSegmentationMode::SingleBlock,
    }
}

fn crop_region(img: &image::DynamicImage, bbox: BBox) -> image::DynamicImage {
    let (w, h) = img.dimensions();
    let x = bbox.x_min.min(w.saturating_sub(1));
    let y = bbox.y_min.min(h.saturating_sub(1));
    let cw = bbox.width().min(w.saturating_sub(x)).max(1);
    let ch = bbox.height().min(h.saturating_sub(y)).max(1);
    img.crop_imm(x, y, cw, ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ends_sentence_punctuation() {
        assert!(ends_sentence("hello world."));
        assert!(ends_sentence("really?"));
        assert!(!ends_sentence("ended in"));
    }

    #[test]
    fn psm_per_region_type() {
        assert!(matches!(
            psm_for(&RegionType::Heading { level_hint: 1 }),
            PageSegmentationMode::SingleLine
        ));
        assert!(matches!(
            psm_for(&RegionType::Paragraph),
            PageSegmentationMode::SingleBlock
        ));
    }
}
