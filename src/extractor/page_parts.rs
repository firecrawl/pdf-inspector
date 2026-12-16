//! A document's positioned text extracted a few pages at a time, so that
//! separate processes can each extract some of its pages: each extracts its
//! pages ([`extract_pages`]) and hands them over as bytes
//! ([`PagesExtraction::to_bytes`]), and one process joins them
//! ([`document_extraction`]) into what
//! [`super::extract_positioned_text_for_document_analysis`] gives for the
//! whole document.

use super::geometry::PageRotation;
use super::{
    extract_positioned_text_impl_keeping_skipped, form_field_items, CoordinateFrame,
    DocumentExtraction, PageRotations, PageThresholds, TextExtractionOptions,
};
use crate::tounicode::FontCMaps;
use crate::types::{BoldSource, CMapCoverageByFont, ItemType, PdfLine, PdfRect, TextItem};
use crate::PdfError;
use lopdf::Document;
use std::collections::{HashMap, HashSet};

/// What some of a document's pages contribute to the document's extraction.
/// Form fields are left out: they come from the document, not from a page,
/// and [`document_extraction`] adds them.
pub(crate) struct PagesExtraction {
    /// The pages extracted (from 1), ascending.
    pages: Vec<u32>,
    items: Vec<TextItem>,
    rects: Vec<PdfRect>,
    lines: Vec<PdfLine>,
    thresholds: PageThresholds,
    gid_pages: HashSet<u32>,
    rotations: PageRotations,
    /// The pages whose extraction failed, ascending, each with its error.
    failed: Vec<(u32, PdfError)>,
}

/// Extracts those of `pages` (from 1) that the document has. A page that
/// fails is recorded, not raised: whether its failure fails the document is
/// known only where the parts are joined.
pub(crate) fn extract_pages(
    doc: &Document,
    font_cmaps: &FontCMaps,
    pages: &HashSet<u32>,
) -> Result<PagesExtraction, PdfError> {
    let mut failed = Vec::new();
    let ((mut items, rects, lines), thresholds, gid_pages, rotations, _) =
        extract_positioned_text_impl_keeping_skipped(
            doc,
            font_cmaps,
            Some(pages),
            TextExtractionOptions::default(),
            Some(&HashSet::new()),
            CoordinateFrame::UserSpace,
            Some(&mut failed),
        )?;
    items.retain(|item| !matches!(item.item_type, ItemType::FormField));
    Ok(PagesExtraction {
        pages: doc
            .get_pages()
            .into_keys()
            .filter(|page| pages.contains(page))
            .collect(),
        items,
        rects,
        lines,
        thresholds,
        gid_pages,
        rotations,
        failed,
    })
}

/// Joins the parts, given in page order, into what
/// [`super::extract_positioned_text_for_document_analysis`] gives for the
/// document with these `required_pages`: a failed page that is required
/// fails the document with its own error, and any other contributes nothing.
/// The parts must hold each page of the document once.
pub(crate) fn document_extraction(
    doc: &Document,
    parts: Vec<PagesExtraction>,
    required_pages: &HashSet<u32>,
) -> Result<DocumentExtraction, PdfError> {
    let pages = doc.get_pages();
    if !parts.iter().flat_map(|part| &part.pages).eq(pages.keys()) {
        return Err(PdfError::Parse(
            "the page items do not hold each page of the document once, in page order".to_string(),
        ));
    }
    let mut all_items = Vec::new();
    let mut all_rects = Vec::new();
    let mut all_lines = Vec::new();
    let mut page_thresholds = PageThresholds::new();
    let mut gid_encoded_pages = HashSet::new();
    let mut page_rotations = PageRotations::new();
    for part in parts {
        for (page, error) in part.failed {
            if required_pages.contains(&page) {
                return Err(error);
            }
        }
        all_items.extend(part.items);
        all_rects.extend(part.rects);
        all_lines.extend(part.lines);
        page_thresholds.extend(part.thresholds);
        gid_encoded_pages.extend(part.gid_pages);
        page_rotations.extend(part.rotations);
    }
    all_items.extend(form_field_items(
        doc,
        &pages,
        None,
        &page_rotations,
        CoordinateFrame::UserSpace,
        &HashMap::new(),
    ));
    Ok((
        (all_items, all_rects, all_lines),
        page_thresholds,
        gid_encoded_pages,
        page_rotations,
        CMapCoverageByFont::new(),
    ))
}

const MAGIC: &[u8; 4] = b"PDFi";
const VERSION: u8 = 2;

impl PagesExtraction {
    /// These pages as bytes that [`Self::from_bytes`] reads back unchanged,
    /// every float bit for bit.
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut out = Writer(Vec::new());
        out.0.extend_from_slice(MAGIC);
        out.u8(VERSION);
        out.count(self.pages.len());
        for &page in &self.pages {
            out.u32(page);
        }
        out.count(self.items.len());
        for item in &self.items {
            out.item(item);
        }
        out.count(self.rects.len());
        for PdfRect {
            x,
            y,
            width,
            height,
            page,
        } in &self.rects
        {
            out.f32(*x);
            out.f32(*y);
            out.f32(*width);
            out.f32(*height);
            out.u32(*page);
        }
        out.count(self.lines.len());
        for PdfLine {
            x1,
            y1,
            x2,
            y2,
            page,
        } in &self.lines
        {
            out.f32(*x1);
            out.f32(*y1);
            out.f32(*x2);
            out.f32(*y2);
            out.u32(*page);
        }
        let mut thresholds: Vec<(u32, f32)> =
            self.thresholds.iter().map(|(&p, &t)| (p, t)).collect();
        thresholds.sort_by_key(|&(page, _)| page);
        out.count(thresholds.len());
        for (page, threshold) in thresholds {
            out.u32(page);
            out.f32(threshold);
        }
        let mut gid_pages: Vec<u32> = self.gid_pages.iter().copied().collect();
        gid_pages.sort_unstable();
        out.count(gid_pages.len());
        for page in gid_pages {
            out.u32(page);
        }
        let mut rotations: Vec<(u32, PageRotation)> =
            self.rotations.iter().map(|(&p, &r)| (p, r)).collect();
        rotations.sort_by_key(|&(page, _)| page);
        out.count(rotations.len());
        for (page, rotation) in rotations {
            out.u32(page);
            out.u8(match rotation {
                PageRotation::Upright => 0,
                PageRotation::Ccw => 1,
                PageRotation::Cw => 2,
            });
        }
        out.count(self.failed.len());
        for (page, error) in &self.failed {
            out.u32(*page);
            match error {
                PdfError::Io(error) => {
                    out.u8(0);
                    out.str(&error.to_string());
                }
                PdfError::Parse(message) => {
                    out.u8(1);
                    out.str(message);
                }
                PdfError::Encrypted => out.u8(2),
                PdfError::InvalidStructure => out.u8(3),
                PdfError::NotAPdf(message) => {
                    out.u8(4);
                    out.str(message);
                }
            }
        }
        out.0
    }

    /// The pages [`Self::to_bytes`] wrote.
    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Self, PdfError> {
        let mut input = Reader { bytes, at: 0 };
        if input.take(MAGIC.len())? != MAGIC || input.u8()? != VERSION {
            return Err(malformed());
        }
        let pages = input.list(Reader::u32)?;
        let items = input.list(Reader::item)?;
        let rects = input.list(|input| {
            Ok(PdfRect {
                x: input.f32()?,
                y: input.f32()?,
                width: input.f32()?,
                height: input.f32()?,
                page: input.u32()?,
            })
        })?;
        let lines = input.list(|input| {
            Ok(PdfLine {
                x1: input.f32()?,
                y1: input.f32()?,
                x2: input.f32()?,
                y2: input.f32()?,
                page: input.u32()?,
            })
        })?;
        let thresholds = input.list(|input| Ok((input.u32()?, input.f32()?)))?;
        let gid_pages = input.list(Reader::u32)?;
        let rotations = input.list(|input| {
            let page = input.u32()?;
            let rotation = match input.u8()? {
                0 => PageRotation::Upright,
                1 => PageRotation::Ccw,
                2 => PageRotation::Cw,
                _ => return Err(malformed()),
            };
            Ok((page, rotation))
        })?;
        let failed = input.list(|input| {
            let page = input.u32()?;
            let error = match input.u8()? {
                // The error's text is all that is shown of it.
                0 => PdfError::Io(std::io::Error::other(input.str()?)),
                1 => PdfError::Parse(input.str()?),
                2 => PdfError::Encrypted,
                3 => PdfError::InvalidStructure,
                4 => PdfError::NotAPdf(input.str()?),
                _ => return Err(malformed()),
            };
            Ok((page, error))
        })?;
        if input.at != bytes.len() {
            return Err(malformed());
        }
        Ok(PagesExtraction {
            pages,
            items,
            rects,
            lines,
            thresholds: thresholds.into_iter().collect(),
            gid_pages: gid_pages.into_iter().collect(),
            rotations: rotations.into_iter().collect(),
            failed,
        })
    }
}

fn malformed() -> PdfError {
    PdfError::Parse("malformed page items".to_string())
}

struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn bool(&mut self, value: bool) {
        self.u8(value as u8);
    }

    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn f32(&mut self, value: f32) {
        self.u32(value.to_bits());
    }

    fn count(&mut self, value: usize) {
        self.0.extend_from_slice(&(value as u64).to_le_bytes());
    }

    fn str(&mut self, value: &str) {
        self.count(value.len());
        self.0.extend_from_slice(value.as_bytes());
    }

    fn color(&mut self, value: Option<[u8; 3]>) {
        self.bool(value.is_some());
        if let Some(rgb) = value {
            self.0.extend_from_slice(&rgb);
        }
    }

    /// Every field, by name: a field added to [`TextItem`] does not compile
    /// here until it is written, and read in [`Reader::item`].
    fn item(&mut self, item: &TextItem) {
        let TextItem {
            text,
            x,
            y,
            width,
            height,
            rotation,
            advance_known,
            font,
            font_tag,
            legacy_symbol_rewrite,
            font_size,
            page,
            is_bold,
            is_italic,
            font_weight,
            bold_source,
            fixed_pitch,
            fill_color,
            stroke_color,
            render_mode,
            is_underline,
            is_strikeout,
            layout_strikeout,
            item_type,
            mcid,
            baseline_shift,
        } = item;
        self.str(text);
        self.f32(*x);
        self.f32(*y);
        self.f32(*width);
        self.f32(*height);
        self.f32(*rotation);
        self.bool(*advance_known);
        self.str(font);
        self.str(font_tag);
        self.bool(*legacy_symbol_rewrite);
        self.f32(*font_size);
        self.u32(*page);
        self.bool(*is_bold);
        self.bool(*is_italic);
        self.bool(font_weight.is_some());
        if let Some(weight) = font_weight {
            self.0.extend_from_slice(&weight.to_le_bytes());
        }
        self.u8(match bold_source {
            None => 0,
            Some(BoldSource::FontName) => 1,
            Some(BoldSource::FontFlags) => 2,
            Some(BoldSource::WeightClass) => 3,
            Some(BoldSource::Painted) => 4,
        });
        self.u8(match fixed_pitch {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        });
        self.color(*fill_color);
        self.color(*stroke_color);
        self.bool(render_mode.is_some());
        if let Some(mode) = render_mode {
            self.u8(*mode);
        }
        self.bool(*is_underline);
        self.bool(*is_strikeout);
        self.bool(*layout_strikeout);
        match item_type {
            ItemType::Text => self.u8(0),
            ItemType::Image => self.u8(1),
            ItemType::Link(url) => {
                self.u8(2);
                self.str(url);
            }
            ItemType::FormField => self.u8(3),
        }
        self.bool(mcid.is_some());
        if let Some(mcid) = mcid {
            self.0.extend_from_slice(&mcid.to_le_bytes());
        }
        self.f32(*baseline_shift);
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, len: usize) -> Result<&[u8], PdfError> {
        let end = self.at.checked_add(len).ok_or_else(malformed)?;
        let taken = self.bytes.get(self.at..end).ok_or_else(malformed)?;
        self.at = end;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], PdfError> {
        self.take(N)?.try_into().map_err(|_| malformed())
    }

    fn u8(&mut self) -> Result<u8, PdfError> {
        Ok(self.array::<1>()?[0])
    }

    fn bool(&mut self) -> Result<bool, PdfError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(malformed()),
        }
    }

    fn u32(&mut self) -> Result<u32, PdfError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn f32(&mut self) -> Result<f32, PdfError> {
        Ok(f32::from_bits(self.u32()?))
    }

    fn count(&mut self) -> Result<usize, PdfError> {
        usize::try_from(u64::from_le_bytes(self.array()?)).map_err(|_| malformed())
    }

    fn str(&mut self) -> Result<String, PdfError> {
        let len = self.count()?;
        String::from_utf8(self.take(len)?.to_vec()).map_err(|_| malformed())
    }

    fn list<T>(
        &mut self,
        mut one: impl FnMut(&mut Self) -> Result<T, PdfError>,
    ) -> Result<Vec<T>, PdfError> {
        let count = self.count()?;
        (0..count).map(|_| one(self)).collect()
    }

    fn color(&mut self) -> Result<Option<[u8; 3]>, PdfError> {
        Ok(if self.bool()? {
            Some(self.array()?)
        } else {
            None
        })
    }

    fn item(&mut self) -> Result<TextItem, PdfError> {
        Ok(TextItem {
            text: self.str()?,
            x: self.f32()?,
            y: self.f32()?,
            width: self.f32()?,
            height: self.f32()?,
            rotation: self.f32()?,
            advance_known: self.bool()?,
            font: self.str()?,
            font_tag: self.str()?,
            legacy_symbol_rewrite: self.bool()?,
            font_size: self.f32()?,
            page: self.u32()?,
            is_bold: self.bool()?,
            is_italic: self.bool()?,
            font_weight: if self.bool()? {
                Some(u16::from_le_bytes(self.array()?))
            } else {
                None
            },
            bold_source: match self.u8()? {
                0 => None,
                1 => Some(BoldSource::FontName),
                2 => Some(BoldSource::FontFlags),
                3 => Some(BoldSource::WeightClass),
                4 => Some(BoldSource::Painted),
                _ => return Err(malformed()),
            },
            fixed_pitch: match self.u8()? {
                0 => None,
                1 => Some(false),
                2 => Some(true),
                _ => return Err(malformed()),
            },
            fill_color: self.color()?,
            stroke_color: self.color()?,
            render_mode: if self.bool()? { Some(self.u8()?) } else { None },
            is_underline: self.bool()?,
            is_strikeout: self.bool()?,
            layout_strikeout: self.bool()?,
            item_type: match self.u8()? {
                0 => ItemType::Text,
                1 => ItemType::Image,
                2 => ItemType::Link(self.str()?),
                3 => ItemType::FormField,
                _ => return Err(malformed()),
            },
            mcid: if self.bool()? {
                Some(i64::from_le_bytes(self.array()?))
            } else {
                None
            },
            baseline_shift: self.f32()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Object, ObjectId, Stream};

    /// Three pages with a link on the second, a form field on the third and
    /// one on the first, the third page's listed first; the third page's text
    /// reads bottom-to-top.
    fn pdf_with_form_fields_and_a_turned_page() -> Document {
        fn field(doc: &mut Document, name: &str, page: ObjectId) -> ObjectId {
            let field = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Widget",
                "FT" => "Tx",
                "T" => Object::string_literal(name),
                "V" => Object::string_literal(format!("value of {name}")),
                "Rect" => vec![100.into(), 500.into(), 300.into(), 520.into()],
                "P" => page,
            });
            let page = doc.get_object_mut(page).unwrap().as_dict_mut().unwrap();
            page.set("Annots", vec![field.into()]);
            field
        }

        let mut doc = Document::with_version("1.4");
        let pages_id = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let upright = "BT /F1 12 Tf 72 700 Td (An upright line of text) Tj ET";
        let turned = "BT /F1 12 Tf 0 1 -1 0 300 100 Tm (A line read bottom to top) Tj \
                      0 1 -1 0 320 100 Tm (And a second line of it) Tj ET";
        let pages: Vec<ObjectId> = [upright, upright, turned]
            .into_iter()
            .map(|content| {
                let contents = doc.add_object(Stream::new(dictionary! {}, content.into()));
                doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
                    "Contents" => contents,
                })
            })
            .collect();
        let link = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![72.into(), 695.into(), 200.into(), 712.into()],
            "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/") },
        });
        let second = doc.get_object_mut(pages[1]).unwrap().as_dict_mut().unwrap();
        second.set("Annots", vec![link.into()]);
        let third = field(&mut doc, "third", pages[2]);
        let first = field(&mut doc, "first", pages[0]);
        let kids: Vec<Object> = pages.into_iter().map(Object::from).collect();
        doc.objects.insert(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 3 }.into(),
        );
        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "AcroForm" => dictionary! { "Fields" => vec![third.into(), first.into()] },
        });
        doc.trailer.set("Root", catalog);
        doc
    }

    /// The document's pages extracted `size` at a time, each part through
    /// its bytes.
    fn parts(doc: &Document, font_cmaps: &FontCMaps, size: usize) -> Vec<PagesExtraction> {
        let pages: Vec<u32> = doc.get_pages().into_keys().collect();
        pages
            .chunks(size)
            .map(|pages| {
                let pages = pages.iter().copied().collect();
                let extraction = extract_pages(doc, font_cmaps, &pages).unwrap();
                PagesExtraction::from_bytes(&extraction.to_bytes()).unwrap()
            })
            .collect()
    }

    #[test]
    fn parts_join_into_the_documents_extraction_form_fields_included() {
        let doc = pdf_with_form_fields_and_a_turned_page();
        let font_cmaps = FontCMaps::from_doc(&doc);
        let all: HashSet<u32> = doc.get_pages().into_keys().collect();
        let ((items, rects, lines), thresholds, gid_pages, rotations, _) =
            super::super::extract_positioned_text_for_document_analysis(&doc, &font_cmaps, &all)
                .unwrap();
        // What the join has to give: the fields in the form's order, not the
        // pages', after every page's items, the third page's turned with it.
        let field_pages: Vec<u32> = items
            .iter()
            .skip_while(|item| !matches!(item.item_type, ItemType::FormField))
            .map(|item| item.page)
            .collect();
        assert_eq!(field_pages, vec![3, 1]);
        let link_pages: Vec<u32> = items
            .iter()
            .filter(|item| matches!(item.item_type, ItemType::Link(_)))
            .map(|item| item.page)
            .collect();
        assert_eq!(link_pages, vec![2]);
        assert_eq!(rotations, [(3, PageRotation::Ccw)].into());

        for size in [1, 2, 3] {
            let (
                (joined_items, joined_rects, joined_lines),
                joined_thresholds,
                joined_gid,
                joined_rotations,
                _,
            ) = document_extraction(&doc, parts(&doc, &font_cmaps, size), &all).unwrap();
            assert_eq!(
                format!("{joined_items:?}"),
                format!("{items:?}"),
                "ranges of {size}"
            );
            assert_eq!(
                format!("{joined_rects:?}"),
                format!("{rects:?}"),
                "ranges of {size}"
            );
            assert_eq!(
                format!("{joined_lines:?}"),
                format!("{lines:?}"),
                "ranges of {size}"
            );
            assert_eq!(joined_thresholds, thresholds, "ranges of {size}");
            assert_eq!(joined_gid, gid_pages, "ranges of {size}");
            assert_eq!(joined_rotations, rotations, "ranges of {size}");
        }
    }

    #[test]
    fn the_join_keeps_each_parts_thresholds_and_gid_pages() {
        let doc = pdf_with_form_fields_and_a_turned_page();
        let part = |pages: &[u32], thresholds: &[(u32, f32)], gid_pages: &[u32]| PagesExtraction {
            pages: pages.to_vec(),
            items: Vec::new(),
            rects: Vec::new(),
            lines: Vec::new(),
            thresholds: thresholds.iter().copied().collect(),
            gid_pages: gid_pages.iter().copied().collect(),
            rotations: PageRotations::new(),
            failed: Vec::new(),
        };
        let parts = vec![
            part(&[1], &[(1, 0.5)], &[1]),
            part(&[2, 3], &[(3, 0.75)], &[]),
        ];

        let (_, thresholds, gid_pages, _, _) =
            document_extraction(&doc, parts, &HashSet::new()).unwrap();

        assert_eq!(thresholds, [(1, 0.5), (3, 0.75)].into());
        assert_eq!(gid_pages, [1].into());
    }

    #[test]
    fn bytes_give_back_every_field_bit_for_bit() {
        // A NaN with a payload, a negative zero and a subnormal are floats a
        // decimal round trip could change.
        let nan = f32::from_bits(0x7fc0_0001);
        let extraction = PagesExtraction {
            pages: vec![3, 4, 7],
            items: vec![
                TextItem {
                    text: "naïve ﬁ 文字".to_string(),
                    x: 1.5,
                    y: -2.25,
                    width: 0.1 + 0.2,
                    height: 4.75,
                    rotation: 90.0,
                    advance_known: true,
                    font: "ABCDEF+Times-Bold".to_string(),
                    font_tag: "F7".to_string(),
                    legacy_symbol_rewrite: true,
                    font_size: 11.955,
                    page: 3,
                    is_bold: true,
                    is_italic: false,
                    font_weight: Some(700),
                    bold_source: Some(BoldSource::WeightClass),
                    fixed_pitch: Some(false),
                    fill_color: Some([1, 2, 3]),
                    stroke_color: Some([250, 251, 252]),
                    render_mode: Some(2),
                    is_underline: true,
                    is_strikeout: false,
                    layout_strikeout: true,
                    item_type: ItemType::Link("https://example.com/a?b=c".to_string()),
                    mcid: Some(-9_000_000_000),
                    baseline_shift: -3.5,
                },
                TextItem {
                    text: String::new(),
                    x: nan,
                    y: -0.0,
                    width: f32::MIN_POSITIVE / 2.0,
                    height: f32::INFINITY,
                    rotation: 0.0,
                    advance_known: false,
                    font: String::new(),
                    font_tag: String::new(),
                    legacy_symbol_rewrite: false,
                    font_size: f32::MAX,
                    page: u32::MAX,
                    is_bold: false,
                    is_italic: true,
                    font_weight: None,
                    bold_source: None,
                    fixed_pitch: None,
                    fill_color: None,
                    stroke_color: None,
                    render_mode: None,
                    is_underline: false,
                    is_strikeout: true,
                    layout_strikeout: false,
                    item_type: ItemType::Image,
                    mcid: None,
                    baseline_shift: 0.0,
                },
            ],
            rects: vec![PdfRect {
                x: 10.5,
                y: 20.5,
                width: -30.5,
                height: 40.5,
                page: 4,
            }],
            lines: vec![PdfLine {
                x1: 1.25,
                y1: 2.25,
                x2: 3.25,
                y2: 4.25,
                page: 7,
            }],
            thresholds: [(3, 0.11), (7, 0.37)].into(),
            gid_pages: [4, 7].into(),
            rotations: [
                (3, PageRotation::Ccw),
                (4, PageRotation::Cw),
                (7, PageRotation::Upright),
            ]
            .into(),
            failed: vec![
                (4, PdfError::Parse("unbalanced inline image".to_string())),
                (5, PdfError::Io(std::io::Error::other("disk gone"))),
                (6, PdfError::Encrypted),
                (7, PdfError::InvalidStructure),
                (8, PdfError::NotAPdf("no header".to_string())),
            ],
        };

        let bytes = extraction.to_bytes();
        let back = PagesExtraction::from_bytes(&bytes).unwrap();

        assert_eq!(back.to_bytes(), bytes);
        assert_eq!(back.items[1].x.to_bits(), nan.to_bits());
        assert_eq!(back.items[1].y.to_bits(), (-0.0f32).to_bits());
        assert_eq!(back.pages, extraction.pages);
        assert_eq!(
            format!("{:?}", back.items),
            format!("{:?}", extraction.items)
        );
        assert_eq!(
            format!("{:?}", back.rects),
            format!("{:?}", extraction.rects)
        );
        assert_eq!(
            format!("{:?}", back.lines),
            format!("{:?}", extraction.lines)
        );
        assert_eq!(back.thresholds, extraction.thresholds);
        assert_eq!(back.gid_pages, extraction.gid_pages);
        assert_eq!(back.rotations, extraction.rotations);
        let shown = |failed: &[(u32, PdfError)]| -> Vec<(u32, String)> {
            failed
                .iter()
                .map(|(page, error)| (*page, error.to_string()))
                .collect()
        };
        assert_eq!(shown(&back.failed), shown(&extraction.failed));
    }

    #[test]
    fn bytes_cut_short_or_followed_by_more_are_refused() {
        let extraction = PagesExtraction {
            pages: vec![1],
            items: Vec::new(),
            rects: Vec::new(),
            lines: Vec::new(),
            thresholds: PageThresholds::new(),
            gid_pages: HashSet::new(),
            rotations: PageRotations::new(),
            failed: Vec::new(),
        };
        let bytes = extraction.to_bytes();
        assert!(PagesExtraction::from_bytes(&bytes).is_ok());
        for cut in 0..bytes.len() {
            assert!(
                PagesExtraction::from_bytes(&bytes[..cut]).is_err(),
                "{cut} bytes"
            );
        }
        let mut more = bytes.clone();
        more.push(0);
        assert!(PagesExtraction::from_bytes(&more).is_err());
        let mut other_version = bytes;
        other_version[MAGIC.len()] = VERSION + 1;
        assert!(PagesExtraction::from_bytes(&other_version).is_err());
    }
}
