//! Search text: every page's visible text as words in local reading order, for
//! full-text (BM25) indexing — no Markdown, tables, headings or global layout.
//!
//! Extraction is the crate's own (content streams, fonts, ToUnicode repair,
//! letter-spacing repair); [`order`] then groups the positioned runs into lines
//! and column blocks so that words a reader meets one after another stay
//! adjacent for phrase queries, and normalises the text (NFKC, ligatures,
//! soft hyphens, line-end hyphenation).

#[cfg(all(feature = "ocr", not(target_arch = "wasm32")))]
mod ocr;
mod order;

use std::collections::{HashMap, HashSet};

use lopdf::Document;

pub use order::{PageText, Word};

use crate::extractor::{self, visible_page_box, PageBox};
use crate::tounicode::FontCMaps;
use crate::types::{ItemType, TextItem};
use crate::PdfError;

/// One positioned run in the frame [`order`] works in: viewport space (origin
/// top-left, y down), rotation clockwise in degrees.
#[derive(Debug, Clone, Default)]
pub(crate) struct Item {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub rotation: f32,
    pub font_size: Option<f32>,
    /// The run ends with a word space that is not in its text.
    pub followed_by_space: bool,
    /// OCR confidence; `None` for native text.
    pub confidence: Option<f32>,
    /// Word boxes when the producer knows them (OCR).
    pub words: Vec<WordBox>,
    /// Native words placed apart with no space characters between them: word
    /// gaps are layout, so a gutter is told from the line's own word spacing.
    pub spaced_by_layout: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct WordBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub confidence: Option<f32>,
}

/// One page's runs for [`order::page_text`].
#[derive(Debug, Clone, Default)]
pub(crate) struct Page {
    pub page_number: usize,
    pub page_width: f32,
    pub page_height: f32,
    pub text_items: Vec<Item>,
}

/// Strong right-to-left character (bidi class R or AL), not Arabic digits.
pub(crate) fn is_rtl_char(c: char) -> bool {
    !matches!(c as u32, 0x0660..=0x066C | 0x06F0..=0x06F9)
        && matches!(c as u32,
            0x0590..=0x05FF
            | 0x0600..=0x07BF
            | 0x0800..=0x08FF
            | 0xFB1D..=0xFDFF
            | 0xFE70..=0xFEFF
            | 0x10800..=0x10FFF
            | 0x1E800..=0x1EFFF
        )
}

/// Search text of a PDF file's pages (`password` for an encrypted one).
pub fn search_text_file<P: AsRef<std::path::Path>>(
    path: P,
    password: Option<&str>,
    options: &SearchOptions,
) -> Result<Vec<PageText>, PdfError> {
    crate::validate_pdf_file(&path)?;
    let bytes = std::fs::read(path.as_ref())?;
    search_text_mem(&bytes, password, options)
}

/// Search text of a PDF held in memory.
pub fn search_text_mem(
    buffer: &[u8],
    password: Option<&str>,
    options: &SearchOptions,
) -> Result<Vec<PageText>, PdfError> {
    crate::validate_pdf_bytes(buffer)?;
    let (doc, _) = crate::load_document_from_mem_with_password(buffer, password)?;
    let (mut pages, flagged) = extract_native(&doc, options, options.ocr)?;
    drop(doc);
    if options.ocr {
        ocr_missing_text(buffer, password, options, &mut pages, &flagged)?;
    }
    Ok(pages)
}

/// Native search text of a PDF held in memory, without OCR, and the 1-indexed
/// pages whose text the detector distrusts (scanned, garbled, outlined or an
/// invisible layer): for callers that decide on OCR themselves.
pub fn search_text_mem_flagged(
    buffer: &[u8],
    password: Option<&str>,
    options: &SearchOptions,
) -> Result<(Vec<PageText>, HashSet<u32>), PdfError> {
    crate::validate_pdf_bytes(buffer)?;
    let (doc, _) = crate::load_document_from_mem_with_password(buffer, password)?;
    extract_native(&doc, options, true)
}

/// Letters and digits in a page's text.
#[cfg(all(feature = "ocr", not(target_arch = "wasm32")))]
fn alnum_chars(text: &str) -> usize {
    text.chars().filter(|c| c.is_alphanumeric()).count()
}

/// Replace the text of pages whose native text is missing with their OCR.
#[cfg(all(feature = "ocr", not(target_arch = "wasm32")))]
fn ocr_missing_text(
    buffer: &[u8],
    password: Option<&str>,
    options: &SearchOptions,
    pages: &mut [PageText],
    flagged: &HashSet<u32>,
) -> Result<(), PdfError> {
    let wanted: Vec<u32> = pages
        .iter()
        .filter(|p| alnum_chars(&p.text) < options.ocr_min_chars || flagged.contains(&p.page))
        .map(|p| p.page)
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let read =
        ocr::ocr_pages(buffer, &wanted, password, options.ocr_dpi).map_err(PdfError::Parse)?;
    for page in read {
        let text = order::page_text(&page, options.word_boxes);
        if let Some(slot) = pages.iter_mut().find(|p| p.page == text.page) {
            // OCR replaces text the detector distrusts unless it reads far less;
            // otherwise only when it reads more
            let (ocr, native) = (alnum_chars(&text.text), alnum_chars(&slot.text));
            let better = if flagged.contains(&slot.page) {
                ocr * 2 >= native
            } else {
                ocr > native
            };
            if better && ocr > 0 {
                *slot = text;
            }
        }
    }
    Ok(())
}

#[cfg(not(all(feature = "ocr", not(target_arch = "wasm32"))))]
fn ocr_missing_text(
    _: &[u8],
    _: Option<&str>,
    _: &SearchOptions,
    _: &mut [PageText],
    _: &HashSet<u32>,
) -> Result<(), PdfError> {
    Err(PdfError::Parse("OCR needs the `ocr` feature".into()))
}

/// Options of [`extract_search_text`].
#[derive(Debug, Clone)]
pub struct SearchOptions {
    /// 0-indexed pages to extract; all when `None`.
    pub pages: Option<Vec<u32>>,
    /// Emit word boxes (in the visible page box, origin top-left, y down).
    pub word_boxes: bool,
    /// OCR pages whose native text is missing (needs the `ocr` feature, PDFium
    /// and ONNX Runtime; models are fetched on first use).
    pub ocr: bool,
    /// A page with fewer letters and digits than this in its native text is
    /// read by OCR instead.
    pub ocr_min_chars: usize,
    /// Render resolution for OCR.
    pub ocr_dpi: f32,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            pages: None,
            word_boxes: false,
            ocr: cfg!(feature = "ocr"),
            ocr_min_chars: 30,
            ocr_dpi: 150.0,
        }
    }
}

/// Search text of a loaded document's pages, in page order.
pub fn extract_search_text(
    doc: &Document,
    options: &SearchOptions,
) -> Result<Vec<PageText>, PdfError> {
    extract_native(doc, options, false).map(|(pages, _)| pages)
}

/// Native search text, and (with `flag_ocr`) the 1-indexed pages whose text
/// the detector distrusts: garbled, drawn as outlines, or only an invisible
/// layer over a scan.
fn extract_native(
    doc: &Document,
    options: &SearchOptions,
    flag_ocr: bool,
) -> Result<(Vec<PageText>, HashSet<u32>), PdfError> {
    let filter: Option<HashSet<u32>> = options
        .pages
        .as_ref()
        .map(|p| p.iter().map(|&i| i + 1).collect());
    let font_cmaps = FontCMaps::from_doc_pages(doc, filter.as_ref());
    let ((items, _, _), _, _, rotations, _) =
        extractor::extract_for_search(doc, &font_cmaps, filter.as_ref(), true)?;
    let lopdf_pages = doc.get_pages();
    let mut flagged: HashSet<u32> = HashSet::new();
    if flag_ocr {
        flagged.extend(crate::text_quality::analyze_text_quality(&items).pages_needing_ocr);
        for (&page_number, &page_id) in &lopdf_pages {
            if filter.as_ref().is_some_and(|f| !f.contains(&page_number)) {
                continue;
            }
            let signals = crate::detector::page_ocr_signals(doc, page_id);
            if signals.template_image_needs_ocr
                || signals.has_vector_text
                || signals.has_invisible_text_layer
            {
                flagged.insert(page_number);
            }
        }
    }
    let mut by_page: HashMap<u32, Vec<TextItem>> = HashMap::new();
    for item in items {
        if matches!(item.item_type, ItemType::Text | ItemType::FormField) {
            by_page.entry(item.page).or_default().push(item);
        }
    }
    let mut out = Vec::new();
    for (&page_number, &page_id) in &lopdf_pages {
        if filter.as_ref().is_some_and(|f| !f.contains(&page_number)) {
            continue;
        }
        let b = visible_page_box(doc, page_id).unwrap_or(PageBox::LETTER);
        let (mut w, mut h) = (b.x1 - b.x0, b.y1 - b.y0);
        if rotations.contains_key(&page_number) {
            std::mem::swap(&mut w, &mut h);
        }
        let items = by_page.remove(&page_number).unwrap_or_default();
        let page = Page {
            page_number: page_number as usize,
            page_width: w,
            page_height: h,
            text_items: convert(items, h),
        };
        out.push(order::page_text(&page, options.word_boxes));
    }
    Ok((out, flagged))
}

/// One page of [`detect_and_search_pages_mem`]: its search text, and whether
/// that text can be trusted, by the same rules as the Markdown pages of
/// [`crate::detect_and_extract_pages_mem`].
#[derive(Debug, Clone, Default)]
pub struct SearchPage {
    /// 0-indexed page number.
    pub page: u32,
    /// Empty when `needs_ocr`, as a Markdown page is.
    pub text: String,
    /// The text is missing or cannot be trusted: garbled, GID-encoded, drawn as
    /// outlines, only an invisible layer, or a scan behind a little text.
    pub needs_ocr: bool,
    /// Why, as the `OCR_REASON_*` identifiers, the first one first.
    pub ocr_reasons: Vec<String>,
}

/// [`crate::detect_pdf_mem`] and every page's search text, from one load of the
/// document and one analysis of each page: what
/// [`crate::detect_and_extract_pages_mem`] gives, with search text in place of
/// Markdown, for indexing without the cost of layout.
pub fn detect_and_search_pages_mem(
    buffer: &[u8],
) -> Result<(crate::PdfProcessResult, Vec<SearchPage>), PdfError> {
    use rayon::prelude::*;
    crate::validate_pdf_bytes(buffer)?;
    let (doc, page_count) = crate::load_document_from_mem_with_password(buffer, None)?;
    let (detected, analyses) = crate::detect_loaded_keeping_analyses(&doc, page_count)?;
    let font_cmaps = FontCMaps::from_doc_pages(&doc, None);
    let ((items, _, _), _, gid_pages, rotations, _) =
        extractor::extract_for_search(&doc, &font_cmaps, None, true)?;
    // Judged on the visible text, as the Markdown path (which never reads the
    // invisible layer) judges it.
    let quality = if items.iter().any(|t| t.render_mode == Some(3)) {
        let visible: Vec<TextItem> = items
            .iter()
            .filter(|t| t.render_mode != Some(3))
            .cloned()
            .collect();
        crate::text_quality::analyze_text_quality(&visible)
    } else {
        crate::text_quality::analyze_text_quality(&items)
    };
    let mut by_page: HashMap<u32, Vec<TextItem>> = HashMap::new();
    for item in items {
        if matches!(item.item_type, ItemType::Text | ItemType::FormField) {
            by_page.entry(item.page).or_default().push(item);
        }
    }
    let lopdf_pages: Vec<(u32, lopdf::ObjectId)> = doc.get_pages().into_iter().collect();
    let work: Vec<(u32, lopdf::ObjectId, Vec<TextItem>)> = lopdf_pages
        .into_iter()
        .map(|(n, id)| (n, id, by_page.remove(&n).unwrap_or_default()))
        .collect();
    let pages = work
        .into_par_iter()
        .map(|(page_1idx, page_id, items)| {
            let b = visible_page_box(&doc, page_id).unwrap_or(PageBox::LETTER);
            let (mut w, mut h) = (b.x1 - b.x0, b.y1 - b.y0);
            if rotations.contains_key(&page_1idx) {
                std::mem::swap(&mut w, &mut h);
            }
            let page = Page {
                page_number: page_1idx as usize,
                page_width: w,
                page_height: h,
                text_items: convert(items, h),
            };
            let text = order::page_text(&page, false).text;
            let signals = match analyses.get(&page_1idx) {
                Some(analysis) => crate::detector::ocr_signals_of(analysis),
                None => crate::detector::page_ocr_signals(&doc, page_id),
            };
            let quality_issue = quality.pages_needing_ocr.contains(&page_1idx);
            let decoding_issue = quality_issue
                || (!text.is_empty()
                    && (crate::text_quality::is_cid_garbage(&text)
                        || crate::text_quality::detect_encoding_issues(&text)));
            let mut reasons: Vec<String> = Vec::new();
            for (on, reason) in [
                (
                    signals.has_invisible_text_layer,
                    crate::OCR_REASON_INVISIBLE_TEXT_LAYER,
                ),
                (decoding_issue, crate::OCR_REASON_SUSPECTED_GARBLED_TEXT),
                (signals.template_image_needs_ocr, crate::OCR_REASON_SCANNED),
                (signals.has_vector_text, crate::OCR_REASON_VECTOR_TEXT),
            ] {
                if on {
                    reasons.push(reason.to_string());
                }
            }
            let needs_ocr = !reasons.is_empty()
                || text.trim().is_empty()
                || gid_pages.contains(&page_1idx)
                || crate::text_quality::is_garbage_text(&text);
            SearchPage {
                page: page_1idx - 1,
                text: if needs_ocr { String::new() } else { text },
                needs_ocr,
                ocr_reasons: reasons,
            }
        })
        .collect();
    Ok((detected, pages))
}

/// Into [`order`]'s frame. Invisible (Tr 3) text is kept only on a page whose
/// visible text is scarce beside it: there it is the page's OCR layer.
fn convert(items: Vec<TextItem>, page_height: f32) -> Vec<Item> {
    let alnum = |t: &TextItem| t.text.chars().filter(|c| c.is_alphanumeric()).count();
    let invisible = |t: &TextItem| t.render_mode == Some(3);
    let (mut seen, mut hidden) = (0usize, 0usize);
    for t in &items {
        if invisible(t) {
            hidden += alnum(t);
        } else {
            seen += alnum(t);
        }
    }
    let keep_hidden = hidden > 0 && seen * 2 < hidden;
    items
        .into_iter()
        .filter(|t| keep_hidden || !invisible(t))
        .map(|t| Item {
            x: t.x,
            // box is [y, y + height] with y up; turn it to y down
            y: page_height - (t.y + t.height),
            width: t.width,
            height: t.height,
            rotation: (360.0 - t.rotation).rem_euclid(360.0),
            font_size: (t.font_size > 0.0).then_some(t.font_size),
            // a single word: the gaps around it are word spacing (or gutters)
            spaced_by_layout: !t.text.trim().contains(char::is_whitespace),
            text: t.text,
            ..Item::default()
        })
        .collect()
}
