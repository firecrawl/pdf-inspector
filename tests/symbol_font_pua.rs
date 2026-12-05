//! A symbol font's codes reach Unicode as the private-use block
//! U+F000..=U+F0FF, which only the font's own repertoire can read.
//!
//! Word writes the sign a user picked from "Insert Symbol" as a run of a
//! symbol font, and the ToUnicode CMap it generates records that font's own
//! code 0xNN as U+F0NN, the code point its Windows (3,0) cmap exposes the
//! glyph at. Reading those codes without looking at the font turns Symbol's
//! 0xB3 into a superscript three instead of "greater-than or equal to", and
//! Wingdings' 0xE0 into an a-grave instead of an arrow.
//!
//! Every reading path has to agree, so each case here is checked through
//! text items, through markdown, and through the regions API. Source
//! mappings, glyph advances and content are synthetic.

use lopdf::{dictionary, Document, Object, Stream};
use pdf_inspector::{
    extract_pages_markdown_mem, extract_text_in_regions_mem, extract_text_with_positions_mem,
};

/// A `beginbfchar` section mapping CID `i + 1` to each of `destinations`,
/// given as Unicode scalar values.
fn bfchars(destinations: &[u32]) -> String {
    let entries: String = destinations
        .iter()
        .enumerate()
        .map(|(i, &dst)| format!("<{:04X}> <{:04X}>\n", i + 1, dst))
        .collect();
    format!(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
         /CMapName /ExampleMap def /CMapType 2 def\n\
         1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
         {} beginbfchar\n{}endbfchar endcmap\n\
         CMapName currentdict /CMap defineresource pop end end\n",
        destinations.len(),
        entries
    )
}

/// A one-page PDF showing CIDs 1..=n of a Type0 Identity-H font called
/// `base_font`, whose ToUnicode CMap sends each CID to `destinations`.
fn type0_pdf(base_font: &str, destinations: &[u32]) -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let cmap = doc.add_object(Stream::new(
        dictionary! {},
        bfchars(destinations).into_bytes(),
    ));
    let descriptor = doc.add_object(dictionary! {
        "Type" => "FontDescriptor", "FontName" => base_font,
        // Symbolic: the font has its own repertoire, not a text encoding.
        "Flags" => 4, "ItalicAngle" => 0,
        "Ascent" => 750, "Descent" => -250, "CapHeight" => 700, "StemV" => 80,
        "FontBBox" => vec![0.into(), (-250).into(), 600.into(), 750.into()],
    });
    let descendant = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => base_font,
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "FontDescriptor" => descriptor, "DW" => 600,
    });
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type0", "BaseFont" => base_font,
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![descendant.into()],
        "ToUnicode" => cmap,
    });
    // One show operator per code, 40 units apart, so a region can address
    // each of them on its own.
    let content: String = (1..=destinations.len())
        .map(|cid| {
            format!(
                "BT /F1 10 Tf {} 300 Td <{:04X}> Tj ET\n",
                50 + 40 * cid,
                cid
            )
        })
        .collect();
    finish(doc, pages, content, font)
}

/// A one-page PDF showing single-byte codes of a simple Type1 font called
/// `base_font`, whose ToUnicode CMap sends each code to `destinations`.
fn simple_pdf(base_font: &str, codes: &[u8], destinations: &[u32]) -> Vec<u8> {
    let entries: String = codes
        .iter()
        .zip(destinations)
        .map(|(&code, &dst)| format!("<{:02X}> <{:04X}>\n", code, dst))
        .collect();
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let cmap = doc.add_object(Stream::new(
        dictionary! {},
        format!(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
             /CMapName /ExampleMap def /CMapType 2 def\n\
             1 begincodespacerange <00> <FF> endcodespacerange\n\
             {} beginbfchar\n{}endbfchar endcmap\n\
             CMapName currentdict /CMap defineresource pop end end\n",
            codes.len(),
            entries
        )
        .into_bytes(),
    ));
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => base_font,
        "FirstChar" => 0, "LastChar" => 255,
        "Widths" => Object::Array((0..=255).map(|_| 600.into()).collect()),
        "ToUnicode" => cmap,
    });
    let content: String = codes
        .iter()
        .enumerate()
        .map(|(i, &code)| format!("BT /F1 10 Tf {} 300 Td <{:02X}> Tj ET\n", 90 + 40 * i, code))
        .collect();
    finish(doc, pages, content, font)
}

fn finish(mut doc: Document, pages: (u32, u16), content: String, font: (u32, u16)) -> Vec<u8> {
    let resources = dictionary! { "Font" => dictionary! { "F1" => font } };
    let stream = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 600.into(), 400.into()],
        "Resources" => resources, "Contents" => stream,
    });
    doc.objects.insert(
        pages,
        dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }.into(),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

/// The text of `bytes` as the three reading paths give it: the items joined
/// in order, the page's markdown, and one region per shown code.
fn readings(bytes: &[u8], shows: usize, first_x: f32) -> (String, String, String) {
    let items = extract_text_with_positions_mem(bytes).expect("text items");
    let items_text: String = items.iter().map(|i| i.text.as_str()).collect();
    let markdown = extract_pages_markdown_mem(bytes, None)
        .expect("markdown")
        .pages[0]
        .markdown
        .clone();
    let rects: Vec<[f32; 4]> = (0..shows)
        .map(|i| {
            let x = first_x + 40.0 * i as f32;
            [x - 5.0, 80.0, x + 35.0, 120.0]
        })
        .collect();
    let regions = extract_text_in_regions_mem(bytes, &[(0, rects)]).expect("regions");
    let regions_text: String = regions[0].regions.iter().map(|r| r.text.as_str()).collect();
    (items_text, markdown, regions_text)
}

/// Every path reads the same text, and the markdown contains it.
fn assert_reads(bytes: &[u8], shows: usize, first_x: f32, expected: &str, label: &str) {
    let (items, markdown, regions) = readings(bytes, shows, first_x);
    assert_eq!(items, expected, "{label}: text items");
    assert_eq!(regions, expected, "{label}: regions API");
    let in_markdown: String = markdown.chars().filter(|c| expected.contains(*c)).collect();
    assert_eq!(in_markdown, expected, "{label}: markdown ({markdown:?})");
}

#[test]
fn symbol_private_codes_are_read_through_the_symbol_repertoire() {
    // ≥ ≤ µ α × • — the signs a Word author picks from Insert Symbol.
    let codes = [0xF0B3, 0xF0A3, 0xF06D, 0xF061, 0xF0B4, 0xF0B7];
    let bytes = type0_pdf("ABCDEF+Symbol", &codes);
    assert_reads(
        &bytes,
        codes.len(),
        90.0,
        "\u{2265}\u{2264}\u{00B5}\u{03B1}\u{00D7}\u{2022}",
        "Symbol",
    );
}

#[test]
fn wingdings_private_codes_are_read_through_the_wingdings_repertoire() {
    // An arrow, a pointing arrowhead, a check mark, and the square the
    // legacy reading already turned into a bullet.
    let codes = [0xF0E0, 0xF0D8, 0xF0FC, 0xF0A7];
    let bytes = type0_pdf("ABCDEF+Wingdings-Regular", &codes);
    assert_reads(
        &bytes,
        codes.len(),
        90.0,
        "\u{1F86A}\u{2B9A}\u{2713}\u{25AA}",
        "Wingdings",
    );
}

#[test]
fn a_private_code_with_no_glyph_in_the_repertoire_is_not_turned_into_a_control() {
    // 0x7F and 0xFF have no glyph in Wingdings; dropping the private-use
    // offset would make 0xF09F a C1 control, and the repertoire reads it as
    // the bullet it is.
    let codes = [0xF09F, 0xF07F, 0xF0FF];
    let bytes = type0_pdf("ABCDEF+Wingdings-Regular", &codes);
    let items = extract_text_with_positions_mem(&bytes).expect("text items");
    let text: String = items.iter().map(|i| i.text.as_str()).collect();
    assert_eq!(text, "\u{2022}\u{F07F}\u{F0FF}");
    assert!(
        !text.chars().any(|c| c.is_control()),
        "no C0/C1 control may come out of a private code: {text:?}"
    );
    assert!(
        items.iter().all(|i| !i.legacy_symbol_rewrite),
        "a reading through a known repertoire is not a legacy rewrite"
    );
}

#[test]
fn a_font_outside_the_known_families_keeps_the_legacy_reading() {
    // Nothing is known about this font's repertoire, so the pre-existing
    // behaviour stands: the private-use offset is dropped, and the item
    // says so through `legacy_symbol_rewrite`.
    let codes = [0xF057, 0xF0B3];
    let bytes = type0_pdf("ABCDEF+TimesNewRomanPSMT", &codes);
    let items = extract_text_with_positions_mem(&bytes).expect("text items");
    let text: String = items.iter().map(|i| i.text.as_str()).collect();
    assert_eq!(text, "W\u{00B3}");
    assert!(items.iter().all(|i| i.legacy_symbol_rewrite));
}

#[test]
fn a_simple_symbol_font_reads_the_same_as_a_type0_one() {
    // The same codes through a single-byte font: the reading must not
    // depend on how the font is organised.
    let bytes = simple_pdf(
        "ABCDEF+Symbol",
        &[0xB3, 0xA3, 0xB7],
        &[0xF0B3, 0xF0A3, 0xF0B7],
    );
    assert_reads(&bytes, 3, 90.0, "\u{2265}\u{2264}\u{2022}", "simple Symbol");

    let bytes = simple_pdf("ABCDEF+Wingdings-Regular", &[0xE0, 0xA7], &[0xF0E0, 0xF0A7]);
    assert_reads(&bytes, 2, 90.0, "\u{1F86A}\u{25AA}", "simple Wingdings");
}

#[test]
fn the_same_code_reads_differently_in_each_repertoire() {
    // 0xA7 is the evidence that the font has to be looked at: a club in
    // Symbol, a small black square in Wingdings, a florette in
    // ZapfDingbats. The legacy reading made all three a bullet.
    for (base_font, expected) in [
        ("ABCDEF+Symbol", "\u{2663}"),
        ("ABCDEF+Wingdings-Regular", "\u{25AA}"),
        ("ZapfDingbats", "\u{2767}"),
    ] {
        let bytes = type0_pdf(base_font, &[0xF0A7]);
        assert_reads(&bytes, 1, 90.0, expected, base_font);
    }
}
