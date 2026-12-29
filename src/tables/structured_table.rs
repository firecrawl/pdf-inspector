//! Structured table output: one grid per detected table, with spans,
//! header rows and per-cell boxes.
//!
//! The grid is built from the same [`Table`]s the Markdown pipeline
//! renders, after the same cleanup ([`table_to_markdown`] drops empty rows,
//! moves footnote rows out and merges continuation rows), so a structured
//! table and its pipe table agree on rows and cell text. On top of that it
//! recovers what a pipe table cannot express: a spanner header above the
//! value columns ("Year Ended December 31," over three year columns), the
//! columns each header cell spans, and how many leading rows are headers.
//!
//! Every grid is bounded by [`TableLimits`]: rows, columns, cells per table,
//! cells per document and the span of a single cell.
//!
//! [`table_to_markdown`]: super::table_to_markdown

use super::format::clean_table_cells_with_sources;
use super::{StructuredCell, Table, TableKind};
use crate::types::TextItem;
use std::collections::{HashMap, HashSet};

/// Bounds on the size of structured table output.
///
/// A table that would exceed a per-table bound is truncated (rows past the
/// bound are dropped, columns past the bound are dropped, spans are clipped)
/// and flagged with [`StructuredTable::truncated`]. Once a document has
/// produced `max_total_cells` grid cells, later tables are dropped and
/// the result reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableLimits {
    /// Most rows one table may have.
    pub max_rows: usize,
    /// Most columns one table may have.
    pub max_cols: usize,
    /// Most grid positions (rows x columns) one table may have.
    pub max_cells: usize,
    /// Most grid positions across every table of one document.
    pub max_total_cells: usize,
    /// Largest row span or column span of one cell.
    pub max_span: usize,
}

impl Default for TableLimits {
    fn default() -> Self {
        Self {
            max_rows: 10_000,
            max_cols: 256,
            max_cells: 250_000,
            max_total_cells: 2_000_000,
            max_span: 256,
        }
    }
}

/// One detected table as a grid.
#[derive(Debug, Clone)]
pub struct StructuredTable {
    /// 1-indexed page the table is on.
    pub page: u32,
    /// Table bbox `[x0, y0, x1, y1]` in PDF points, top-left origin,
    /// relative to the page's visible page box (the frame the region APIs
    /// use).
    pub bbox: [f32; 4],
    /// Grid rows.
    pub n_rows: usize,
    /// Grid columns.
    pub n_cols: usize,
    /// Leading rows that are column headers. A spanner header above its
    /// column headers makes this 2 or more.
    pub header_rows: usize,
    /// Origin cells in row-major order. A cell covering several positions
    /// (`rowspan`/`colspan` > 1) appears once, at its top-left position;
    /// the positions it covers have no cell of their own. Positions no cell
    /// covers are empty. Each cell's `page_pt_bbox` is in the same frame as
    /// [`Self::bbox`]; an empty cell takes its row and column bands.
    pub cells: Vec<StructuredCell>,
    /// `true` when [`TableLimits`] cut rows, columns or spans from this table.
    pub truncated: bool,
}

impl StructuredTable {
    /// The cell covering grid position `(row, col)`, if any.
    pub fn cell_at(&self, row: usize, col: usize) -> Option<&StructuredCell> {
        self.cells.iter().find(|cell| {
            row >= cell.row
                && row < cell.row + cell.rowspan.max(1)
                && col >= cell.col
                && col < cell.col + cell.colspan.max(1)
        })
    }

    /// Dense text grid: one string per position, the origin cell's text at
    /// its top-left position and empty strings at the positions it covers.
    pub fn text_rows(&self) -> Vec<Vec<String>> {
        let mut rows = vec![vec![String::new(); self.n_cols]; self.n_rows];
        for cell in &self.cells {
            if let Some(slot) = rows.get_mut(cell.row).and_then(|row| row.get_mut(cell.col)) {
                slot.clone_from(&cell.text);
            }
        }
        rows
    }
}

type Rect = [f32; 4];

fn union(a: Option<Rect>, b: Rect) -> Rect {
    match a {
        Some(a) => [
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ],
        None => b,
    }
}

fn item_rect(item: &TextItem) -> Option<Rect> {
    let (x0, x1) = (item.x, item.x + item.width);
    let (y0, y1) = (item.y, item.y + item.height);
    let rect = [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)];
    rect.iter().all(|v| v.is_finite()).then_some(rect)
}

fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Box of every raw cell of `table`, from the items it was built from.
///
/// Detectors keep the cell text and the claimed items but not which item
/// went to which cell, so each item is placed again: in a cell of a nearby
/// row whose text contains the item's text, the nearest by row and column
/// position.
fn raw_cell_boxes(table: &Table, items: &[TextItem]) -> Vec<Vec<Option<Rect>>> {
    let n_rows = table.cells.len();
    let mut boxes: Vec<Vec<Option<Rect>>> = table
        .cells
        .iter()
        .map(|row| vec![None; row.len()])
        .collect();
    let compact_cells: Vec<Vec<String>> = table
        .cells
        .iter()
        .map(|row| row.iter().map(|cell| compact(cell)).collect())
        .collect();
    let rows_known = table.rows.len() == n_rows;

    for &index in &table.item_indices {
        let Some(item) = items.get(index) else {
            continue;
        };
        let Some(rect) = item_rect(item) else {
            continue;
        };
        let needle = compact(&item.text);
        if needle.is_empty() {
            continue;
        }
        let candidate_rows: Vec<usize> = if rows_known {
            let mut by_distance: Vec<usize> = (0..n_rows).collect();
            by_distance.sort_by(|&a, &b| {
                (table.rows[a] - item.y)
                    .abs()
                    .total_cmp(&(table.rows[b] - item.y).abs())
            });
            by_distance.truncate(3);
            by_distance
        } else {
            (0..n_rows).collect()
        };
        let mut best: Option<(f32, usize, usize)> = None;
        for &row in &candidate_rows {
            for (col, cell) in compact_cells[row].iter().enumerate() {
                if !cell.contains(&needle) {
                    continue;
                }
                let row_distance = if rows_known {
                    (table.rows[row] - item.y).abs()
                } else {
                    row as f32
                };
                let col_distance = table.columns.get(col).map_or(0.0, |&x| (x - item.x).abs());
                let score = row_distance * 4.0 + col_distance;
                if best.is_none_or(|(s, _, _)| score < s) {
                    best = Some((score, row, col));
                }
            }
        }
        if let Some((_, row, col)) = best {
            boxes[row][col] = Some(union(boxes[row][col], rect));
        }
    }
    boxes
}

fn overlap(a0: f32, a1: f32, b0: f32, b1: f32) -> f32 {
    (a1.min(b1) - a0.max(b0)).max(0.0)
}

/// Columns whose band a box covers: at least half the band's width, or the
/// band sits inside the box.
fn covered_columns(rect: &Rect, bands: &[Option<(f32, f32)>]) -> Vec<usize> {
    bands
        .iter()
        .enumerate()
        .filter_map(|(col, band)| {
            let (b0, b1) = (*band)?;
            let width = (b1 - b0).max(1.0);
            (overlap(rect[0], rect[2], b0, b1) >= width * 0.5).then_some(col)
        })
        .collect()
}

/// Build the structured grid for one detected table. `items` is the slice
/// `table.item_indices` points into. Returns `None` for a contents table
/// or a table cleanup empties; more than one when the grid holds stacked
/// tables. Boxes are in PDF user space (bottom-left origin) until
/// [`into_page_frame`] moves them.
pub(crate) fn build_structured_table(
    table: &Table,
    items: &[TextItem],
    page: u32,
) -> Vec<StructuredTable> {
    if table.kind == TableKind::Toc || table.cells.is_empty() {
        return Vec::new();
    }
    let raw_boxes = raw_cell_boxes(table, items);
    let cleaned = clean_table_cells_with_sources(&table.cells);
    if cleaned.rows.is_empty() {
        return Vec::new();
    }
    let n_cols = cleaned.rows.iter().map(Vec::len).max().unwrap_or(0);
    if n_cols == 0 {
        return Vec::new();
    }

    let mut texts: Vec<Vec<String>> = cleaned
        .rows
        .iter()
        .map(|row| {
            let mut row = row.clone();
            row.resize(n_cols, String::new());
            row
        })
        .collect();
    let mut boxes: Vec<Vec<Option<Rect>>> = cleaned
        .sources
        .iter()
        .map(|sources| {
            (0..n_cols)
                .map(|col| {
                    sources.iter().fold(None, |acc, &raw_row| {
                        match raw_boxes.get(raw_row).and_then(|row| row.get(col)).copied() {
                            Some(Some(rect)) => Some(union(acc, rect)),
                            _ => acc,
                        }
                    })
                })
                .collect()
        })
        .collect();
    let mut colspans: HashMap<(usize, usize), usize> = HashMap::new();

    // Body starts at the first row with a stub (column 0) label; rows above
    // it with an empty stub are column headers.
    let body_start = |texts: &[Vec<String>]| texts.iter().position(|row| !row[0].trim().is_empty());

    let bands = |texts: &[Vec<String>], boxes: &[Vec<Option<Rect>>], from: usize| {
        let mut bands: Vec<Option<(f32, f32)>> = vec![None; n_cols];
        for (row, row_boxes) in boxes.iter().enumerate().skip(from) {
            for (col, rect) in row_boxes.iter().enumerate() {
                if let Some(rect) = rect {
                    if texts[row][col].is_empty() {
                        continue;
                    }
                    bands[col] = Some(match bands[col] {
                        Some((b0, b1)) => (b0.min(rect[0]), b1.max(rect[2])),
                        None => (rect[0], rect[2]),
                    });
                }
            }
        }
        bands
    };

    // Spanner header lines above the table: text over two or more value
    // columns, clear of the stub column, close above the top row.
    let claimed: HashSet<usize> = table.item_indices.iter().copied().collect();
    let font_sizes: Vec<f32> = table
        .item_indices
        .iter()
        .filter_map(|&i| items.get(i))
        .map(|item| item.font_size)
        .collect();
    let median_font = {
        let mut sizes = font_sizes.clone();
        sizes.sort_by(f32::total_cmp);
        sizes.get(sizes.len() / 2).copied().unwrap_or(10.0)
    };
    let mut used: HashSet<usize> = HashSet::new();
    for _level in 0..3 {
        let body_bands = bands(&texts, &boxes, body_start(&texts).unwrap_or(0));
        let Some(stub_right) = body_bands[0].map(|(_, b1)| b1) else {
            break;
        };
        let Some(top) = boxes
            .first()
            .and_then(|row| row.iter().flatten().map(|r| r[3]).reduce(f32::max))
        else {
            break;
        };
        let reach = median_font * 2.0;
        let mut line: Vec<(usize, Rect)> = items
            .iter()
            .enumerate()
            .filter(|(i, item)| {
                !claimed.contains(i)
                    && !used.contains(i)
                    && item.page == page
                    && item.is_horizontal()
                    && !item.text.trim().is_empty()
                    && item.font_size >= median_font * 0.7
                    && item.font_size <= median_font * 1.4
            })
            .filter_map(|(i, item)| item_rect(item).map(|r| (i, r)))
            .filter(|(_, r)| r[1] >= top - 1.0 && r[1] <= top + reach)
            .collect();
        let Some(nearest) = line.iter().map(|(_, r)| r[1]).reduce(f32::min) else {
            break;
        };
        line.retain(|(_, r)| (r[1] - nearest).abs() < 3.0);
        line.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
        // Merge runs of one phrase: a word gap, not a column gap.
        let mut phrases: Vec<(Vec<usize>, Rect)> = Vec::new();
        for (i, rect) in line {
            match phrases.last_mut() {
                Some((members, prev)) if rect[0] - prev[2] < median_font * 1.0 => {
                    members.push(i);
                    *prev = union(Some(*prev), rect);
                }
                _ => phrases.push((vec![i], rect)),
            }
        }
        if phrases.is_empty() || phrases.iter().any(|(_, r)| r[0] < stub_right - 1.0) {
            break;
        }
        let spans: Vec<Vec<usize>> = phrases
            .iter()
            .map(|(_, rect)| covered_columns(rect, &body_bands))
            .collect();
        if spans.iter().any(|cols| cols.len() < 2 || cols[0] == 0) {
            break;
        }
        let mut row_texts = vec![String::new(); n_cols];
        let mut row_boxes = vec![None; n_cols];
        let mut row_spans = Vec::new();
        for ((members, rect), cols) in phrases.iter().zip(&spans) {
            let first = cols[0];
            let last = *cols.last().unwrap_or(&first);
            if !row_texts[first].is_empty() {
                row_spans.clear();
                break;
            }
            let mut ordered = members.clone();
            ordered.sort_by(|&a, &b| items[a].x.total_cmp(&items[b].x));
            row_texts[first] = ordered
                .iter()
                .map(|&i| items[i].text.trim())
                .collect::<Vec<_>>()
                .join(" ");
            row_boxes[first] = Some(*rect);
            row_spans.push((first, last - first + 1));
        }
        if row_spans.is_empty() {
            break;
        }
        for (members, _) in &phrases {
            used.extend(members.iter().copied());
        }
        texts.insert(0, row_texts);
        boxes.insert(0, row_boxes);
        colspans = colspans
            .into_iter()
            .map(|((row, col), span)| ((row + 1, col), span))
            .collect();
        for (col, span) in row_spans {
            colspans.insert((0, col), span);
        }
    }

    // Header cells already in the grid that stand over several columns.
    let header_end = body_start(&texts).unwrap_or(0);
    if header_end > 0 && header_end <= 6 && header_end < texts.len() {
        let body_bands = bands(&texts, &boxes, header_end);
        for row in 0..header_end {
            for col in 0..n_cols {
                if colspans.contains_key(&(row, col)) || texts[row][col].is_empty() {
                    continue;
                }
                let Some(rect) = boxes[row][col] else {
                    continue;
                };
                let cols = covered_columns(&rect, &body_bands);
                let (Some(&first), Some(&last)) = (cols.first(), cols.last()) else {
                    continue;
                };
                if cols.len() < 2 || first == 0 || first > col || last < col {
                    continue;
                }
                let others_empty = (first..=last).all(|c| c == col || texts[row][c].is_empty());
                let none_spanned = colspans
                    .iter()
                    .all(|(&(r, c), &span)| r != row || c + span <= first || c > last);
                if !others_empty || !none_spanned {
                    continue;
                }
                if first != col {
                    let text = std::mem::take(&mut texts[row][col]);
                    texts[row][first] = text;
                    boxes[row][first] = boxes[row][col].take();
                }
                colspans.insert((row, first), last - first + 1);
            }
        }
    }

    // A row of new column headings under rows of figures opens the next
    // table: stacked statements share one grid in detection.
    let is_figure = |text: &str| super::detect_heuristic::is_figure_text(text);
    let mut starts = vec![0usize];
    if n_cols >= 3 {
        for row in 2..texts.len() {
            let heading = texts[row][0].trim().is_empty()
                && texts[row][1..]
                    .iter()
                    .all(|cell| !cell.trim().is_empty() && !is_figure(cell));
            let after_figures = !texts[row - 1][0].trim().is_empty()
                && texts[row - 1][1..].iter().any(|cell| is_figure(cell));
            let unspanned = !colspans.keys().any(|&(r, _)| r == row);
            if heading && after_figures && unspanned && row + 1 < texts.len() {
                starts.push(row);
            }
        }
    }
    let mut tables = Vec::new();
    for (i, &from) in starts.iter().enumerate() {
        let to = starts.get(i + 1).copied().unwrap_or(texts.len());
        let spans: HashMap<(usize, usize), usize> = colspans
            .iter()
            .filter(|(&(r, _), _)| r >= from && r < to)
            .map(|(&(r, c), &span)| ((r - from, c), span))
            .collect();
        if let Some(table) = emit_grid(
            texts[from..to].to_vec(),
            &boxes[from..to],
            &spans,
            n_cols,
            page,
        ) {
            tables.push(table);
        }
    }
    tables
}

/// Turn a grid of texts, boxes and column spans into a [`StructuredTable`].
fn emit_grid(
    mut texts: Vec<Vec<String>>,
    boxes: &[Vec<Option<Rect>>],
    colspans: &HashMap<(usize, usize), usize>,
    n_cols: usize,
    page: u32,
) -> Option<StructuredTable> {
    let n_rows = texts.len();
    if n_rows == 0 {
        return None;
    }
    let header_rows = match texts.iter().position(|row| !row[0].trim().is_empty()) {
        Some(start) if (1..=6).contains(&start) && start < n_rows => start,
        _ => 1.min(n_rows),
    };

    // Row and column bands give empty cells a box.
    let mut row_bands: Vec<Option<(f32, f32)>> = vec![None; n_rows];
    let mut col_bands: Vec<Option<(f32, f32)>> = vec![None; n_cols];
    for (row, row_boxes) in boxes.iter().enumerate() {
        for (col, rect) in row_boxes.iter().enumerate() {
            let Some(rect) = rect else { continue };
            row_bands[row] = Some(match row_bands[row] {
                Some((a, b)) => (a.min(rect[1]), b.max(rect[3])),
                None => (rect[1], rect[3]),
            });
            if colspans.get(&(row, col)).copied().unwrap_or(1) == 1 {
                col_bands[col] = Some(match col_bands[col] {
                    Some((a, b)) => (a.min(rect[0]), b.max(rect[2])),
                    None => (rect[0], rect[2]),
                });
            }
        }
    }

    let mut cells = Vec::new();
    let mut missing_box: Vec<usize> = Vec::new();
    let mut table_box: Option<Rect> = None;
    let mut covered: HashSet<(usize, usize)> = HashSet::new();
    for row in 0..n_rows {
        for col in 0..n_cols {
            if covered.contains(&(row, col)) {
                continue;
            }
            let colspan = colspans.get(&(row, col)).copied().unwrap_or(1);
            for c in col..col + colspan {
                covered.insert((row, c));
            }
            let rect = boxes[row][col].or_else(|| {
                let (y0, y1) = row_bands[row]?;
                let (x0, _) = col_bands[col]?;
                let (_, x1) = col_bands[col + colspan - 1]?;
                Some([x0, y0, x1, y1])
            });
            match rect {
                Some(rect) => table_box = Some(union(table_box, rect)),
                None => missing_box.push(cells.len()),
            }
            cells.push(StructuredCell {
                row,
                col,
                rowspan: 1,
                colspan,
                is_header: row < header_rows,
                text: std::mem::take(&mut texts[row][col]),
                page_pt_bbox: rect.unwrap_or([0.0; 4]),
            });
        }
    }

    let table_box = table_box?;
    for index in missing_box {
        cells[index].page_pt_bbox = table_box;
    }
    Some(StructuredTable {
        page,
        bbox: table_box,
        n_rows,
        n_cols,
        header_rows,
        cells,
        truncated: false,
    })
}

/// Apply per-table [`TableLimits`]. Returns the table's grid positions
/// after truncation.
pub(crate) fn apply_limits(table: &mut StructuredTable, limits: &TableLimits) -> usize {
    let max_cols = limits.max_cols.max(1);
    let max_span = limits.max_span.max(1);
    let mut truncated = false;
    if table.n_cols > max_cols {
        table.n_cols = max_cols;
        truncated = true;
    }
    let by_cells = limits.max_cells.max(1) / table.n_cols.max(1);
    let max_rows = limits.max_rows.max(1).min(by_cells.max(1));
    if table.n_rows > max_rows {
        table.n_rows = max_rows;
        truncated = true;
    }
    let (n_rows, n_cols) = (table.n_rows, table.n_cols);
    table
        .cells
        .retain(|cell| cell.row < n_rows && cell.col < n_cols);
    for cell in &mut table.cells {
        let rowspan = cell.rowspan.clamp(1, max_span).min(n_rows - cell.row);
        let colspan = cell.colspan.clamp(1, max_span).min(n_cols - cell.col);
        if rowspan != cell.rowspan || colspan != cell.colspan {
            truncated = true;
        }
        cell.rowspan = rowspan;
        cell.colspan = colspan;
    }
    table.header_rows = table.header_rows.min(n_rows);
    table.truncated |= truncated;
    n_rows * n_cols
}

/// Map every box of a table (its bbox and each cell's) through `frame`, which
/// moves a user-space box into the page frame.
pub(crate) fn into_page_frame(table: &mut StructuredTable, frame: impl Fn(Rect) -> Rect) {
    table.bbox = frame(table.bbox);
    for cell in &mut table.cells {
        cell.page_pt_bbox = frame(cell.page_pt_bbox);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(row: usize, col: usize, rowspan: usize, colspan: usize) -> StructuredCell {
        StructuredCell {
            row,
            col,
            rowspan,
            colspan,
            is_header: row == 0,
            text: format!("{row},{col}"),
            page_pt_bbox: [0.0; 4],
        }
    }

    fn table(n_rows: usize, n_cols: usize, cells: Vec<StructuredCell>) -> StructuredTable {
        StructuredTable {
            page: 1,
            bbox: [0.0; 4],
            n_rows,
            n_cols,
            header_rows: 2,
            cells,
            truncated: false,
        }
    }

    #[test]
    fn limits_clip_spans_and_drop_cells_outside_the_grid() {
        let mut t = table(
            10,
            10,
            vec![
                cell(0, 0, 1, 10),
                cell(1, 0, 9, 1),
                cell(1, 1, 1, 1),
                cell(9, 9, 1, 1),
            ],
        );
        let limits = TableLimits {
            max_rows: 4,
            max_cols: 5,
            max_span: 3,
            ..TableLimits::default()
        };
        let cells = apply_limits(&mut t, &limits);
        assert!(t.truncated);
        assert_eq!((t.n_rows, t.n_cols, cells), (4, 5, 20));
        assert_eq!(t.cells.len(), 3);
        assert_eq!(t.cells[0].colspan, 3);
        assert_eq!(t.cells[1].rowspan, 3);
        assert_eq!(t.header_rows, 2);
    }

    #[test]
    fn limits_leave_a_small_table_alone() {
        let mut t = table(
            2,
            2,
            vec![cell(0, 0, 1, 2), cell(1, 0, 1, 1), cell(1, 1, 1, 1)],
        );
        assert_eq!(apply_limits(&mut t, &TableLimits::default()), 4);
        assert!(!t.truncated);
        assert_eq!(t.cells[0].colspan, 2);
        assert_eq!(t.text_rows(), [["0,0", ""], ["1,0", "1,1"]]);
        assert_eq!(t.cell_at(0, 1).map(|c| c.col), Some(0));
    }
}
