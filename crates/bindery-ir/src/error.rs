use std::path::PathBuf;

use thiserror::Error;

pub type Result<T, E = BinderyError> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum BinderyError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse {kind} at {path}: {source}")]
    Parse {
        kind: &'static str,
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("OCR error: {0}")]
    Ocr(String),
    #[error("layout analysis error: {0}")]
    Layout(String),
}
