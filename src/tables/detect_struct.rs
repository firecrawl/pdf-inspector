//! Structure-tree-based table detection.
//!
//! When a PDF has a well-formed structure tree with `/Table` > `/TR` > `/TD|TH`
//! elements linked to MCIDs, this module builds `Table` structs directly from
//! the semantic hierarchy — no geometry heuristics needed.

use std::collections::{HashMap, HashSet};

use log::debug;

use crate::structure_tree::{
    is_sparse_tagged_table, StructTable, StructTableRow, MAX_STRUCT_NODES,
};
use crate::text_utils::effective_width;
use crate::types::TextItem;

use super::sparse_rows::{recover_columns, Extent, TaggedRow};
use super::Table;

#[derive(Debug, Clone)]
struct MatchedCell {
    text: String,
    item_indices: Vec<usize>,
    x: Option<f32>,
    y: Option<f32>,
}

fn legacy_column_positions(
    page_rows: &[&StructTableRow],
    mcid_to_items: &HashMap<i64, Vec<usize>>,
    items: &[TextItem],
    page: u32,
    num_cols: usize,
    sparse_columns: &[Option<Vec<usize>>],
) -> Vec<f32> {
    let mut col_positions: Vec<f32> = vec![0.0; num_cols];
    for (col, col_pos) in col_positions.iter_mut().enumerate() {
        for (row_idx, row) in page_rows.iter().enumerate() {
            let placed = sparse_columns.get(row_idx).and_then(Option::as_ref);
            let cell = match placed {
                Some(columns) => columns.iter().position(|&column| column == col),
                None => Some(col),
            };
            if let Some(cell) = cell.and_then(|cell| row.cells.get(cell)) {
                if let Some(x) = cell
                    .mcids
                    .iter()
                    .filter(|(_, p)| *p == page)
                    .filter_map(|(mcid, _)| mcid_to_items.get(mcid))
                    .flatten()
                    .map(|&idx| items[idx].x)
                    .reduce(f32::min)
                {
                    *col_pos = x;
                    break;
                }
            }
        }
    }
    col_positions
}

fn infer_column_positions(
    raw_rows: &[Vec<MatchedCell>],
    fallback_positions: &[f32],
    num_cols: usize,
) -> Vec<f32> {
    const SAME_COLUMN_TOLERANCE: f32 = 18.0;

    let mut anchors = raw_rows
        .iter()
        .max_by_key(|row| row.iter().filter(|cell| cell.x.is_some()).count())
        .map(|row| row.iter().filter_map(|cell| cell.x).collect::<Vec<_>>())
        .unwrap_or_default();

    if anchors.len() > num_cols {
        anchors.truncate(num_cols);
    }

    let mut additional_positions: Vec<f32> = raw_rows
        .iter()
        .flat_map(|row| row.iter().filter_map(|cell| cell.x))
        .collect();
    additional_positions.sort_by(|a, b| a.total_cmp(b));

    for x in additional_positions {
        if anchors.len() >= num_cols {
            break;
        }
        if anchors
            .iter()
            .all(|existing| (x - *existing).abs() > SAME_COLUMN_TOLERANCE)
        {
            anchors.push(x);
            anchors.sort_by(|a, b| a.total_cmp(b));
        }
    }

    if anchors.len() < num_cols {
        for &x in fallback_positions {
            if anchors.len() >= num_cols {
                break;
            }
            if anchors
                .iter()
                .all(|existing| (x - *existing).abs() > SAME_COLUMN_TOLERANCE)
            {
                anchors.push(x);
                anchors.sort_by(|a, b| a.total_cmp(b));
            }
        }
    }

    if anchors.is_empty() {
        return fallback_positions.to_vec();
    }

    while anchors.len() < num_cols {
        anchors.push(*anchors.last().unwrap());
    }

    anchors
}

fn align_positions_to_columns(cell_xs: &[f32], columns: &[f32]) -> Vec<usize> {
    if cell_xs.is_empty() || columns.is_empty() {
        return Vec::new();
    }
    if cell_xs.len() >= columns.len() {
        return (0..cell_xs.len().min(columns.len())).collect();
    }

    let mut dp = vec![vec![f32::INFINITY; columns.len() + 1]; cell_xs.len() + 1];
    let mut take = vec![vec![false; columns.len() + 1]; cell_xs.len() + 1];

    dp[0].fill(0.0);

    for i in 1..=cell_xs.len() {
        for j in 1..=columns.len() {
            let skip_cost = dp[i][j - 1];
            let take_cost = dp[i - 1][j - 1] + (cell_xs[i - 1] - columns[j - 1]).abs();
            if take_cost <= skip_cost {
                dp[i][j] = take_cost;
                take[i][j] = true;
            } else {
                dp[i][j] = skip_cost;
            }
        }
    }

    let mut assignments_rev = Vec::with_capacity(cell_xs.len());
    let mut i = cell_xs.len();
    let mut j = columns.len();
    while i > 0 && j > 0 {
        if take[i][j] {
            assignments_rev.push(j - 1);
            i -= 1;
            j -= 1;
        } else {
            j -= 1;
        }
    }

    assignments_rev.reverse();
    assignments_rev
}

fn align_struct_rows(
    raw_rows: &[Vec<MatchedCell>],
    col_positions: &[f32],
) -> (Vec<Vec<String>>, Vec<f32>, Vec<usize>) {
    let mut cells: Vec<Vec<String>> = Vec::with_capacity(raw_rows.len());
    let mut row_positions: Vec<f32> = Vec::with_capacity(raw_rows.len());
    let mut all_item_indices: Vec<usize> = Vec::new();

    for row in raw_rows {
        let present_cells: Vec<&MatchedCell> = row
            .iter()
            .filter(|cell| {
                !cell.item_indices.is_empty() || !cell.text.is_empty() || cell.x.is_some()
            })
            .collect();
        let cell_xs: Vec<f32> = present_cells.iter().filter_map(|cell| cell.x).collect();
        let assignments = if cell_xs.len() == present_cells.len() {
            align_positions_to_columns(&cell_xs, col_positions)
        } else {
            (0..present_cells.len().min(col_positions.len())).collect()
        };

        let mut row_cells = vec![String::new(); col_positions.len()];
        for (cell, &col_idx) in present_cells.iter().zip(assignments.iter()) {
            if !cell.text.is_empty() {
                if !row_cells[col_idx].is_empty() {
                    row_cells[col_idx].push(' ');
                }
                row_cells[col_idx].push_str(&cell.text);
            }
            all_item_indices.extend(cell.item_indices.iter().copied());
        }

        let row_y = row
            .iter()
            .filter_map(|cell| cell.y)
            .reduce(f32::max)
            .unwrap_or(0.0);
        cells.push(row_cells);
        row_positions.push(row_y);
    }

    (cells, row_positions, all_item_indices)
}

fn left_align_struct_rows(
    raw_rows: &[Vec<MatchedCell>],
    num_cols: usize,
    sparse_columns: &[Option<Vec<usize>>],
) -> (Vec<Vec<String>>, Vec<f32>, Vec<usize>) {
    let mut cells: Vec<Vec<String>> = Vec::with_capacity(raw_rows.len());
    let mut row_positions: Vec<f32> = Vec::with_capacity(raw_rows.len());
    let mut all_item_indices: Vec<usize> = Vec::new();

    for (row_idx, row) in raw_rows.iter().enumerate() {
        let columns = sparse_columns.get(row_idx).and_then(Option::as_ref);
        let mut row_cells = vec![String::new(); num_cols];
        for (idx, cell) in row.iter().enumerate() {
            row_cells[columns.map_or(idx, |columns| columns[idx])].clone_from(&cell.text);
        }
        cells.push(row_cells);

        all_item_indices.extend(
            row.iter()
                .flat_map(|cell| cell.item_indices.iter().copied()),
        );
        row_positions.push(
            row.iter()
                .filter_map(|cell| cell.y)
                .reduce(f32::max)
                .unwrap_or(0.0),
        );
    }

    (cells, row_positions, all_item_indices)
}

/// Find the columns of the rows that hold fewer cells than the header because
/// their blank cells have no tag (see [`super::sparse_rows`]). `None` stands
/// for a row that keeps the order of its tags.
fn sparse_row_columns(
    page_rows: &[&StructTableRow],
    raw_rows: &[Vec<MatchedCell>],
    items: &[TextItem],
    num_cols: usize,
) -> Vec<Option<Vec<usize>>> {
    // Gaps of a quarter of the text size and up separate words, as in the
    // script detection; anything closer is one place on the page.
    const WORD_SPACE: f32 = 0.25;

    let mut text_sizes: Vec<f32> = raw_rows
        .iter()
        .flatten()
        .flat_map(|cell| &cell.item_indices)
        .map(|&idx| items[idx].font_size)
        .collect();
    text_sizes.sort_by(f32::total_cmp);
    let text_size = text_sizes.get(text_sizes.len() / 2).copied().unwrap_or(0.0);

    let extent = |cell: &MatchedCell| {
        let edges = cell.item_indices.iter().map(|&idx| {
            let item = &items[idx];
            (item.x, item.x + effective_width(item))
        });
        let (left, right) = edges.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))?;
        (left.is_finite() && right.is_finite()).then_some(Extent { left, right })
    };
    let rows = page_rows
        .iter()
        .zip(raw_rows)
        .map(|(row, cells)| TaggedRow {
            is_header: row.cells.iter().all(|cell| cell.is_header),
            columns: row.columns.clone(),
            cells: cells.iter().map(extent).collect(),
        })
        .collect();
    recover_columns(rows, num_cols, WORD_SPACE * text_size)
}

fn recover_unclaimed_header_row(table: &mut Table, items: &[TextItem], has_ragged_rows: bool) {
    if !has_ragged_rows || table.rows.is_empty() || table.columns.len() < 3 {
        return;
    }

    const MAX_HEADER_DISTANCE: f32 = 90.0;
    const MAX_GAP_TO_TABLE: f32 = 35.0;
    const MAX_INTER_HEADER_GAP: f32 = 25.0;
    const MAX_HEADER_ROWS: usize = 3;
    const Y_TOLERANCE: f32 = 5.0;

    let top_row_y = table.rows[0];
    let x_min = table.columns.first().copied().unwrap_or(0.0) - 25.0;
    let x_max = table.columns.last().copied().unwrap_or(0.0) + 120.0;
    let claimed: HashSet<usize> = table.item_indices.iter().copied().collect();

    let mut candidate_rows: Vec<(f32, Vec<(usize, &TextItem)>)> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        if claimed.contains(&idx)
            || item.text.trim().is_empty()
            || item.y <= top_row_y
            || item.y - top_row_y > MAX_HEADER_DISTANCE
            || item.x < x_min
            || item.x > x_max
        {
            continue;
        }

        if let Some((_, row_items)) = candidate_rows
            .iter_mut()
            .find(|(row_y, _)| (item.y - *row_y).abs() < Y_TOLERANCE)
        {
            row_items.push((idx, item));
        } else {
            candidate_rows.push((item.y, vec![(idx, item)]));
        }
    }

    if candidate_rows.is_empty() {
        return;
    }

    for (_, row_items) in &mut candidate_rows {
        row_items.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));
    }
    candidate_rows.sort_by(|a, b| a.0.total_cmp(&b.0));

    if candidate_rows[0].0 - top_row_y > MAX_GAP_TO_TABLE {
        return;
    }

    let mut candidate_iter = candidate_rows.into_iter();
    let Some(first_row) = candidate_iter.next() else {
        return;
    };
    let mut selected_rows: Vec<(f32, Vec<(usize, &TextItem)>)> = vec![first_row];
    let mut prev_y = selected_rows[0].0;
    for (row_y, row_items) in candidate_iter {
        if selected_rows.len() >= MAX_HEADER_ROWS {
            break;
        }
        if row_y - prev_y > MAX_INTER_HEADER_GAP {
            break;
        }
        prev_y = row_y;
        selected_rows.push((row_y, row_items));
    }

    if selected_rows.is_empty() {
        return;
    }

    let mut assigned_rows: Vec<(f32, Vec<String>, Vec<usize>)> = Vec::new();
    let mut closest_row_populated = 0usize;
    let mut combined_cols: HashSet<usize> = HashSet::new();

    for (row_idx, (row_y, row_items)) in selected_rows.iter().enumerate() {
        if row_items.len() > table.columns.len() {
            return;
        }

        let row_xs: Vec<f32> = row_items.iter().map(|(_, item)| item.x).collect();
        let assignments = align_positions_to_columns(&row_xs, &table.columns);
        if assignments.len() != row_items.len() {
            return;
        }

        let mut row_cells = vec![String::new(); table.columns.len()];
        let mut row_indices = Vec::with_capacity(row_items.len());
        let mut populated_cols: HashSet<usize> = HashSet::new();

        for ((idx, item), &col_idx) in row_items.iter().zip(assignments.iter()) {
            let text = item.text.trim();
            if text.is_empty() {
                continue;
            }
            if !row_cells[col_idx].is_empty() {
                row_cells[col_idx].push(' ');
            }
            row_cells[col_idx].push_str(text);
            row_indices.push(*idx);
            populated_cols.insert(col_idx);
        }

        if row_idx == 0 {
            closest_row_populated = populated_cols.len();
        }

        combined_cols.extend(populated_cols.iter().copied());
        assigned_rows.push((*row_y, row_cells, row_indices));
    }

    let required_cols = if table.columns.len() <= 4 {
        table.columns.len()
    } else {
        table.columns.len() - 1
    };
    if closest_row_populated < 2 || combined_cols.len() < required_cols {
        return;
    }

    let mut header_cells = vec![String::new(); table.columns.len()];
    let mut header_indices = Vec::new();
    for (_, row_cells, row_indices) in assigned_rows.iter().rev() {
        for (col_idx, cell_text) in row_cells.iter().enumerate() {
            if cell_text.is_empty() {
                continue;
            }
            if !header_cells[col_idx].is_empty() {
                header_cells[col_idx].push(' ');
            }
            header_cells[col_idx].push_str(cell_text);
        }
        header_indices.extend(row_indices.iter().copied());
    }

    table.rows.insert(
        0,
        assigned_rows
            .iter()
            .map(|(row_y, _, _)| *row_y)
            .reduce(f32::max)
            .unwrap_or(top_row_y),
    );
    table.cells.insert(0, header_cells);
    table.item_indices.extend(header_indices);
    table.item_indices.sort_unstable();
    table.item_indices.dedup();
}

/// Build tables from structure-tree table descriptors by matching MCIDs to TextItems.
///
/// Returns tables for the given page.  Tables where fewer than 50% of cells
/// resolve to TextItems are rejected (stale or broken structure tree).
pub fn detect_tables_from_struct_tree(
    items: &[TextItem],
    struct_tables: &[StructTable],
    page: u32,
) -> Vec<Table> {
    if struct_tables.is_empty() {
        return Vec::new();
    }

    // Build MCID → item indices for this page
    let mut mcid_to_items: HashMap<i64, Vec<usize>> = HashMap::new();
    for (idx, item) in items.iter().enumerate() {
        if item.page == page {
            if let Some(mcid) = item.mcid {
                mcid_to_items.entry(mcid).or_default().push(idx);
            }
        }
    }

    let mut tables = Vec::new();
    // A few wide rows over many short ones would be laid out as far more cells
    // than the PDF has tags for. The tables of a page may not take up more
    // cells than a structure tree may have nodes.
    let mut free_grid_cells = MAX_STRUCT_NODES;

    for st in struct_tables {
        // Filter rows to this page
        let page_rows: Vec<_> = st
            .rows
            .iter()
            .filter(|row| {
                row.cells
                    .iter()
                    .any(|cell| cell.mcids.iter().any(|&(_, p)| p == page))
            })
            .collect();

        debug!(
            "page {}: struct table has {} rows on this page (from {} total)",
            page,
            page_rows.len(),
            st.rows.len()
        );

        if page_rows.len() < 2 {
            continue;
        }

        // Determine column count from max cells per row. When every row on a
        // later page has an untagged blank, that is fewer than the table has,
        // but the header cells that the rows name still show all its columns.
        let is_sparse = is_sparse_tagged_table(st);
        let names_columns = is_sparse && page_rows.iter().any(|row| row.columns.is_some());
        let num_cols = if names_columns {
            st.rows[0].cells.len()
        } else {
            page_rows.iter().map(|r| r.cells.len()).max().unwrap_or(0)
        };
        if num_cols < 2 {
            continue;
        }
        let Some(rest) = page_rows
            .len()
            .checked_mul(num_cols)
            .and_then(|grid_cells| free_grid_cells.checked_sub(grid_cells))
        else {
            debug!(
                "page {}: struct table {}x{} is too large to lay out, skipped",
                page,
                page_rows.len(),
                num_cols
            );
            continue;
        };
        free_grid_cells = rest;

        // Build cell text and geometry for alignment and header recovery.
        let mut raw_rows: Vec<Vec<MatchedCell>> = Vec::new();
        let mut total_cells = 0u32;
        let mut matched_cells = 0u32;

        for row in &page_rows {
            let mut row_cells = Vec::with_capacity(row.cells.len());
            for cell in &row.cells {
                total_cells += 1;

                // Collect all items for this cell's MCIDs
                let mut cell_items: Vec<(usize, &TextItem)> = Vec::new();
                for &(mcid, p) in &cell.mcids {
                    if p == page {
                        if let Some(indices) = mcid_to_items.get(&mcid) {
                            for &idx in indices {
                                cell_items.push((idx, &items[idx]));
                            }
                        }
                    }
                }

                if !cell_items.is_empty() {
                    matched_cells += 1;
                }

                // Sort by Y (descending = top-to-bottom) then X in reading
                // direction: ascending, or right-to-left in baseline bands
                // for RTL cells (embedded LTR phrases keep screen order).
                // Direction comes from strong RTL letters only — a digit-only
                // cell split across items must not have its number reversed.
                let rtl = crate::text_utils::is_rtl_text(cell_items.iter().map(|(_, i)| &i.text));
                if rtl {
                    crate::text_utils::sort_rtl_cell_items(&mut cell_items, |(_, i)| *i);
                } else {
                    cell_items.sort_by(|a, b| {
                        b.1.line_y()
                            .partial_cmp(&a.1.line_y())
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then(
                                a.1.x
                                    .partial_cmp(&b.1.x)
                                    .unwrap_or(std::cmp::Ordering::Equal),
                            )
                    });
                }

                let mut text = String::new();
                let mut last = None;
                for (_, item) in &cell_items {
                    super::cell_text::push_cell_item(&mut text, &mut last, item, &item.text);
                }

                let item_indices = cell_items.iter().map(|(idx, _)| *idx).collect::<Vec<_>>();
                let x = cell_items.iter().map(|(_, item)| item.x).reduce(f32::min);
                let y = cell_items.iter().map(|(_, item)| item.y).reduce(f32::max);

                row_cells.push(MatchedCell {
                    text,
                    item_indices,
                    x,
                    y,
                });
            }
            raw_rows.push(row_cells);
        }

        // Reject if too few cells matched (stale structure tree)
        let coverage = if total_cells > 0 {
            matched_cells as f32 / total_cells as f32
        } else {
            0.0
        };
        debug!(
            "page {}: struct table {}x{}, {}/{} cells matched ({:.0}%)",
            page,
            page_rows.len(),
            num_cols,
            matched_cells,
            total_cells,
            coverage * 100.0
        );
        if total_cells == 0 || coverage < 0.3 {
            continue;
        }

        let has_ragged_rows = raw_rows
            .iter()
            .any(|row| row.iter().filter(|cell| cell.x.is_some()).count() < num_cols);
        let first_row_has_tagged_header = page_rows.first().is_some_and(|row| {
            let header_cells = row.cells.iter().filter(|cell| cell.is_header).count();
            header_cells * 2 >= row.cells.len()
        });
        let sparse_columns = if is_sparse && st.rows[0].cells.len() == num_cols {
            sparse_row_columns(&page_rows, &raw_rows, items, num_cols)
        } else {
            Vec::new()
        };
        let fallback_col_positions = legacy_column_positions(
            &page_rows,
            &mcid_to_items,
            items,
            page,
            num_cols,
            &sparse_columns,
        );
        let moved_rows = sparse_columns.iter().flatten().count();
        if moved_rows > 0 {
            debug!("page {page}: placed {moved_rows} rows with untagged blanks");
        }
        let (legacy_cells, legacy_row_positions, mut legacy_item_indices) =
            left_align_struct_rows(&raw_rows, num_cols, &sparse_columns);
        legacy_item_indices.sort_unstable();
        legacy_item_indices.dedup();
        let mut legacy_table = Table::new(
            fallback_col_positions.clone(),
            legacy_row_positions,
            legacy_cells,
            legacy_item_indices,
        );
        // Rows whose cells name their headers are rows, whether or not a blank
        // cell has a tag. Other producers may tag each line of a row as a row.
        legacy_table.tagged_rows = is_sparse || st.rows.iter().any(|row| row.columns.is_some());

        let col_positions = infer_column_positions(&raw_rows, &fallback_col_positions, num_cols);
        let (aligned_cells, aligned_row_positions, mut aligned_item_indices) =
            align_struct_rows(&raw_rows, &col_positions);
        aligned_item_indices.sort_unstable();
        aligned_item_indices.dedup();

        let mut aligned_table = Table::new(
            col_positions,
            aligned_row_positions,
            aligned_cells,
            aligned_item_indices,
        );
        let item_count_before_header = aligned_table.item_indices.len();
        let row_count_before_header = aligned_table.cells.len();
        recover_unclaimed_header_row(
            &mut aligned_table,
            items,
            has_ragged_rows && !first_row_has_tagged_header && !names_columns,
        );

        let recovered_header = aligned_table.item_indices.len() > item_count_before_header
            || aligned_table.cells.len() > row_count_before_header;
        let prefer_aligned = recovered_header;

        tables.push(if prefer_aligned {
            aligned_table
        } else {
            legacy_table
        });
    }

    tables
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structure_tree::{StructTableCell, StructTableRow};
    use crate::types::ItemType;

    fn make_item(text: &str, x: f32, y: f32, page: u32, mcid: Option<i64>) -> TextItem {
        TextItem {
            text: text.to_string(),
            x,
            y,
            width: text.len() as f32 * 5.0,
            height: 10.0,
            font: "Test".to_string(),
            font_tag: String::new(),
            legacy_symbol_rewrite: false,
            font_size: 10.0,
            page,
            is_bold: false,
            is_italic: false,
            font_weight: None,
            bold_source: None,
            fixed_pitch: None,
            fill_color: None,
            stroke_color: None,
            render_mode: None,
            is_underline: false,
            is_strikeout: false,
            layout_strikeout: false,
            rotation: 0.0,
            advance_known: true,
            item_type: ItemType::Text,
            mcid,
            baseline_shift: 0.0,
        }
    }

    #[test]
    fn basic_struct_table() {
        let items = vec![
            make_item("Name", 50.0, 700.0, 1, Some(10)),
            make_item("Age", 200.0, 700.0, 1, Some(11)),
            make_item("Alice", 50.0, 680.0, 1, Some(20)),
            make_item("30", 200.0, 680.0, 1, Some(21)),
            make_item("Bob", 50.0, 660.0, 1, Some(30)),
            make_item("25", 200.0, 660.0, 1, Some(31)),
        ];

        let struct_tables = vec![StructTable {
            rows: vec![
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: true,
                            mcids: vec![(10, 1)],
                        },
                        StructTableCell {
                            is_header: true,
                            mcids: vec![(11, 1)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(20, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(21, 1)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(30, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(31, 1)],
                        },
                    ],
                    columns: None,
                },
            ],
        }];

        let tables = detect_tables_from_struct_tree(&items, &struct_tables, 1);
        assert_eq!(tables.len(), 1);
        let table = &tables[0];
        assert_eq!(table.cells.len(), 3);
        assert_eq!(table.cells[0], vec!["Name", "Age"]);
        assert_eq!(table.cells[1], vec!["Alice", "30"]);
        assert_eq!(table.cells[2], vec!["Bob", "25"]);
        assert_eq!(table.item_indices.len(), 6);
    }

    #[test]
    fn rejects_low_mcid_coverage() {
        // Items have no MCIDs matching the struct table
        let items = vec![
            make_item("Orphan", 50.0, 700.0, 1, Some(999)),
            make_item("Text", 200.0, 700.0, 1, None),
        ];

        let struct_tables = vec![StructTable {
            rows: vec![
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(10, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(11, 1)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(20, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(21, 1)],
                        },
                    ],
                    columns: None,
                },
            ],
        }];

        let tables = detect_tables_from_struct_tree(&items, &struct_tables, 1);
        assert!(
            tables.is_empty(),
            "should reject table with no MCID matches"
        );
    }

    #[test]
    fn filters_by_page() {
        let items = vec![
            make_item("A", 50.0, 700.0, 2, Some(10)),
            make_item("B", 200.0, 700.0, 2, Some(11)),
            make_item("C", 50.0, 680.0, 2, Some(20)),
            make_item("D", 200.0, 680.0, 2, Some(21)),
        ];

        let struct_tables = vec![StructTable {
            rows: vec![
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(10, 2)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(11, 2)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(20, 2)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(21, 2)],
                        },
                    ],
                    columns: None,
                },
            ],
        }];

        // Page 1 should find nothing
        let tables = detect_tables_from_struct_tree(&items, &struct_tables, 1);
        assert!(tables.is_empty());

        // Page 2 should find the table
        let tables = detect_tables_from_struct_tree(&items, &struct_tables, 2);
        assert_eq!(tables.len(), 1);
    }

    #[test]
    fn realigns_ragged_rows_and_recovers_untagged_header() {
        let items = vec![
            make_item("Category", 50.0, 120.0, 1, None),
            make_item("Potentially", 150.0, 120.0, 1, None),
            make_item("Summary", 250.0, 120.0, 1, None),
            make_item("Most commonly", 350.0, 120.0, 1, None),
            make_item("concerning aspect", 150.0, 110.0, 1, None),
            make_item("suggested", 350.0, 110.0, 1, None),
            make_item("of circumstances", 150.0, 100.0, 1, None),
            make_item("intervention", 350.0, 100.0, 1, None),
            make_item("Existence of red-teaming", 150.0, 80.0, 1, Some(10)),
            make_item("Important for safety", 250.0, 80.0, 1, Some(11)),
            make_item("Ensure welfare interviews", 350.0, 80.0, 1, Some(12)),
            make_item("Identity & self-knowledge", 50.0, 60.0, 1, Some(20)),
            make_item("Lack of knowledge", 150.0, 60.0, 1, Some(21)),
            make_item("Overall negative", 250.0, 60.0, 1, Some(22)),
            make_item("Describe training process", 350.0, 60.0, 1, Some(23)),
            make_item("Uncertainty around other copies", 150.0, 40.0, 1, Some(30)),
            make_item("High uncertainty", 250.0, 40.0, 1, Some(31)),
            make_item("No intervention suggested", 350.0, 40.0, 1, Some(32)),
        ];

        let struct_tables = vec![StructTable {
            rows: vec![
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(10, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(11, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(12, 1)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(20, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(21, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(22, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(23, 1)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(30, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(31, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(32, 1)],
                        },
                    ],
                    columns: None,
                },
            ],
        }];

        let tables = detect_tables_from_struct_tree(&items, &struct_tables, 1);
        assert_eq!(tables.len(), 1);
        let table = &tables[0];
        assert_eq!(table.cells.len(), 4);
        assert_eq!(
            table.cells[0],
            vec![
                "Category",
                "Potentially concerning aspect of circumstances",
                "Summary",
                "Most commonly suggested intervention",
            ]
        );
        assert_eq!(table.cells[1][0], "");
        assert_eq!(table.cells[1][1], "Existence of red-teaming");
        assert_eq!(table.cells[2][0], "Identity & self-knowledge");
        assert_eq!(table.cells[3][0], "");
        assert_eq!(table.columns.len(), 4);
        assert!(table.columns.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(table.item_indices.len(), items.len());
    }

    #[test]
    fn does_not_absorb_caption_above_ragged_struct_table() {
        let items = vec![
            make_item("Table 5-7: Summary of responses", 50.0, 120.0, 1, None),
            make_item("Aspect one", 150.0, 80.0, 1, Some(10)),
            make_item("Summary one", 250.0, 80.0, 1, Some(11)),
            make_item("Category", 50.0, 60.0, 1, Some(20)),
            make_item("Aspect two", 150.0, 60.0, 1, Some(21)),
            make_item("Summary two", 250.0, 60.0, 1, Some(22)),
            make_item("Aspect three", 150.0, 40.0, 1, Some(30)),
            make_item("Summary three", 250.0, 40.0, 1, Some(31)),
        ];

        let struct_tables = vec![StructTable {
            rows: vec![
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(10, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(11, 1)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(20, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(21, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(22, 1)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(30, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(31, 1)],
                        },
                    ],
                    columns: None,
                },
            ],
        }];

        let tables = detect_tables_from_struct_tree(&items, &struct_tables, 1);
        assert_eq!(tables.len(), 1);
        let table = &tables[0];
        assert_eq!(table.cells.len(), 3);
        assert!(
            table
                .cells
                .iter()
                .flatten()
                .all(|cell| !cell.contains("Table 5-7")),
            "caption must stay outside the table"
        );
        assert!(!table.item_indices.contains(&0));
    }

    #[test]
    fn keeps_existing_tagged_header_without_absorbing_intro_or_caption() {
        let items = vec![
            make_item(
                "Eighteen people left other comments regarding the Project.",
                50.0,
                130.0,
                1,
                None,
            ),
            make_item("Table 5-1:", 220.0, 130.0, 1, None),
            make_item("Other Comments", 350.0, 130.0, 1, None),
            make_item("Theme", 50.0, 110.0, 1, Some(10)),
            make_item("Specific Concern/Inquiry", 200.0, 110.0, 1, Some(11)),
            make_item("Response", 420.0, 110.0, 1, Some(12)),
            make_item("Traffic", 50.0, 90.0, 1, Some(20)),
            make_item("Road conditions", 200.0, 90.0, 1, Some(21)),
            make_item("Maintenance response", 420.0, 90.0, 1, Some(22)),
            make_item("Noise", 50.0, 70.0, 1, Some(30)),
            make_item("Dust concerns", 200.0, 70.0, 1, Some(31)),
            make_item("Mitigation response", 420.0, 70.0, 1, Some(32)),
            make_item("Resource Use", 50.0, 50.0, 1, Some(40)),
            make_item("Snowmobile trails", 200.0, 50.0, 1, Some(41)),
            make_item("Access response", 420.0, 50.0, 1, Some(42)),
        ];

        let struct_tables = vec![StructTable {
            rows: vec![
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: true,
                            mcids: vec![(10, 1)],
                        },
                        StructTableCell {
                            is_header: true,
                            mcids: vec![(11, 1)],
                        },
                        StructTableCell {
                            is_header: true,
                            mcids: vec![(12, 1)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(20, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(21, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(22, 1)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(30, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(31, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(32, 1)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(40, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(41, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(42, 1)],
                        },
                    ],
                    columns: None,
                },
            ],
        }];

        let tables = detect_tables_from_struct_tree(&items, &struct_tables, 1);
        assert_eq!(tables.len(), 1);
        let table = &tables[0];
        assert_eq!(table.cells.len(), 4);
        assert_eq!(
            table.cells[0],
            vec!["Theme", "Specific Concern/Inquiry", "Response"]
        );
        assert!(!table.item_indices.contains(&0));
        assert!(!table.item_indices.contains(&1));
        assert!(!table.item_indices.contains(&2));
    }

    #[test]
    fn does_not_recover_header_for_narrow_two_column_table() {
        let items = vec![
            make_item("Alpha", 50.0, 120.0, 1, None),
            make_item("Beta", 200.0, 120.0, 1, None),
            make_item("First value", 200.0, 80.0, 1, Some(10)),
            make_item("Only labeled row", 50.0, 60.0, 1, Some(20)),
            make_item("Second value", 200.0, 60.0, 1, Some(21)),
            make_item("Third value", 200.0, 40.0, 1, Some(30)),
        ];

        let struct_tables = vec![StructTable {
            rows: vec![
                StructTableRow {
                    cells: vec![StructTableCell {
                        is_header: false,
                        mcids: vec![(10, 1)],
                    }],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(20, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(21, 1)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![StructTableCell {
                        is_header: false,
                        mcids: vec![(30, 1)],
                    }],
                    columns: None,
                },
            ],
        }];

        let tables = detect_tables_from_struct_tree(&items, &struct_tables, 1);
        assert_eq!(tables.len(), 1);
        let table = &tables[0];
        assert_eq!(table.cells.len(), 3);
        assert_eq!(table.cells[0], vec!["First value", ""]);
        assert_eq!(table.cells[1], vec!["Only labeled row", "Second value"]);
        assert_eq!(table.cells[2], vec!["Third value", ""]);
        assert!(!table.item_indices.contains(&0));
        assert!(!table.item_indices.contains(&1));
    }

    const STATEMENT_ROWS: [[&str; 5]; 4] = [
        ["Date", "Description", "Withdrawals", "Deposits", "Balance"],
        ["10/01", "LOAN PMT", "2,675.12", "", "15,777.25"],
        ["10/06", "MOBILE DEPOSIT", "", "6,146.48", "21,923.73"],
        ["10/07", "NO MOVEMENT", "", "", "21,923.73"],
    ];

    fn tagged_statement_cells(omits_tag: impl Fn(usize, usize) -> bool) -> Vec<Vec<String>> {
        let header_x = [76.8, 167.73, 272.77, 392.92, 502.86];
        let body_x = [36.0, 144.6, 253.2, 361.79, 470.39];
        let mut items = Vec::new();
        let mut tagged_rows = Vec::new();
        for (row_index, row) in STATEMENT_ROWS.iter().enumerate() {
            let is_header = row_index == 0;
            let coords = if is_header { header_x } else { body_x };
            let mut cells = Vec::new();
            for (column, text) in row.iter().enumerate() {
                if text.is_empty() {
                    if !omits_tag(row_index, column) {
                        cells.push(StructTableCell {
                            is_header: false,
                            mcids: Vec::new(),
                        });
                    }
                    continue;
                }
                let mcid = items.len() as i64;
                items.push(make_item(
                    text,
                    coords[column],
                    120.0 - row_index as f32 * 20.0,
                    1,
                    Some(mcid),
                ));
                cells.push(StructTableCell {
                    is_header,
                    mcids: vec![(mcid, 1)],
                });
            }
            tagged_rows.push(StructTableRow {
                cells,
                columns: None,
            });
        }

        let mut tables =
            detect_tables_from_struct_tree(&items, &[StructTable { rows: tagged_rows }], 1);
        assert_eq!(tables.len(), 1);
        tables.remove(0).cells
    }

    #[test]
    fn tagged_statement_keeps_explicit_empty_cells() {
        assert_eq!(
            tagged_statement_cells(|_, _| false),
            STATEMENT_ROWS.map(|row| row.map(String::from).to_vec())
        );
    }

    #[test]
    fn tagged_statement_restores_omitted_empty_cells() {
        // Chrome omits the structure element for an empty HTML cell.
        assert_eq!(
            tagged_statement_cells(|_, _| true),
            STATEMENT_ROWS.map(|row| row.map(String::from).to_vec())
        );
    }

    #[test]
    fn tagged_statement_restores_omitted_cells_next_to_explicit_blanks() {
        assert_eq!(
            tagged_statement_cells(|row, column| row != 3 || column == 3),
            STATEMENT_ROWS.map(|row| row.map(String::from).to_vec())
        );
    }

    /// The text and left edge of a cell.
    type PlacedText = (&'static str, f32);

    /// A cell whose text ends at `right`. `make_item` sets 5 points a character.
    fn ending_at(text: &'static str, right: f32) -> PlacedText {
        (text, right - text.len() as f32 * 5.0)
    }

    /// Detect a tagged table whose first row is its header and whose blank
    /// cells have no tag, as Chrome writes them.
    fn detect_untagged_blanks(rows: &[Vec<PlacedText>]) -> Table {
        detect_named_columns(rows, &[])
    }

    /// Like [`detect_untagged_blanks`], with the header columns that the
    /// cells of a row name.
    fn detect_named_columns(rows: &[Vec<PlacedText>], named: &[(usize, &[usize])]) -> Table {
        let mut items = Vec::new();
        let mut tagged_rows = Vec::new();
        for (row, cells) in rows.iter().enumerate() {
            let mut tagged = Vec::new();
            for &(text, x) in cells {
                let mcid = items.len() as i64;
                let y = 700.0 - row as f32 * 20.0;
                items.push(make_item(text, x, y, 1, Some(mcid)));
                tagged.push(StructTableCell {
                    is_header: row == 0,
                    mcids: vec![(mcid, 1)],
                });
            }
            let columns = named.iter().find(|(named_row, _)| *named_row == row);
            tagged_rows.push(StructTableRow {
                cells: tagged,
                columns: columns.map(|(_, columns)| columns.to_vec()),
            });
        }
        let tables =
            detect_tables_from_struct_tree(&items, &[StructTable { rows: tagged_rows }], 1);
        assert_eq!(tables.len(), 1);
        tables.into_iter().next().unwrap()
    }

    #[test]
    fn cells_go_to_the_header_columns_they_name() {
        let header = vec![
            ("Date", 50.0),
            ("Debit", 150.0),
            ("Credit", 250.0),
            ("Balance", 350.0),
        ];
        let rows = [
            header,
            // Between two headers, where positions cannot tell.
            vec![("10/01", 50.0), ("5.00", 215.0), ("95.00", 350.0)],
            // Under Debit on the page, but tagged as a credit.
            vec![("10/02", 50.0), ("7.00", 150.0)],
            // No date.
            vec![("9.00", 150.0), ("104.00", 350.0)],
        ];
        let named: [(usize, &[usize]); 3] = [(1, &[0, 2, 3]), (2, &[0, 2]), (3, &[1, 3])];
        let table = detect_named_columns(&rows, &named);
        assert_eq!(
            table.cells[1..],
            [
                ["10/01", "", "5.00", "95.00"],
                ["10/02", "", "7.00", ""],
                ["", "9.00", "", "104.00"],
            ]
        );
        assert!(super::super::table_to_markdown(&table).ends_with("||9.00||104.00|\n"));
    }

    #[test]
    fn row_without_named_headers_is_still_placed_by_position() {
        let mut rows = wide_statement(&[
            vec![
                ("10/01", 50.0),
                ("LOAN PMT", 110.0),
                ending_at("25.10", 340.0),
                ending_at("974.90", 540.0),
            ],
            vec![
                ("10/06", 50.0),
                ("MOBILE DEPOSIT", 110.0),
                ending_at("6.48", 440.0),
                ending_at("981.38", 540.0),
            ],
        ]);
        let table = detect_named_columns(&rows, &[(1, &[0, 1, 2, 4])]);
        assert_eq!(table.cells[1][4], "974.90");
        assert_eq!(table.cells[2][3..], ["6.48", "981.38"]);

        // Without a usable header, the named row shows where the columns are.
        rows[0][0].1 = f32::NAN;
        let table = detect_named_columns(&rows, &[(1, &[0, 1, 2, 4])]);
        assert_eq!(table.cells[1][4], "974.90");
        assert_eq!(table.cells[2][2..], ["", "6.48", "981.38"]);
    }

    #[test]
    fn header_set_in_another_order_than_its_tags_is_not_a_guide() {
        let mut rows = wide_statement(&[
            vec![
                ("10/01", 50.0),
                ("LOAN PMT", 110.0),
                ending_at("25.10", 340.0),
                ending_at("974.90", 540.0),
            ],
            vec![
                ("10/06", 50.0),
                ("MOBILE DEPOSIT", 110.0),
                ending_at("6.48", 440.0),
                ending_at("981.38", 540.0),
            ],
        ]);
        // "Date" is tagged first but stands last on the page.
        rows[0][0].1 = 560.0;
        let table = detect_named_columns(&rows, &[(1, &[0, 1, 2, 4])]);
        assert_eq!(table.cells[1][2..], ["25.10", "", "974.90"]);
        assert_eq!(table.cells[2][2..], ["", "6.48", "981.38"]);
    }

    #[test]
    fn band_that_spills_past_its_header_keeps_its_column() {
        // Most credits are wider than their column and reach under Fee.
        let table = detect_untagged_blanks(&[
            vec![
                ("Date", 50.0),
                ("Debit", 100.0),
                ("Credit", 150.0),
                ("Fee", 193.0),
                ("Balance", 300.0),
            ],
            vec![("10/01", 50.0), ("935,562.85", 150.0), ("95.00", 300.0)],
            vec![("10/02", 50.0), ("148,804.33", 150.0), ("96.00", 300.0)],
            vec![("10/03", 50.0), ("6.00", 150.0), ("97.00", 300.0)],
            vec![
                ("10/04", 50.0),
                ("1.50", 100.0),
                ("2.25", 193.0),
                ("98.00", 300.0),
            ],
        ]);
        assert_eq!(table.cells[1], ["10/01", "", "935,562.85", "", "95.00"]);
        assert_eq!(table.cells[3], ["10/03", "", "6.00", "", "97.00"]);
        assert_eq!(table.cells[4], ["10/04", "1.50", "", "2.25", "98.00"]);
    }

    /// Left-aligned headers over right-aligned amounts that end at 340, 440
    /// and 540, so a short amount starts nearer to the next column's header.
    fn wide_statement(body: &[Vec<PlacedText>]) -> Vec<Vec<PlacedText>> {
        let mut rows = vec![vec![
            ("Date", 50.0),
            ("Description", 110.0),
            ("Withdrawals", 250.0),
            ("Deposits", 350.0),
            ("Balance", 450.0),
        ]];
        rows.extend_from_slice(body);
        rows
    }

    #[test]
    fn right_aligned_amount_is_not_moved_to_the_next_header() {
        let header = vec![("Date", 50.0), ("Debit", 150.0), ("Credit", 250.0)];

        // One row alone: 220 is nearer to Credit, but nothing says so.
        let table = detect_untagged_blanks(&[
            header.clone(),
            vec![("10/01", 50.0), ending_at("5.00", 240.0)],
        ]);
        assert_eq!(table.cells[1], ["10/01", "5.00", ""]);

        // With both columns in use, their right edges tell them apart.
        let table = detect_untagged_blanks(&[
            header,
            vec![("10/01", 50.0), ending_at("5.00", 240.0)],
            vec![("10/02", 50.0), ending_at("7.00", 340.0)],
            vec![("10/03", 50.0), ending_at("19.00", 240.0)],
        ]);
        assert_eq!(table.cells[1], ["10/01", "5.00", ""]);
        assert_eq!(table.cells[2], ["10/02", "", "7.00"]);
        assert_eq!(table.cells[3], ["10/03", "19.00", ""]);
    }

    #[test]
    fn statement_without_a_complete_row_keeps_every_column() {
        let table = detect_untagged_blanks(&wide_statement(&[
            vec![
                ("10/01", 50.0),
                ("LOAN PMT", 110.0),
                ending_at("25.10", 340.0),
                ending_at("974.90", 540.0),
            ],
            vec![
                ("10/06", 50.0),
                ("MOBILE DEPOSIT", 110.0),
                ending_at("6.48", 440.0),
                ending_at("981.38", 540.0),
            ],
            vec![
                ("10/07", 50.0),
                ("NO MOVEMENT", 110.0),
                ending_at("981.38", 540.0),
            ],
        ]));
        assert_eq!(
            table.cells[1..],
            [
                ["10/01", "LOAN PMT", "25.10", "", "974.90"],
                ["10/06", "MOBILE DEPOSIT", "", "6.48", "981.38"],
                ["10/07", "NO MOVEMENT", "", "", "981.38"],
            ]
        );
    }

    #[test]
    fn column_blank_in_every_row_is_found_from_the_steady_edge() {
        // Only deposits. Right-aligned amounts end past their own header, so
        // text between two headers belongs to the one on its left.
        let table = detect_untagged_blanks(&wide_statement(&[
            vec![
                ("10/01", 50.0),
                ("PAYROLL", 110.0),
                ending_at("6.48", 440.0),
                ending_at("6.48", 540.0),
            ],
            vec![
                ("10/02", 50.0),
                ("PAYROLL", 110.0),
                ending_at("12.50", 440.0),
                ending_at("18.98", 540.0),
            ],
        ]));
        assert_eq!(table.cells[1], ["10/01", "PAYROLL", "", "6.48", "6.48"]);
        assert_eq!(table.cells[2], ["10/02", "PAYROLL", "", "12.50", "18.98"]);

        // Left-aligned text under centred headers (Chrome's defaults) starts
        // before its own header, so it belongs to the one on its right.
        let table = detect_untagged_blanks(&[
            vec![
                ("Date", 80.0),
                ("Withdrawals", 170.0),
                ("Deposits", 300.0),
                ("Balance", 420.0),
            ],
            vec![("10/01", 50.0), ("6.48", 260.0), ("6.48", 380.0)],
            vec![("10/02", 50.0), ("12.50", 260.0), ("18.98", 380.0)],
        ]);
        assert_eq!(table.cells[1], ["10/01", "", "6.48", "6.48"]);
        assert_eq!(table.cells[2], ["10/02", "", "12.50", "18.98"]);
    }

    #[test]
    fn tagged_row_gap_recovery_declines_ambiguous_positions() {
        // Between Debit and Credit, in one row only: either is possible.
        let header = vec![
            ("Date", 50.0),
            ("Debit", 150.0),
            ("Credit", 250.0),
            ("Balance", 350.0),
        ];
        let table =
            detect_untagged_blanks(&[header.clone(), vec![("10/01", 50.0), ("5.00", 215.0)]]);
        assert_eq!(table.cells[1], ["10/01", "5.00", "", ""]);

        // A certain cell beside it still reaches its own column.
        let table = detect_untagged_blanks(&[
            header,
            vec![("10/01", 50.0), ("5.00", 215.0), ("95.00", 350.0)],
        ]);
        assert_eq!(table.cells[1], ["10/01", "5.00", "", "95.00"]);
    }

    #[test]
    fn row_tagged_out_of_order_is_left_alone() {
        let table = detect_untagged_blanks(&wide_statement(&[
            vec![
                ("10/01", 50.0),
                ("LOAN PMT", 110.0),
                ending_at("25.10", 340.0),
                ending_at("974.90", 540.0),
            ],
            vec![
                ("10/06", 50.0),
                ending_at("981.38", 540.0),
                ending_at("6.48", 440.0),
            ],
        ]));
        assert_eq!(table.cells[1][4], "974.90");
        assert_eq!(table.cells[2], ["10/06", "981.38", "6.48", "", ""]);
    }

    #[test]
    fn one_odd_row_does_not_spoil_the_columns() {
        let table = detect_untagged_blanks(&wide_statement(&[
            vec![
                ("10/01", 50.0),
                ("LOAN PMT", 110.0),
                ending_at("25.10", 340.0),
                ending_at("974.90", 540.0),
            ],
            vec![
                ("10/06", 50.0),
                ("MOBILE DEPOSIT", 110.0),
                ending_at("6.48", 440.0),
                ending_at("981.38", 540.0),
            ],
            // Spills over the blank withdrawal, under two headers.
            vec![
                ("10/07", 50.0),
                ("INTEREST PAID ON THE AVERAGE DAILY BALANCE", 110.0),
                ending_at("1.00", 440.0),
                ending_at("982.38", 540.0),
            ],
            // Set across two columns, in line with neither.
            vec![
                ("Total", 200.0),
                ending_at("25.10", 340.0),
                ending_at("7.48", 440.0),
                ending_at("982.38", 540.0),
            ],
        ]));
        assert_eq!(table.cells[1], ["10/01", "LOAN PMT", "25.10", "", "974.90"]);
        assert_eq!(
            table.cells[2],
            ["10/06", "MOBILE DEPOSIT", "", "6.48", "981.38"]
        );
        assert_eq!(
            table.cells[3],
            [
                "10/07",
                "INTEREST PAID ON THE AVERAGE DAILY BALANCE",
                "",
                "1.00",
                "982.38"
            ]
        );
        assert_eq!(table.cells[4], ["Total", "", "25.10", "7.48", "982.38"]);
    }

    #[test]
    fn marked_and_bracketed_amounts_stay_with_their_column() {
        // A closing bracket or a CR mark can hang past the shared right edge.
        let table = detect_untagged_blanks(&wide_statement(&[
            vec![
                ("10/01", 50.0),
                ("FEE", 110.0),
                ending_at("(25.10)", 345.0),
                ending_at("974.90", 540.0),
            ],
            vec![
                ("10/02", 50.0),
                ("CARD", 110.0),
                ending_at("1,300.00", 340.0),
                ending_at("325.10-", 545.0),
            ],
            vec![
                ("10/03", 50.0),
                ("REFUND", 110.0),
                ending_at("40.00CR", 450.0),
                ending_at("285.10-", 545.0),
            ],
        ]));
        assert_eq!(table.cells[1], ["10/01", "FEE", "(25.10)", "", "974.90"]);
        assert_eq!(table.cells[2], ["10/02", "CARD", "1,300.00", "", "325.10-"]);
        assert_eq!(
            table.cells[3],
            ["10/03", "REFUND", "", "40.00CR", "285.10-"]
        );
    }

    #[test]
    fn right_to_left_table_is_read_from_its_right_edge() {
        let table = detect_untagged_blanks(&[
            vec![("Date", 430.0), ("Debit", 325.0), ("Credit", 220.0)],
            vec![("10/01", 425.0), ("5.00", 260.0)],
            vec![("10/02", 425.0), ("7.00", 160.0)],
        ]);
        assert_eq!(table.cells[1], ["10/01", "5.00", ""]);
        assert_eq!(table.cells[2], ["10/02", "", "7.00"]);
    }

    #[test]
    fn lone_cell_moves_only_when_it_shares_a_column_edge() {
        let table = detect_untagged_blanks(&[
            vec![("Item", 50.0), ("Price", 250.0)],
            vec![("Service", 50.0), ending_at("25.10", 300.0)],
            vec![("Delivery", 50.0), ending_at("1,012.50", 300.0)],
            // A price without its item, then a label that starts and ends
            // where no price does.
            vec![ending_at("7.00", 300.0)],
            vec![("Discounts", 262.0)],
        ]);
        assert_eq!(table.cells[3], ["", "7.00"]);
        assert_eq!(table.cells[4], ["Discounts", ""]);
    }

    #[test]
    fn page_without_a_header_is_placed_by_a_complete_row() {
        let cell = |mcid: i64, page: u32, is_header: bool| StructTableCell {
            is_header,
            mcids: vec![(mcid, page)],
        };
        let row = |cells: Vec<StructTableCell>| StructTableRow {
            cells,
            columns: None,
        };
        let rows = vec![
            row((0..3).map(|mcid| cell(mcid, 1, true)).collect()),
            row((3..6).map(|mcid| cell(mcid, 2, false)).collect()),
            row((6..8).map(|mcid| cell(mcid, 2, false)).collect()),
        ];
        let texts = [
            ("10/01", 50.0),
            ending_at("5.00", 240.0),
            ending_at("95.00", 340.0),
            ("10/02", 50.0),
            ending_at("95.00", 340.0),
        ];
        let items: Vec<TextItem> = (3..)
            .zip(texts)
            .map(|(mcid, (text, x))| {
                let y = if mcid < 6 { 700.0 } else { 680.0 };
                make_item(text, x, y, 2, Some(mcid))
            })
            .collect();

        let tables = detect_tables_from_struct_tree(&items, &[StructTable { rows }], 2);
        assert_eq!(tables[0].cells[0], ["10/01", "5.00", "95.00"]);
        assert_eq!(tables[0].cells[1], ["10/02", "", "95.00"]);
    }

    /// The rows of the second page of a table whose header is only on the
    /// first. Each row comes with the columns that its cells name.
    fn detect_second_page(
        header: &[PlacedText],
        rows: &[(Vec<PlacedText>, Option<&[usize]>)],
    ) -> Table {
        let mut items = Vec::new();
        let mut tagged_rows = Vec::new();
        let first_page = std::iter::once((header.to_vec(), None));
        for (row, (cells, columns)) in first_page.chain(rows.iter().cloned()).enumerate() {
            let page = if row == 0 { 1 } else { 2 };
            let mut tagged = Vec::new();
            for (text, x) in cells {
                let mcid = items.len() as i64;
                let y = 700.0 - row as f32 * 20.0;
                items.push(make_item(text, x, y, page, Some(mcid)));
                tagged.push(StructTableCell {
                    is_header: row == 0,
                    mcids: vec![(mcid, page)],
                });
            }
            tagged_rows.push(StructTableRow {
                cells: tagged,
                columns: columns.map(<[usize]>::to_vec),
            });
        }
        let tables =
            detect_tables_from_struct_tree(&items, &[StructTable { rows: tagged_rows }], 2);
        assert_eq!(tables.len(), 1);
        tables.into_iter().next().unwrap()
    }

    fn statement_header() -> Vec<PlacedText> {
        vec![
            ("Date", 50.0),
            ("Item", 110.0),
            ("Debit", 215.0),
            ("Credit", 310.0),
            ("Balance", 405.0),
        ]
    }

    #[test]
    fn second_page_without_header_or_complete_row_keeps_every_column() {
        let table = detect_second_page(
            &statement_header(),
            &[
                (
                    vec![
                        ("10/07", 50.0),
                        ("Rent", 110.0),
                        ending_at("900.00", 240.0),
                        ending_at("100.00", 440.0),
                    ],
                    Some(&[0, 1, 2, 4]),
                ),
                (
                    vec![
                        ("10/08", 50.0),
                        ("Pay", 110.0),
                        ending_at("1,500.00", 340.0),
                        ending_at("1,600.00", 440.0),
                    ],
                    Some(&[0, 1, 3, 4]),
                ),
                // A second transaction of the day, printed without its date.
                (
                    vec![
                        ("Fee", 110.0),
                        ending_at("5.00", 240.0),
                        ending_at("1,595.00", 440.0),
                    ],
                    Some(&[1, 2, 4]),
                ),
            ],
        );
        assert_eq!(
            table.cells,
            [
                ["10/07", "Rent", "900.00", "", "100.00"],
                ["10/08", "Pay", "", "1,500.00", "1,600.00"],
                ["", "Fee", "5.00", "", "1,595.00"],
            ]
        );
        assert!(super::super::table_to_markdown(&table).ends_with("||Fee|5.00||1,595.00|\n"));
    }

    #[test]
    fn second_page_with_a_wholly_blank_column_keeps_it() {
        // No credit on this page, and the last column is blank as well.
        let table = detect_second_page(
            &statement_header(),
            &[
                (
                    vec![("10/07", 50.0), ("Rent", 110.0), ending_at("900.00", 240.0)],
                    Some(&[0, 1, 2]),
                ),
                (
                    vec![("10/08", 50.0), ending_at("5.00", 240.0)],
                    Some(&[0, 2]),
                ),
            ],
        );
        assert_eq!(
            table.cells,
            [
                ["10/07", "Rent", "900.00", "", ""],
                ["10/08", "", "5.00", "", ""]
            ]
        );
        assert_eq!(table.columns[..3], [50.0, 110.0, 210.0]);
    }

    #[test]
    fn second_page_row_without_names_lines_up_with_the_named_rows() {
        let rows: Vec<(Vec<PlacedText>, Option<&[usize]>)> = vec![
            (
                vec![
                    ("10/07", 50.0),
                    ("Rent", 110.0),
                    ending_at("900.00", 240.0),
                    ending_at("100.00", 440.0),
                ],
                Some(&[0, 1, 2, 4]),
            ),
            (
                vec![
                    ("10/08", 50.0),
                    ("Pay", 110.0),
                    ending_at("1,500.00", 340.0),
                    ending_at("1,600.00", 440.0),
                ],
                Some(&[0, 1, 3, 4]),
            ),
            // The label spans several columns, so it names several headers.
            (vec![("Closing", 50.0), ending_at("1,600.00", 440.0)], None),
        ];
        let table = detect_second_page(&statement_header(), &rows);
        assert_eq!(table.cells[2], ["Closing", "", "", "", "1,600.00"]);

        // The same page read from right to left.
        let mirror = |cells: &[PlacedText]| -> Vec<PlacedText> {
            let mirrored = |&(text, x): &PlacedText| (text, 500.0 - x - text.len() as f32 * 5.0);
            cells.iter().map(mirrored).collect()
        };
        let mirrored: Vec<_> = rows.iter().map(|(cells, c)| (mirror(cells), *c)).collect();
        let table = detect_second_page(&mirror(&statement_header()), &mirrored);
        assert_eq!(table.cells[0], ["10/07", "Rent", "900.00", "", "100.00"]);
        assert_eq!(table.cells[2], ["Closing", "", "", "", "1,600.00"]);
    }

    #[test]
    fn second_page_cell_beside_the_named_columns_keeps_its_order() {
        // No other cell shows whether the note stands under Item or Debit.
        let table = detect_second_page(
            &statement_header(),
            &[
                (
                    vec![("10/07", 50.0), ending_at("100.00", 440.0)],
                    Some(&[0, 4]),
                ),
                (vec![("10/08", 50.0), ("Note", 200.0)], None),
            ],
        );
        assert_eq!(table.cells[1], ["10/08", "Note", "", "", ""]);
    }

    #[test]
    fn second_page_without_names_or_a_complete_row_is_left_as_it_is_tagged() {
        let table = detect_second_page(
            &statement_header(),
            &[
                (vec![("10/07", 50.0), ending_at("100.00", 440.0)], None),
                (vec![("10/08", 50.0), ending_at("5.00", 240.0)], None),
            ],
        );
        assert_eq!(table.cells, [["10/07", "100.00"], ["10/08", "5.00"]]);
    }

    #[test]
    fn text_above_the_second_page_does_not_replace_its_named_columns() {
        let header = statement_header();
        let cell = |mcid: i64, page: u32, is_header: bool| StructTableCell {
            is_header,
            mcids: vec![(mcid, page)],
        };
        let mut items: Vec<TextItem> = Vec::new();
        for (mcid, &(text, x)) in header.iter().enumerate() {
            items.push(make_item(text, x, 700.0, 1, Some(mcid as i64)));
        }
        // An untagged running head just above the table.
        for (text, x) in [("Account", 50.0), ("12-34", 110.0), ("Page 2", 405.0)] {
            items.push(make_item(text, x, 720.0, 2, None));
        }
        let mut rows = vec![StructTableRow {
            cells: (0..5).map(|mcid| cell(mcid, 1, true)).collect(),
            columns: None,
        }];
        let body = [
            (
                [("10/07", 50.0), ("900.00", 215.0), ("100.00", 405.0)],
                [0, 2, 4],
            ),
            (
                [("10/08", 50.0), ("1,500.00", 310.0), ("1,600.00", 405.0)],
                [0, 3, 4],
            ),
        ];
        let mut mcid = 5;
        for (row, (cells, columns)) in body.into_iter().enumerate() {
            let mut tagged = Vec::new();
            for (text, x) in cells {
                items.push(make_item(text, x, 700.0 - row as f32 * 20.0, 2, Some(mcid)));
                tagged.push(cell(mcid, 2, false));
                mcid += 1;
            }
            rows.push(StructTableRow {
                cells: tagged,
                columns: Some(columns.to_vec()),
            });
        }
        let tables = detect_tables_from_struct_tree(&items, &[StructTable { rows }], 2);
        assert_eq!(
            tables[0].cells,
            [
                ["10/07", "", "900.00", "", "100.00"],
                ["10/08", "", "", "1,500.00", "1,600.00"],
            ]
        );
    }

    #[test]
    fn cells_without_usable_positions_are_left_alone() {
        for x in [f32::NAN, f32::INFINITY] {
            let table = detect_untagged_blanks(&[
                vec![("Date", 50.0), ("Debit", 150.0), ("Credit", 250.0)],
                vec![("10/01", x), ("7.00", x)],
            ]);
            assert_eq!(table.cells[1], ["10/01", "7.00", ""]);
        }
    }

    #[test]
    fn row_with_a_blank_first_cell_stays_a_row_of_its_own() {
        // The second transaction of a day, printed without its date.
        let table = detect_untagged_blanks(&[
            vec![("Date", 50.0), ("Description", 110.0), ("Balance", 250.0)],
            vec![("10/01", 50.0), ("Transfer from savings", 110.0)],
            vec![("Interest", 110.0), ("15,777.25", 250.0)],
        ]);
        assert_eq!(
            super::super::table_to_markdown(&table),
            concat!(
                "|Date|Description|Balance|\n",
                "|---|---|---|\n",
                "|10/01|Transfer from savings||\n",
                "||Interest|15,777.25|\n",
            )
        );
    }

    #[test]
    fn row_with_a_tagged_blank_first_cell_stays_a_row_of_its_own() {
        // Every blank has a tag, so no row is short, but the cells name their
        // headers: the rows are known to be rows.
        let rows = [
            vec![("Date", 50.0), ("Description", 110.0), ("Balance", 250.0)],
            vec![("10/01", 50.0), ("Transfer", 110.0), ("20.00", 250.0)],
            vec![("", 50.0), ("Interest", 110.0), ("25.00", 250.0)],
        ];
        let named: [(usize, &[usize]); 2] = [(1, &[0, 1, 2]), (2, &[0, 1, 2])];
        assert_eq!(
            super::super::table_to_markdown(&detect_named_columns(&rows, &named)),
            concat!(
                "|Date|Description|Balance|\n",
                "|---|---|---|\n",
                "|10/01|Transfer|20.00|\n",
                "||Interest|25.00|\n",
            )
        );
    }

    #[test]
    fn grid_larger_than_the_tagged_tree_allows_is_skipped() {
        // 1,000 header cells over 501 one-cell rows are 1,501 tags but would
        // be laid out as 501,000 cells.
        let row = |cells: usize, first: usize, is_header| StructTableRow {
            cells: (first..first + cells)
                .map(|mcid| StructTableCell {
                    is_header,
                    mcids: vec![(mcid as i64, 1)],
                })
                .collect(),
            columns: None,
        };
        let mut rows = vec![row(1000, 0, true)];
        rows.extend((0..500).map(|index| row(1, 1000 + index, false)));
        let items: Vec<TextItem> = (0..1500)
            .map(|mcid| make_item("1", mcid as f32, 700.0, 1, Some(mcid)))
            .collect();
        let detect = |rows: &[StructTableRow]| {
            let table = StructTable {
                rows: rows.to_vec(),
            };
            detect_tables_from_struct_tree(&items, &[table], 1).len()
        };

        assert_eq!(detect(&rows), 0);
        assert_eq!(detect(&rows[..400]), 1);
    }

    #[test]
    fn ragged_rows_without_recovered_header_keep_legacy_alignment() {
        let items = vec![
            make_item("Date", 150.0, 120.0, 1, Some(10)),
            make_item("Title", 250.0, 120.0, 1, Some(11)),
            make_item("PE", 350.0, 120.0, 1, Some(12)),
            make_item("Bidder", 450.0, 120.0, 1, Some(13)),
            make_item("Amount", 550.0, 120.0, 1, Some(14)),
            make_item("1", 50.0, 100.0, 1, Some(20)),
            make_item("8/1", 150.0, 100.0, 1, Some(21)),
            make_item("Procurement", 250.0, 100.0, 1, Some(22)),
            make_item("PUC", 350.0, 100.0, 1, Some(23)),
            make_item("Vendor", 450.0, 100.0, 1, Some(24)),
            make_item("SR1", 550.0, 100.0, 1, Some(25)),
        ];

        let struct_tables = vec![StructTable {
            rows: vec![
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: true,
                            mcids: vec![(10, 1)],
                        },
                        StructTableCell {
                            is_header: true,
                            mcids: vec![(11, 1)],
                        },
                        StructTableCell {
                            is_header: true,
                            mcids: vec![(12, 1)],
                        },
                        StructTableCell {
                            is_header: true,
                            mcids: vec![(13, 1)],
                        },
                        StructTableCell {
                            is_header: true,
                            mcids: vec![(14, 1)],
                        },
                    ],
                    columns: None,
                },
                StructTableRow {
                    cells: vec![
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(20, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(21, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(22, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(23, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(24, 1)],
                        },
                        StructTableCell {
                            is_header: false,
                            mcids: vec![(25, 1)],
                        },
                    ],
                    columns: None,
                },
            ],
        }];

        let tables = detect_tables_from_struct_tree(&items, &struct_tables, 1);
        assert_eq!(tables.len(), 1);
        let table = &tables[0];
        assert_eq!(table.cells[0][0], "Date");
        assert_eq!(table.cells[0][4], "Amount");
        assert_eq!(table.cells[0][5], "");
    }
}
