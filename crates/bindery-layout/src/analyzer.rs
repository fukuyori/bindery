//! Layout analyzer trait + Tesseract hOCR-based implementation.
//!
//! Phase 1 scope:
//! - Run Tesseract in hOCR mode against each page image
//! - Each `ocr_par` becomes a `Region` (typed `Paragraph` by default)
//! - Heading detection: paragraphs whose median line height exceeds
//!   1.3× the page-wide median become `Heading { level_hint: 1 }`
//! - Header/Footer/PageNumber detection is deferred to Phase 2

use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use bindery_ir::layout::{
    BBox, Region, RegionId, RegionMetadata, RegionType,
};
use image::DynamicImage;
use regex::Regex;
use scraper::{Html, Selector};
use thiserror::Error;
use tracing::{debug, warn};

#[derive(Debug, Error)]
pub enum AnalyzerError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("image error: {0}")]
    Image(#[from] image::ImageError),
    #[error("tesseract failed (exit {code:?}): {stderr}")]
    Tesseract { code: Option<i32>, stderr: String },
    #[error("hOCR parse error: {0}")]
    Hocr(String),
}

pub trait LayoutAnalyzer {
    type Error: std::error::Error + Send + Sync + 'static;
    fn analyze(&self, image: &DynamicImage, page_num: u32) -> Result<Vec<Region>, Self::Error>;
}

/// Tesseract-based analyzer using hOCR output.
#[derive(Debug, Clone)]
pub struct TesseractLayoutAnalyzer {
    pub command: PathBuf,
    pub language: String,
    pub heading_height_ratio: f32,
}

impl Default for TesseractLayoutAnalyzer {
    fn default() -> Self {
        Self {
            command: PathBuf::from("tesseract"),
            language: "eng".into(),
            heading_height_ratio: 1.3,
        }
    }
}

impl LayoutAnalyzer for TesseractLayoutAnalyzer {
    type Error = AnalyzerError;

    fn analyze(&self, image: &DynamicImage, page_num: u32) -> Result<Vec<Region>, Self::Error> {
        let hocr = run_hocr(&self.command, &self.language, image)?;
        let mut paras = parse_hocr_paragraphs(&hocr)?;
        debug!(page_num, count = paras.len(), "parsed paragraphs from hOCR");

        // Heading detection: compare each paragraph's typical line height to
        // the page-wide body baseline, computed as the median across *all*
        // lines (not per-paragraph medians, which get inflated by headings).
        let mut all_line_heights: Vec<u32> =
            paras.iter().flat_map(|p| p.line_heights.iter().copied()).collect();
        if let Some(body) = median(&mut all_line_heights) {
            let threshold = body as f32 * self.heading_height_ratio;
            for p in &mut paras {
                let mut local = p.line_heights.clone();
                let line_h = median(&mut local).unwrap_or(body);
                if (line_h as f32) >= threshold {
                    p.classify_as_heading = true;
                }
            }
        }

        let mut regions = Vec::with_capacity(paras.len());
        for (idx, p) in paras.into_iter().enumerate() {
            let region_type = if p.classify_as_heading {
                RegionType::Heading { level_hint: 1 }
            } else {
                RegionType::Paragraph
            };
            regions.push(Region {
                id: RegionId::new(page_num, idx as u32),
                region_type,
                bbox: p.bbox,
                confidence: p.confidence,
                metadata: RegionMetadata::default(),
                pdf_native_text: None,
            });
        }
        Ok(regions)
    }
}

#[derive(Debug)]
struct HocrParagraph {
    bbox: BBox,
    confidence: f32,
    line_heights: Vec<u32>,
    classify_as_heading: bool,
}

fn run_hocr(
    command: &std::path::Path,
    language: &str,
    image: &DynamicImage,
) -> Result<String, AnalyzerError> {
    let mut png = Vec::new();
    image.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)?;

    let mut child = Command::new(command)
        .arg("-")
        .arg("-")
        .arg("-l")
        .arg(language)
        .arg("--psm")
        .arg("1") // automatic page segmentation with OSD
        .arg("hocr")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&png)?;
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(AnalyzerError::Tesseract {
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn parse_hocr_paragraphs(hocr: &str) -> Result<Vec<HocrParagraph>, AnalyzerError> {
    let bbox_re = Regex::new(r"bbox\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)").unwrap();
    let wconf_re = Regex::new(r"x_wconf\s+(\d+)").unwrap();

    let doc = Html::parse_document(hocr);
    let par_sel = Selector::parse("p.ocr_par").unwrap();
    let line_sel = Selector::parse(".ocr_line").unwrap();
    let word_sel = Selector::parse(".ocrx_word").unwrap();

    let mut out = Vec::new();
    for par in doc.select(&par_sel) {
        let title = par.value().attr("title").unwrap_or("");
        let Some(bbox) = bbox_from_title(&bbox_re, title) else {
            warn!(title, "skipping ocr_par without parseable bbox");
            continue;
        };

        let mut line_heights: Vec<u32> = Vec::new();
        for line in par.select(&line_sel) {
            if let Some(line_bb) = bbox_from_title(&bbox_re, line.value().attr("title").unwrap_or("")) {
                line_heights.push(line_bb.height());
            }
        }
        let mut confidences: Vec<u32> = Vec::new();
        for w in par.select(&word_sel) {
            if let Some(c) = wconf_from_title(&wconf_re, w.value().attr("title").unwrap_or("")) {
                confidences.push(c);
            }
        }
        let conf_mean: f32 = if confidences.is_empty() {
            0.0
        } else {
            (confidences.iter().sum::<u32>() as f32) / (confidences.len() as f32) / 100.0
        };

        out.push(HocrParagraph {
            bbox,
            confidence: conf_mean,
            line_heights,
            classify_as_heading: false,
        });
    }
    Ok(out)
}

fn bbox_from_title(re: &Regex, title: &str) -> Option<BBox> {
    let cap = re.captures(title)?;
    Some(BBox {
        x_min: cap.get(1)?.as_str().parse().ok()?,
        y_min: cap.get(2)?.as_str().parse().ok()?,
        x_max: cap.get(3)?.as_str().parse().ok()?,
        y_max: cap.get(4)?.as_str().parse().ok()?,
    })
}

fn wconf_from_title(re: &Regex, title: &str) -> Option<u32> {
    re.captures(title)?.get(1)?.as_str().parse().ok()
}

fn median(values: &mut [u32]) -> Option<u32> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    Some(values[values.len() / 2])
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<!DOCTYPE html><html><body>
<div class='ocr_carea' title="bbox 0 0 1000 1000">
  <p class='ocr_par' title="bbox 100 100 900 200">
    <span class='ocr_line' title="bbox 100 100 900 150">
      <span class='ocrx_word' title="bbox 100 100 200 150; x_wconf 90">Hello</span>
    </span>
    <span class='ocr_line' title="bbox 100 160 900 200">
      <span class='ocrx_word' title="bbox 100 160 200 200; x_wconf 80">world</span>
    </span>
  </p>
  <p class='ocr_par' title="bbox 100 300 900 500">
    <span class='ocr_line' title="bbox 100 300 900 400">
      <span class='ocrx_word' title="bbox 100 300 400 400; x_wconf 95">BIG</span>
    </span>
  </p>
</div>
</body></html>"#;

    #[test]
    fn parses_paragraphs() {
        let p = parse_hocr_paragraphs(SAMPLE).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].bbox, BBox { x_min: 100, y_min: 100, x_max: 900, y_max: 200 });
        assert!((p[0].confidence - 0.85).abs() < 1e-3);
    }

    #[test]
    fn heading_detection_via_line_height() {
        let analyzer = TesseractLayoutAnalyzer::default();
        let mut paras = parse_hocr_paragraphs(SAMPLE).unwrap();
        // Lines: 50, 40 in para 0; 100 in para 1. Body median = 50, threshold 65.
        let mut all: Vec<u32> = paras.iter().flat_map(|p| p.line_heights.iter().copied()).collect();
        let body = median(&mut all).unwrap();
        let threshold = body as f32 * analyzer.heading_height_ratio;
        for p in &mut paras {
            let mut local = p.line_heights.clone();
            let h = median(&mut local).unwrap();
            if (h as f32) >= threshold {
                p.classify_as_heading = true;
            }
        }
        assert!(!paras[0].classify_as_heading);
        assert!(paras[1].classify_as_heading);
    }

    #[test]
    fn bbox_regex() {
        let re = Regex::new(r"bbox\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)").unwrap();
        assert_eq!(
            bbox_from_title(&re, "bbox 1 2 3 4; baseline 0"),
            Some(BBox { x_min: 1, y_min: 2, x_max: 3, y_max: 4 })
        );
    }
}
