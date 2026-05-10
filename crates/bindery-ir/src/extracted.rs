use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::layout::{BBox, RegionId};
use crate::metadata::SourceMetadata;

/// Stable identifier for a `FigureAsset`. Wire form: `"p001-f02"`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FigureAssetId(pub String);

impl FigureAssetId {
    pub fn new(page_num: u32, figure_idx: u32) -> Self {
        Self(format!("p{:03}-f{:02}", page_num, figure_idx))
    }
}

impl std::fmt::Display for FigureAssetId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Element {
    Heading {
        level_hint: u8,
        text: String,
        source_region: RegionId,
    },
    Paragraph {
        text: String,
        source_region: RegionId,
        ends_mid_sentence: bool,
    },
    FigureRef {
        asset_id: FigureAssetId,
        source_region: RegionId,
    },
    Caption {
        text: String,
        belongs_to: Option<FigureAssetId>,
        source_region: RegionId,
    },
    Footnote {
        marker: String,
        text: String,
        source_region: RegionId,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FigureAsset {
    pub id: FigureAssetId,
    pub file_path: PathBuf,
    pub original_bbox: BBox,
    pub page_num: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedPage {
    pub page_num: u32,
    pub elements: Vec<Element>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedDocument {
    pub metadata: SourceMetadata,
    pub pages: Vec<ExtractedPage>,
    pub figures: Vec<FigureAsset>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn figure_id_format() {
        assert_eq!(FigureAssetId::new(7, 1).0, "p007-f01");
    }

    #[test]
    fn element_paragraph_roundtrip() {
        let e = Element::Paragraph {
            text: "hello".into(),
            source_region: RegionId::new(1, 0),
            ends_mid_sentence: true,
        };
        let s = serde_json::to_string(&e).unwrap();
        let back: Element = serde_json::from_str(&s).unwrap();
        match back {
            Element::Paragraph { text, ends_mid_sentence, .. } => {
                assert_eq!(text, "hello");
                assert!(ends_mid_sentence);
            }
            _ => panic!("wrong variant"),
        }
    }
}
