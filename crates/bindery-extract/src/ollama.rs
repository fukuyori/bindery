//! Stage 2.5: optional OCR text correction via Ollama. See `docs/design.md` §14.3.
//!
//! Sends each text element through a local Ollama instance with a focused
//! correction prompt. Guards against hallucination by capping the accepted
//! Levenshtein-distance ratio between input and output: if the LLM
//! "rewrites" the text too aggressively the original is kept.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use bindery_ir::extracted::{Element, ExtractedDocument};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, info, warn};

#[derive(Debug, Error)]
pub enum CorrectError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse {what}: {source}")]
    Parse {
        what: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("Ollama HTTP error: {0}")]
    Http(#[from] Box<ureq::Error>),
    #[error("Ollama returned malformed JSON: {0}")]
    OllamaJson(String),
}

#[derive(Debug, Clone)]
pub struct OllamaCorrector {
    pub base_url: String,
    pub model: String,
    /// Skip elements whose text is shorter than this (in chars). Headings and
    /// captions are usually short and not worth the LLM round-trip.
    pub min_text_len: usize,
    /// Reject corrections whose normalized edit distance to the input
    /// exceeds this threshold. Catches cases where the LLM rewrote or
    /// hallucinated rather than corrected.
    pub max_edit_ratio: f32,
    /// Cap the predicted token count per request. Keeps runaway generations
    /// short. ~1.4× the input word count is usually plenty.
    pub max_predict: u32,
    pub temperature: f32,
}

impl Default for OllamaCorrector {
    fn default() -> Self {
        Self {
            base_url: "http://localhost:11434".into(),
            model: "qwen2.5:7b".into(),
            min_text_len: 30,
            max_edit_ratio: 0.4,
            max_predict: 1024,
            temperature: 0.1,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct CorrectionStats {
    pub elements_seen: usize,
    pub elements_attempted: usize,
    pub elements_accepted: usize,
    pub elements_rejected_edit_ratio: usize,
    pub elements_rejected_empty: usize,
    pub elements_skipped_short: usize,
    pub total_request_seconds: f64,
}

impl OllamaCorrector {
    /// Correct every textual element in `doc`, returning corrected stats.
    pub fn correct_document(&self, doc: &mut ExtractedDocument) -> CorrectionStats {
        let mut stats = CorrectionStats::default();
        for page in &mut doc.pages {
            for el in &mut page.elements {
                stats.elements_seen += 1;
                let Some(text) = element_text_mut(el) else {
                    continue;
                };
                if text.chars().count() < self.min_text_len {
                    stats.elements_skipped_short += 1;
                    continue;
                }
                stats.elements_attempted += 1;
                let started = Instant::now();
                match self.correct_one(text) {
                    Ok(Some(corrected)) => {
                        *text = corrected;
                        stats.elements_accepted += 1;
                    }
                    Ok(None) => {
                        stats.elements_rejected_edit_ratio += 1;
                    }
                    Err(e) => {
                        warn!(error = %e, "ollama correction failed; keeping original");
                        stats.elements_rejected_empty += 1;
                    }
                }
                stats.total_request_seconds += started.elapsed().as_secs_f64();
                if stats.elements_attempted % 25 == 0 {
                    info!(
                        attempted = stats.elements_attempted,
                        accepted = stats.elements_accepted,
                        avg_sec = stats.total_request_seconds / stats.elements_attempted as f64,
                        "ollama progress"
                    );
                }
            }
        }
        stats
    }

    /// Send one paragraph to Ollama. Returns `Ok(Some)` if the corrected
    /// text passed all guards, `Ok(None)` if rejected, `Err` on transport
    /// or parsing failure.
    pub fn correct_one(&self, text: &str) -> Result<Option<String>, CorrectError> {
        let prompt = format_prompt(text);
        let request = OllamaGenerateRequest {
            model: &self.model,
            prompt: &prompt,
            stream: false,
            think: false,
            options: OllamaOptions {
                temperature: self.temperature,
                num_predict: self.max_predict as i32,
            },
        };
        let url = format!("{}/api/generate", self.base_url.trim_end_matches('/'));
        let resp_str = ureq::post(&url)
            .set("content-type", "application/json")
            .send_json(&request)
            .map_err(|e| CorrectError::Http(Box::new(e)))?
            .into_string()?;
        let resp: OllamaGenerateResponse = serde_json::from_str(&resp_str)
            .map_err(|e| CorrectError::OllamaJson(e.to_string()))?;

        let cleaned = postprocess_llm_output(&resp.response);
        debug!(
            input_len = text.len(),
            output_len = cleaned.len(),
            "ollama response"
        );
        if cleaned.is_empty() {
            return Ok(None);
        }
        let ratio = edit_ratio(text, &cleaned);
        if ratio > self.max_edit_ratio {
            debug!(ratio, "rejected: edit ratio too high");
            return Ok(None);
        }
        Ok(Some(cleaned))
    }
}

/// In-place mutable text for elements that have it. Returns `None` for
/// elements like `FigureRef` that have no text payload.
fn element_text_mut(el: &mut Element) -> Option<&mut String> {
    match el {
        Element::Heading { text, .. }
        | Element::Paragraph { text, .. }
        | Element::Caption { text, .. }
        | Element::Footnote { text, .. } => Some(text),
        Element::FigureRef { .. } => None,
    }
}

fn format_prompt(text: &str) -> String {
    format!(
        "Fix OCR errors in this English paragraph from a 1990s computer-game \
book. Output only the corrected text — no preamble, no quotes, no markdown, \
no commentary. Preserve original wording, capitalization style, sentence \
boundaries. Do not invent content not in the input. If the input is \
unintelligible, return it unchanged.\n\n\
INPUT:\n{text}\n",
    )
}

/// Strip thinking-model artifacts (`<think>...</think>` blocks) and any
/// stray markdown fencing or leading "OUTPUT:" labels the model may emit.
fn postprocess_llm_output(raw: &str) -> String {
    let mut s = raw.to_string();
    // Drop everything inside <think>...</think>, including newlines.
    while let Some(start) = s.find("<think>") {
        match s[start..].find("</think>") {
            Some(end_offset) => {
                let end = start + end_offset + "</think>".len();
                s.drain(start..end);
            }
            None => {
                s.truncate(start);
                break;
            }
        }
    }
    let s = s.trim();
    let s = s.trim_start_matches("OUTPUT:").trim_start_matches("Output:");
    let s = s.trim_start_matches("```").trim_end_matches("```");
    let s = s.trim();
    // If the LLM wrapped output in matching quotes, strip them.
    let s = if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        &s[1..s.len() - 1]
    } else {
        s
    };
    s.trim().to_string()
}

fn edit_ratio(a: &str, b: &str) -> f32 {
    let n = a.chars().count();
    if n == 0 {
        return if b.is_empty() { 0.0 } else { 1.0 };
    }
    let dist = levenshtein(a, b);
    dist as f32 / n as f32
}

/// Standard Levenshtein with rolling-row optimization. Operates on chars.
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            curr[j + 1] = (curr[j] + 1)
                .min(prev[j + 1] + 1)
                .min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

#[derive(Serialize)]
struct OllamaGenerateRequest<'a> {
    model: &'a str,
    prompt: &'a str,
    stream: bool,
    think: bool,
    options: OllamaOptions,
}

#[derive(Serialize)]
struct OllamaOptions {
    temperature: f32,
    num_predict: i32,
}

#[derive(Deserialize)]
struct OllamaGenerateResponse {
    response: String,
    #[serde(default)]
    #[allow(dead_code)]
    done: bool,
}

/// Read `<dir>/extracted.json`, run correction, write to `<out_dir>/extracted.json`.
pub fn correct_extracted_dir(
    extracted_dir: &Path,
    out_dir: &Path,
    corrector: &OllamaCorrector,
) -> Result<CorrectionStats, CorrectError> {
    let in_path = extracted_dir.join("extracted.json");
    let raw = fs::read_to_string(&in_path)?;
    let mut doc: ExtractedDocument = serde_json::from_str(&raw).map_err(|source| {
        CorrectError::Parse { what: "extracted.json", source }
    })?;
    let stats = corrector.correct_document(&mut doc);

    fs::create_dir_all(out_dir)?;
    let out_path = out_dir.join("extracted.json");
    fs::write(
        &out_path,
        serde_json::to_string_pretty(&doc).expect("serialize"),
    )?;

    // Also copy the figures directory if present, since Stage 3 reads
    // figures alongside extracted.json from the same directory.
    let figures_src = extracted_dir.join("figures");
    if figures_src.is_dir() {
        let figures_dst: PathBuf = out_dir.join("figures");
        fs::create_dir_all(&figures_dst)?;
        for entry in fs::read_dir(&figures_src)? {
            let entry = entry?;
            let from = entry.path();
            let to = figures_dst.join(entry.file_name());
            if !to.exists() {
                fs::copy(&from, &to)?;
            }
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levenshtein_basic() {
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("", "abc"), 3);
        assert_eq!(levenshtein("abc", ""), 3);
        assert_eq!(levenshtein("abc", "abc"), 0);
    }

    #[test]
    fn edit_ratio_within_bounds() {
        let r = edit_ratio("hello world", "hello, world");
        assert!(r < 0.2);
    }

    #[test]
    fn postprocess_strips_thinking_block() {
        let s = "<think>let me think...\nokay</think>The corrected text.";
        assert_eq!(postprocess_llm_output(s), "The corrected text.");
    }

    #[test]
    fn postprocess_strips_quotes_and_label() {
        let s = "OUTPUT: \"Hello world\"";
        assert_eq!(postprocess_llm_output(s), "Hello world");
    }

    #[test]
    fn postprocess_handles_unterminated_think() {
        let s = "<think>partial output without close";
        assert_eq!(postprocess_llm_output(s), "");
    }
}
