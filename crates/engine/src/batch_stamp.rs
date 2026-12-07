//! Headless multi-document PDF stamping with anchor-relative positioning.

use std::sync::Arc;

use pdfcraft_annot::{Meta, NewAnnotation, Shape, StampKind, Style};
use pdfcraft_cos::{SaveOptions, write_incremental};
use serde::{Deserialize, Serialize};

use crate::error::EditError;
use crate::pictures::MarkFile;

fn default_opacity() -> f32 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", content = "pages", rename_all = "kebab-case")]
pub enum PageMode {
    Specific(Vec<usize>),
    First,
    Last,
    All,
}

impl Default for PageMode {
    fn default() -> Self {
        Self::First
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum StampAnchor {
    #[default]
    TopLeft,
    BottomLeft,
    BottomRight,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StampPlacementConfig {
    #[serde(default)]
    pub page_mode: PageMode,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub anchor: StampAnchor,
    #[serde(default)]
    pub rotation: f32,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub stamp_image_bytes: Vec<u8>,
    #[serde(default)]
    pub stamp_text: Option<String>,
}

/// Convert anchor-relative coordinates (in PDF points) to a PDF `[x1, y1, x2, y2]` rectangle
/// against `crop_box` (`[bx0, by0, bx1, by1]`).
pub fn compute_rect(crop_box: [f64; 4], placement: &StampPlacementConfig) -> [f64; 4] {
    let [bx0, by0, bx1, by1] = crop_box;
    let x = f64::from(placement.x);
    let y = f64::from(placement.y);
    let w = f64::from(placement.width).max(1.0);
    let h = f64::from(placement.height).max(1.0);
    match placement.anchor {
        StampAnchor::BottomLeft => [bx0 + x, by0 + y, bx0 + x + w, by0 + y + h],
        StampAnchor::TopLeft => [bx0 + x, by1 - y - h, bx0 + x + w, by1 - y],
        StampAnchor::BottomRight => [bx1 - x - w, by0 + y, bx1 - x, by0 + y + h],
    }
}

/// Convert an existing PDF rect `[x1, y1, x2, y2]` on `crop_box` into `(x, y, width, height)` for `anchor`.
pub fn placement_from_rect(crop_box: [f64; 4], rect: [f64; 4], anchor: StampAnchor) -> (f32, f32, f32, f32) {
    let [bx0, by0, bx1, by1] = crop_box;
    let rx0 = rect[0].min(rect[2]);
    let ry0 = rect[1].min(rect[3]);
    let rx1 = rect[0].max(rect[2]);
    let ry1 = rect[1].max(rect[3]);
    let w = (rx1 - rx0).max(1.0) as f32;
    let h = (ry1 - ry0).max(1.0) as f32;
    let (x, y) = match anchor {
        StampAnchor::BottomLeft => ((rx0 - bx0) as f32, (ry0 - by0) as f32),
        StampAnchor::TopLeft => ((rx0 - bx0) as f32, (by1 - ry1) as f32),
        StampAnchor::BottomRight => ((bx1 - rx1) as f32, (ry0 - by0) as f32),
    };
    (x, y, w, h)
}

fn target_pages(mode: &PageMode, page_count: usize) -> Vec<usize> {
    if page_count == 0 {
        return Vec::new();
    }
    match mode {
        PageMode::First => vec![0],
        PageMode::Last => vec![page_count - 1],
        PageMode::All => (0..page_count).collect(),
        PageMode::Specific(pages) => {
            let mut out: Vec<usize> = pages.iter().copied().filter(|&p| p < page_count).collect();
            out.sort_unstable();
            out.dedup();
            out
        }
    }
}

/// Apply a stamp headlessly to PDF bytes without opening any UI or renderer.
pub fn apply_stamp_to_pdf_bytes(pdf_bytes: &[u8], placement: &StampPlacementConfig) -> Result<Vec<u8>, EditError> {
    let mut doc = pdfcraft_cos::Document::open(Arc::new(pdf_bytes.to_vec()))
        .map_err(|e| EditError::Write(format!("failed to open PDF: {e}")))?;
    let boxes = pdfcraft_organize::page_boxes(&doc).map_err(|e| EditError::Write(format!("page boxes: {e}")))?;
    let pages = target_pages(&placement.page_mode, boxes.len());
    if pages.is_empty() {
        return Err(EditError::Invalid("no target pages matched in PDF".into()));
    }

    let opacity = f64::from(placement.opacity).clamp(0.0, 1.0);
    let meta = Meta::default();

    let image_src = if !placement.stamp_image_bytes.is_empty() {
        let file = MarkFile {
            name: "batch-stamp.png".into(),
            bytes: Arc::new(placement.stamp_image_bytes.clone()),
            page: 0,
        };
        Some(crate::pictures::mark_source(&mut doc, &file)?)
    } else {
        None
    };

    for page in pages {
        let crop_box = boxes[page][1];
        let rect = compute_rect(crop_box, placement);
        let page_rot = pdfcraft_organize::page_rotation(&doc, page).unwrap_or(0);
        let extra_rot = (placement.rotation.round() as i64).rem_euclid(360);
        let effective_rot = (page_rot + extra_rot).rem_euclid(360);

        if let Some(src) = &image_src {
            let picture = (src.size.0.max(1.0), src.size.1.max(1.0));
            let shape = Shape::CustomStamp {
                rect,
                name: placement.stamp_text.clone().unwrap_or_else(|| "Stamp".into()),
                picture: src.xobject,
                image: src.image,
                size: picture,
                line: None,
            };
            let mut style = Style::default_for(&shape);
            style.opacity = opacity;
            let new = NewAnnotation {
                page,
                shape,
                style,
                contents: placement.stamp_text.clone().unwrap_or_else(|| "Stamp".into()),
                author: String::new(),
            };
            let index = pdfcraft_annot::add_annotation(&mut doc, &new, &meta)?;
            let _ = pdfcraft_annot::orient_image_stamp(&mut doc, page, index, effective_rot);
        } else {
            let label = placement.stamp_text.as_deref().unwrap_or("APPROVED");
            let kind = StampKind::from_name(label.as_bytes()).unwrap_or(StampKind::Approved);
            let shape = Shape::Stamp {
                rect,
                stamp: kind,
                by: placement.stamp_text.clone(),
            };
            let mut style = Style::default_for(&shape);
            style.opacity = opacity;
            let new = NewAnnotation {
                page,
                shape,
                style,
                contents: label.to_string(),
                author: String::new(),
            };
            let _ = pdfcraft_annot::add_annotation(&mut doc, &new, &meta)?;
        }
    }

    write_incremental(&doc, &SaveOptions::default()).map_err(|e| EditError::Write(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_pdf() -> Vec<u8> {
        let raw = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>\nendobj\n3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] >>\nendobj\nxref\n0 5\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n0000000115 00000 n \n0000000190 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n265\n%%EOF\n";
        raw.to_vec()
    }

    #[test]
    fn anchor_rect_calculations() {
        let crop = [10.0, 20.0, 610.0, 820.0];
        let mut cfg = StampPlacementConfig {
            page_mode: PageMode::First,
            x: 50.0,
            y: 40.0,
            width: 100.0,
            height: 30.0,
            anchor: StampAnchor::BottomLeft,
            rotation: 0.0,
            opacity: 1.0,
            stamp_image_bytes: vec![],
            stamp_text: Some("APPROVED".into()),
        };
        assert_eq!(compute_rect(crop, &cfg), [60.0, 60.0, 160.0, 90.0]);
        cfg.anchor = StampAnchor::TopLeft;
        assert_eq!(compute_rect(crop, &cfg), [60.0, 750.0, 160.0, 780.0]);
        cfg.anchor = StampAnchor::BottomRight;
        assert_eq!(compute_rect(crop, &cfg), [460.0, 60.0, 560.0, 90.0]);
    }

    #[test]
    fn headless_stamp_applies_to_all_pages() {
        let pdf = minimal_pdf();
        let cfg = StampPlacementConfig {
            page_mode: PageMode::All,
            x: 24.0,
            y: 24.0,
            width: 120.0,
            height: 36.0,
            anchor: StampAnchor::BottomRight,
            rotation: 0.0,
            opacity: 0.85,
            stamp_image_bytes: vec![],
            stamp_text: Some("APPROVED".into()),
        };
        let out = apply_stamp_to_pdf_bytes(&pdf, &cfg).expect("stamp should succeed");
        assert!(out.len() > pdf.len());
        let doc = pdfcraft_cos::Document::open(Arc::new(out)).expect("output should be valid PDF");
        assert_eq!(pdfcraft_organize::page_count(&doc).unwrap(), 2);
    }
}
