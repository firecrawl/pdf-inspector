//! Vector ruling segments (stroked path lines and rectangle edges) for the
//! table-grid student: page-level segments in top-left PDF points, and one
//! region's segments in crop-image pixels.

use std::collections::HashSet;

use crate::extractor;
use crate::extractor::geometry::PageRotation;
use crate::tounicode::FontCMaps;
use crate::types::{PdfLine, PdfRect};
use crate::{load_document_from_mem, validate_pdf_bytes, PdfError};

/// Rectangles thinner than this (PDF points) are read as one ruling line.
const THIN_RECT_PT: f32 = 3.0;
/// Segments shorter than this (PDF points) are dropped as glyph-scale marks.
const MIN_SEGMENT_PT: f32 = 4.0;
/// Upper bound on segments returned per page or region.
pub const MAX_RULING_SEGMENTS: usize = 4096;

/// One ruling segment. `kind` is 0 for a stroked path line, 1 for a thin
/// rectangle read as a line, 2 for an edge of a larger rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RulingSegment {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub kind: u8,
}

/// Rulings of one page in top-left PDF points relative to the visible page
/// box. `rotated` pages report no segments.
#[derive(Debug, Clone)]
pub struct PageRulings {
    /// 0-indexed page number.
    pub page: u32,
    pub width: f32,
    pub height: f32,
    pub rotated: bool,
    pub segments: Vec<RulingSegment>,
}

fn seg(x1: f32, y1: f32, x2: f32, y2: f32, kind: u8, page_h: f32) -> RulingSegment {
    RulingSegment {
        x1,
        y1: page_h - y1,
        x2,
        y2: page_h - y2,
        kind,
    }
}

fn page_segments(rects: &[PdfRect], lines: &[PdfLine], page_h: f32) -> Vec<RulingSegment> {
    let mut out = Vec::new();
    for l in lines {
        if (l.x2 - l.x1).hypot(l.y2 - l.y1) >= MIN_SEGMENT_PT {
            out.push(seg(l.x1, l.y1, l.x2, l.y2, 0, page_h));
        }
    }
    for r in rects {
        let (x0, y0) = (r.x.min(r.x + r.width), r.y.min(r.y + r.height));
        let (w, h) = (r.width.abs(), r.height.abs());
        if w.max(h) < MIN_SEGMENT_PT {
            continue;
        }
        if h <= THIN_RECT_PT {
            out.push(seg(x0, y0 + h / 2.0, x0 + w, y0 + h / 2.0, 1, page_h));
        } else if w <= THIN_RECT_PT {
            out.push(seg(x0 + w / 2.0, y0, x0 + w / 2.0, y0 + h, 1, page_h));
        } else {
            out.push(seg(x0, y0, x0 + w, y0, 2, page_h));
            out.push(seg(x0, y0 + h, x0 + w, y0 + h, 2, page_h));
            out.push(seg(x0, y0, x0, y0 + h, 2, page_h));
            out.push(seg(x0 + w, y0, x0 + w, y0 + h, 2, page_h));
        }
    }
    let mut seen = HashSet::new();
    out.retain(|s| {
        let k = [s.x1, s.y1, s.x2, s.y2].map(|v| (v * 4.0).round() as i32);
        let k = if (k[0], k[1]) <= (k[2], k[3]) {
            k
        } else {
            [k[2], k[3], k[0], k[1]]
        };
        seen.insert(k)
    });
    out
}

/// Ruling segments for each requested 0-indexed page, in top-left PDF points
/// relative to the visible page box (the frame of fire-pdf's crop contract).
pub fn extract_page_rulings_mem(
    buffer: &[u8],
    pages: &[u32],
) -> Result<Vec<PageRulings>, PdfError> {
    validate_pdf_bytes(buffer)?;
    let (doc, _page_count) = load_document_from_mem(buffer)?;
    let page_ids = doc.get_pages();
    let needed: HashSet<u32> = pages.iter().map(|p| p + 1).collect();
    let font_cmaps = FontCMaps::from_doc_pages_fast(&doc, Some(&needed));
    let mut out = Vec::new();
    for &p in pages {
        let Some(&page_id) = page_ids.get(&(p + 1)) else {
            continue;
        };
        let ex = extractor::extract_page_text_items_in_page_box(
            &doc,
            page_id,
            p + 1,
            &font_cmaps,
            false,
            &mut extractor::FontStyleCache::new(),
            &mut extractor::FormWalkBudget::new(),
        )?;
        let rotated = !matches!(ex.coords_rotated, PageRotation::Upright);
        let page_h = ex.page_box.height();
        let mut segments = if rotated {
            Vec::new()
        } else {
            page_segments(&ex.rects, &ex.lines, page_h)
        };
        segments.truncate(MAX_RULING_SEGMENTS);
        out.push(PageRulings {
            page: p,
            width: ex.page_box.width(),
            height: page_h,
            rotated,
            segments,
        });
    }
    Ok(out)
}

fn clip(s: &RulingSegment, b: [f32; 4]) -> Option<RulingSegment> {
    // Liang-Barsky on [x1, y1, x2, y2] = b.
    let (dx, dy) = (s.x2 - s.x1, s.y2 - s.y1);
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    for (p, q) in [
        (-dx, s.x1 - b[0]),
        (dx, b[2] - s.x1),
        (-dy, s.y1 - b[1]),
        (dy, b[3] - s.y1),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
        }
    }
    (t0 <= t1).then_some(RulingSegment {
        x1: s.x1 + t0 * dx,
        y1: s.y1 + t0 * dy,
        x2: s.x1 + t1 * dx,
        y2: s.y1 + t1 * dy,
        kind: s.kind,
    })
}

/// Map top-left page-point segments into one crop: clip to
/// `crop_pdf_pt_bbox` (`[x1, y1, x2, y2]`, top-left points) and scale to
/// crop pixels at `px_per_pt`.
pub fn rulings_in_crop(
    segments: &[RulingSegment],
    crop_pdf_pt_bbox: [f32; 4],
    px_per_pt: f32,
) -> Vec<RulingSegment> {
    let [x1, y1, x2, y2] = crop_pdf_pt_bbox;
    let b = [x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)];
    let mut out: Vec<RulingSegment> = segments
        .iter()
        .filter_map(|s| clip(s, b))
        .filter(|s| (s.x2 - s.x1).hypot(s.y2 - s.y1) >= MIN_SEGMENT_PT)
        .map(|s| RulingSegment {
            x1: (s.x1 - b[0]) * px_per_pt,
            y1: (s.y1 - b[1]) * px_per_pt,
            x2: (s.x2 - b[0]) * px_per_pt,
            y2: (s.y2 - b[1]) * px_per_pt,
            kind: s.kind,
        })
        .collect();
    out.truncate(MAX_RULING_SEGMENTS);
    out
}

/// Ruling segments inside one page region, in crop-image pixels.
/// `crop_pdf_pt_bbox` is `[x1, y1, x2, y2]` in top-left PDF points relative
/// to the visible page box (as for [`crate::detect_vector_grid_in_region_mem`]);
/// `px_per_pt` is the crop's pixels per PDF point. Rotated pages return none.
pub fn extract_region_rulings_mem(
    buffer: &[u8],
    page_idx: u32,
    crop_pdf_pt_bbox: [f32; 4],
    px_per_pt: f32,
) -> Result<Vec<RulingSegment>, PdfError> {
    let pages = extract_page_rulings_mem(buffer, &[page_idx])?;
    Ok(pages
        .first()
        .map(|p| rulings_in_crop(&p.segments, crop_pdf_pt_bbox, px_per_pt))
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thin_rect_becomes_one_line_and_box_four_edges() {
        let rects = vec![
            PdfRect {
                x: 10.0,
                y: 100.0,
                width: 200.0,
                height: 1.0,
                page: 1,
            },
            PdfRect {
                x: 10.0,
                y: 10.0,
                width: 50.0,
                height: 20.0,
                page: 1,
            },
        ];
        let s = page_segments(&rects, &[], 200.0);
        assert_eq!(s.iter().filter(|s| s.kind == 1).count(), 1);
        assert_eq!(s.iter().filter(|s| s.kind == 2).count(), 4);
        let l = s.iter().find(|s| s.kind == 1).unwrap();
        assert!((l.y1 - 99.5).abs() < 1e-4 && (l.x2 - 210.0).abs() < 1e-4);
    }

    #[test]
    fn crop_clips_and_scales() {
        let s = [RulingSegment {
            x1: 0.0,
            y1: 50.0,
            x2: 300.0,
            y2: 50.0,
            kind: 0,
        }];
        let c = rulings_in_crop(&s, [100.0, 40.0, 200.0, 80.0], 2.0);
        assert_eq!(c.len(), 1);
        assert!(
            (c[0].x1 - 0.0).abs() < 1e-4
                && (c[0].x2 - 200.0).abs() < 1e-4
                && (c[0].y1 - 20.0).abs() < 1e-4
        );
        assert!(rulings_in_crop(&s, [100.0, 60.0, 200.0, 80.0], 2.0).is_empty());
    }
}
