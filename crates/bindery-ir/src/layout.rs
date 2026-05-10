use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::metadata::SourceMetadata;

/// Stable identifier for a region within a `LayoutDocument`.
///
/// Wire form is a string like `"p001-r03"` (page 1, region 3).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RegionId(pub String);

impl RegionId {
    pub fn new(page_num: u32, region_idx: u32) -> Self {
        Self(format!("p{:03}-r{:02}", page_num, region_idx))
    }
}

impl std::fmt::Display for RegionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Bounding box in image-pixel coordinates, origin top-left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BBox {
    pub x_min: u32,
    pub y_min: u32,
    pub x_max: u32,
    pub y_max: u32,
}

impl BBox {
    pub fn width(&self) -> u32 {
        self.x_max.saturating_sub(self.x_min)
    }

    pub fn height(&self) -> u32 {
        self.y_max.saturating_sub(self.y_min)
    }

    pub fn area(&self) -> u64 {
        u64::from(self.width()) * u64::from(self.height())
    }
}

/// Region classification. See design §5.1 / §6.4.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RegionType {
    Heading { level_hint: u8 },
    Paragraph,
    Figure,
    Caption { belongs_to: Option<RegionId> },
    Table,
    Footnote,
    Header,
    Footer,
    PageNumber,
    Unknown,
}

/// Open-ended type-specific extras attached during layout analysis.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RegionMetadata {
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Region {
    pub id: RegionId,
    pub region_type: RegionType,
    pub bbox: BBox,
    pub confidence: f32,
    #[serde(default)]
    pub metadata: RegionMetadata,
    /// Text harvested from the PDF's embedded text layer that falls inside
    /// this region's bbox, when such a layer exists. Stage 2 prefers this
    /// over running Tesseract OCR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_native_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutPage {
    pub page_num: u32,
    pub image_path: PathBuf,
    pub width_px: u32,
    pub height_px: u32,
    pub dpi: u32,
    pub regions: Vec<Region>,
    pub reading_order: Vec<RegionId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutDocument {
    pub source_pdf: PathBuf,
    pub metadata: SourceMetadata,
    pub pages: Vec<LayoutPage>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_id_format() {
        assert_eq!(RegionId::new(1, 3).0, "p001-r03");
        assert_eq!(RegionId::new(42, 0).0, "p042-r00");
    }

    #[test]
    fn bbox_geometry() {
        let b = BBox { x_min: 10, y_min: 20, x_max: 110, y_max: 220 };
        assert_eq!(b.width(), 100);
        assert_eq!(b.height(), 200);
        assert_eq!(b.area(), 20_000);
    }

    #[test]
    fn region_type_serde_roundtrip() {
        let r = RegionType::Heading { level_hint: 2 };
        let s = serde_json::to_string(&r).unwrap();
        let back: RegionType = serde_json::from_str(&s).unwrap();
        assert!(matches!(back, RegionType::Heading { level_hint: 2 }));
    }

    #[test]
    fn layout_page_roundtrip() {
        let page = LayoutPage {
            page_num: 1,
            image_path: PathBuf::from("pages/p001.png"),
            width_px: 2480,
            height_px: 3508,
            dpi: 300,
            regions: vec![Region {
                id: RegionId::new(1, 0),
                region_type: RegionType::Paragraph,
                bbox: BBox { x_min: 0, y_min: 0, x_max: 100, y_max: 50 },
                confidence: 0.9,
                metadata: RegionMetadata::default(),
                pdf_native_text: None,
            }],
            reading_order: vec![RegionId::new(1, 0)],
        };
        let s = serde_json::to_string(&page).unwrap();
        let back: LayoutPage = serde_json::from_str(&s).unwrap();
        assert_eq!(back.regions.len(), 1);
        assert_eq!(back.reading_order[0], RegionId::new(1, 0));
    }
}
