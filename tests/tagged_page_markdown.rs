use lopdf::{dictionary, Document, Object, Stream};
use pdf_inspector::{extract_pages_markdown_mem, process_pdf_mem};

const TAGGED_STATEMENT: &[u8] = include_bytes!("fixtures/chrome_compact_tagged_statement.pdf");

fn assert_transaction_columns(markdown: &str) {
    assert!(
        markdown.contains("|10/01|LOAN PMT|2,675.12||15,777.25|"),
        "withdrawal row lost its empty Deposits cell:\n{markdown}"
    );
    assert!(
        markdown.contains("|10/06|MOBILE DEPOSIT||6,146.48|21,923.73|"),
        "deposit row lost its empty Withdrawals cell:\n{markdown}"
    );
}

#[test]
fn all_pages_markdown_keeps_tagged_cells_aligned() {
    let result = extract_pages_markdown_mem(TAGGED_STATEMENT, None)
        .expect("extract all pages from the tagged statement");
    assert_eq!(result.pages.len(), 1);
    assert_transaction_columns(&result.pages[0].markdown);
}

#[test]
fn selected_page_markdown_keeps_tagged_cells_aligned() {
    let result = extract_pages_markdown_mem(TAGGED_STATEMENT, Some(&[0]))
        .expect("extract the selected tagged statement page");
    assert_eq!(result.pages.len(), 1);
    assert_transaction_columns(&result.pages[0].markdown);
}

/// A cell's text, left edge and font size. Text smaller than 10 points is
/// raised like a footnote mark.
type PlacedCell<'a> = (&'a str, f32, f32);

/// A one-page PDF of one tagged table in Helvetica. The first row is the
/// header, and blank cells have no tag.
fn tagged_table_pdf(rows: &[Vec<PlacedCell>]) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let page = doc.new_object_id();
    let table = doc.new_object_id();
    let mut content = String::new();
    let mut mcid = 0;
    let mut row_ids: Vec<Object> = Vec::new();
    for (index, cells) in rows.iter().enumerate() {
        let role = if index == 0 { "TH" } else { "TD" };
        let mut cell_ids: Vec<Object> = Vec::new();
        for (text, x, size) in cells {
            let y = 700.0 - 20.0 * index as f32 + if *size < 10.0 { 3.0 } else { 0.0 };
            content += &format!(
                "/{role} <</MCID {mcid}>> BDC BT /F1 {size} Tf {x} {y} Td ({text}) Tj ET EMC\n"
            );
            let cell = dictionary! { "S" => role, "Pg" => page, "K" => mcid };
            cell_ids.push(doc.add_object(cell).into());
            mcid += 1;
        }
        row_ids.push(
            doc.add_object(dictionary! { "S" => "TR", "K" => cell_ids })
                .into(),
        );
    }
    doc.set_object(table, dictionary! { "S" => "Table", "K" => row_ids });

    let font = dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" };
    let font = doc.add_object(font);
    let content = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
    let pages = doc.add_object(dictionary! {
        "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()],
    });
    doc.set_object(
        page,
        dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
        },
    );
    let tree = doc.add_object(dictionary! { "Type" => "StructTreeRoot", "K" => table });
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages, "StructTreeRoot" => tree,
        "MarkInfo" => dictionary! { "Marked" => true },
    });
    doc.trailer.set("Root", catalog);

    let mut pdf = Vec::new();
    doc.save_to(&mut pdf).expect("write the tagged PDF");
    pdf
}

/// The document and page-by-page readers must both give `expected`.
fn assert_markdown(rows: &[Vec<PlacedCell>], expected: &str) {
    let pdf = tagged_table_pdf(rows);
    let document = process_pdf_mem(&pdf).expect("parse the tagged table");
    assert_eq!(document.markdown.as_deref().map(str::trim), Some(expected));
    let pages = extract_pages_markdown_mem(&pdf, None).expect("extract every page");
    assert_eq!(pages.pages[0].markdown.trim(), expected);
}

#[test]
fn small_raised_number_stays_in_its_own_tagged_cell() {
    assert_markdown(
        &[
            vec![
                ("Item", 50.0, 10.0),
                ("Note", 150.0, 10.0),
                ("Price", 250.0, 10.0),
            ],
            // "Service fees" ends at 105, a point before the note.
            vec![
                ("Service fees", 50.0, 10.0),
                ("1", 106.0, 6.0),
                ("25.10", 250.0, 10.0),
            ],
            vec![("Delivery", 50.0, 10.0), ("12.50", 250.0, 10.0)],
        ],
        "|Item|Note|Price|\n|---|---|---|\n|Service fees|1|25.10|\n|Delivery||12.50|",
    );
}

#[test]
fn right_aligned_statement_without_a_complete_row_keeps_its_columns() {
    let header = vec![
        ("Date", 50.0, 10.0),
        ("Description", 110.0, 10.0),
        ("Withdrawals", 250.0, 10.0),
        ("Deposits", 350.0, 10.0),
        ("Balance", 450.0, 10.0),
    ];
    // Amounts end at 340, 440 and 540; Helvetica digits are 5.56 points wide
    // and its full stops 2.78.
    let amount = |text: &'static str, right: f32| {
        let width = text.chars().map(|c| if c == '.' { 2.78 } else { 5.56 });
        (text, right - width.sum::<f32>(), 10.0)
    };
    assert_markdown(
        &[
            header,
            vec![
                ("10/01", 50.0, 10.0),
                ("LOAN PMT", 110.0, 10.0),
                amount("25.10", 340.0),
                amount("974.90", 540.0),
            ],
            vec![
                ("10/06", 50.0, 10.0),
                ("MOBILE DEPOSIT", 110.0, 10.0),
                amount("6.48", 440.0),
                amount("981.38", 540.0),
            ],
            // The second transaction of the day has no date.
            vec![
                ("INTEREST", 110.0, 10.0),
                amount("0.12", 440.0),
                amount("981.50", 540.0),
            ],
        ],
        concat!(
            "|Date|Description|Withdrawals|Deposits|Balance|\n",
            "|---|---|---|---|---|\n",
            "|10/01|LOAN PMT|25.10||974.90|\n",
            "|10/06|MOBILE DEPOSIT||6.48|981.38|\n",
            "||INTEREST||0.12|981.50|",
        ),
    );
}

/// A PDF of one tagged statement over several pages, as Chrome prints it. Every
/// cell names its header cell, blank cells have no tag, and the header is only
/// on the first page. `note` is a line of text below the table on each page.
fn statement_pdf(columns: [i64; 5], pages: &[&[[&str; 5]]], note: Option<&str>) -> Vec<u8> {
    const HEADER: [&str; 5] = ["Date", "Description", "Withdrawals", "Deposits", "Balance"];
    let mut doc = Document::with_version("1.7");
    let page_tree = doc.new_object_id();
    let table = doc.new_object_id();
    let font = dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" };
    let font = doc.add_object(font);
    let mut page_ids: Vec<Object> = Vec::new();
    let mut row_ids: Vec<Object> = Vec::new();
    for (page_index, body) in pages.iter().enumerate() {
        let page = doc.new_object_id();
        let mut content = String::new();
        let mut mcid = 0;
        let mut y = 700;
        let header = (page_index == 0).then_some((&HEADER, "TH"));
        for (texts, role) in header.into_iter().chain(body.iter().map(|row| (row, "TD"))) {
            let mut cell_ids: Vec<Object> = Vec::new();
            for (column, text) in texts
                .iter()
                .enumerate()
                .filter(|(_, text)| !text.is_empty())
            {
                let x = columns[column];
                content += &format!(
                    "/{role} <</MCID {mcid}>> BDC BT /F1 10 Tf {x} {y} Td ({text}) Tj ET EMC\n"
                );
                let id = Object::string_literal(format!("column{column}"));
                let mut cell = dictionary! { "S" => role, "Pg" => page, "K" => mcid };
                if role == "TH" {
                    cell.set("ID", id);
                } else {
                    cell.set("A", dictionary! { "O" => "Table", "Headers" => vec![id] });
                }
                cell_ids.push(doc.add_object(cell).into());
                mcid += 1;
            }
            let row = dictionary! { "S" => "TR", "K" => cell_ids };
            row_ids.push(doc.add_object(row).into());
            y -= 20;
        }
        if let Some(note) = note {
            content += &format!("BT /F1 10 Tf 50 60 Td ({note}) Tj ET\n");
        }
        let content = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        doc.set_object(
            page,
            dictionary! {
                "Type" => "Page", "Parent" => page_tree, "Contents" => content,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
            },
        );
        page_ids.push(page.into());
    }
    doc.set_object(table, dictionary! { "S" => "Table", "K" => row_ids });
    doc.set_object(
        page_tree,
        dictionary! { "Type" => "Pages", "Count" => page_ids.len() as i64, "Kids" => page_ids },
    );
    let tree = doc.add_object(dictionary! { "Type" => "StructTreeRoot", "K" => table });
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => page_tree, "StructTreeRoot" => tree,
        "MarkInfo" => dictionary! { "Marked" => true },
    });
    doc.trailer.set("Root", catalog);

    let mut pdf = Vec::new();
    doc.save_to(&mut pdf).expect("write the tagged PDF");
    pdf
}

const COLUMNS: [i64; 5] = [50, 110, 250, 350, 450];

/// No row on any page has a value in every column.
const STATEMENT_PAGES: [&[[&str; 5]]; 3] = [
    &[
        ["10/01", "LOAN PMT", "2,675.12", "", "15,777.25"],
        ["10/06", "MOBILE DEPOSIT", "", "6,146.48", "21,923.73"],
    ],
    &[
        ["10/07", "RENT", "900.00", "", "21,023.73"],
        ["10/08", "PAYROLL", "", "1,500.00", "22,523.73"],
        ["", "TRANSFER", "", "10.00", "22,533.73"],
    ],
    // Withdrawals only.
    &[
        ["10/09", "FEE", "5.00", "", "22,528.73"],
        ["10/10", "GROCERIES", "28.73", "", "22,500.00"],
    ],
];

fn markdown_rows(rows: &[[&str; 5]]) -> Vec<String> {
    rows.iter()
        .map(|row| format!("|{}|", row.join("|")))
        .collect()
}

#[test]
fn statement_over_several_pages_keeps_every_row_and_column() {
    let pdf = statement_pdf(COLUMNS, &STATEMENT_PAGES, None);
    let mut expected = vec![
        "|Date|Description|Withdrawals|Deposits|Balance|".to_string(),
        "|---|---|---|---|---|".to_string(),
    ];
    expected.extend(STATEMENT_PAGES.iter().flat_map(|rows| markdown_rows(rows)));
    let document = process_pdf_mem(&pdf).expect("parse the statement");
    assert_eq!(document.markdown.unwrap().trim(), expected.join("\n"));
}

#[test]
fn each_page_of_a_statement_keeps_its_rows_and_columns() {
    for note in [None, Some("Thank you for banking with us")] {
        let pdf = statement_pdf(COLUMNS, &STATEMENT_PAGES, note);
        let document = process_pdf_mem(&pdf).expect("parse the statement");
        let document = document.markdown.unwrap();
        let pages = extract_pages_markdown_mem(&pdf, None).expect("extract every page");
        assert_eq!(pages.pages.len(), STATEMENT_PAGES.len());
        for (rows, page) in STATEMENT_PAGES.iter().zip(&pages.pages) {
            let alone = extract_pages_markdown_mem(&pdf, Some(&[page.page])).unwrap();
            for row in markdown_rows(rows) {
                for markdown in [&document, &page.markdown, &alone.pages[0].markdown] {
                    let count = markdown.lines().filter(|line| *line == row).count();
                    assert_eq!(count, 1, "{row} in:\n{markdown}");
                }
            }
        }
    }
}

#[test]
fn wide_gap_inside_a_tagged_table_does_not_cut_it_in_two() {
    // The amounts stand far to the right, like the right half of a page that
    // is set in two columns.
    let rows = [
        ["10/01", "RENT", "900.00", "", "100.00"],
        ["10/02", "PAY", "", "50.00", "150.00"],
    ]
    .repeat(12);
    let pdf = statement_pdf([50, 110, 400, 460, 520], &[&rows], None);
    let mut expected = vec![
        "|Date|Description|Withdrawals|Deposits|Balance|".to_string(),
        "|---|---|---|---|---|".to_string(),
    ];
    expected.extend(markdown_rows(&rows));
    let document = process_pdf_mem(&pdf).expect("parse the statement");
    assert_eq!(document.markdown.unwrap().trim(), expected.join("\n"));
}
