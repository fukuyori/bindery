//! `bindery verify`: compare OCR output to the PDF's embedded text layer.
//!
//! Token recall = (# distinct words present in both PDF text and OCR text) /
//! (# distinct words in PDF text). Token precision is the symmetric ratio.
//! Both are computed per page in case-insensitive ASCII lowercase, with
//! tokens of >= 2 alphanumeric characters.
//!
//! This is only meaningful when the PDF actually has a text layer. A pure
//! image-only scan will report 0 reference tokens for every page and the
//! recall metric becomes vacuous.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use bindery_ir::extracted::{Element, ExtractedDocument};
use bindery_layout::extract_embedded_text;
use tracing::info;

pub fn run(
    pdf: &Path,
    extracted_dir: &Path,
    pdfium_dir: Option<&Path>,
    max_pages: Option<u32>,
    per_page: bool,
) -> Result<()> {
    info!("loading extracted.json");
    let extracted_json = extracted_dir.join("extracted.json");
    let raw = fs::read_to_string(&extracted_json)
        .with_context(|| format!("reading {}", extracted_json.display()))?;
    let extracted: ExtractedDocument = serde_json::from_str(&raw)?;

    info!(pdf = %pdf.display(), "extracting PDF embedded text");
    let pdf_pages = extract_embedded_text(pdf, pdfium_dir, max_pages)?;

    let mut report = Vec::with_capacity(pdf_pages.len());
    let extracted_by_page: std::collections::HashMap<u32, &_> = extracted
        .pages
        .iter()
        .map(|p| (p.page_num, p))
        .collect();

    for (page_num, pdf_text) in &pdf_pages {
        let ref_tokens = tokenize(pdf_text);
        let hyp_text = extracted_by_page
            .get(page_num)
            .map(|p| concat_text(&p.elements))
            .unwrap_or_default();
        let hyp_tokens = tokenize(&hyp_text);
        let matched = ref_tokens.intersection(&hyp_tokens).count();
        report.push(PageReport {
            page_num: *page_num,
            ref_token_count: ref_tokens.len(),
            hyp_token_count: hyp_tokens.len(),
            matched,
        });
    }

    print_summary(&report);
    if per_page {
        print_per_page(&report);
    }
    print_low_recall_pages(&report);
    Ok(())
}

#[derive(Debug)]
struct PageReport {
    page_num: u32,
    ref_token_count: usize,
    hyp_token_count: usize,
    matched: usize,
}

impl PageReport {
    fn recall(&self) -> Option<f64> {
        (self.ref_token_count > 0)
            .then(|| self.matched as f64 / self.ref_token_count as f64)
    }
    fn precision(&self) -> Option<f64> {
        (self.hyp_token_count > 0)
            .then(|| self.matched as f64 / self.hyp_token_count as f64)
    }
}

fn tokenize(s: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut buf = String::new();
    for c in s.chars() {
        if c.is_alphanumeric() {
            for low in c.to_lowercase() {
                buf.push(low);
            }
        } else if !buf.is_empty() {
            if buf.chars().count() >= 2 {
                out.insert(std::mem::take(&mut buf));
            } else {
                buf.clear();
            }
        }
    }
    if buf.chars().count() >= 2 {
        out.insert(buf);
    }
    out
}

fn concat_text(elements: &[Element]) -> String {
    let mut out = String::new();
    for el in elements {
        match el {
            Element::Heading { text, .. }
            | Element::Paragraph { text, .. }
            | Element::Caption { text, .. }
            | Element::Footnote { text, .. } => {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(text);
            }
            Element::FigureRef { .. } => {}
        }
    }
    out
}

fn print_summary(report: &[PageReport]) {
    let pages_with_ref = report.iter().filter(|r| r.ref_token_count > 0).count();
    let total_ref: usize = report.iter().map(|r| r.ref_token_count).sum();
    let total_hyp: usize = report.iter().map(|r| r.hyp_token_count).sum();
    let total_matched: usize = report.iter().map(|r| r.matched).sum();

    let micro_recall = if total_ref > 0 {
        Some(total_matched as f64 / total_ref as f64)
    } else {
        None
    };
    let micro_precision = if total_hyp > 0 {
        Some(total_matched as f64 / total_hyp as f64)
    } else {
        None
    };

    let macro_recall: Option<f64> = {
        let recalls: Vec<f64> = report.iter().filter_map(|r| r.recall()).collect();
        if recalls.is_empty() {
            None
        } else {
            Some(recalls.iter().sum::<f64>() / recalls.len() as f64)
        }
    };

    println!("=== bindery verify summary ===");
    println!("Pages compared:              {}", report.len());
    println!("Pages with PDF text layer:   {}", pages_with_ref);
    if pages_with_ref == 0 {
        println!();
        println!("WARNING: no page had embedded text — this PDF appears to be a pure scan.");
        println!("Run a side-by-side spot check via `bindery overlay` instead.");
        return;
    }
    println!("Reference tokens (PDF):      {}", total_ref);
    println!("OCR tokens (extracted.json): {}", total_hyp);
    println!("Matched tokens:              {}", total_matched);
    println!();
    if let Some(r) = micro_recall {
        println!("Micro recall    (matched / ref): {:6.2}%", r * 100.0);
    }
    if let Some(p) = micro_precision {
        println!("Micro precision (matched / hyp): {:6.2}%", p * 100.0);
    }
    if let Some(r) = macro_recall {
        println!("Macro recall (page-averaged):    {:6.2}%", r * 100.0);
    }
}

fn print_per_page(report: &[PageReport]) {
    println!();
    println!("=== per-page detail ===");
    println!(
        "{:>5}  {:>8}  {:>8}  {:>8}  {:>8}  {:>8}",
        "page", "ref_tok", "hyp_tok", "matched", "recall", "prec"
    );
    for r in report {
        let recall_s = r
            .recall()
            .map(|v| format!("{:>7.2}%", v * 100.0))
            .unwrap_or_else(|| "      —".into());
        let prec_s = r
            .precision()
            .map(|v| format!("{:>7.2}%", v * 100.0))
            .unwrap_or_else(|| "      —".into());
        println!(
            "{:>5}  {:>8}  {:>8}  {:>8}  {}  {}",
            r.page_num, r.ref_token_count, r.hyp_token_count, r.matched, recall_s, prec_s
        );
    }
}

fn print_low_recall_pages(report: &[PageReport]) {
    let mut low: Vec<&PageReport> = report
        .iter()
        .filter(|r| r.ref_token_count >= 20 && r.recall().is_some_and(|x| x < 0.6))
        .collect();
    low.sort_by(|a, b| {
        a.recall()
            .unwrap_or(0.0)
            .partial_cmp(&b.recall().unwrap_or(0.0))
            .unwrap()
    });
    if low.is_empty() {
        return;
    }
    println!();
    println!("=== pages with recall < 60% (>=20 ref tokens) ===");
    for r in low.iter().take(20) {
        println!(
            "  p{:>3}  ref={:>4}  hyp={:>4}  matched={:>4}  recall={:>5.1}%",
            r.page_num,
            r.ref_token_count,
            r.hyp_token_count,
            r.matched,
            r.recall().unwrap() * 100.0,
        );
    }
    if low.len() > 20 {
        println!("  ... and {} more", low.len() - 20);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_basics() {
        let s = "Hello, World! Hello again.";
        let t = tokenize(s);
        assert!(t.contains("hello"));
        assert!(t.contains("world"));
        assert!(t.contains("again"));
        // single letter A is dropped (< 2 chars)
        assert!(!t.contains("a"));
    }

    #[test]
    fn tokenize_skips_short_words() {
        let s = "I a am bb 12 X";
        let t = tokenize(s);
        assert!(t.contains("am"));
        assert!(t.contains("bb"));
        assert!(t.contains("12"));
        assert!(!t.contains("i"));
        assert!(!t.contains("a"));
        assert!(!t.contains("x"));
    }

    #[test]
    fn matched_tokens_are_set_intersection() {
        let pdf = tokenize("Hello world this is a sentence");
        let ocr = tokenize("HELLO World, ths IS @ sentanco");
        let m = pdf.intersection(&ocr).count();
        // hello, world, is, sentence(no — "sentanco"), this(no — "ths")
        // → matched: hello, world, is = 3
        assert_eq!(m, 3);
    }
}
