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
    type0_pdf_with_program(base_font, destinations, None)
}

/// [`type0_pdf`], with `program` embedded as the font's TrueType program.
fn type0_pdf_with_program(
    base_font: &str,
    destinations: &[u32],
    program: Option<Vec<u8>>,
) -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let font = add_type0_font(&mut doc, base_font, destinations, program);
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

/// A Type0 Identity-H font called `base_font` whose ToUnicode CMap sends
/// CID `i + 1` to `destinations[i]`, with `program` as its TrueType program.
fn add_type0_font(
    doc: &mut Document,
    base_font: &str,
    destinations: &[u32],
    program: Option<Vec<u8>>,
) -> (u32, u16) {
    let cmap = doc.add_object(Stream::new(
        dictionary! {},
        bfchars(destinations).into_bytes(),
    ));
    let mut descriptor = dictionary! {
        "Type" => "FontDescriptor", "FontName" => base_font,
        // Symbolic: the font has its own repertoire, not a text encoding.
        "Flags" => 4, "ItalicAngle" => 0,
        "Ascent" => 750, "Descent" => -250, "CapHeight" => 700, "StemV" => 80,
        "FontBBox" => vec![0.into(), (-250).into(), 600.into(), 750.into()],
    };
    if let Some(program) = program {
        let length = program.len() as i64;
        let file = doc.add_object(Stream::new(dictionary! { "Length1" => length }, program));
        descriptor.set("FontFile2", file);
    }
    let descriptor = doc.add_object(descriptor);
    let descendant = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => base_font,
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "FontDescriptor" => descriptor, "DW" => 600,
    });
    doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type0", "BaseFont" => base_font,
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![descendant.into()],
        "ToUnicode" => cmap,
    })
}

/// A minimal TrueType program whose glyphs 1..=n carry `names` in a
/// format 2 `post` table and no `cmap`: what a program reading of the font
/// has to go on is the names alone. Each glyph is a square, so none reads
/// as blank.
fn named_truetype(names: &[&str]) -> Vec<u8> {
    let num_glyphs = names.len() as u16 + 1;
    let square: Vec<u8> = {
        let mut g = Vec::new();
        g.extend(1i16.to_be_bytes()); // one contour
        for v in [0i16, 0, 500, 700] {
            g.extend(v.to_be_bytes()); // bbox
        }
        g.extend(2u16.to_be_bytes()); // endPtsOfContours
        g.extend(0u16.to_be_bytes()); // no instructions
        g.extend([1u8, 1, 1]); // on-curve, i16 coordinates
        for v in [0i16, 500, 0, 0, 0, 700] {
            g.extend(v.to_be_bytes());
        }
        g
    };
    let mut glyf = Vec::new();
    let mut loca = 0u32.to_be_bytes().to_vec();
    for _ in 0..num_glyphs {
        glyf.extend(&square);
        loca.extend((glyf.len() as u32).to_be_bytes());
    }
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magic
    head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm
    head[50..52].copy_from_slice(&1i16.to_be_bytes()); // long loca offsets
    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
    let mut maxp = vec![0u8; 32];
    maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());
    let hmtx: Vec<u8> = (0..num_glyphs)
        .flat_map(|_| [600u16.to_be_bytes(), 0u16.to_be_bytes()].concat())
        .collect();
    let mut post = 0x0002_0000u32.to_be_bytes().to_vec();
    post.extend([0u8; 28]);
    post.extend(num_glyphs.to_be_bytes());
    post.extend(0u16.to_be_bytes()); // glyph 0: .notdef
    for i in 0..names.len() as u16 {
        post.extend((258 + i).to_be_bytes()); // custom names follow
    }
    for name in names {
        post.push(name.len() as u8);
        post.extend(name.as_bytes());
    }
    let mut tables: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
        (b"post", post),
    ];
    tables.sort_by_key(|(tag, _)| **tag);
    let mut font = 0x0001_0000u32.to_be_bytes().to_vec();
    font.extend((tables.len() as u16).to_be_bytes());
    font.extend([0u8; 6]);
    let mut offset = 12 + 16 * tables.len();
    let mut body = Vec::new();
    for (tag, data) in &tables {
        font.extend(*tag);
        font.extend(0u32.to_be_bytes()); // checksum
        font.extend((offset as u32).to_be_bytes());
        font.extend((data.len() as u32).to_be_bytes());
        let padded = data.len().div_ceil(4) * 4;
        body.extend(data);
        body.extend(std::iter::repeat_n(0u8, padded - data.len()));
        offset += padded;
    }
    font.extend(body);
    font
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

/// A one-page PDF showing codes `first_code..` of a simple Type1 font called
/// `base_font` that is neither embedded nor given a ToUnicode CMap: its
/// `/Differences` name each code's glyph, and the names are all there is to
/// read.
fn differences_pdf(base_font: &str, first_code: u8, names: &[&str]) -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let mut differences: Vec<Object> = vec![i64::from(first_code).into()];
    differences.extend(
        names
            .iter()
            .map(|name| Object::Name(name.as_bytes().to_vec())),
    );
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => base_font,
        "FirstChar" => 0, "LastChar" => 255,
        "Widths" => Object::Array((0..=255).map(|_| 600.into()).collect()),
        "Encoding" => dictionary! { "Type" => "Encoding", "Differences" => differences },
    });
    let content: String = (0..names.len())
        .map(|i| {
            format!(
                "BT /F1 10 Tf {} 300 Td <{:02X}> Tj ET\n",
                90 + 40 * i,
                usize::from(first_code) + i
            )
        })
        .collect();
    finish(doc, pages, content, font)
}

/// A one-page PDF of three list items, each a bullet drawn from the Type0
/// font `base_font` (CID 1, which its ToUnicode CMap sends to `bullet`)
/// followed by Helvetica text, as Word lays out a bulleted list.
fn bulleted_list_pdf(base_font: &str, bullet: u32) -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let symbol = add_type0_font(&mut doc, base_font, &[bullet], None);
    let text = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let content: String = [
        "Take the tablets with water",
        "Do not crush them",
        "Store below 25 C",
    ]
    .iter()
    .enumerate()
    .map(|(i, item)| {
        let y = 700 - 20 * i;
        format!(
            "BT /F1 10 Tf 72 {y} Td <0001> Tj ET\n\
                 BT /F2 10 Tf 90 {y} Td ({item}) Tj ET\n"
        )
    })
    .collect();
    let resources = dictionary! { "Font" => dictionary! { "F1" => symbol, "F2" => text } };
    finish_with(doc, pages, content, resources)
}

fn finish(doc: Document, pages: (u32, u16), content: String, font: (u32, u16)) -> Vec<u8> {
    let resources = dictionary! { "Font" => dictionary! { "F1" => font } };
    finish_with(doc, pages, content, resources)
}

fn finish_with(
    mut doc: Document,
    pages: (u32, u16),
    content: String,
    resources: lopdf::Dictionary,
) -> Vec<u8> {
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

/// The `legacy_symbol_rewrite` flags of the text items of `bytes`.
fn rewrite_flags(bytes: &[u8]) -> Vec<bool> {
    extract_text_with_positions_mem(bytes)
        .expect("text items")
        .iter()
        .map(|item| item.legacy_symbol_rewrite)
        .collect()
}

#[test]
fn a_private_code_with_no_glyph_in_the_repertoire_is_not_turned_into_a_control() {
    // 0x7F has no glyph in Wingdings, and 0xFF, the Windows logo, has no
    // Unicode equivalent: both keep their private code point. Dropping the
    // private-use offset would make 0xF09F a C1 control; the repertoire
    // reads it as the bullet it is. (A line that starts with a bullet is a
    // list item in markdown, so the bullet comes second.)
    let codes = [0xF07F, 0xF09F, 0xF0FF];
    let bytes = type0_pdf("ABCDEF+Wingdings-Regular", &codes);
    assert_reads(
        &bytes,
        codes.len(),
        90.0,
        "\u{F07F}\u{2022}\u{F0FF}",
        "Wingdings",
    );
    assert!(
        rewrite_flags(&bytes).iter().all(|flag| !flag),
        "a reading through a known repertoire is not a legacy rewrite"
    );

    // A font whose repertoire is unknown cannot read 0xF09F as anything
    // but its code: the Windows code page's character there, not a control.
    // A code that code page leaves unassigned, and one below 0x20, keep
    // their private code point.
    let codes = [0xF09F, 0xF081, 0xF010];
    let bytes = type0_pdf("ABCDEF+TimesNewRomanPSMT", &codes);
    let (items, markdown, regions) = readings(&bytes, codes.len(), 90.0);
    for (path, text) in [
        ("items", &items),
        ("markdown", &markdown),
        ("regions", &regions),
    ] {
        assert!(
            !text.chars().any(|c| c.is_control() && c != '\n'),
            "{path}: no C0/C1 control may come out of a private code: {text:?}"
        );
    }
    assert_eq!(items, "\u{0178}\u{F081}\u{F010}");
    assert_eq!(regions, items);
}

#[test]
fn a_font_outside_the_known_families_keeps_the_legacy_reading() {
    // Nothing is known about this font's repertoire, so the pre-existing
    // behaviour stands: the private-use offset is dropped, and the item
    // says so through `legacy_symbol_rewrite`.
    let codes = [0xF057, 0xF0B3];
    let bytes = type0_pdf("ABCDEF+TimesNewRomanPSMT", &codes);
    assert_reads(&bytes, codes.len(), 90.0, "W\u{00B3}", "TimesNewRomanPSMT");
    let flags = rewrite_flags(&bytes);
    assert!(!flags.is_empty() && flags.iter().all(|flag| *flag));
}

#[test]
fn a_glyph_name_of_the_private_block_reads_through_the_font_it_names_a_glyph_of() {
    // `uniF0XX` names in `/Differences`, with nothing else to read: a font
    // outside the known families reads them as it always has, the offset
    // dropped and no item flagged, and below 0x20 nothing visible comes
    // out; Wingdings reads the same names through its repertoire.
    let names = [
        "uniF041", "uniF0A1", "uniF0A7", "uniF0B7", "uniF0FC", "uniF0B3",
    ];
    for base_font in ["ABCDEF+MyDingbats", "Wingdings3", "Webdings"] {
        let bytes = differences_pdf(base_font, 0x41, &names);
        assert_reads(
            &bytes,
            names.len(),
            90.0,
            "A\u{00A1}\u{00A7}\u{00B7}\u{00FC}\u{00B3}",
            base_font,
        );
        assert!(
            rewrite_flags(&bytes).iter().all(|flag| !flag),
            "{base_font}"
        );
    }
    let bytes = differences_pdf(
        "ABCDEF+MyDingbats",
        0x41,
        &["uniF041", "uniF009", "uniF042"],
    );
    let (items, _, _) = readings(&bytes, 3, 90.0);
    assert!(
        !items.contains(|c| ('\u{F000}'..='\u{F01F}').contains(&c)),
        "{items:?}"
    );

    let names = ["uniF0E0", "uniF0A7", "uniF0FC"];
    let bytes = differences_pdf("Wingdings-Regular", 0x41, &names);
    assert_reads(
        &bytes,
        names.len(),
        90.0,
        "\u{1F86A}\u{25AA}\u{2713}",
        "Wingdings",
    );
    assert!(rewrite_flags(&bytes).iter().all(|flag| !flag));
}

#[test]
fn a_wingdings_bulleted_list_is_a_markdown_list() {
    // Word's square bullet is Wingdings 0xA7, which reads as ▪; its round
    // one, Symbol 0xB7, as •. Either way the lines are list items.
    for (base_font, bullet) in [
        ("ABCDEF+Wingdings-Regular", 0xF0A7),
        ("ABCDEF+Wingdings-Regular", 0xF0A1),
        ("ABCDEF+SymbolMT", 0xF0B7),
    ] {
        let bytes = bulleted_list_pdf(base_font, bullet);
        let markdown = extract_pages_markdown_mem(&bytes, None)
            .expect("markdown")
            .pages[0]
            .markdown
            .clone();
        for item in [
            "Take the tablets with water",
            "Do not crush them",
            "Store below 25 C",
        ] {
            assert!(
                markdown
                    .lines()
                    .any(|line| line.trim() == format!("- {item}")),
                "{base_font} U+{bullet:04X}: {item:?} should be a list item in {markdown:?}"
            );
        }
    }
}

#[test]
fn a_symbol_fonts_sparse_tounicode_wins_over_its_renamed_subset_program() {
    // A subset program whose glyphs are renamed by position: its names
    // spell `#`, `!` and `∃` whatever the document used. The font's
    // ToUnicode CMap is sparse, three entries, and records the codes the
    // document did use: ±, a bullet and µ. It must keep the primary role.
    let renamed = named_truetype(&["numbersign", "exclam", "existential"]);
    let bytes = type0_pdf_with_program("ABCDEF+SymbolMT", &[0xF0B1, 0xF0B7, 0xF06D], Some(renamed));
    assert_reads(
        &bytes,
        3,
        90.0,
        "\u{00B1}\u{2022}\u{00B5}",
        "renamed subset",
    );

    // A subset that keeps the real names reads the same, whether its
    // ToUnicode CMap speaks the font's codes or the characters themselves.
    for destinations in [[0xF0B3, 0xF0B1], [0x2265, 0x00B1]] {
        let named = named_truetype(&["greaterequal", "plusminus"]);
        let bytes = type0_pdf_with_program("ABCDEF+SymbolMT", &destinations, Some(named));
        assert_reads(
            &bytes,
            2,
            90.0,
            "\u{2265}\u{00B1}",
            &format!("named subset {destinations:X?}"),
        );
    }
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
