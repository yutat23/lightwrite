//! UI-independent line layout, cell walking, wrapping (with word-wrap and kinsoku hanging),
//! and per-scalar cell-width cache table.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::unicode_tables;

/// Upper bound on tab width in characters to prevent overflow in cell arithmetic.
pub const MAX_TAB_WIDTH: usize = 4096;

/// Upper bound on the space advance, including fonts with 16,384 design units per em.
pub const MAX_ASCII_WIDTH: usize = 16384;

static NEXT_WIDTH_REVISION: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_width_revision() -> u64 {
    NEXT_WIDTH_REVISION.fetch_add(1, Ordering::Relaxed)
}

const ONES: u64 = 0x0101_0101_0101_0101;
const HIGHS: u64 = 0x8080_8080_8080_8080;

#[inline]
fn zero_bytes(x: u64) -> u64 {
    x.wrapping_sub(ONES) & !x & HIGHS
}

/// Decodes one UTF-8 scalar at `i`. Invalid bytes decode as U+FFFD with length 1.
#[inline]
pub fn decode_utf8(bytes: &[u8], i: usize) -> (u32, usize) {
    let n = bytes.len();
    let b0 = bytes[i] as u32;
    if b0 < 0x80 {
        return (b0, 1);
    }
    if b0 < 0xE0 {
        if i + 1 < n && b0 >= 0xC2 {
            return (((b0 & 0x1F) << 6) | (bytes[i + 1] as u32 & 0x3F), 2);
        }
    } else if b0 < 0xF0 {
        if i + 2 < n {
            return (
                ((b0 & 0x0F) << 12)
                    | ((bytes[i + 1] as u32 & 0x3F) << 6)
                    | (bytes[i + 2] as u32 & 0x3F),
                3,
            );
        }
    } else if i + 3 < n {
        return (
            ((b0 & 0x07) << 18)
                | ((bytes[i + 1] as u32 & 0x3F) << 12)
                | ((bytes[i + 2] as u32 & 0x3F) << 6)
                | (bytes[i + 3] as u32 & 0x3F),
            4,
        );
    }
    (0xFFFD, 1)
}

/// True if the scalar at `i` directly follows a ZERO WIDTH JOINER (U+200D = E2 80 8D).
#[inline]
fn follows_zwj(bytes: &[u8], i: usize) -> bool {
    i >= 3 && bytes[i - 1] == 0x8D && bytes[i - 2] == 0x80 && bytes[i - 3] == 0xE2
}

/// Explicit zero-width ranges in addition to Unicode General Category Mn / Me.
const ZERO_WIDTH_EXTRA_RANGES: &[(u32, u32)] = &[
    (0x1160, 0x11FF),
    (0x200B, 0x200F),
    (0x202A, 0x202E),
    (0x2060, 0x2064),
    (0xFE00, 0xFE0F),
    (0x1F3FB, 0x1F3FF),
    (0xE0100, 0xE01EF),
];

/// East Asian Wide / full-width / emoji ranges matching Swift `CharWidth.isWide`.
const WIDE_RANGES: &[(u32, u32)] = &[
    (0x1100, 0x115F),
    (0x2E80, 0x303E),
    (0x3041, 0x33FF),
    (0x3400, 0x4DBF),
    (0x4E00, 0x9FFF),
    (0xA000, 0xA4CF),
    (0xAC00, 0xD7A3),
    (0xF900, 0xFAFF),
    (0xFE30, 0xFE4F),
    (0xFF00, 0xFF60),
    (0xFFE0, 0xFFE6),
    (0x1F300, 0x1F64F),
    (0x1F680, 0x1F6FF),
    (0x1F900, 0x1FAFF),
    (0x20000, 0x2FFFD),
    (0x30000, 0x3FFFD),
];

/// Display width rules in grid cells (half-width = 1, full-width = 2).
pub struct CharWidth;

impl CharWidth {
    /// Unicode-based default (East Asian Width approximation).
    #[inline]
    pub fn cells(v: u32) -> usize {
        if v < 0x300 {
            return 1;
        }
        if Self::is_zero_width(v) {
            return 0;
        }
        if Self::is_wide(v) {
            return 2;
        }
        1
    }

    #[inline]
    pub fn is_zero_width(v: u32) -> bool {
        if v < 0x300 {
            return false;
        }
        match v {
            0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0xFE00..=0xFE0F
            | 0xE0100..=0xE01EF
            | 0x1160..=0x11FF
            | 0x1F3FB..=0x1F3FF => true,
            _ => unicode_tables::is_mn_or_me(v),
        }
    }

    #[inline]
    pub fn is_wide(v: u32) -> bool {
        matches!(
            v,
            0x1100..=0x115F
                | 0x2E80..=0x303E
                | 0x3041..=0x33FF
                | 0x3400..=0x4DBF
                | 0x4E00..=0x9FFF
                | 0xA000..=0xA4CF
                | 0xAC00..=0xD7A3
                | 0xF900..=0xFAFF
                | 0xFE30..=0xFE4F
                | 0xFF00..=0xFF60
                | 0xFFE0..=0xFFE6
                | 0x1F300..=0x1F64F
                | 0x1F680..=0x1F6FF
                | 0x1F900..=0x1FAFF
                | 0x20000..=0x2FFFD
                | 0x30000..=0x3FFFD
        )
    }
}

/// Parameters controlling tab expansion, cell unit, and line wrapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayoutParams {
    /// Tab width in characters (clamped to `1..=MAX_TAB_WIDTH`).
    pub tab_width: usize,
    /// Wrap width in cells (clamped to >= 8), or `None` for no wrapping.
    pub wrap_columns: Option<usize>,
    /// Width of a space. Also the width of every printable ASCII character on a fixed grid.
    pub ascii_width: usize,
    /// Use measured advances for printable ASCII as well as non-ASCII characters.
    pub proportional: bool,
}

impl LayoutParams {
    pub fn new(tab_width: usize, wrap_columns: Option<usize>, ascii_width: usize) -> Self {
        Self {
            tab_width: tab_width.clamp(1, MAX_TAB_WIDTH),
            wrap_columns: wrap_columns.map(|w| w.max(8)),
            ascii_width: ascii_width.clamp(1, MAX_ASCII_WIDTH),
            proportional: false,
        }
    }

    pub fn with_proportional(mut self, proportional: bool) -> Self {
        self.proportional = proportional;
        self
    }

    /// Returns a normalized copy with `tab_width`, `ascii_width`, and `wrap_columns` clamped.
    #[inline]
    pub fn normalized(self) -> Self {
        Self::new(self.tab_width, self.wrap_columns, self.ascii_width).with_proportional(self.proportional)
    }

    #[inline]
    fn effective_unit_and_tab(self) -> (usize, usize) {
        let unit = self.ascii_width.clamp(1, MAX_ASCII_WIDTH);
        let tab = self.tab_width.clamp(1, MAX_TAB_WIDTH).saturating_mul(unit);
        (unit, tab)
    }
}

/// Keep tab stops, wrap counting, checkpoints and hit testing on exactly the same grid.
#[inline]
fn ascii_advance(b: u8, cell: usize, unit: usize, tab: usize, proportional: bool, mut width: impl FnMut(u32) -> usize) -> usize {
    if b == b'\t' {
        tab - cell % tab
    } else if proportional && (b'!'..=b'~').contains(&b) {
        width(b as u32)
    } else {
        unit
    }
}

impl Default for LayoutParams {
    fn default() -> Self {
        Self::new(4, None, 1)
    }
}

/// A (byte, cell) position relative to the start of a logical line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Mark {
    /// Byte offset relative to line start.
    pub byte: usize,
    /// Absolute cell offset from line start.
    pub cell: usize,
}

impl Mark {
    #[inline]
    pub const fn new(byte: usize, cell: usize) -> Self {
        Self { byte, cell }
    }
}

#[inline]
fn is_word_char(v: u32) -> bool {
    matches!(v, 0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A | 0x5F | 0xC0..=0x2FF)
}

#[inline]
fn previous_utf8_boundary(bytes: &[u8], i: usize) -> usize {
    let mut j = i.saturating_sub(1);
    while j > 0 && bytes[j] & 0xC0 == 0x80 {
        j -= 1;
    }
    j
}

/// Visual structure of one logical line: wrapped rows and cell checkpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineLayout {
    /// Start of each visual row (at least one).
    rows: Vec<Mark>,
    /// Sparse (byte, cell) checkpoints for long lines, sorted, starting with (0, 0).
    checkpoints: Vec<Mark>,
    byte_length: usize,
    total_cells: usize,
}

impl LineLayout {
    pub const CHECKPOINT_INTERVAL: usize = 1024;

    /// Computes wrapped rows and checkpoints for `bytes`.
    pub fn new<F>(bytes: &[u8], params: LayoutParams, mut width: F) -> Self
    where
        F: FnMut(u32) -> usize,
    {
        let n = bytes.len();
        let mut rows = vec![Mark::new(0, 0)];
        let mut checkpoints = vec![Mark::new(0, 0)];
        if n == 0 {
            return Self {
                rows,
                checkpoints,
                byte_length: 0,
                total_cells: 0,
            };
        }

        let (unit, tab) = params.effective_unit_and_tab();
        let mut i = 0usize;
        let mut cell = 0usize;
        let mut next_checkpoint = Self::CHECKPOINT_INTERVAL;

        match params.wrap_columns {
            None => {
                let tabs = ONES.wrapping_mul(b'\t' as u64);
                let fast_step = 8usize.saturating_mul(unit);
                while i < n {
                    // Fast path without wrapping: 8 non-tab ASCII bytes are 8 * unit cells.
                    if !params.proportional && i + 8 <= n && i + 8 < next_checkpoint {
                        let word = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
                        if (word & HIGHS) == 0 && zero_bytes(word ^ tabs) == 0 {
                            cell = cell.saturating_add(fast_step);
                            i += 8;
                            continue;
                        }
                    }
                    let b = bytes[i];
                    let (len, w) = if b < 0x80 {
                        let w = ascii_advance(b, cell, unit, tab, params.proportional, &mut width);
                        (1, w)
                    } else {
                        let (v, len) = decode_utf8(bytes, i);
                        let w = if follows_zwj(bytes, i) { 0 } else { width(v) };
                        (len, w)
                    };
                    cell = cell.saturating_add(w);
                    i += len;
                    if i >= next_checkpoint && i < n {
                        checkpoints.push(Mark::new(i, cell));
                        next_checkpoint = i.saturating_add(Self::CHECKPOINT_INTERVAL);
                    }
                }
            }
            Some(raw_wrap) => {
                let wrap = raw_wrap.max(8);
                let wrap_u128 = wrap as u128;
                let hang_limit = wrap_u128 + (2 * unit) as u128;
                let mut row_cell = 0usize;
                let mut last_row_byte = 0usize;
                // Last place where a row may break before (word wrap), within the current row.
                let mut break_byte: Option<usize> = None;
                let mut break_cell = 0usize;
                let mut prev_was_space_or_wide = false;

                while i < n {
                    let b = bytes[i];
                    let (v, len, w) = if b < 0x80 {
                        let w = ascii_advance(b, cell, unit, tab, params.proportional, &mut width);
                        (b as u32, 1, w)
                    } else {
                        let (v, len) = decode_utf8(bytes, i);
                        let w = if follows_zwj(bytes, i) { 0 } else { width(v) };
                        (v, len, w)
                    };
                    let word_char = is_word_char(v);
                    if (prev_was_space_or_wide || !word_char) && i > last_row_byte {
                        break_byte = Some(i);
                        break_cell = cell;
                    }
                    let next_row_cells = cell.saturating_sub(row_cell) as u128 + w as u128;
                    if w > 0 && next_row_cells > wrap_u128 && i > last_row_byte {
                        if Self::is_hanging_punctuation(v) && next_row_cells <= hang_limit {
                            // Kinsoku: let closing punctuation hang past the edge.
                        } else if word_char
                            && !prev_was_space_or_wide
                            && break_byte.is_some_and(|bb| bb > last_row_byte)
                        {
                            let bb = break_byte.unwrap();
                            rows.push(Mark::new(bb, break_cell));
                            last_row_byte = bb;
                            row_cell = break_cell;
                        } else {
                            rows.push(Mark::new(i, cell));
                            last_row_byte = i;
                            row_cell = cell;
                        }
                        break_byte = None;
                    }
                    prev_was_space_or_wide = !word_char;
                    cell = cell.saturating_add(w);
                    i += len;
                    if i >= next_checkpoint && i < n {
                        checkpoints.push(Mark::new(i, cell));
                        next_checkpoint = i.saturating_add(Self::CHECKPOINT_INTERVAL);
                    }
                }
            }
        }

        Self {
            rows,
            checkpoints,
            byte_length: n,
            total_cells: cell,
        }
    }

    /// Computes only the wrapped row count of `bytes` without heap allocation.
    ///
    /// Always returns the exact same value as `LineLayout::new(bytes, params, width).row_count()`.
    pub fn count_rows<F>(bytes: &[u8], params: LayoutParams, mut width: F) -> usize
    where
        F: FnMut(u32) -> usize,
    {
        let Some(raw_wrap) = params.wrap_columns else {
            return 1;
        };
        let n = bytes.len();
        if n == 0 {
            return 1;
        }
        let (unit, tab) = params.effective_unit_and_tab();
        let wrap = raw_wrap.max(8);
        let wrap_u128 = wrap as u128;
        let hang_limit = wrap_u128 + (2 * unit) as u128;

        let mut i = 0usize;
        let mut cell = 0usize;
        let mut row_count = 1usize;
        let mut row_cell = 0usize;
        let mut last_row_byte = 0usize;
        let mut break_byte: Option<usize> = None;
        let mut break_cell = 0usize;
        let mut prev_was_space_or_wide = false;

        while i < n {
            let b = bytes[i];
            let (v, len, w) = if b < 0x80 {
                let w = ascii_advance(b, cell, unit, tab, params.proportional, &mut width);
                (b as u32, 1, w)
            } else {
                let (v, len) = decode_utf8(bytes, i);
                let w = if follows_zwj(bytes, i) { 0 } else { width(v) };
                (v, len, w)
            };
            let word_char = is_word_char(v);
            if (prev_was_space_or_wide || !word_char) && i > last_row_byte {
                break_byte = Some(i);
                break_cell = cell;
            }
            let next_row_cells = cell.saturating_sub(row_cell) as u128 + w as u128;
            if w > 0 && next_row_cells > wrap_u128 && i > last_row_byte {
                if Self::is_hanging_punctuation(v) && next_row_cells <= hang_limit {
                    // Kinsoku: let closing punctuation hang past the edge.
                } else if word_char
                    && !prev_was_space_or_wide
                    && break_byte.is_some_and(|bb| bb > last_row_byte)
                {
                    let bb = break_byte.unwrap();
                    row_count += 1;
                    last_row_byte = bb;
                    row_cell = break_cell;
                } else {
                    row_count += 1;
                    last_row_byte = i;
                    row_cell = cell;
                }
                break_byte = None;
            }
            prev_was_space_or_wide = !word_char;
            cell = cell.saturating_add(w);
            i += len;
        }

        row_count
    }

    /// True if `v` is closing punctuation allowed to hang past the wrap margin (`、。，．,.`).
    #[inline]
    pub fn is_hanging_punctuation(v: u32) -> bool {
        matches!(v, 0x3001 | 0x3002 | 0xFF0C | 0xFF0E | 0x2C | 0x2E)
    }

    #[inline]
    pub fn rows(&self) -> &[Mark] {
        &self.rows
    }

    #[inline]
    pub fn checkpoints(&self) -> &[Mark] {
        &self.checkpoints
    }

    #[inline]
    pub fn byte_length(&self) -> usize {
        self.byte_length
    }

    #[inline]
    pub fn total_cells(&self) -> usize {
        self.total_cells
    }

    #[inline]
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Relative byte range of visual row `r`.
    #[inline]
    pub fn row_range(&self, r: usize) -> Range<usize> {
        let start = self.rows[r].byte;
        let end = if r + 1 < self.rows.len() {
            self.rows[r + 1].byte
        } else {
            self.byte_length
        };
        start..end
    }

    /// Row containing relative byte offset `b` (a row-boundary offset belongs to the next row).
    pub fn row_for_byte(&self, b: usize) -> usize {
        let mut lo = 0usize;
        let mut hi = self.rows.len() - 1;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if self.rows[mid].byte <= b {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    }

    /// Nearest known mark at or before byte `b`.
    pub fn mark_before_byte(&self, b: usize) -> Mark {
        let r = self.rows[self.row_for_byte(b)];
        let mut lo = 0usize;
        let mut hi = self.checkpoints.len() - 1;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if self.checkpoints[mid].byte <= b {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let c = self.checkpoints[lo];
        if c.byte > r.byte {
            c
        } else {
            r
        }
    }

    /// Nearest known mark at or before cell `c` anywhere in the line.
    pub fn mark_before_cell(&self, c: usize) -> Mark {
        let mut lo = 0usize;
        let mut hi = self.rows.len() - 1;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if self.rows[mid].cell <= c {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        self.mark_before_cell_in_row(c, lo)
    }

    /// Nearest known mark at or before cell `c` within visual row `row`.
    pub fn mark_before_cell_in_row(&self, c: usize, row: usize) -> Mark {
        let r = self.rows[row];
        let mut lo = 0usize;
        let mut hi = self.checkpoints.len() - 1;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if self.checkpoints[mid].cell <= c {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let k = self.checkpoints[lo];
        let end = self.row_range(row).end;
        if k.byte > r.byte && k.byte < end {
            k
        } else {
            r
        }
    }

    /// Absolute cell within the line and sub-row of relative byte offset `rel`.
    pub fn cell_and_row<F>(
        &self,
        bytes: &[u8],
        params: LayoutParams,
        width: F,
        rel: usize,
    ) -> (usize, usize)
    where
        F: Fn(u32) -> usize,
    {
        let r = self.row_for_byte(rel);
        let walker = CellWalker::with_params(bytes, params, width);
        let cell = walker.cell_at_byte(rel, self.mark_before_byte(rel));
        (cell, r)
    }

    /// Relative byte offset closest to a (fractional) absolute cell within sub-row `row`.
    pub fn byte_at_row_cell<F>(
        &self,
        bytes: &[u8],
        params: LayoutParams,
        width: F,
        row: usize,
        cell: f64,
    ) -> usize
    where
        F: Fn(u32) -> usize,
    {
        let rr = self.row_range(row);
        let is_last_row = row + 1 == self.row_count();
        let c_floor = if cell > 0.0 && cell.is_finite() {
            cell as usize
        } else if cell.is_infinite() && cell.is_sign_positive() {
            usize::MAX
        } else {
            0
        };
        let mark = self.mark_before_cell_in_row(c_floor, row);
        let walker = CellWalker::with_params(bytes, params, width);
        let b = walker.byte_nearest_cell(cell, mark, rr.end);
        // On a wrapped row, the row-end offset belongs to the next row; stay before it.
        if !is_last_row && b >= rr.end && rr.end > rr.start {
            return previous_utf8_boundary(bytes, rr.end);
        }
        b
    }

    /// Relative byte range covering cells `[c0, c1)` in the line, including partially covered chars.
    ///
    /// Returns `(byte_range, start_cell, end_cell)`.
    pub fn byte_range_for_cells<F>(
        &self,
        bytes: &[u8],
        params: LayoutParams,
        width: F,
        c0: usize,
        c1: usize,
    ) -> (Range<usize>, usize, usize)
    where
        F: Fn(u32) -> usize,
    {
        let walker = CellWalker::with_params(bytes, params, width);
        let s = walker.byte_at_or_after_cell(c0, self.mark_before_cell(c0), bytes.len());
        let mut eb = walker.byte_at_or_after_cell(c1, self.mark_before_cell(c1), bytes.len());
        if eb.cell < c1 && eb.byte < bytes.len() {
            let st = walker.step(eb.byte, eb.cell);
            eb = Mark::new(eb.byte + st.len, eb.cell.saturating_add(st.width));
        }
        (s.byte..s.byte.max(eb.byte), s.cell, eb.cell)
    }
}

/// One scalar step produced by [`CellWalker::step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellStep {
    pub scalar: u32,
    pub len: usize,
    pub width: usize,
}

/// Scalar walking over a line's bytes with cell accounting.
#[derive(Debug, Clone, Copy)]
pub struct CellWalker<'a, F> {
    bytes: &'a [u8],
    tab: usize,
    unit: usize,
    proportional: bool,
    width: F,
}

impl<'a, F> CellWalker<'a, F>
where
    F: Fn(u32) -> usize,
{
    pub fn new(bytes: &'a [u8], tab_width: usize, ascii_width: usize, width: F) -> Self {
        let unit = ascii_width.clamp(1, MAX_ASCII_WIDTH);
        let tab = tab_width.clamp(1, MAX_TAB_WIDTH).saturating_mul(unit);
        Self {
            bytes,
            tab,
            unit,
            proportional: false,
            width,
        }
    }

    pub fn with_params(bytes: &'a [u8], params: LayoutParams, width: F) -> Self {
        Self { proportional: params.proportional, ..Self::new(bytes, params.tab_width, params.ascii_width, width) }
    }

    /// Scalar, UTF-8 byte length, and cell width at byte `i` when starting at `cell`.
    #[inline]
    pub fn step(&self, i: usize, cell: usize) -> CellStep {
        let b = self.bytes[i];
        if b < 0x80 {
            let width = ascii_advance(b, cell, self.unit, self.tab, self.proportional, &self.width);
            return CellStep {
                scalar: b as u32,
                len: 1,
                width,
            };
        }
        let (scalar, len) = decode_utf8(self.bytes, i);
        let width = if follows_zwj(self.bytes, i) {
            0
        } else {
            (self.width)(scalar)
        };
        CellStep { scalar, len, width }
    }

    /// Cell at byte `target`, scanning from `mark`.
    pub fn cell_at_byte(&self, target: usize, from: Mark) -> usize {
        let mut i = from.byte;
        let mut cell = from.cell;
        let n = self.bytes.len();
        while i < target && i < n {
            let s = self.step(i, cell);
            cell = cell.saturating_add(s.width);
            i += s.len;
        }
        cell
    }

    /// Byte boundary closest to `target_cell`, scanning from `mark` up to `limit`.
    /// Zero-width scalars stay attached to their base character.
    pub fn byte_nearest_cell(&self, target_cell: f64, from: Mark, limit: usize) -> usize {
        let limit = limit.min(self.bytes.len());
        let mut i = from.byte;
        let mut cell = from.cell;
        while i < limit {
            let s = self.step(i, cell);
            let next_cell = cell.saturating_add(s.width);
            let mut len = s.len;
            // Absorb following zero-width scalars into this cluster.
            while i + len < limit {
                let t = self.step(i + len, next_cell);
                if t.width != 0 || t.scalar == 9 {
                    break;
                }
                len += t.len;
            }
            if s.width > 0 && target_cell < cell as f64 + s.width as f64 / 2.0 {
                return i;
            }
            if s.width == 0 && target_cell <= cell as f64 {
                return i;
            }
            cell = next_cell;
            i += len;
        }
        i.min(limit)
    }

    /// First byte boundary whose end cell is `> target_cell` (for clipping drawing ranges).
    pub fn byte_at_or_after_cell(&self, target_cell: usize, from: Mark, limit: usize) -> Mark {
        let limit = limit.min(self.bytes.len());
        let mut i = from.byte;
        let mut cell = from.cell;
        while i < limit {
            let s = self.step(i, cell);
            if cell as u128 + s.width as u128 > target_cell as u128 {
                return Mark::new(i, cell);
            }
            cell = cell.saturating_add(s.width);
            i += s.len;
        }
        Mark::new(i.min(limit), cell)
    }
}

/// Number of layout cells per half-width character (1 cell = 1/6 of a half-width character).
pub const CELLS_PER_HALF: usize = 6;

// Matches Swift's `adv.width > halfWidth * 1.4` threshold in cell units (6 * 1.4 = 8.4 -> > 8).
const FULL_WIDTH_SNAP_THRESHOLD: usize = (CELLS_PER_HALF * 7) / 5;

/// The fixed grid needs a single byte per scalar. Proportional advances
/// use finer units, so allocate their wider entries only for pages in use.
#[derive(Debug, Clone)]
enum WidthStorage {
    Grid(Box<[u8]>),
    Proportional {
        space: usize,
        pages: Vec<Option<Box<[u32; 256]>>>,
    },
}

impl WidthStorage {
    #[inline]
    fn get(&self, idx: usize) -> usize {
        match self {
            Self::Grid(table) => table[idx] as usize,
            Self::Proportional { pages, .. } => {
                pages[idx >> 8].as_ref().map_or(0, |page| page[idx & 255] as usize)
            }
        }
    }

    fn insert(&mut self, idx: usize, encoded: usize) {
        match self {
            Self::Grid(table) => table[idx] = encoded as u8,
            Self::Proportional { pages, .. } => {
                let page = pages[idx >> 8].get_or_insert_with(|| Box::new([0; 256]));
                page[idx & 255] = encoded as u32;
            }
        }
    }
}

/// Per-scalar cell-width cache table with batch UI measurement support.
///
/// On the fixed grid, built-in core rules (ASCII `< 0x7F` and C1 `< 0xA0` = 1 half-width, zero-width = 0,
/// surrogates = 1 half-width, and when `full_width_grid` is true, `CharWidth::is_wide` = 2
/// half-widths) are pre-populated. All other scalars are collected via [`Self::collect_missing`]
/// or [`MissingScalarCollector`] so the UI can measure them in a batch and register results via
/// [`Self::register_cells`] or [`Self::register_advances`].
#[derive(Debug)]
pub struct CellWidthTable {
    full_width_grid: bool,
    // Monotonically increasing revision across all instances and mutations.
    revision: u64,
    // 0 = unmeasured, otherwise stored as (cells + 1).
    table: WidthStorage,
    // One bit per scalar: `cells` returned an estimate for it while it was unmeasured. Registering
    // a scalar changes the revision only if layouts may already hold a different width for it.
    estimated: Box<[AtomicU64]>,
}

impl Clone for CellWidthTable {
    fn clone(&self) -> Self {
        Self {
            full_width_grid: self.full_width_grid,
            // A copy can change apart from the original, so it must not share its revisions.
            revision: next_width_revision(),
            table: self.table.clone(),
            estimated: self.estimated.iter().map(|w| AtomicU64::new(w.load(Ordering::Relaxed))).collect(),
        }
    }
}

impl CellWidthTable {
    pub const TABLE_SIZE: usize = 0x11_0000;

    pub fn new(full_width_grid: bool) -> Self {
        let mut table = vec![0u8; Self::TABLE_SIZE].into_boxed_slice();
        Self::fill_core_rules(&mut table, full_width_grid);
        Self {
            full_width_grid,
            revision: next_width_revision(),
            table: WidthStorage::Grid(table),
            estimated: (0..Self::TABLE_SIZE.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    /// The UI supplies advances in font units. A space fixes the tab interval,
    /// but all other printable scalars (including ASCII) are measured individually.
    pub fn proportional(space: usize) -> Self {
        Self {
            full_width_grid: false,
            revision: next_width_revision(),
            table: WidthStorage::Proportional {
                space: space.clamp(1, MAX_ASCII_WIDTH),
                pages: vec![None; Self::TABLE_SIZE / 256],
            },
            estimated: (0..Self::TABLE_SIZE.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    #[inline]
    fn space(&self) -> usize {
        match self.table {
            WidthStorage::Grid(_) => CELLS_PER_HALF,
            WidthStorage::Proportional { space, .. } => space,
        }
    }

    #[inline]
    fn mark_estimated(&self, idx: usize) {
        self.estimated[idx / 64].fetch_or(1 << (idx % 64), Ordering::Relaxed);
    }

    #[inline]
    fn was_estimated(&self, idx: usize) -> bool {
        self.estimated[idx / 64].load(Ordering::Relaxed) & (1 << (idx % 64)) != 0
    }

    /// The width `cells` gives an unmeasured scalar.
    #[inline]
    fn estimate(&self, v: u32) -> usize {
        self.space() * if CharWidth::is_wide(v) { 2 } else { 1 }
    }

    fn fill_core_rules(table: &mut [u8], full_width_grid: bool) {
        let half_enc = CELLS_PER_HALF as u8 + 1;
        let wide_enc = (CELLS_PER_HALF * 2) as u8 + 1;
        let zero_enc = 1u8;

        // Apply in ascending precedence order: surrogates < wide < zero-width < ASCII/C1.
        table[0xD800..=0xDFFF].fill(half_enc);
        if full_width_grid {
            for &(start, end) in WIDE_RANGES {
                table[start as usize..=end as usize].fill(wide_enc);
            }
        }
        for &(start, end) in unicode_tables::MN_ME_RANGES {
            table[start as usize..=end as usize].fill(zero_enc);
        }
        for &(start, end) in ZERO_WIDTH_EXTRA_RANGES {
            table[start as usize..=end as usize].fill(zero_enc);
        }
        table[0x0000..0x00A0].fill(half_enc);
    }

    #[inline]
    pub fn full_width_grid(&self) -> bool {
        self.full_width_grid
    }

    /// Monotonically increasing revision identifier for this table's contents.
    ///
    /// Changes whenever a new table is constructed, measured entries are cleared, or a
    /// registration changes a width someone may have used: overwriting a measured width, or
    /// measuring a scalar differently from the estimate [`Self::cells`] already returned for it.
    /// Registering a scalar nobody has asked about yet keeps the revision, so meeting new
    /// characters does not invalidate everything measured so far. Used by
    /// [`crate::rows::RowIndex`] to invalidate stale wrap counts.
    #[inline]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Clears all UI-measured entries while preserving built-in core rules.
    pub fn clear_measured(&mut self) {
        match &mut self.table {
            WidthStorage::Grid(table) => {
                table.fill(0);
                Self::fill_core_rules(table, self.full_width_grid);
            }
            WidthStorage::Proportional { pages, .. } => pages.fill(None),
        }
        for w in self.estimated.iter_mut() {
            *w.get_mut() = 0;
        }
        self.revision = next_width_revision();
    }

    #[inline]
    fn is_core_rule(&self, v: u32) -> bool {
        v <= 0x20
            || (0x7f..0xa0).contains(&v)
            || (v < 0x7f && matches!(self.table, WidthStorage::Grid(_)))
            || (0xD800..=0xDFFF).contains(&v)
            || CharWidth::is_zero_width(v)
            || (self.full_width_grid && CharWidth::is_wide(v))
    }

    /// Returns true if the width is already determined.
    #[inline]
    pub fn is_known(&self, v: u32) -> bool {
        self.known_cells(v).is_some()
    }

    /// Returns the known cell width for a scalar, or None if UI measurement is needed.
    #[inline]
    pub fn known_cells(&self, v: u32) -> Option<usize> {
        let idx = v as usize;
        if idx >= Self::TABLE_SIZE {
            return Some(self.space());
        }
        let encoded = self.table.get(idx);
        if encoded != 0 {
            return Some(encoded - 1);
        }
        if let WidthStorage::Proportional { space, .. } = self.table {
            if CharWidth::is_zero_width(v) {
                return Some(0);
            }
            if v <= 0x20 || (0x7f..0xa0).contains(&v) || (0xD800..=0xDFFF).contains(&v) {
                return Some(space);
            }
        }
        None
    }

    /// Returns the cell width of a scalar, falling back to a wide/narrow estimate.
    #[inline]
    pub fn cells(&self, v: u32) -> usize {
        if let Some(width) = self.known_cells(v) {
            return width;
        }
        self.mark_estimated(v as usize);
        self.estimate(v)
    }

    /// Converts a UI-measured font advance into cells according to `full_width_grid`.
    #[inline]
    pub fn cells_for_advance(&self, advance: f64, half_width: f64) -> usize {
        if !advance.is_finite() || !half_width.is_finite() || half_width <= 0.0 {
            return self.space();
        }
        if let WidthStorage::Proportional { space, .. } = self.table {
            return self.normalize_cells((advance / half_width * space as f64).round() as usize);
        }
        if self.full_width_grid {
            if advance > half_width * 1.4 {
                CELLS_PER_HALF * 2
            } else {
                CELLS_PER_HALF
            }
        } else {
            let cell_width = half_width / CELLS_PER_HALF as f64;
            let raw = (advance / cell_width).round();
            let lo = (CELLS_PER_HALF / 2) as f64;
            let hi = (CELLS_PER_HALF * 2) as f64;
            raw.clamp(lo, hi) as usize
        }
    }

    /// Proportional widths keep their measured advance. On a fixed grid:
    /// - `full_width_grid = true`: snaps to `CELLS_PER_HALF` (6) or `CELLS_PER_HALF * 2` (12).
    /// - `full_width_grid = false`: clamps to `CELLS_PER_HALF / 2 ..= CELLS_PER_HALF * 2` (3..=12).
    #[inline]
    pub fn normalize_cells(&self, cells: usize) -> usize {
        if matches!(self.table, WidthStorage::Proportional { .. }) {
            return cells.clamp(1, u32::MAX as usize - 1);
        }
        if self.full_width_grid {
            if cells > FULL_WIDTH_SNAP_THRESHOLD {
                CELLS_PER_HALF * 2
            } else {
                CELLS_PER_HALF
            }
        } else {
            cells.clamp(CELLS_PER_HALF / 2, CELLS_PER_HALF * 2)
        }
    }

    /// Stores the width; true if a width someone may have used changed (see [`Self::revision`]).
    #[inline]
    fn register_raw(&mut self, v: u32, cells: usize) -> bool {
        let idx = v as usize;
        if idx >= Self::TABLE_SIZE || self.is_core_rule(v) {
            return false;
        }
        let cells = self.normalize_cells(cells);
        let encoded = cells + 1;
        let old = self.table.get(idx);
        if old == encoded {
            return false;
        }
        self.table.insert(idx, encoded);
        if old != 0 {
            return true;
        }
        self.was_estimated(idx) && cells != self.estimate(v)
    }

    /// Registers the measured cell width for a single scalar, normalized via [`Self::normalize_cells`].
    ///
    /// Core rules for controls, spaces, combining marks and fixed grid widths take precedence.
    #[inline]
    pub fn register(&mut self, v: u32, cells: usize) {
        if self.register_raw(v, cells) {
            self.revision = next_width_revision();
        }
    }

    /// Batch-registers measured `(scalar, cells)` pairs (normalized via [`Self::normalize_cells`]).
    pub fn register_cells(&mut self, entries: &[(u32, usize)]) {
        let mut changed = false;
        for &(v, cells) in entries {
            changed |= self.register_raw(v, cells);
        }
        if changed {
            self.revision = next_width_revision();
        }
    }

    /// Batch-registers measured `(scalar, advance)` pairs using `half_width`.
    pub fn register_advances(&mut self, half_width: f64, entries: &[(u32, f64)]) {
        let mut changed = false;
        for &(v, advance) in entries {
            let cells = self.cells_for_advance(advance, half_width);
            changed |= self.register_raw(v, cells);
        }
        if changed {
            self.revision = next_width_revision();
        }
    }

    /// Appends every distinct unmeasured scalar occurring in `bytes` into `out`, using `seen`
    /// to deduplicate across repeated calls in O(bytes) total time.
    pub fn collect_missing_with(
        &self,
        bytes: &[u8],
        seen: &mut HashSet<u32>,
        out: &mut Vec<u32>,
    ) {
        let n = bytes.len();
        let mut i = 0usize;
        let mut last_miss = u32::MAX;

        while i < n {
            if matches!(self.table, WidthStorage::Grid(_)) && i + 8 <= n {
                let word = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
                if (word & HIGHS) == 0 {
                    i += 8;
                    continue;
                }
            }
            if matches!(self.table, WidthStorage::Grid(_)) && bytes[i] < 0x80 {
                i += 1;
                continue;
            }
            let (v, len) = decode_utf8(bytes, i);
            i += len;
            if v != last_miss && !self.is_known(v) {
                last_miss = v;
                if seen.insert(v) {
                    out.push(v);
                }
            }
        }
    }

    /// Appends every distinct unmeasured scalar across all `spans` into `out` in one pass,
    /// retaining the deduplication set across the entire batch.
    pub fn collect_missing_spans<'a, I>(&self, spans: I, out: &mut Vec<u32>)
    where
        I: IntoIterator<Item = &'a [u8]>,
    {
        let mut seen: Option<HashSet<u32>> = None;
        for bytes in spans {
            self.collect_missing_lazy(bytes, &mut seen, out);
        }
    }

    fn collect_missing_lazy(
        &self,
        bytes: &[u8],
        seen: &mut Option<HashSet<u32>>,
        out: &mut Vec<u32>,
    ) {
        let n = bytes.len();
        let mut i = 0usize;
        let mut last_miss = u32::MAX;

        while i < n {
            if matches!(self.table, WidthStorage::Grid(_)) && i + 8 <= n {
                let word = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
                if (word & HIGHS) == 0 {
                    i += 8;
                    continue;
                }
            }
            if matches!(self.table, WidthStorage::Grid(_)) && bytes[i] < 0x80 {
                i += 1;
                continue;
            }
            let (v, len) = decode_utf8(bytes, i);
            i += len;
            if v != last_miss && !self.is_known(v) {
                last_miss = v;
                let set = seen.get_or_insert_with(|| out.iter().copied().collect());
                if set.insert(v) {
                    out.push(v);
                }
            }
        }
    }

    /// Appends every distinct unmeasured scalar occurring in `bytes` into `out`.
    ///
    /// For collecting across many lines or spans, prefer [`MissingScalarCollector`],
    /// [`Self::collect_missing_with`], or [`Self::collect_missing_spans`] so the deduplication
    /// set is reused across the batch.
    pub fn collect_missing(&self, bytes: &[u8], out: &mut Vec<u32>) {
        let mut seen: Option<HashSet<u32>> = None;
        self.collect_missing_lazy(bytes, &mut seen, out);
    }

    /// Returns all distinct unmeasured scalars occurring in `bytes`.
    pub fn missing_scalars(&self, bytes: &[u8]) -> Vec<u32> {
        let mut out = Vec::new();
        self.collect_missing(bytes, &mut out);
        out
    }
}

/// Stateful batch collector for distinct unmeasured scalars across multiple spans or lines.
///
/// Retains its deduplication set across calls to [`Self::collect`], avoiding quadratic rebuilds
/// when scanning many lines.
#[derive(Debug, Default, Clone)]
pub struct MissingScalarCollector {
    scalars: Vec<u32>,
    seen: HashSet<u32>,
}

impl MissingScalarCollector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Scans `bytes` and appends any newly encountered unmeasured scalars from `table`.
    pub fn collect(&mut self, table: &CellWidthTable, bytes: &[u8]) {
        table.collect_missing_with(bytes, &mut self.seen, &mut self.scalars);
    }

    #[inline]
    pub fn scalars(&self) -> &[u32] {
        &self.scalars
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.scalars.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.scalars.is_empty()
    }

    pub fn clear(&mut self) {
        self.scalars.clear();
        self.seen.clear();
    }

    pub fn into_vec(self) -> Vec<u32> {
        self.scalars
    }
}
