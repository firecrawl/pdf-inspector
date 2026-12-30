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

/// Leading rows that belong to the column header band.
///
/// Leading rows with an empty stub (column 0) are column headers (up to 6).
/// When row 0 carries a stub label (such as "Metric" beside a spanner or
/// group heading) and immediately following rows have an empty stub before
/// the first body row, include those subheader rows when row 0 has empty
/// value columns or the subheader rows carry non-figure text. Otherwise fall
/// back to 1 header row.
fn header_row_count(texts: &[Vec<String>]) -> usize {
    let n_rows = texts.len();
    if n_rows == 0 {
        return 0;
    }
    let first_stub = texts.iter().position(|row| !row[0].trim().is_empty());
    match first_stub {
        Some(start) if (1..=6).contains(&start) && start < n_rows => start,
        Some(0) if n_rows >= 3 => {
            let next_stub = texts[1..]
                .iter()
                .position(|row| !row[0].trim().is_empty())
                .map(|rel| rel + 1);
            if let Some(end) = next_stub {
                if (2..=6).contains(&end) && end < n_rows {
                    let row0_has_empty_value_col = texts[0]
                        .get(1..)
                        .is_some_and(|cols| cols.iter().any(|c| c.trim().is_empty()));
                    let subheaders_non_figure = texts[1..end].iter().all(|row| {
                        let vals = row.get(1..).unwrap_or(&[]);
                        vals.iter().any(|c| !c.trim().is_empty())
                            && vals
                                .iter()
                                .filter(|c| !c.trim().is_empty())
                                .all(|c| !super::detect_heuristic::is_figure_text(c))
                    });
                    if row0_has_empty_value_col || subheaders_non_figure {
                        return end;
                    }
                }
            }
            1
        }
        _ => 1.min(n_rows),
    }
}

/// Build the structured grid(s) for one detected table under `limits` and a
/// shared document cell counter `cells_used`. `items` is the slice
/// `table.item_indices` points into. Returns the built tables and whether
/// `limits.max_total_cells` stopped output before every table was emitted.
/// Boxes are in PDF user space (bottom-left origin) until
/// [`into_page_frame`] moves them.
pub(crate) fn build_structured_table(
    table: &Table,
    items: &[TextItem],
    page: u32,
    limits: &TableLimits,
    cells_used: &mut usize,
) -> (Vec<StructuredTable>, bool) {
    if table.kind == TableKind::Toc || table.cells.is_empty() {
        return (Vec::new(), false);
    }
    let raw_boxes = raw_cell_boxes(table, items);
    let cleaned = clean_table_cells_with_sources(&table.cells);
    if cleaned.rows.is_empty() {
        return (Vec::new(), false);
    }
    let n_cols = cleaned.rows.iter().map(Vec::len).max().unwrap_or(0);
    if n_cols == 0 {
        return (Vec::new(), false);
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
        let header_end = header_row_count(&texts);
        let body_from = if header_end < texts.len() {
            header_end
        } else {
            0
        };
        let body_bands = bands(&texts, &boxes, body_from);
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
    let header_end = header_row_count(&texts);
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
    let max_cells = limits.max_cells.max(1);
    let max_cols = limits.max_cols.max(1).min(max_cells);
    let kept_cols = n_cols.min(max_cols);
    let by_cells = max_cells / kept_cols.max(1);
    let max_rows = limits.max_rows.max(1).min(by_cells.max(1));

    let mut tables = Vec::new();
    let mut budget_hit = false;
    for (i, &from) in starts.iter().enumerate() {
        let to = starts.get(i + 1).copied().unwrap_or(texts.len());
        let raw_rows = to.saturating_sub(from);
        if raw_rows == 0 {
            continue;
        }
        let kept_rows = raw_rows.min(max_rows);
        let needed = kept_rows.saturating_mul(kept_cols);
        if cells_used.saturating_add(needed) > limits.max_total_cells {
            budget_hit = true;
            break;
        }
        let header_rows = header_row_count(&texts[from..to]).min(kept_rows);
        let spans: HashMap<(usize, usize), usize> = colspans
            .iter()
            .filter(|(&(r, _), _)| r >= from && r < from + kept_rows)
            .map(|(&(r, c), &span)| ((r - from, c), span))
            .collect();
        let row_truncated = raw_rows > kept_rows;
        let col_truncated = n_cols > kept_cols;
        if let Some(table) = emit_grid(
            &texts[from..from + kept_rows],
            &boxes[from..from + kept_rows],
            &spans,
            kept_cols,
            header_rows,
            page,
            limits.max_span.max(1),
            row_truncated || col_truncated,
        ) {
            *cells_used = cells_used.saturating_add(table.n_rows.saturating_mul(table.n_cols));
            tables.push(table);
        }
    }
    (tables, budget_hit)
}

/// Turn a bounded grid of texts, boxes and column spans into a
/// [`StructuredTable`].
#[allow(clippy::too_many_arguments)]
fn emit_grid(
    texts: &[Vec<String>],
    boxes: &[Vec<Option<Rect>>],
    colspans: &HashMap<(usize, usize), usize>,
    n_cols: usize,
    header_rows: usize,
    page: u32,
    max_span: usize,
    mut truncated: bool,
) -> Option<StructuredTable> {
    let n_rows = texts.len();
    if n_rows == 0 || n_cols == 0 {
        return None;
    }

    // Row and column bands give empty cells a box.
    let mut row_bands: Vec<Option<(f32, f32)>> = vec![None; n_rows];
    let mut col_bands: Vec<Option<(f32, f32)>> = vec![None; n_cols];
    for (row, row_boxes) in boxes.iter().enumerate() {
        for (col, rect) in row_boxes.iter().take(n_cols).enumerate() {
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

    let mut cells = Vec::with_capacity(n_rows.saturating_mul(n_cols));
    let mut missing_box: Vec<usize> = Vec::new();
    let mut table_box: Option<Rect> = None;
    let mut covered: HashSet<(usize, usize)> = HashSet::new();
    for row in 0..n_rows {
        for col in 0..n_cols {
            if covered.contains(&(row, col)) {
                continue;
            }
            let raw_colspan = colspans.get(&(row, col)).copied().unwrap_or(1).max(1);
            let colspan = raw_colspan.min(max_span).min(n_cols - col).max(1);
            if colspan != raw_colspan {
                truncated = true;
            }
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
                text: texts[row][col].clone(),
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
        truncated,
    })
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

    fn item(text: &str, x: f32, y: f32, width: f32) -> TextItem {
        TextItem {
            text: text.to_string(),
            x,
            y,
            width,
            height: 10.0,
            font: "Helvetica".to_string(),
            font_tag: String::new(),
            font_size: 10.0,
            page: 1,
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
            item_type: crate::types::ItemType::Text,
            mcid: None,
            baseline_shift: 0.0,
            legacy_symbol_rewrite: false,
        }
    }

    #[test]
    fn limits_clip_grid_and_spans_during_construction() {
        let texts: Vec<Vec<String>> = (0..10)
            .map(|r| (0..10).map(|c| format!("{r},{c}")).collect())
            .collect();
        let boxes: Vec<Vec<Option<Rect>>> = (0..10)
            .map(|r| {
                (0..10)
                    .map(|c| {
                        let x = c as f32 * 20.0;
                        let y = 200.0 - r as f32 * 12.0;
                        Some([x, y, x + 15.0, y + 10.0])
                    })
                    .collect()
            })
            .collect();
        let mut colspans = HashMap::new();
        colspans.insert((0, 0), 10);

        let limits = TableLimits {
            max_rows: 4,
            max_cols: 5,
            max_span: 3,
            ..TableLimits::default()
        };
        let t = emit_grid(
            &texts[..4],
            &boxes[..4],
            &colspans,
            5,
            2,
            1,
            limits.max_span,
            true,
        )
        .expect("table");
        assert!(t.truncated);
        assert_eq!((t.n_rows, t.n_cols), (4, 5));
        assert_eq!(t.cells[0].colspan, 3);
        assert_eq!(t.header_rows, 2);
        assert!(t
            .cells
            .iter()
            .all(|c| c.row + c.rowspan <= t.n_rows && c.col + c.colspan <= t.n_cols));
    }

    #[test]
    fn limits_leave_a_small_table_alone() {
        let texts = vec![
            vec!["0,0".to_string(), String::new()],
            vec!["1,0".to_string(), "1,1".to_string()],
        ];
        let boxes = vec![
            vec![Some([0.0, 100.0, 40.0, 110.0]), None],
            vec![
                Some([0.0, 88.0, 18.0, 98.0]),
                Some([22.0, 88.0, 40.0, 98.0]),
            ],
        ];
        let mut colspans = HashMap::new();
        colspans.insert((0, 0), 2);
        let t = emit_grid(&texts, &boxes, &colspans, 2, 1, 1, 256, false).expect("table");
        assert!(!t.truncated);
        assert_eq!(t.cells[0].colspan, 2);
        assert_eq!(t.text_rows(), [["0,0", ""], ["1,0", "1,1"]]);
        assert_eq!(t.cell_at(0, 1).map(|c| c.col), Some(0));
    }

    #[test]
    fn multi_row_header_with_stub_label_recovers_spanner_and_header_rows() {
        let items = vec![
            item("Metric", 50.0, 700.0, 35.0),
            item("Year Ended December 31,", 210.0, 700.0, 175.0),
            item("2018", 220.0, 685.0, 28.0),
            item("2017", 285.0, 685.0, 28.0),
            item("2016", 350.0, 685.0, 28.0),
            item("Revenue", 50.0, 665.0, 45.0),
            item("12,401", 215.0, 665.0, 33.0),
            item("11,082", 280.0, 665.0, 33.0),
            item("9,735", 350.0, 665.0, 28.0),
            item("Cost", 50.0, 650.0, 25.0),
            item("7,215", 220.0, 650.0, 28.0),
            item("6,630", 285.0, 650.0, 28.0),
            item("5,904", 350.0, 650.0, 28.0),
        ];
        let table = Table::new(
            vec![50.0, 215.0, 280.0, 350.0],
            vec![700.0, 685.0, 665.0, 650.0],
            vec![
                vec![
                    "Metric".into(),
                    "Year Ended December 31,".into(),
                    String::new(),
                    String::new(),
                ],
                vec![String::new(), "2018".into(), "2017".into(), "2016".into()],
                vec![
                    "Revenue".into(),
                    "12,401".into(),
                    "11,082".into(),
                    "9,735".into(),
                ],
                vec![
                    "Cost".into(),
                    "7,215".into(),
                    "6,630".into(),
                    "5,904".into(),
                ],
            ],
            (0..items.len()).collect(),
        );
        let mut used = 0;
        let (built, budget_hit) =
            build_structured_table(&table, &items, 1, &TableLimits::default(), &mut used);
        assert!(!budget_hit);
        assert_eq!(built.len(), 1);
        let grid = &built[0];
        assert_eq!(grid.header_rows, 2);
        let spanner = grid
            .cells
            .iter()
            .find(|c| c.text == "Year Ended December 31,")
            .expect("spanner");
        assert_eq!((spanner.row, spanner.col, spanner.colspan), (0, 1, 3));
        assert!(spanner.is_header);
        assert!(grid
            .cell_at(1, 1)
            .is_some_and(|c| c.is_header && c.text == "2018"));
        assert!(grid
            .cell_at(2, 0)
            .is_some_and(|c| !c.is_header && c.text == "Revenue"));
    }

    #[test]
    fn header_row_count_keeps_data_row_with_empty_stub_as_body() {
        let texts = vec![
            vec!["Item".into(), "Q1".into(), "Q2".into()],
            vec![String::new(), "$ 100".into(), "$ 200".into()],
            vec!["Total".into(), "$ 100".into(), "$ 200".into()],
        ];
        assert_eq!(header_row_count(&texts), 1);

        let units = vec![
            vec!["Account".into(), "Q1".into(), "Q2".into()],
            vec![String::new(), "($M)".into(), "($M)".into()],
            vec!["Revenue".into(), "100".into(), "120".into()],
        ];
        assert_eq!(header_row_count(&units), 2);
    }

    #[test]
    fn max_cells_smaller_than_max_cols_still_bounds_grid() {
        let items = vec![
            item("A", 10.0, 100.0, 10.0),
            item("B", 30.0, 100.0, 10.0),
            item("C", 50.0, 100.0, 10.0),
            item("D", 70.0, 100.0, 10.0),
            item("1", 10.0, 88.0, 10.0),
            item("2", 30.0, 88.0, 10.0),
            item("3", 50.0, 88.0, 10.0),
            item("4", 70.0, 88.0, 10.0),
        ];
        let table = Table::new(
            vec![10.0, 30.0, 50.0, 70.0],
            vec![100.0, 88.0],
            vec![
                vec!["A".into(), "B".into(), "C".into(), "D".into()],
                vec!["1".into(), "2".into(), "3".into(), "4".into()],
            ],
            (0..items.len()).collect(),
        );
        let limits = TableLimits {
            max_cells: 3,
            max_cols: 256,
            ..TableLimits::default()
        };
        let mut used = 0;
        let (built, budget_hit) = build_structured_table(&table, &items, 1, &limits, &mut used);
        assert!(!budget_hit);
        assert_eq!(built.len(), 1);
        assert!(built[0].truncated);
        assert!(built[0].n_rows * built[0].n_cols <= 3);
        assert_eq!((built[0].n_rows, built[0].n_cols, used), (1, 3, 3));
    }
}
