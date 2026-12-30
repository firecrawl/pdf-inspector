//! Structured table output (`PdfOptions::tables`, `extract_tables_mem`).

use pdf_inspector::{
    extract_tables_mem, process_pdf_mem, process_pdf_mem_with_options, PdfOptions, StructuredTable,
    TableLimits,
};

/// A PDF with Helvetica as `/F1` and one page per stream in `pages`.
fn pdf_with_pages(pages: &[&str]) -> Vec<u8> {
    let mut pdf = b"%PDF-1.4
"
    .to_vec();
    let mut offsets = Vec::new();
    let font_obj = 3 + pages.len() * 2;
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", 3 + i * 2))
        .collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        ),
    ];
    for (i, content) in pages.iter().enumerate() {
        let content_obj = 4 + i * 2;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 {font_obj} 0 R >> >> /Contents {content_obj} 0 R >>"
        ));
        objects.push(format!(
            "<< /Length {} >>
stream
{}
endstream",
            content.len(),
            content
        ));
    }
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());
    for (i, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(
            format!(
                "{} 0 obj
{}
endobj
",
                i + 1,
                body
            )
            .as_bytes(),
        );
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!(
            "xref
0 {}
0000000000 65535 f 
",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    for offset in &offsets {
        pdf.extend_from_slice(
            format!(
                "{offset:010} 00000 n 
"
            )
            .as_bytes(),
        );
    }
    pdf.extend_from_slice(
        format!(
            "trailer
<< /Size {} /Root 1 0 R >>
startxref
{}
%%EOF",
            offsets.len() + 1,
            xref
        )
        .as_bytes(),
    );
    pdf
}

/// A one-page PDF with Helvetica as `/F1` and `content` as its stream.
fn pdf_with_content(content: &str) -> Vec<u8> {
    pdf_with_pages(&[content])
}

/// Helvetica advance of `text` at `size` for the characters these
/// tables use.
fn helvetica_width(text: &str, size: f32) -> f32 {
    text.chars()
        .map(|c| match c {
            '0'..='9' | '$' => 556.0,
            ',' | '.' | ' ' => 278.0,
            _ => 556.0,
        })
        .sum::<f32>()
        * size
        / 1000.0
}

fn show(x: f32, y: f32, text: &str) -> String {
    format!(
        "BT /F1 12 Tf 1 0 0 1 {x:.2} {y:.2} Tm ({text}) Tj ET
"
    )
}

/// Show `text` with its right edge at `right`.
fn show_right(right: f32, y: f32, text: &str) -> String {
    show(right - helvetica_width(text, 12.0), y, text)
}

/// A financial table with a spanner header: an intro sentence,
/// a phrase centred over three year columns, the years, and four rows of
/// right-aligned amounts beside a label column.
fn spanner_header_stream() -> String {
    let rights = [283.0, 342.0, 396.0];
    let mut content = String::new();
    content.push_str(
        "BT /F1 10 Tf 1 0 0 1 57.8 725 Tm (The following table shows revenue and expenses for the last three years.) Tj ET
",
    );
    content.push_str(&show(245.5, 702.0, "Year Ended December 31,"));
    for (right, year) in rights.iter().zip(["2018", "2017", "2016"]) {
        content.push_str(&show_right(*right, 689.2, year));
    }
    let rows = [
        ("Revenue", ["$ 12,401", "$ 11,082", "$ 9,735"]),
        ("Cost of revenue", ["7,215", "6,630", "5,904"]),
        ("Operating expenses", ["3,118", "2,961", "2,544"]),
        ("Operating income", ["$ 2,068", "$ 1,491", "$ 1,287"]),
    ];
    for (i, (label, values)) in rows.iter().enumerate() {
        let y = 668.2 - 16.5 * i as f32;
        content.push_str(&show(57.8, y, label));
        for (right, value) in rights.iter().zip(values) {
            content.push_str(&show_right(*right, y, value));
        }
    }
    content
}

fn spanner_header_pdf() -> Vec<u8> {
    pdf_with_content(&spanner_header_stream())
}

/// A long, plainly ruled-free table: a label column and five value columns
/// over `rows` rows, small enough in bytes to fit a test.
fn long_table_pdf(rows: usize) -> Vec<u8> {
    let mut content = String::new();
    let columns = [72.0, 200.0, 270.0, 340.0, 410.0, 480.0];
    let header = ["Item", "Alpha", "Beta", "Gamma", "Delta", "Omega"];
    let size = 6.0;
    let pitch = 7.0;
    let top = 760.0;
    for (x, h) in columns.iter().zip(header) {
        content.push_str(&format!(
            "BT /F1 {size} Tf 1 0 0 1 {x} {top} Tm ({h}) Tj ET
"
        ));
    }
    for r in 0..rows {
        let y = top - pitch * (r + 1) as f32;
        content.push_str(&format!(
            "BT /F1 {size} Tf 1 0 0 1 {} {y:.2} Tm (Row {r}) Tj ET
",
            columns[0]
        ));
        for (c, x) in columns.iter().enumerate().skip(1) {
            content.push_str(&format!(
                "BT /F1 {size} Tf 1 0 0 1 {x} {y:.2} Tm ({}) Tj ET
",
                r * 10 + c
            ));
        }
    }
    let mut body = String::from(
        "BT /F1 10 Tf 1 0 0 1 72 780 Tm (Inventory by row.) Tj ET
",
    );
    body.push_str(&content);
    pdf_with_content(&body)
}

fn text_rows(table: &StructuredTable) -> Vec<Vec<String>> {
    table.text_rows()
}

#[test]
fn spanner_header_heads_the_year_columns() {
    let result = extract_tables_mem(&spanner_header_pdf()).expect("processes");
    assert_eq!(result.tables.len(), 1, "{:#?}", result.tables);
    let table = &result.tables[0];
    assert_eq!(table.page, 1);
    assert_eq!((table.n_rows, table.n_cols), (6, 4));
    assert_eq!(table.header_rows, 2);
    assert!(!table.truncated);

    let spanner = table
        .cells
        .iter()
        .find(|cell| cell.text == "Year Ended December 31,")
        .expect("spanner cell");
    assert_eq!((spanner.row, spanner.col, spanner.colspan), (0, 1, 3));
    assert!(spanner.is_header);

    let rows = text_rows(table);
    assert_eq!(rows[1], ["", "2018", "2017", "2016"]);
    assert_eq!(rows[2], ["Revenue", "$ 12,401", "$ 11,082", "$ 9,735"]);
    assert_eq!(rows[5][0], "Operating income");
    assert!(table
        .cells
        .iter()
        .filter(|c| c.row >= 2)
        .all(|c| !c.is_header));
    assert!(table.cell_at(0, 3).is_some_and(|c| c.col == 1));
}

#[test]
fn table_boxes_use_a_top_left_page_frame() {
    let result = extract_tables_mem(&spanner_header_pdf()).expect("processes");
    let table = &result.tables[0];
    let [x0, y0, x1, y1] = table.bbox;
    assert!(x0 < x1 && y0 < y1, "{:?}", table.bbox);
    // The spanner's top edge is 78pt below the top of the 792pt page.
    assert!((y0 - 78.0).abs() < 1.0, "{:?}", table.bbox);
    assert!(y1 < 200.0, "{:?}", table.bbox);
    let spanner = table.cell_at(0, 1).unwrap();
    let revenue = table.cell_at(2, 0).unwrap();
    assert!(spanner.page_pt_bbox[1] < revenue.page_pt_bbox[1]);
    for cell in &table.cells {
        let [cx0, cy0, cx1, cy1] = cell.page_pt_bbox;
        assert!(cx0 <= cx1 && cy0 <= cy1, "{cell:?}");
        assert!(cx0 >= x0 - 0.01 && cx1 <= x1 + 0.01, "{cell:?}");
        assert!(cy0 >= y0 - 0.01 && cy1 <= y1 + 0.01, "{cell:?}");
    }
    // The spanner box covers the three year columns.
    let years: Vec<_> = (1..4)
        .map(|c| table.cell_at(1, c).unwrap().page_pt_bbox)
        .collect();
    assert!(spanner.page_pt_bbox[0] < years[0][2] && spanner.page_pt_bbox[2] > years[2][0]);
}

#[test]
fn asking_for_tables_leaves_markdown_unchanged() {
    for pdf in [spanner_header_pdf(), long_table_pdf(30)] {
        let plain = process_pdf_mem(&pdf).expect("processes");
        let with_tables =
            process_pdf_mem_with_options(&pdf, PdfOptions::new().tables(true)).expect("processes");
        assert_eq!(plain.markdown, with_tables.markdown);
        assert!(plain.tables.is_empty());
        assert!(!with_tables.tables.is_empty());
    }
}

#[test]
fn long_table_is_returned_whole_under_default_limits() {
    let result = extract_tables_mem(&long_table_pdf(90)).expect("processes");
    assert_eq!(result.tables.len(), 1, "{:#?}", result.tables);
    let table = &result.tables[0];
    assert_eq!((table.n_rows, table.n_cols), (91, 6));
    assert!(!table.truncated && !result.tables_truncated);
    assert_eq!(text_rows(table)[90][0], "Row 89");
}

#[test]
fn table_limits_truncate_rows_and_columns() {
    let pdf = long_table_pdf(90);
    let limits = TableLimits {
        max_cells: 60,
        max_cols: 4,
        ..TableLimits::default()
    };
    let result =
        process_pdf_mem_with_options(&pdf, PdfOptions::new().tables(true).table_limits(limits))
            .expect("processes");
    let table = &result.tables[0];
    assert!(table.truncated);
    assert_eq!(table.n_cols, 4);
    assert_eq!(table.n_rows, 15);
    assert!(table.n_rows * table.n_cols <= 60);
    assert!(table
        .cells
        .iter()
        .all(|c| c.row + c.rowspan <= table.n_rows && c.col + c.colspan <= table.n_cols));
}

#[test]
fn document_cell_budget_drops_later_tables() {
    let stream = spanner_header_stream();
    let two_page_pdf = pdf_with_pages(&[&stream, &stream]);

    // Both 6x4 tables fit under default limits.
    let full = extract_tables_mem(&two_page_pdf).expect("processes");
    assert_eq!(full.tables.len(), 2);
    assert!(!full.tables_truncated);

    // Budget for one 24-cell table keeps page 1 and drops page 2.
    let keep_first = TableLimits {
        max_total_cells: 30,
        ..TableLimits::default()
    };
    let partial = process_pdf_mem_with_options(
        &two_page_pdf,
        PdfOptions::new().tables(true).table_limits(keep_first),
    )
    .expect("processes");
    assert_eq!(partial.tables.len(), 1);
    assert_eq!(partial.tables[0].page, 1);
    assert!(partial.tables_truncated);

    // Budget smaller than even the first table drops all tables.
    let too_small = TableLimits {
        max_total_cells: 10,
        ..TableLimits::default()
    };
    let empty = process_pdf_mem_with_options(
        &two_page_pdf,
        PdfOptions::new().tables(true).table_limits(too_small),
    )
    .expect("processes");
    assert!(empty.tables.is_empty());
    assert!(empty.tables_truncated);
}

#[test]
fn spanner_header_markdown_is_unchanged() {
    // The structured pass finds this table; the Markdown pipeline keeps its
    // current output for it.
    let markdown = process_pdf_mem(&spanner_header_pdf())
        .expect("processes")
        .markdown
        .unwrap_or_default();
    assert!(!markdown.contains("|2018|"), "{markdown}");
}

fn tsr_input(tokens: &[&str], cells: usize) -> pdf_inspector::TsrTableInput {
    pdf_inspector::TsrTableInput {
        page: 0,
        crop_pdf_pt_bbox: [50.0, 60.0, 400.0, 200.0],
        render_dpi: 72.0,
        structure_tokens: tokens.iter().map(|t| t.to_string()).collect(),
        cell_bboxes: (0..cells)
            .map(|i| vec![i as f32 * 10.0, 0.0, i as f32 * 10.0 + 9.0, 10.0])
            .collect(),
    }
}

#[test]
fn structure_tokens_with_huge_spans_stay_bounded() {
    let pdf = spanner_header_pdf();
    let tokens = [
        "<table>",
        "<tr>",
        "<td",
        " colspan=\"1000000000\"",
        " rowspan=\"1000000000\"",
        ">",
        "</td>",
        "<td></td>",
        "</tr>",
        "<tr>",
        "<td></td>",
        "</tr>",
        "</table>",
    ];
    let started = std::time::Instant::now();
    let cells =
        pdf_inspector::extract_tables_with_structure_cells_mem(&pdf, &[tsr_input(&tokens, 3)])
            .expect("processes");
    let markdown = pdf_inspector::extract_tables_with_structure_mem(&pdf, &[tsr_input(&tokens, 3)])
        .expect("processes");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let limits = TableLimits::default();
    for cell in &cells[0] {
        assert!(
            cell.rowspan <= limits.max_span && cell.colspan <= limits.max_span,
            "{cell:?}"
        );
    }
    let rows = cells[0]
        .iter()
        .map(|c| c.row + c.rowspan)
        .max()
        .unwrap_or(0);
    let cols = cells[0]
        .iter()
        .map(|c| c.col + c.colspan)
        .max()
        .unwrap_or(0);
    assert!(rows * cols <= limits.max_cells, "{rows}x{cols}");
    assert!(
        markdown[0].len() < 4 * limits.max_cells,
        "{}",
        markdown[0].len()
    );
}
