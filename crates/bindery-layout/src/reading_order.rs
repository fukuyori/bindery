//! Naive reading order. See `docs/design.md` §6.6.
//!
//! Phase 1: y-ascending, then x-ascending. Multi-column detection lands in Phase 2.

use bindery_ir::layout::{Region, RegionId, RegionType};

pub fn compute(regions: &[Region]) -> Vec<RegionId> {
    let mut content: Vec<&Region> = regions
        .iter()
        .filter(|r| !is_chrome(&r.region_type))
        .collect();
    content.sort_by_key(|r| (r.bbox.y_min, r.bbox.x_min));
    content.iter().map(|r| r.id.clone()).collect()
}

fn is_chrome(rt: &RegionType) -> bool {
    matches!(
        rt,
        RegionType::Header | RegionType::Footer | RegionType::PageNumber | RegionType::Unknown
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bindery_ir::layout::{BBox, Region, RegionId, RegionMetadata, RegionType};

    fn r(id: &str, y: u32, x: u32, rt: RegionType) -> Region {
        Region {
            id: RegionId(id.into()),
            region_type: rt,
            bbox: BBox { x_min: x, y_min: y, x_max: x + 100, y_max: y + 30 },
            confidence: 1.0,
            metadata: RegionMetadata::default(),
            pdf_native_text: None,
        }
    }

    #[test]
    fn header_and_footer_dropped() {
        let regions = vec![
            r("h", 0, 0, RegionType::Header),
            r("p1", 100, 0, RegionType::Paragraph),
            r("p2", 200, 0, RegionType::Paragraph),
            r("f", 999, 0, RegionType::Footer),
        ];
        let order = compute(&regions);
        assert_eq!(order.len(), 2);
        assert_eq!(order[0].0, "p1");
        assert_eq!(order[1].0, "p2");
    }

    #[test]
    fn y_then_x_ordering() {
        let regions = vec![
            r("a", 0, 200, RegionType::Paragraph),
            r("b", 0, 50, RegionType::Paragraph),
            r("c", 100, 0, RegionType::Paragraph),
        ];
        let order = compute(&regions);
        assert_eq!(order.iter().map(|i| i.0.as_str()).collect::<Vec<_>>(), vec!["b", "a", "c"]);
    }
}
