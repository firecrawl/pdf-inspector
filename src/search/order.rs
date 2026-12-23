//! Local word order: turn a page's text items into indexable text.
//!
//! This replaces layout reconstruction with the little a search index needs:
//! words in the order a reader meets them *locally*, so phrase queries match.
//!
//! 1. Items are grouped by writing direction (upright, 90°, 180°, 270°, or their
//!    own oblique angle) and measured in that direction's frame: `u` along the
//!    line, `v` across it.
//! 2. Items whose bands overlap by half the smaller height share a line. A line
//!    is cut into segments at gaps wider than a column gutter.
//! 3. Each segment joins the block directly above it when it starts within about
//!    a line of it and overlaps it horizontally, so a column reads top to bottom
//!    and side-by-side columns stay apart. Blocks are emitted top to bottom.
//!    There is no global reading order: blocks are not sequenced across
//!    columns, tables are not rebuilt, headings are not classified.
//! 4. Adjacent items join without a space when the gap between them is below the
//!    word-space threshold (a word split across fonts or text objects). A word
//!    hyphenated at a line end is rejoined with the start of the next line.
//! 5. Text is NFKC-normalised (ligatures, full-width forms, compatibility
//!    characters), soft hyphens and zero-width characters are dropped.
//!
//! Output text: words separated by single spaces, lines by `\n`, blocks by a
//! blank line.

use unicode_normalization::UnicodeNormalization;

use super::{is_rtl_char, Item as TextItem, Page};

/// A word with its box (viewport points, top-left origin).
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// OCR confidence; absent for native text.
    pub conf: Option<f32>,
}

/// One page's searchable text.
#[derive(Debug, Clone, Default)]
pub struct PageText {
    pub page: u32,
    pub width: f32,
    pub height: f32,
    pub text: String,
    /// Words in text order, when boxes were requested.
    pub words: Vec<Word>,
    /// Characters that came from OCR (0 for a fully native page).
    pub ocr_chars: usize,
}

/// Column gutters (and table-cell gaps) split a line into segments. Between native
/// runs, any gap wider than GUTTER_EM font sizes is one. Between OCR words it must
/// also be GUTTER_WORD_GAPS times the line's typical word gap (or, on a line with
/// too few gaps to tell, wider than GUTTER_LONE_EM), and always is past GUTTER_HARD_EM.
const GUTTER_EM: f32 = 0.8;
const GUTTER_WORD_GAPS: f32 = 1.5;
const GUTTER_LONE_EM: f32 = 1.5;
const GUTTER_HARD_EM: f32 = 3.0;
/// Gaps above this many font sizes count as word gaps for the typical word gap.
const WORD_GAP_EM: f32 = 0.15;
/// An item joins a line only within this many font sizes of the line's extent.
const LINE_REACH_EM: f32 = 8.0;
/// A segment continues the block above it when the vertical gap is at most this many
/// line heights.
const BLOCK_GAP_LINES: f32 = 0.9;
/// ...and their horizontal extents overlap by at least this share of the narrower one.
const BLOCK_MIN_OVERLAP: f32 = 0.2;
/// Space rule (same as the grid projection it replaces): a gap above
/// max(min(height * 0.15, median advance * 0.30), 0.3pt) is a word space.
const SPACE_HEIGHT_RATIO: f32 = 0.15;
const SPACE_ADV_RATIO: f32 = 0.30;
const SPACE_MIN: f32 = 0.3;

/// An item measured in its direction's frame.
struct Frag<'a> {
    item: &'a TextItem,
    u0: f32,
    u1: f32,
    v0: f32,
    v1: f32,
    /// Font size, or the across-line extent when the font size is unknown.
    em: f32,
}

impl Frag<'_> {
    fn h(&self) -> f32 {
        self.v1 - self.v0
    }
    fn vc(&self) -> f32 {
        (self.v0 + self.v1) * 0.5
    }
}

/// A run of frags on one line with no gutter inside it.
struct Seg {
    /// The line (chain) it was cut from.
    line: usize,
    frags: Vec<usize>,
    u0: f32,
    u1: f32,
    v0: f32,
    v1: f32,
    em: f32,
}

/// Direction bucket of a rotation in degrees: the nearest quarter turn when within
/// 3°, else the angle rounded to a degree (each oblique angle reads on its own).
fn direction_key(rotation: f32) -> i32 {
    let r = rotation.rem_euclid(360.0);
    let q = (r / 90.0).round();
    if (r - q * 90.0).abs() <= 3.0 {
        ((q as i32) % 4) * 90
    } else {
        r.round() as i32 % 360
    }
}

fn frag<'a>(item: &'a TextItem, key: i32) -> Frag<'a> {
    let (cx, cy) = (item.x + item.width * 0.5, item.y + item.height * 0.5);
    let theta = (key as f32).to_radians();
    // Reading direction in viewport space (y down; rotations turn clockwise, so 90°
    // reads top to bottom), and the direction lines advance in.
    let (dx, dy) = (theta.cos(), theta.sin());
    let (nx, ny) = (-dy, dx);
    let u = cx * dx + cy * dy;
    let v = cx * nx + cy * ny;
    let (along, across) = match key {
        0 | 180 => (item.width, item.height),
        90 | 270 => (item.height, item.width),
        _ => {
            // An oblique item's box is axis-aligned around the rotated run: its
            // diagonal is the run's length, its font size the line's height.
            let fs = item.font_size.unwrap_or(item.height.min(item.width));
            ((item.width.hypot(item.height) - fs).max(fs), fs)
        }
    };
    let em = item
        .font_size
        .filter(|f| *f > 0.0)
        .unwrap_or(across)
        .min(across.max(1.0) * 1.5);
    Frag {
        item,
        u0: u - along * 0.5,
        u1: u + along * 0.5,
        v0: v - across * 0.5,
        v1: v + across * 0.5,
        em,
    }
}

/// Group frags into lines, each in reading order along the line. Every frag links
/// to its nearest successor along the line that shares its band (vertical overlap
/// of at least half the shorter of the two) within LINE_REACH_EM; a frag claimed by
/// several keeps the best aligned one; the chains are the lines. Chaining follows a
/// skewed scan's sloping baselines and never joins words on far sides of a page.
fn lines(frags: &[Frag]) -> Vec<Vec<usize>> {
    let n = frags.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| frags[a].vc().total_cmp(&frags[b].vc()));
    let max_h = frags.iter().map(Frag::h).fold(0.0f32, f32::max);
    let uc = |f: &Frag| (f.u0 + f.u1) * 0.5;
    // next[i] = (j, alignment) for i's chosen successor
    let mut next: Vec<Option<(usize, f32)>> = vec![None; n];
    for (pos, &i) in order.iter().enumerate() {
        let f = &frags[i];
        let window = (f.h() + max_h) * 0.5;
        let reach = LINE_REACH_EM * f.em;
        let mut best: Option<(usize, f32, f32)> = None; // (j, distance along, alignment)
        let mut consider = |j: usize| {
            let g = &frags[j];
            if uc(g) <= uc(f) || g.u0 < f.u0 {
                return;
            }
            let overlap = f.v1.min(g.v1) - f.v0.max(g.v0);
            let short = f.h().min(g.h()).max(1e-3);
            if overlap < 0.5 * short || g.u0 - f.u1 > reach.max(LINE_REACH_EM * g.em) {
                return;
            }
            let along = g.u0 - f.u0;
            let align = overlap / short;
            if best.is_none_or(|(_, a, _)| along < a) {
                best = Some((j, along, align));
            }
        };
        for &j in order[pos + 1..].iter() {
            if frags[j].vc() - f.vc() > window {
                break;
            }
            consider(j);
        }
        for &j in order[..pos].iter().rev() {
            if f.vc() - frags[j].vc() > window {
                break;
            }
            consider(j);
        }
        next[i] = best.map(|(j, _, align)| (j, align));
    }
    // A frag claimed as successor by several keeps the best aligned claimant.
    let mut prev: Vec<Option<(usize, f32)>> = vec![None; n];
    for (i, link) in next.iter().enumerate() {
        if let Some((j, align)) = *link {
            if prev[j].is_none_or(|(_, a)| align > a) {
                prev[j] = Some((i, align));
            }
        }
    }
    let mut out = Vec::new();
    for &head in &order {
        if prev[head].is_some() {
            continue;
        }
        let mut line = vec![head];
        let mut cur = head;
        while let Some((j, _)) = next[cur] {
            if prev[j].map(|(p, _)| p) != Some(cur) {
                break;
            }
            line.push(j);
            cur = j;
        }
        out.push(line);
    }
    out
}

/// Cut a line into segments at gutters.
fn segments(frags: &[Frag], line_id: usize, line: &[usize], out: &mut Vec<Seg>) {
    let word_gap = typical_word_gap(frags, line);
    let mut cur: Option<Seg> = None;
    for &i in line {
        let f = &frags[i];
        if let Some(s) = cur.as_mut() {
            let gap = f.u0 - s.u1;
            let em = s.em.max(f.em);
            let last = frags[*s.frags.last().unwrap()].item;
            // OCR *words* (an engine that reads words, as Tesseract does); line
            // spans of an engine that reads lines carry their spaces like runs
            let ocr_word = |t: &TextItem| {
                t.confidence.is_some() && !t.text.trim().contains(char::is_whitespace)
            };
            let ocr_pair = ocr_word(f.item) && ocr_word(last);
            let laid_out = f.item.spaced_by_layout && last.spaced_by_layout;
            let gutter = if laid_out && word_gap > 0.0 {
                // native words placed apart (no space characters): as with OCR,
                // a gutter stands out from the line's own word spacing
                gap > GUTTER_HARD_EM * em
                    || (gap > GUTTER_EM * em && gap > GUTTER_WORD_GAPS * word_gap)
            } else if !ocr_pair {
                // native runs carry their own spaces: a gap between them wider than
                // a space can be is a gutter
                gap > GUTTER_EM * em
            } else if word_gap > 0.0 {
                // OCR words: justified and typewritten scans space words widely
                // and evenly; a gutter stands out from the line's own spacing
                gap > GUTTER_HARD_EM * em
                    || (gap > GUTTER_EM * em && gap > GUTTER_WORD_GAPS * word_gap)
            } else {
                // too few OCR word gaps to compare against (tight glyph boxes make
                // the em look small, too)
                gap > GUTTER_LONE_EM * em
            };
            if !gutter {
                s.frags.push(i);
                s.u1 = s.u1.max(f.u1);
                s.v0 = s.v0.min(f.v0);
                s.v1 = s.v1.max(f.v1);
                s.em = s.em.max(f.em);
                continue;
            }
            out.push(cur.take().unwrap());
        }
        cur = Some(Seg {
            line: line_id,
            frags: vec![i],
            u0: f.u0,
            u1: f.u1,
            v0: f.v0,
            v1: f.v1,
            em: f.em,
        });
    }
    out.extend(cur);
}

/// The lower median of the gaps between a line's OCR words, or 0 when it has fewer
/// than two (too few to tell word spacing from a gutter).
fn typical_word_gap(frags: &[Frag], line: &[usize]) -> f32 {
    let mut gaps: Vec<f32> = line
        .windows(2)
        .filter_map(|w| {
            let (a, b) = (&frags[w[0]], &frags[w[1]]);
            let gap = b.u0 - a.u1;
            let word = |t: &TextItem| !t.text.trim().contains(char::is_whitespace);
            let ocr = a.item.confidence.is_some()
                && b.item.confidence.is_some()
                && word(a.item)
                && word(b.item);
            let laid_out = a.item.spaced_by_layout && b.item.spaced_by_layout;
            ((ocr || laid_out) && gap > WORD_GAP_EM * a.em.max(b.em)).then_some(gap)
        })
        .collect();
    // OCR words: two gaps tell; native words need three (with only two, both may
    // be gutters of a three-column line)
    let ocr_line = line.iter().all(|&i| frags[i].item.confidence.is_some());
    if gaps.len() < if ocr_line { 2 } else { 3 } {
        return 0.0;
    }
    gaps.sort_by(f32::total_cmp);
    gaps[(gaps.len() - 1) / 2]
}

/// Rejoin a line whose pieces each stand alone (one-segment blocks sharing a band):
/// a running header or footer, a date line, a caption cut by wide gaps. Their pieces
/// belong together for phrase search; pieces of multi-line columns stay apart.
/// Returns the blocks, each flagged when it is such a rejoined line.
fn join_lone_lines(segs: &[Seg], blocks: Vec<Vec<usize>>) -> Vec<(Vec<usize>, bool)> {
    let mut lone: Vec<usize> = (0..blocks.len())
        .filter(|&b| blocks[b].len() == 1)
        .collect();
    lone.sort_by(|&a, &b| {
        let (sa, sb) = (&segs[blocks[a][0]], &segs[blocks[b][0]]);
        (sa.v0 + sa.v1).total_cmp(&(sb.v0 + sb.v1))
    });
    // target[b]: the block that block b joins (itself when none)
    let mut target: Vec<usize> = (0..blocks.len()).collect();
    let mut bands: Vec<(f32, f32, usize)> = Vec::new(); // (top, bottom, first block)
    for &b in &lone {
        let sg = &segs[blocks[b][0]];
        let h = sg.v1 - sg.v0;
        let hit = bands
            .iter()
            .rev()
            .take(4)
            .find(|(t, bt, _)| sg.v1.min(*bt) - sg.v0.max(*t) >= 0.5 * h.min(bt - t));
        match hit {
            Some(&(_, _, first)) => target[b] = first,
            None => bands.push((sg.v0, sg.v1, b)),
        }
    }
    let mut out: Vec<(Vec<usize>, bool)> = vec![(Vec::new(), false); blocks.len()];
    for (b, block) in blocks.into_iter().enumerate() {
        let t = target[b];
        out[t].0.extend(block);
        if t != b {
            out[t].1 = true;
        }
    }
    out.retain(|(b, _)| !b.is_empty());
    for (b, joined) in &mut out {
        if *joined {
            b.sort_by(|&x, &y| segs[x].u0.total_cmp(&segs[y].u0));
        }
    }
    out
}

/// Chain segments into blocks: each segment continues the block whose last segment
/// sits directly above it. Returns blocks (segment indices in reading order) sorted
/// by where they start.
fn blocks(segs: &[Seg]) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = (0..segs.len()).collect();
    order.sort_by(|&a, &b| {
        segs[a]
            .v0
            .total_cmp(&segs[b].v0)
            .then(segs[a].u0.total_cmp(&segs[b].u0))
    });
    let mut blocks: Vec<Vec<usize>> = Vec::new();
    let mut active: Vec<usize> = Vec::new();
    for s in order {
        let seg = &segs[s];
        let reach = BLOCK_GAP_LINES * (seg.v1 - seg.v0).max(seg.em);
        active.retain(|&b| segs[*blocks[b].last().unwrap()].v1 + 4.0 * reach >= seg.v0);
        let mut best: Option<(usize, f32)> = None;
        for &b in &active {
            let last = &segs[*blocks[b].last().unwrap()];
            let below = seg.v0 - last.v1;
            if seg.v0 <= (last.v0 + last.v1) * 0.5 || below > reach {
                continue;
            }
            let overlap = seg.u1.min(last.u1) - seg.u0.max(last.u0);
            let narrower = (seg.u1 - seg.u0).min(last.u1 - last.u0).max(1e-3);
            if overlap >= BLOCK_MIN_OVERLAP * narrower && best.is_none_or(|(_, o)| overlap > o) {
                best = Some((b, overlap));
            }
        }
        match best {
            Some((b, _)) => blocks[b].push(s),
            None => {
                blocks.push(vec![s]);
                active.push(blocks.len() - 1);
            }
        }
    }
    blocks
}

/// The word-space threshold for a segment (see [`SPACE_HEIGHT_RATIO`]).
fn space_threshold(frags: &[Frag], seg: &Seg) -> f32 {
    let mut advs: Vec<f32> = seg
        .frags
        .iter()
        .filter_map(|&i| {
            let f = &frags[i];
            let n = f.item.text.chars().filter(|c| !c.is_whitespace()).count();
            (n > 0 && f.u1 > f.u0).then(|| (f.u1 - f.u0) / n as f32)
        })
        .collect();
    let adv = if advs.is_empty() {
        f32::INFINITY
    } else {
        let mid = advs.len() / 2;
        *advs.select_nth_unstable_by(mid, f32::total_cmp).1 * SPACE_ADV_RATIO
    };
    ((seg.v1 - seg.v0) * SPACE_HEIGHT_RATIO)
        .min(adv)
        .max(SPACE_MIN)
}

/// Whether a run of mostly right-to-left letters, read right to left.
fn is_rtl(frags: &[Frag], seg: &Seg) -> bool {
    let (mut rtl, mut ltr) = (0usize, 0usize);
    for &i in &seg.frags {
        for c in frags[i].item.text.chars() {
            if is_rtl_char(c) {
                rtl += 1;
            } else if c.is_alphabetic() {
                ltr += 1;
            }
        }
    }
    rtl > ltr
}

/// Writes normalised text and (optionally) word boxes for a page.
struct Writer {
    text: String,
    words: Option<Vec<Word>>,
    /// Byte offset in `text` where the current word started, if one is open.
    word_start: Option<usize>,
    /// Box of the open word.
    word_box: Option<(f32, f32, f32, f32, Option<f32>)>,
    /// The last line of the current block ended in a hyphen that may be a line break
    /// inside a word: the hyphen's byte offset.
    pending_hyphen: Option<usize>,
    /// The open word was rejoined across a line break: its box stays the first line's.
    box_frozen: bool,
    ocr_chars: usize,
}

impl Writer {
    fn new(boxes: bool) -> Self {
        Self {
            text: String::new(),
            words: boxes.then(Vec::new),
            word_start: None,
            word_box: None,
            pending_hyphen: None,
            box_frozen: false,
            ocr_chars: 0,
        }
    }

    fn close_word(&mut self) {
        let start = self.word_start.take();
        let word_box = self.word_box.take();
        if let (Some(start), Some(words), Some((x, y, w, h, conf))) =
            (start, self.words.as_mut(), word_box)
        {
            if start < self.text.len() {
                words.push(Word {
                    text: self.text[start..].to_string(),
                    x,
                    y,
                    w,
                    h,
                    conf,
                });
            }
        }
        self.word_box = None;
        self.box_frozen = false;
    }

    /// Separator between words (" "), lines ("\n") or blocks ("\n\n"): closes the
    /// open word; the strongest separator wins. Nothing at the start of a page.
    fn sep(&mut self, s: &str) {
        self.close_word();
        if self.text.is_empty() {
            return;
        }
        let strength = |t: &str| match t {
            _ if t.ends_with("\n\n") => 3,
            _ if t.ends_with('\n') => 2,
            _ if t.ends_with(' ') => 1,
            _ => 0,
        };
        if strength(s) > strength(&self.text) {
            let keep = self.text.trim_end_matches([' ', '\n']).len();
            self.text.truncate(keep);
            self.text.push_str(s);
        }
    }

    fn push_char(&mut self, c: char) {
        match c {
            // soft hyphen, zero-width space / joiners, BOM, word joiner
            '\u{00AD}' | '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}' => {}
            c if c.is_whitespace() => self.sep(" "),
            c if c.is_control() => {}
            c => {
                if self.word_start.is_none() {
                    self.word_start = Some(self.text.len());
                }
                self.text.push(c);
            }
        }
    }

    /// Append `s` (one item's text, or part of it), normalised.
    fn push_str(&mut self, s: &str) {
        if s.is_ascii() {
            for c in s.chars() {
                self.push_char(c);
            }
        } else {
            for c in s.nfkc() {
                self.push_char(c);
            }
        }
    }

    /// Extend the open word's box (or open one).
    fn add_box(&mut self, x: f32, y: f32, w: f32, h: f32, conf: Option<f32>) {
        if self.words.is_none() || self.box_frozen {
            return;
        }
        self.word_box = Some(match self.word_box {
            None => (x, y, w, h, conf),
            Some((x0, y0, w0, h0, c0)) => {
                let (x1, y1) = (x0.min(x), y0.min(y));
                let (x2, y2) = ((x0 + w0).max(x + w), (y0 + h0).max(y + h));
                (x1, y1, x2 - x1, y2 - y1, c0.or(conf))
            }
        });
    }

    /// Write one item. Words take the item's word boxes when it has them, else an
    /// even share of the item's box by character count.
    fn item(&mut self, item: &TextItem) {
        let before = self.text.len();
        if self.words.is_none() {
            self.push_str(&item.text);
        } else if !item.words.is_empty() {
            for (k, w) in item.words.iter().enumerate() {
                if k > 0 {
                    self.sep(" ");
                }
                self.push_str(&w.text);
                self.add_box(
                    w.x,
                    w.y,
                    w.width,
                    w.height,
                    w.confidence.or(item.confidence),
                );
            }
            if item.text.ends_with(char::is_whitespace) {
                self.sep(" ");
            }
        } else {
            let n = item.text.chars().count().max(1) as f32;
            // a quarter-turned run: 90° reads down its box, 270° up it
            let vertical = match direction_key(item.rotation) {
                90 => Some(true),
                270 => Some(false),
                _ => None,
            };
            let mut pos = 0usize;
            for piece in item.text.split_inclusive(char::is_whitespace) {
                let len = piece.chars().count();
                let word_len = piece.trim_end().chars().count();
                if word_len > 0 {
                    let (a, b) = (pos as f32 / n, (pos + word_len) as f32 / n);
                    if let Some(down) = vertical {
                        let (y0, y1) = if down {
                            (item.y + item.height * a, item.y + item.height * b)
                        } else {
                            (
                                item.y + item.height * (1.0 - b),
                                item.y + item.height * (1.0 - a),
                            )
                        };
                        self.push_str(piece.trim_end());
                        self.add_box(item.x, y0, item.width, y1 - y0, item.confidence);
                    } else {
                        self.push_str(piece.trim_end());
                        self.add_box(
                            item.x + item.width * a,
                            item.y,
                            item.width * (b - a),
                            item.height,
                            item.confidence,
                        );
                    }
                }
                if word_len < len {
                    self.sep(" ");
                }
                pos += len;
            }
        }
        if item.confidence.is_some() {
            self.ocr_chars += self.text.len().saturating_sub(before);
        }
    }

    /// End of a line inside a block: remember a trailing hyphen that may split a word.
    fn end_line(&mut self) {
        let t = self.text.trim_end_matches(' ');
        let mut cs = t.chars().rev();
        let hyphen = matches!(cs.next(), Some('-' | '\u{2010}'));
        let letter_before = cs.next().is_some_and(char::is_alphabetic);
        if !(hyphen && letter_before) {
            self.sep("\n");
            return;
        }
        let keep = t.len();
        if self.word_start.is_none() {
            // the hyphenated word was already closed by a trailing space: reopen it
            self.text.truncate(keep);
            match self.words.as_mut().and_then(Vec::pop) {
                Some(w) => {
                    self.word_start = Some(keep - w.text.len());
                    self.word_box = Some((w.x, w.y, w.w, w.h, w.conf));
                }
                None => {
                    let start = self.text[..keep]
                        .rfind(char::is_whitespace)
                        .map_or(0, |i| i + 1);
                    self.word_start = Some(start);
                }
            }
        }
        self.pending_hyphen = Some(keep - 1);
    }

    /// Start of the next line in the same block: rejoin a hyphenated word when the
    /// line opens with a lowercase letter, else break the line as usual.
    fn start_line(&mut self, first: Option<char>) {
        if let Some(pos) = self.pending_hyphen.take() {
            if first.is_some_and(char::is_lowercase) {
                // the word continues: drop the hyphen, keep the first fragment's box
                self.text.truncate(pos);
                self.box_frozen = true;
                return;
            }
            self.sep("\n");
        }
    }

    fn end_block(&mut self) {
        self.pending_hyphen = None;
        self.sep("\n\n");
    }

    fn finish(mut self) -> (String, Vec<Word>, usize) {
        self.close_word();
        while self.text.ends_with(['\n', ' ']) {
            self.text.pop();
        }
        (self.text, self.words.unwrap_or_default(), self.ocr_chars)
    }
}

/// First character of an item's text after normalisation-irrelevant whitespace.
fn first_char(item: &TextItem) -> Option<char> {
    item.text.trim_start().chars().next()
}

/// Order one page's items into searchable text.
pub fn page_text(page: &Page, boxes: bool) -> PageText {
    let mut writer = Writer::new(boxes);
    // Bucket by direction; upright first, then the rest by size.
    let mut buckets: Vec<(i32, Vec<&TextItem>)> = Vec::new();
    for item in &page.text_items {
        if item.text.trim().is_empty() {
            continue;
        }
        let key = direction_key(item.rotation);
        match buckets.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => v.push(item),
            None => buckets.push((key, vec![item])),
        }
    }
    buckets.sort_by_key(|(k, v)| (*k != 0, std::cmp::Reverse(v.len())));
    for (key, items) in &buckets {
        let frags: Vec<Frag> = items.iter().map(|it| frag(it, *key)).collect();
        let mut segs = Vec::new();
        for (id, line) in lines(&frags).iter().enumerate() {
            segments(&frags, id, line, &mut segs);
        }
        for (block, one_line) in join_lone_lines(&segs, blocks(&segs)) {
            for (k, &s) in block.iter().enumerate() {
                let seg = &segs[s];
                let mut members = seg.frags.clone();
                if is_rtl(&frags, seg) {
                    members.reverse();
                }
                if k > 0 && (one_line || segs[block[k - 1]].line == seg.line) {
                    writer.sep(" ");
                } else if k > 0 {
                    writer.start_line(first_char(frags[members[0]].item));
                }
                let thresh = space_threshold(&frags, seg);
                let mut prev: Option<&Frag> = None;
                for &i in &members {
                    let f = &frags[i];
                    if let Some(p) = prev {
                        let gap = if f.u0 >= p.u0 {
                            f.u0 - p.u1
                        } else {
                            p.u0 - f.u1
                        };
                        // OCR items are whole words: never glue two of them, whatever
                        // their (often overlapping) boxes say.
                        let ocr_pair = p.item.confidence.is_some() && f.item.confidence.is_some();
                        if gap > thresh || p.item.followed_by_space || ocr_pair {
                            writer.sep(" ");
                        }
                    }
                    writer.item(f.item);
                    prev = Some(f);
                }
                if k + 1 < block.len() && !one_line && segs[block[k + 1]].line != seg.line {
                    writer.end_line();
                }
            }
            writer.end_block();
        }
    }
    let (text, words, ocr_chars) = writer.finish();
    PageText {
        page: page.page_number as u32,
        width: page.page_width,
        height: page.page_height,
        text,
        words,
        ocr_chars,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str, x: f32, y: f32, w: f32, h: f32) -> TextItem {
        TextItem {
            text: text.into(),
            x,
            y,
            width: w,
            height: h,
            font_size: Some(h),
            ..Default::default()
        }
    }

    fn page(items: Vec<TextItem>) -> Page {
        Page {
            page_number: 1,
            page_width: 600.0,
            page_height: 800.0,
            text_items: items,
            ..Default::default()
        }
    }

    #[test]
    fn wide_even_word_spacing_is_not_a_gutter() {
        // justified OCR line, 10px glyph boxes, ~1em between every word: one segment
        let ocr = |t: &str, x: f32, y: f32| TextItem {
            confidence: Some(0.9),
            ..item(t, x, y, 30.0, 10.0)
        };
        let words = ["those", "interested", "in", "geochemical", "processes"];
        let mut items = Vec::new();
        let mut x = 100.0;
        for w in words {
            items.push(ocr(w, x, 100.0));
            x += 30.0 + 10.5 + (w.len() % 2) as f32;
        }
        items.push(ocr("next", 100.0, 112.0));
        // a second column a gutter to the right
        items.push(ocr("Problems", x + 30.0, 100.0));
        items.push(ocr("arise", x + 30.0, 112.0));
        let text = page_text(&page(items), false).text;
        assert_eq!(
            text,
            "those interested in geochemical processes\nnext\n\nProblems\narise"
        );
    }

    #[test]
    fn a_lone_line_cut_by_gutters_stays_one_line() {
        // a running header: title far left, page number far right
        let p = page(vec![
            item("Results and Lessons Learned", 100.0, 40.0, 150.0, 10.0),
            item("14", 500.0, 40.0, 10.0, 10.0),
            item("body text", 100.0, 100.0, 60.0, 10.0),
        ]);
        assert_eq!(
            page_text(&p, false).text,
            "Results and Lessons Learned 14\n\nbody text"
        );
    }

    #[test]
    fn native_runs_split_at_a_one_em_gutter() {
        // three columns of native runs (their spaces inside), 10pt, 1em gutters
        let p = page(vec![
            item("left run", 100.0, 100.0, 80.0, 10.0),
            item("middle run", 190.0, 100.0, 80.0, 10.0),
            item("right run", 280.0, 100.0, 80.0, 10.0),
            item("left two", 100.0, 112.0, 80.0, 10.0),
            item("middle two", 190.0, 112.0, 80.0, 10.0),
            item("right two", 280.0, 112.0, 80.0, 10.0),
        ]);
        assert_eq!(
            page_text(&p, false).text,
            "left run\nleft two\n\nmiddle run\nmiddle two\n\nright run\nright two"
        );
    }

    #[test]
    fn joins_a_line_and_splits_words_on_gaps() {
        let p = page(vec![
            item("world", 153.0, 100.0, 50.0, 10.0),
            item("hello", 100.0, 100.0, 50.0, 10.0),
            item("ly", 203.1, 100.0, 20.0, 10.0),
        ]);
        assert_eq!(page_text(&p, false).text, "hello worldly");
    }

    #[test]
    fn keeps_columns_apart() {
        let p = page(vec![
            item("left one", 50.0, 100.0, 200.0, 10.0),
            item("right one", 320.0, 100.0, 200.0, 10.0),
            item("left two", 50.0, 112.0, 200.0, 10.0),
            item("right two", 320.0, 112.0, 200.0, 10.0),
        ]);
        assert_eq!(
            page_text(&p, false).text,
            "left one\nleft two\n\nright one\nright two"
        );
    }

    #[test]
    fn rejoins_line_end_hyphenation() {
        let p = page(vec![
            item("an infor-", 50.0, 100.0, 200.0, 10.0),
            item("mation system", 50.0, 112.0, 200.0, 10.0),
            item("Well-", 50.0, 124.0, 200.0, 10.0),
            item("Known", 50.0, 136.0, 200.0, 10.0),
        ]);
        assert_eq!(
            page_text(&p, false).text,
            "an information system\nWell-\nKnown"
        );
    }

    #[test]
    fn normalises_ligatures_and_drops_soft_hyphens() {
        let p = page(vec![item(
            "ﬁnal of\u{00AD}fice ＡＢＣ",
            50.0,
            100.0,
            200.0,
            10.0,
        )]);
        assert_eq!(page_text(&p, false).text, "final office ABC");
    }

    #[test]
    fn reads_vertical_text_as_its_own_line() {
        let mut up = item("vertical label", 20.0, 300.0, 10.0, 120.0);
        up.rotation = 90.0;
        up.font_size = Some(10.0);
        let p = page(vec![item("body text", 100.0, 100.0, 200.0, 10.0), up]);
        assert_eq!(page_text(&p, false).text, "body text\n\nvertical label");
    }

    #[test]
    fn quarter_turned_pieces_read_in_their_direction() {
        // 90° reads top to bottom, 270° bottom to top (clockwise rotations, y down)
        let turned = |t: &str, x: f32, y: f32, h: f32, rot: f32| {
            let mut i = item(t, x, y, 10.0, h);
            i.rotation = rot;
            i.font_size = Some(10.0);
            i
        };
        let down = page(vec![
            turned("on July 5", 560.0, 420.0, 60.0, 90.0),
            turned("Downloaded from", 560.0, 240.0, 80.0, 90.0),
            turned("jb.asm.org", 560.0, 330.0, 60.0, 90.0),
        ]);
        assert_eq!(
            page_text(&down, false).text,
            "Downloaded from jb.asm.org on July 5"
        );
        let up = page(vec![
            turned("second", 20.0, 200.0, 40.0, 270.0),
            turned("first", 20.0, 250.0, 30.0, 270.0),
        ]);
        assert_eq!(page_text(&up, false).text, "first second");
    }

    #[test]
    fn word_boxes_follow_text() {
        let p = page(vec![item("ab cd", 100.0, 100.0, 50.0, 10.0)]);
        let t = page_text(&p, true);
        assert_eq!(
            t.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(),
            ["ab", "cd"]
        );
        assert!((t.words[1].x - 130.0).abs() < 0.01);
    }
}
