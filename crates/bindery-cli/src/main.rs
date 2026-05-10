use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use bindery_epub::{CoverChoice, CoverOptions, EpubBuildOptions, build_epub};
use bindery_extract::ExtractOptions;
use bindery_extract::ocr::TesseractOcrEngine;
use bindery_ir::layout::{LayoutDocument, RegionType};
use bindery_layout::{LayoutOptions, TesseractLayoutAnalyzer};
use clap::{Parser, Subcommand};
use tracing::info;
use tracing_subscriber::EnvFilter;

mod overlay;
mod verify;

#[derive(Debug, Parser)]
#[command(
    name = "bindery",
    version,
    about = "Scanned-PDF → reflowable EPUB 3 converter"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Stage 1: rasterize the PDF and analyze page layouts.
    Layout {
        pdf: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 300)]
        dpi: u32,
        /// Directory holding pdfium.dll (or libpdfium.so / libpdfium.dylib).
        #[arg(long)]
        pdfium_dir: Option<PathBuf>,
        /// Process at most this many pages.
        #[arg(long)]
        max_pages: Option<u32>,
    },
    /// Stage 2: tagged OCR over an existing layout directory.
    Extract {
        layout_dir: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value = "tesseract")]
        ocr: String,
    },
    /// Stage 3: assemble an EPUB from an extracted directory.
    Epub {
        extracted_dir: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        meta: Option<PathBuf>,
        /// Stage 1 layout directory (for cover-image extraction). When the
        /// pipeline is run via `bindery all`, this is wired automatically.
        #[arg(long)]
        layout_dir: Option<PathBuf>,
        /// 1-indexed page to use as the front cover. 0 disables. Default: page 1.
        #[arg(long)]
        front_cover_page: Option<u32>,
        /// 1-indexed page to use as the back cover. 0 disables. Default: last page.
        #[arg(long)]
        back_cover_page: Option<u32>,
    },
    /// Run all three stages end-to-end.
    All {
        pdf: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        meta: Option<PathBuf>,
        #[arg(long, default_value_t = 300)]
        dpi: u32,
        #[arg(long)]
        pdfium_dir: Option<PathBuf>,
        /// Directory for intermediate artifacts (defaults to `<out>.work/`).
        #[arg(long)]
        workdir: Option<PathBuf>,
        /// Process at most this many pages.
        #[arg(long)]
        max_pages: Option<u32>,
    },
    /// Render a debug overlay of detected regions onto page images.
    Overlay {
        layout_dir: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Stage 2.5: clean up OCR text in extracted.json with a local Ollama
    /// model. Reads `<extracted-dir>/extracted.json`, sends each text element
    /// to the LLM with a focused correction prompt, and writes the result
    /// (plus a copy of figures/) to `<out>/extracted.json`.
    Correct {
        extracted_dir: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value = "qwen2.5:7b")]
        model: String,
        #[arg(long, default_value = "http://localhost:11434")]
        ollama_url: String,
        /// Skip elements shorter than this (chars).
        #[arg(long, default_value_t = 30)]
        min_text_len: usize,
        /// Reject corrections whose Levenshtein-ratio vs. input exceeds this.
        #[arg(long, default_value_t = 0.4)]
        max_edit_ratio: f32,
        /// Process at most this many pages (debug aid).
        #[arg(long)]
        max_pages: Option<u32>,
    },
    /// QA: compare OCR output (extracted.json) against the PDF embedded
    /// text layer to estimate OCR accuracy. Only meaningful when the PDF
    /// has an actual text layer (born-digital, OCR'd by Acrobat, etc.).
    Verify {
        pdf: PathBuf,
        extracted_dir: PathBuf,
        #[arg(long)]
        pdfium_dir: Option<PathBuf>,
        /// Limit verification to the first N pages.
        #[arg(long)]
        max_pages: Option<u32>,
        /// Show per-page detail beyond a high-level summary.
        #[arg(long)]
        per_page: bool,
    },
    /// Debug helper: rasterize PDF pages to PNG only (no OCR).
    Rasterize {
        pdf: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 300)]
        dpi: u32,
        #[arg(long)]
        pdfium_dir: Option<PathBuf>,
        #[arg(long)]
        max_pages: Option<u32>,
    },
}

fn init_tracing() {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
}

fn main() -> Result<()> {
    init_tracing();
    let cli = Cli::parse();
    match cli.command {
        Command::Layout { pdf, out, dpi, pdfium_dir, max_pages } => {
            run_layout(&pdf, &out, dpi, pdfium_dir.as_deref(), max_pages)?;
        }
        Command::Extract { layout_dir, out, ocr } => {
            run_extract(&layout_dir, &out, &ocr)?;
        }
        Command::Epub { extracted_dir, out, meta, layout_dir, front_cover_page, back_cover_page } => {
            run_epub(
                &extracted_dir,
                &out,
                meta.as_deref(),
                layout_dir.as_deref(),
                cover_choice(front_cover_page),
                cover_choice(back_cover_page),
            )?;
        }
        Command::All { pdf, out, meta, dpi, pdfium_dir, workdir, max_pages } => {
            run_all(&pdf, &out, meta.as_deref(), dpi, pdfium_dir.as_deref(), workdir.as_deref(), max_pages)?;
        }
        Command::Overlay { layout_dir, out } => {
            overlay::render(&layout_dir, &out)?;
        }
        Command::Rasterize { pdf, out, dpi, pdfium_dir, max_pages } => {
            run_rasterize(&pdf, &out, dpi, pdfium_dir.as_deref(), max_pages)?;
        }
        Command::Verify { pdf, extracted_dir, pdfium_dir, max_pages, per_page } => {
            verify::run(&pdf, &extracted_dir, pdfium_dir.as_deref(), max_pages, per_page)?;
        }
        Command::Correct {
            extracted_dir,
            out,
            model,
            ollama_url,
            min_text_len,
            max_edit_ratio,
            max_pages,
        } => {
            run_correct(
                &extracted_dir,
                &out,
                &model,
                &ollama_url,
                min_text_len,
                max_edit_ratio,
                max_pages,
            )?;
        }
    }
    Ok(())
}

fn run_correct(
    extracted_dir: &Path,
    out_dir: &Path,
    model: &str,
    ollama_url: &str,
    min_text_len: usize,
    max_edit_ratio: f32,
    max_pages: Option<u32>,
) -> Result<()> {
    use bindery_extract::ollama::{OllamaCorrector, correct_extracted_dir};
    use bindery_ir::extracted::ExtractedDocument;

    let corrector = OllamaCorrector {
        base_url: ollama_url.to_string(),
        model: model.to_string(),
        min_text_len,
        max_edit_ratio,
        ..OllamaCorrector::default()
    };

    if let Some(cap) = max_pages {
        // For iteration: load, truncate, then run correction inline.
        let in_path = extracted_dir.join("extracted.json");
        let raw = fs::read_to_string(&in_path)?;
        let mut doc: ExtractedDocument = serde_json::from_str(&raw)?;
        doc.pages.truncate(cap as usize);
        let stats = corrector.correct_document(&mut doc);
        fs::create_dir_all(out_dir)?;
        let out_path = out_dir.join("extracted.json");
        fs::write(&out_path, serde_json::to_string_pretty(&doc)?)?;
        info!(
            attempted = stats.elements_attempted,
            accepted = stats.elements_accepted,
            rejected = stats.elements_rejected_edit_ratio + stats.elements_rejected_empty,
            skipped = stats.elements_skipped_short,
            avg_sec = if stats.elements_attempted > 0 {
                stats.total_request_seconds / stats.elements_attempted as f64
            } else {
                0.0
            },
            "correction complete (max-pages mode)"
        );
        return Ok(());
    }

    let stats = correct_extracted_dir(extracted_dir, out_dir, &corrector)
        .context("LLM correction failed")?;
    info!(
        attempted = stats.elements_attempted,
        accepted = stats.elements_accepted,
        rejected = stats.elements_rejected_edit_ratio + stats.elements_rejected_empty,
        skipped = stats.elements_skipped_short,
        total_seconds = stats.total_request_seconds,
        "correction complete"
    );
    Ok(())
}

fn run_rasterize(
    pdf: &Path,
    out_dir: &Path,
    dpi: u32,
    pdfium_dir: Option<&Path>,
    max_pages: Option<u32>,
) -> Result<()> {
    fs::create_dir_all(out_dir)?;
    let result = bindery_layout::render_pages_to_pngs(pdf, out_dir, dpi, pdfium_dir, max_pages)
        .context("Rasterization failed")?;
    info!(
        pages = result.pages.len(),
        title = ?result.embedded_title,
        author = ?result.embedded_author,
        "rasterized"
    );
    for p in &result.pages {
        info!(path = %p.absolute_path.display(), w = p.width_px, h = p.height_px, "page");
    }
    Ok(())
}

fn run_layout(
    pdf: &Path,
    out: &Path,
    dpi: u32,
    pdfium_dir: Option<&Path>,
    max_pages: Option<u32>,
) -> Result<()> {
    let opts = LayoutOptions {
        pdf_path: pdf.to_path_buf(),
        out_dir: out.to_path_buf(),
        dpi,
        pdfium_lib_dir: pdfium_dir.map(Path::to_path_buf),
        max_pages,
    };
    let analyzer = TesseractLayoutAnalyzer::default();
    bindery_layout::run(&opts, &analyzer).context("Stage 1 failed")?;
    info!("Stage 1 complete");
    Ok(())
}

fn run_extract(layout_dir: &Path, out: &Path, ocr: &str) -> Result<()> {
    if ocr != "tesseract" {
        anyhow::bail!("Phase 1 only supports --ocr tesseract, got {ocr}");
    }
    let opts = ExtractOptions {
        layout_dir: layout_dir.to_path_buf(),
        out_dir: out.to_path_buf(),
    };
    let engine = TesseractOcrEngine::default();
    bindery_extract::run(&opts, &engine).context("Stage 2 failed")?;
    info!("Stage 2 complete");
    Ok(())
}

fn cover_choice(page: Option<u32>) -> CoverChoice {
    match page {
        None => CoverChoice::Auto,
        Some(0) => CoverChoice::None,
        Some(n) => CoverChoice::Page(n),
    }
}

fn run_epub(
    extracted_dir: &Path,
    out: &Path,
    meta: Option<&Path>,
    layout_dir: Option<&Path>,
    front: CoverChoice,
    back: CoverChoice,
) -> Result<()> {
    let mut opts = if let Some(p) = meta {
        EpubBuildOptions::load_metadata_toml(p)
            .with_context(|| format!("loading metadata from {}", p.display()))?
    } else {
        EpubBuildOptions::default()
    };
    opts.layout_dir = layout_dir.map(Path::to_path_buf);
    opts.covers = CoverOptions { front, back };
    build_epub(extracted_dir, out, &opts).context("Stage 3 failed")?;
    info!(path = %out.display(), "Stage 3 complete");
    Ok(())
}

fn run_all(
    pdf: &Path,
    epub_out: &Path,
    meta: Option<&Path>,
    dpi: u32,
    pdfium_dir: Option<&Path>,
    workdir: Option<&Path>,
    max_pages: Option<u32>,
) -> Result<()> {
    let work = match workdir {
        Some(p) => p.to_path_buf(),
        None => default_workdir(epub_out),
    };
    fs::create_dir_all(&work)?;
    let layout_dir = work.join("layout");
    let extracted_dir = work.join("extracted");
    info!(workdir = %work.display(), "intermediate artifacts directory");

    run_layout(pdf, &layout_dir, dpi, pdfium_dir, max_pages)?;
    run_extract(&layout_dir, &extracted_dir, "tesseract")?;
    run_epub(
        &extracted_dir,
        epub_out,
        meta,
        Some(&layout_dir),
        CoverChoice::Auto,
        CoverChoice::Auto,
    )?;
    Ok(())
}

fn default_workdir(epub_out: &Path) -> PathBuf {
    let mut s = epub_out.as_os_str().to_os_string();
    s.push(".work");
    PathBuf::from(s)
}

#[allow(dead_code)]
fn load_layout(path: &Path) -> Result<LayoutDocument> {
    let raw = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&raw)?)
}

#[allow(dead_code)]
fn region_color(rt: &RegionType) -> [u8; 3] {
    overlay::region_color(rt)
}
