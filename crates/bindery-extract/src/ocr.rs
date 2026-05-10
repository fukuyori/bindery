//! OCR engine abstraction. See `docs/design.md` §7.3.

use std::io::Cursor;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use bindery_ir::layout::RegionType;
use image::DynamicImage;
use thiserror::Error;
use tracing::warn;

#[derive(Debug, Error)]
pub enum OcrError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("image error: {0}")]
    Image(#[from] image::ImageError),
    #[error("tesseract failed (exit {code:?}): {stderr}")]
    Tesseract { code: Option<i32>, stderr: String },
}

/// Tesseract page-segmentation modes used by Bindery.
///
/// Names mirror the design table; numbers are Tesseract's PSM IDs.
#[derive(Debug, Clone, Copy)]
pub enum PageSegmentationMode {
    SingleBlock = 6,
    SingleLine = 7,
}

#[derive(Debug, Clone)]
pub struct OcrHints {
    pub region_type: RegionType,
    pub psm: PageSegmentationMode,
}

#[derive(Debug, Clone)]
pub struct OcrResult {
    pub text: String,
    pub mean_confidence: f32,
}

pub trait OcrEngine {
    fn recognize(&self, image: &DynamicImage, hints: OcrHints) -> Result<OcrResult, OcrError>;
}

/// Tesseract CLI driver. Spawns `tesseract` for each region.
///
/// Phase 1: simple subprocess invocation, no language data discovery beyond
/// what tesseract finds itself. The `command` field defaults to the binary
/// name `tesseract` resolved via `PATH`.
#[derive(Debug, Clone)]
pub struct TesseractOcrEngine {
    pub command: PathBuf,
    pub language: String,
}

impl Default for TesseractOcrEngine {
    fn default() -> Self {
        Self { command: PathBuf::from("tesseract"), language: "eng".into() }
    }
}

impl TesseractOcrEngine {
    pub fn with_language(language: impl Into<String>) -> Self {
        Self { command: PathBuf::from("tesseract"), language: language.into() }
    }

    fn invoke(&self, image: &DynamicImage, psm: PageSegmentationMode) -> Result<String, OcrError> {
        let mut png = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)?;

        let psm_str = (psm as u8).to_string();
        let mut child = Command::new(&self.command)
            .arg("-")              // input from stdin
            .arg("-")              // output to stdout
            .arg("-l")
            .arg(&self.language)
            .arg("--psm")
            .arg(&psm_str)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            stdin.write_all(&png)?;
        }

        let output = child.wait_with_output()?;
        if !output.status.success() {
            return Err(OcrError::Tesseract {
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            });
        }
        if !output.stderr.is_empty() {
            let s = String::from_utf8_lossy(&output.stderr);
            if !s.trim().is_empty() && !s.contains("Estimating resolution") {
                warn!(target: "tesseract", "stderr: {}", s.trim());
            }
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

impl OcrEngine for TesseractOcrEngine {
    fn recognize(&self, image: &DynamicImage, hints: OcrHints) -> Result<OcrResult, OcrError> {
        let text = self.invoke(image, hints.psm)?;
        // Phase 1: don't extract per-word confidences; report 1.0 on success.
        Ok(OcrResult { text, mean_confidence: 1.0 })
    }
}
