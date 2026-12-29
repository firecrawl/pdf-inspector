//! Columns of tagged rows whose blank cells carry no tag.
//!
//! Some PDF producers write no tag for a blank cell. The row then holds fewer
//! cells than the header, and the order of its tags does not say which columns
//! it skips. Many producers, Chrome among them, do say it: each cell names its
//! header cell in a `/Headers` attribute, and such a row is placed by that
//! alone (see [`StructTableRow::columns`]).
//!
//! For the other rows, the positions of all the table's cells together show
//! the columns, because the columns of a table do not overlap:
//!
//! 1. Cells of one column line up. Whether they share a left edge, a right
//!    edge or a centre, the middle of the narrower lies within the wider. So
//!    the rows together show the columns as [`Band`]s of text, even when every
//!    single row has a blank.
//! 2. Bands come in the same order as the columns, a cell cannot be further
//!    left or right than the number of cells beside it in its row allows, and
//!    text rarely reaches under another column's header.
//! 3. Right-aligned text never ends before its header does, and left-aligned
//!    text never starts after it. So the edge that stays steady down a band
//!    tells which header the band belongs to when it stands between two.
//!
//! This needs a row on the page with text in every column, normally the header.
//! On a later page that has none, the cells that name their columns stand in for
//! it; without those either, the rows keep the order of their tags.
//!
//! [`match_bands`] gives the bands to the columns so that as many cells as
//! possible have a place, and keeps only what every best match agrees on. A
//! cell without such evidence stays where the order of the tags puts it.
//!
//! [`StructTableRow::columns`]: crate::structure_tree::StructTableRow::columns

use crate::structure_tree::MAX_STRUCT_NODES;

/// Where a cell's text starts and ends, in reading order.
#[derive(Debug, Clone, Copy)]
pub(super) struct Extent {
    pub(super) left: f32,
    pub(super) right: f32,
}

impl Extent {
    fn middle(self) -> f32 {
        (self.left + self.right) / 2.0
    }
}

/// A tagged row. An explicit blank tag is a cell without an extent.
#[derive(Debug, Clone)]
pub(super) struct TaggedRow {
    pub(super) is_header: bool,
    /// The columns that the cells name in their `/Headers` attributes.
    pub(super) columns: Option<Vec<usize>>,
    pub(super) cells: Vec<Option<Extent>>,
}

impl TaggedRow {
    fn middles(&self) -> Vec<f32> {
        self.cells.iter().flatten().map(|c| c.middle()).collect()
    }
}

/// Where the columns are known to be.
struct Anchor {
    /// `None` for a column that nothing on the page shows.
    columns: Vec<Option<Extent>>,
    /// Whether these are the cells of one row, normally the header.
    is_row: bool,
}

impl Anchor {
    /// The space that the cells naming each column take up together.
    fn from_named_cells(rows: &[TaggedRow], width: usize) -> Self {
        let mut columns: Vec<Option<Extent>> = vec![None; width];
        for row in rows {
            let named = row.columns.iter().flatten().zip(&row.cells);
            for (&column, cell) in named.filter_map(|(c, cell)| Some((c, (*cell)?))) {
                let reach = columns[column].get_or_insert(cell);
                reach.left = reach.left.min(cell.left);
                reach.right = reach.right.max(cell.right);
            }
        }
        Self {
            columns,
            is_row: false,
        }
    }
}

/// Cells of one column, or of a part of it that is aligned differently.
#[derive(Debug)]
struct Band {
    /// The median left and right edges.
    typical: Extent,
    middle: f32,
    /// Whether most cells share their left or right edge.
    steady_left: bool,
    steady_right: bool,
    cells: usize,
    /// The first and last column the band can be.
    first: usize,
    last: usize,
}

impl Band {
    fn shares_steady_edge(&self, cell: Extent, word_space: f32) -> bool {
        (self.steady_left && (cell.left - self.typical.left).abs() <= word_space)
            || (self.steady_right && (cell.right - self.typical.right).abs() <= word_space)
    }
}

/// The column of each cell of the rows that skip a column, `None` for a row
/// that keeps the order of its tags. Edges closer than `word_space` are the
/// same place.
pub(super) fn recover_columns(
    mut rows: Vec<TaggedRow>,
    width: usize,
    word_space: f32,
) -> Vec<Option<Vec<usize>>> {
    let skips_column = |columns: &Vec<usize>| columns.iter().enumerate().any(|(i, &c)| i != c);
    let named: Vec<Option<Vec<usize>>> = rows
        .iter()
        .map(|row| row.columns.clone().filter(skips_column))
        .collect();
    if rows
        .iter()
        .all(|row| row.columns.is_some() || row.cells.len() == width)
    {
        return named;
    }
    // A row with text in every column, normally the header, anchors the rest.
    // On a page without one, the cells that name their columns do.
    // Either must stand on the page in the order of its tags, from either side.
    let is_in_order = |row: &TaggedRow| {
        let middles = row.middles();
        middles.windows(2).all(|pair| pair[0] < pair[1])
            || middles.windows(2).all(|pair| pair[0] > pair[1])
    };
    let is_complete = |row: &TaggedRow| {
        row.cells.len() == width && row.middles().len() == width && is_in_order(row)
    };
    let shows_direction =
        |row: &TaggedRow| row.columns.is_some() && row.middles().len() > 1 && is_in_order(row);
    let complete = rows.iter().position(is_complete);
    let Some(guide) = complete.or_else(|| rows.iter().position(shows_direction)) else {
        return named;
    };
    let middles = rows[guide].middles();
    if middles[0] > middles[middles.len() - 1] {
        // Right-to-left columns: measure from the other side of the page.
        for cell in rows.iter_mut().flat_map(|row| &mut row.cells).flatten() {
            (cell.left, cell.right) = (-cell.right, -cell.left);
        }
    }
    // The positions of a row tagged in another order say nothing.
    for row in &mut rows {
        if !row.middles().windows(2).all(|pair| pair[0] < pair[1]) {
            row.cells.fill(None);
        }
    }
    let anchor = match complete {
        Some(row) => Anchor {
            columns: rows[row].cells.clone(),
            is_row: true,
        },
        None => Anchor::from_named_cells(&rows, width),
    };

    let bands = match_bands(find_bands(&rows, &anchor, word_space), width);
    rows.iter()
        .zip(named)
        .map(|(row, named)| match row.columns {
            Some(_) => named,
            None => place_row(row, &bands, width, word_space).filter(skips_column),
        })
        .collect()
}

/// Group the body cells that line up, from left to right.
fn find_bands(rows: &[TaggedRow], anchor: &Anchor, word_space: f32) -> Vec<Band> {
    let width = anchor.columns.len();
    let mut neighbours: Vec<(f32, f32)> = Vec::new();
    // Each cell with the first and last column its place in the row allows.
    let mut cells: Vec<(Extent, usize, usize)> = Vec::new();
    for row in rows {
        let middles = row.middles();
        neighbours.extend(middles.windows(2).map(|pair| (pair[0], pair[1])));
        // A header can be aligned unlike its column, and a lone cell is often
        // a label set across the table.
        if !row.is_header && middles.len() > 1 {
            let blanks = width - row.cells.len();
            cells.extend(row.cells.iter().enumerate().filter_map(|(i, cell)| {
                let (first, last) = match &row.columns {
                    Some(columns) => (columns[i], columns[i]),
                    None => (i, i + blanks),
                };
                Some(((*cell)?, first, last))
            }));
        }
    }

    // A cell that covers the middles of two neighbours in some row spans or
    // spills over a column boundary, and would join their bands.
    neighbours.sort_by(|a, b| a.0.total_cmp(&b.0));
    for i in (1..neighbours.len()).rev() {
        neighbours[i - 1].1 = neighbours[i - 1].1.min(neighbours[i].1);
    }
    cells.retain(|(cell, ..)| {
        let next = neighbours.partition_point(|pair| pair.0 < cell.left);
        neighbours.get(next).is_none_or(|pair| pair.1 > cell.right)
    });

    // A band ends where no cell covers the middles on both sides.
    cells.sort_by(|(a, ..), (b, ..)| a.middle().total_cmp(&b.middle()));
    let mut starts: Vec<f32> = cells.iter().map(|(cell, ..)| cell.left).collect();
    for i in (1..starts.len()).rev() {
        starts[i - 1] = starts[i - 1].min(starts[i]);
    }
    let mut bands = Vec::new();
    let mut band_start = 0;
    let mut reach = f32::NEG_INFINITY;
    for (i, (cell, ..)) in cells.iter().enumerate() {
        reach = reach.max(cell.right);
        let continues = cells
            .get(i + 1)
            .is_some_and(|(next, ..)| reach >= next.middle() || starts[i + 1] <= cell.middle());
        if !continues {
            bands.push(describe_band(&cells[band_start..=i], anchor, word_space));
            band_start = i + 1;
        }
    }
    bands
}

fn describe_band(cells: &[(Extent, usize, usize)], anchor: &Anchor, word_space: f32) -> Band {
    let sorted = |edge: fn(Extent) -> f32| {
        let mut edges: Vec<f32> = cells.iter().map(|&(cell, ..)| edge(cell)).collect();
        edges.sort_by(f32::total_cmp);
        edges
    };
    let (lefts, rights) = (sorted(|cell| cell.left), sorted(|cell| cell.right));
    // The middle half decides, so that a few odd cells do not.
    let is_steady =
        |edges: &[f32]| edges[edges.len() * 3 / 4] - edges[edges.len() / 4] <= word_space;
    let (steady_left, steady_right) = (is_steady(&lefts), is_steady(&rights));
    let typical = Extent {
        left: lefts[cells.len() / 2],
        right: rights[cells.len() / 2],
    };

    // The anchor cell the band overlaps, or the two that it stands between or
    // that most of its cells reach.
    let columns = &anchor.columns;
    let mut first = columns
        .iter()
        .rposition(|column| column.is_some_and(|c| c.left + word_space < typical.right))
        .unwrap_or(0);
    let mut last = columns
        .iter()
        .position(|column| column.is_some_and(|c| c.right - word_space > typical.left))
        .unwrap_or(columns.len() - 1);
    // Only a header shows on which side of it the text of its column can end.
    if anchor.is_row && last <= first + 1 {
        if steady_left && !steady_right {
            first = last;
        } else if steady_right && !steady_left {
            last = first;
        }
    }
    for &(_, row_first, row_last) in cells {
        first = first.max(row_first);
        last = last.min(row_last);
    }

    Band {
        typical,
        middle: cells[cells.len() / 2].0.middle(),
        steady_left,
        steady_right,
        cells: cells.len(),
        first,
        last,
    }
}

/// Give each band its own column, in order, so that the most cells have a
/// place. Bands that a best match can do without are dropped; the others keep
/// the columns that the best matches give them.
fn match_bands(mut bands: Vec<Band>, width: usize) -> Vec<Band> {
    let stride = width + 1;
    let size = (bands.len() + 1).saturating_mul(stride);
    if size > MAX_STRUCT_NODES {
        return Vec::new();
    }
    // The most cells placed by the bands before `band` in the columns before
    // `column`, and by those from `band` on in the columns from `column` on.
    let at = |band: usize, column: usize| band * stride + column;
    let mut before = vec![0; size];
    let mut after = vec![0; size];
    for (i, band) in bands.iter().enumerate() {
        for column in 0..width {
            let mut most = before[at(i, column + 1)].max(before[at(i + 1, column)]);
            if (band.first..=band.last).contains(&column) {
                most = most.max(before[at(i, column)] + band.cells);
            }
            before[at(i + 1, column + 1)] = most;
        }
    }
    for (i, band) in bands.iter().enumerate().rev() {
        for column in (0..width).rev() {
            let mut most = after[at(i + 1, column)].max(after[at(i, column + 1)]);
            if (band.first..=band.last).contains(&column) {
                most = most.max(after[at(i + 1, column + 1)] + band.cells);
            }
            after[at(i, column)] = most;
        }
    }

    let most = after[at(0, 0)];
    let mut index = 0;
    bands.retain_mut(|band| {
        let i = index;
        index += 1;
        let is_optional =
            (0..=width).any(|column| before[at(i, column)] + after[at(i + 1, column)] == most);
        let mut columns = (band.first..=band.last).filter(|&column| {
            before[at(i, column)] + band.cells + after[at(i + 1, column + 1)] == most
        });
        let Some(first) = columns.next().filter(|_| !is_optional) else {
            return false;
        };
        let last = columns.next_back().unwrap_or(first);
        (band.first, band.last) = (first, last);
        true
    });
    bands
}

/// Move each cell of a row right as far as the evidence asks, and no further.
/// A lone cell needs an edge in common with its column, as it is often a label
/// set across the table.
fn place_row(row: &TaggedRow, bands: &[Band], width: usize, word_space: f32) -> Option<Vec<usize>> {
    let blanks = width - row.cells.len();
    let is_lone = row.cells.iter().flatten().count() == 1;
    let mut next = 0;
    let cells = row.cells.iter().enumerate();
    cells
        .map(|(i, cell)| {
            let band = cell.and_then(|cell| {
                band_of(cell, bands, word_space)
                    .filter(|band| !is_lone || band.shares_steady_edge(cell, word_space))
            });
            let (first, last) = band.map_or((i, i + blanks), |band| (band.first, band.last));
            let column = first.max(next);
            next = column + 1;
            (column <= last.min(i + blanks)).then_some(column)
        })
        .collect()
}

/// The band a cell lines up with. A cell that covers several belongs to the
/// one at either end that it shares a steady edge with, and spills from there.
fn band_of(cell: Extent, bands: &[Band], word_space: f32) -> Option<&Band> {
    let start = bands.partition_point(|band| band.middle < cell.left);
    let end = bands.partition_point(|band| band.middle <= cell.right);
    if let [band] = &bands[start..end] {
        return Some(band);
    }
    if start < end {
        return [&bands[start], &bands[end - 1]]
            .into_iter()
            .find(|band| band.shares_steady_edge(cell, word_space));
    }
    // No middle is covered: the cell may lie to one side of its band's middle.
    bands[start.saturating_sub(1)..bands.len().min(start + 1)]
        .iter()
        .find(|band| (band.typical.left..=band.typical.right).contains(&cell.middle()))
}
