use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Metadata derived from the source PDF (filename, page count, embedded title).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceMetadata {
    pub source_path: PathBuf,
    pub page_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded_author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded_creation_date: Option<String>,
}

/// User-provided / inferred book metadata used when emitting EPUB.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BookMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
}
