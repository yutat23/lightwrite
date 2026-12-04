//! Logical-line <-> visual-row index for word-wrapped documents.
//!
//! Stores per-line `extra_rows = row_count - 1` (so unmeasured lines default to 1 row
//! with zero-filled backing memory) together with a Fenwick tree over `extra_rows`.
//! Initializing 10M lines allocates zeroed virtual pages in O(1) wall time, and
//! `first_row` / `position_of_row` / `set_row_count` all run in O(log N).

use std::ops::Range;
use std::time::{Duration, Instant};

use crate::layout::{CellWidthTable, LayoutParams, LineLayout};
use crate::model::TextChange;
use crate::piece::PieceTable;

/// Maximum number of edited lines measured synchronously on an edit before falling back
/// to progressive background measurement (matching Swift `EditorLayout`).
pub const IMMEDIATE_MEASURE_LIMIT: usize = 20_000;

/// Position of a visual row as `(logical line, sub-row within that line)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RowPosition {
    pub line: usize,
    pub sub: usize,
}

impl RowPosition {
    #[inline]
    pub const fn new(line: usize, sub: usize) -> Self {
        Self { line, sub }
    }
}

/// Logical-line <-> visual-row index backed by per-line extra-row counts and a Fenwick tree.
///
/// Unmeasured lines (`>= measured_up_to`) are treated as 1 visual row (`extra = 0`) until
/// measured on demand via [`Self::set_row_count`] or progressively via [`Self::measure_chunk`].
#[derive(Debug, Clone)]
pub struct RowIndex {
    // Per-line `row_count - 1`, so 0 represents 1 visual row.
    extra_rows: Vec<u32>,
    // 1-based Fenwick tree over `extra_rows` (length `extra_rows.len() + 1`).
    fenwick: Vec<usize>,
    // Exact sum of `extra_rows`.
    total_extra: usize,
    // Exclusive line index up to which sequential measurement has completed.
    measured_up_to: usize,
    // Normalized layout parameters associated with current measurements.
    params: Option<LayoutParams>,
    // Last `CellWidthTable::revision()` associated with current measurements, if any.
    width_revision: Option<u64>,
}

impl RowIndex {
    /// Creates an index for `line_count` lines, each initially assumed to occupy 1 visual row.
    pub fn new(line_count: usize) -> Self {
        Self {
            extra_rows: vec![0u32; line_count],
            fenwick: vec![0usize; line_count + 1],
            total_extra: 0,
            measured_up_to: 0,
            params: None,
            width_revision: None,
        }
    }

    /// Resets the index to `line_count` unmeasured lines (1 visual row each).
    pub fn reset(&mut self, line_count: usize) {
        if self.total_extra > 0 {
            self.extra_rows.fill(0);
            self.fenwick.fill(0);
            self.total_extra = 0;
        }
        self.extra_rows.resize(line_count, 0);
        self.fenwick.resize(line_count + 1, 0);
        self.measured_up_to = 0;
    }

    /// Invalidates all measured row counts while preserving line count and configuration.
    pub fn invalidate(&mut self) {
        if self.total_extra > 0 {
            self.extra_rows.fill(0);
            self.fenwick.fill(0);
            self.total_extra = 0;
        }
        self.measured_up_to = if self.params.is_some_and(|p| p.wrap_columns.is_none()) {
            self.extra_rows.len()
        } else {
            0
        };
    }

    /// Updates the layout parameters and optional width-table revision, rebuilding (invalidating)
    /// the wrap index whenever either changes. Returns `true` if the configuration changed.
    pub fn configure(&mut self, params: LayoutParams, width_revision: Option<u64>) -> bool {
        let params = params.normalized();
        if self.params == Some(params) && self.width_revision == width_revision {
            return false;
        }
        if self.total_extra > 0 {
            self.extra_rows.fill(0);
            self.fenwick.fill(0);
            self.total_extra = 0;
        }
        self.params = Some(params);
        self.width_revision = width_revision;
        self.measured_up_to = if params.wrap_columns.is_none() {
            self.extra_rows.len()
        } else {
            0
        };
        true
    }

    /// Convenience wrapper around [`Self::configure`] using `widths.revision()`.
    #[inline]
    pub fn configure_with_table(&mut self, params: LayoutParams, widths: &CellWidthTable) -> bool {
        self.configure(params, Some(widths.revision()))
    }

    /// Returns the layout parameters currently associated with this index, if configured/measured.
    #[inline]
    pub fn params(&self) -> Option<LayoutParams> {
        self.params
    }

    /// Returns the width-table revision currently associated with this index, if any.
    #[inline]
    pub fn width_revision(&self) -> Option<u64> {
        self.width_revision
    }

    #[inline]
    pub fn line_count(&self) -> usize {
        self.extra_rows.len()
    }

    /// Total visual rows across all logical lines.
    #[inline]
    pub fn total_rows(&self) -> usize {
        self.extra_rows.len() + self.total_extra
    }

    /// Exclusive line index up to which progressive measurement has completed.
    #[inline]
    pub fn measured_up_to(&self) -> usize {
        self.measured_up_to
    }

    /// True when every line has been sequentially measured.
    #[inline]
    pub fn is_fully_measured(&self) -> bool {
        self.measured_up_to >= self.extra_rows.len()
    }

    /// Visual row count of `line` (clamped to the last line if out of range; 0 if empty).
    #[inline]
    pub fn row_count(&self, line: usize) -> usize {
        if self.extra_rows.is_empty() {
            return 0;
        }
        let idx = line.min(self.extra_rows.len() - 1);
        self.extra_rows[idx] as usize + 1
    }

    /// 0-based first visual row of `line` (clamped to `line_count()`).
    #[inline]
    pub fn first_row(&self, line: usize) -> usize {
        let n = line.min(self.extra_rows.len());
        self.prefix_extra(n) + n
    }

    /// Maps a 0-based visual `row` to `(line, sub)` using O(log N) Fenwick binary lifting.
    ///
    /// Out-of-range rows clamp to the last sub-row of the last line.
    pub fn position_of_row(&self, row: usize) -> RowPosition {
        let n = self.extra_rows.len();
        if n == 0 {
            return RowPosition::new(0, 0);
        }
        let mut pos = 0usize;
        let mut remaining = row;
        let mut step = 1usize << (usize::BITS - 1 - n.leading_zeros());
        while step > 0 {
            let next = pos + step;
            if next <= n {
                // `fenwick[next]` stores the sum of `extra_rows[pos..pos + step]`,
                // so total visual rows in that block is `fenwick[next] + step`.
                let block_rows = self.fenwick[next] + step;
                if block_rows <= remaining {
                    pos = next;
                    remaining -= block_rows;
                }
            }
            step >>= 1;
        }
        if pos >= n {
            let last = n - 1;
            return RowPosition::new(last, self.extra_rows[last] as usize);
        }
        let max_sub = self.extra_rows[pos] as usize;
        RowPosition::new(pos, remaining.min(max_sub))
    }

    /// Updates a single line's visual row count in O(log N).
    ///
    /// Values `< 1` are clamped to 1. Out-of-bounds line indices are ignored.
    pub fn set_row_count(&mut self, line: usize, count: usize) {
        if line >= self.extra_rows.len() {
            return;
        }
        let new_extra = count.saturating_sub(1).min(u32::MAX as usize);
        let old_extra = self.extra_rows[line] as usize;
        if new_extra == old_extra {
            return;
        }
        self.extra_rows[line] = new_extra as u32;
        self.total_extra = self.total_extra - old_extra + new_extra;
        let delta = new_extra as isize - old_extra as isize;
        self.fenwick_add(line, delta);
    }

    /// Replaces `range` of logical lines with new lines having the given row `counts`.
    pub fn replace_lines(&mut self, range: Range<usize>, counts: &[usize]) {
        let old_n = self.extra_rows.len();
        let start = range.start.min(old_n);
        let end = range.end.min(old_n).max(start);
        let removed_len = end - start;

        if removed_len == counts.len() {
            for (k, &count) in counts.iter().enumerate() {
                self.set_row_count(start + k, count);
            }
            if self.measured_up_to >= start && self.measured_up_to <= end {
                self.measured_up_to = start + counts.len();
            }
            return;
        }

        let was_nonzero = self.total_extra > 0;
        let removed_extra: usize = self.extra_rows[start..end]
            .iter()
            .map(|&e| e as usize)
            .sum();
        let added_extra: usize = counts
            .iter()
            .map(|&c| c.saturating_sub(1).min(u32::MAX as usize))
            .sum();
        self.total_extra = self.total_extra - removed_extra + added_extra;
        self.extra_rows.splice(
            start..end,
            counts
                .iter()
                .map(|&c| c.saturating_sub(1).min(u32::MAX as usize) as u32),
        );
        self.sync_fenwick(was_nonzero);

        if self.measured_up_to > end {
            self.measured_up_to = self.measured_up_to - removed_len + counts.len();
        } else if self.measured_up_to >= start {
            self.measured_up_to = start + counts.len();
        }
        self.measured_up_to = self.measured_up_to.min(self.extra_rows.len());
    }

    /// Inserts new lines at `at` with the given row `counts`.
    pub fn insert_lines(&mut self, at: usize, counts: &[usize]) {
        let pos = at.min(self.extra_rows.len());
        self.replace_lines(pos..pos, counts);
    }

    /// Removes logical lines in `range`.
    pub fn remove_lines(&mut self, range: Range<usize>) {
        self.replace_lines(range, &[]);
    }

    /// Applies a [`TextChange`] using caller-supplied row counts for the affected lines,
    /// or `None` to leave the affected lines unmeasured (assumed 1 row) and pull back
    /// `measured_up_to`.
    pub fn apply_change_with_counts(
        &mut self,
        change: TextChange,
        new_line_count: usize,
        fresh_counts: Option<&[usize]>,
    ) {
        let old_n = self.extra_rows.len();
        let first = change.first_line.min(old_n);
        let old_end = if old_n == 0 {
            0
        } else {
            (change.old_last_line + 1).min(old_n).max(first)
        };
        let new_count = change.new_last_line.saturating_sub(change.first_line) + 1;

        if old_n - (old_end - first) + new_count != new_line_count {
            self.reset(new_line_count);
            return;
        }

        match fresh_counts {
            Some(counts) if counts.len() == new_count => {
                self.replace_lines(first..old_end, counts);
            }
            _ => {
                let was_nonzero = self.total_extra > 0;
                let removed_extra: usize = self.extra_rows[first..old_end]
                    .iter()
                    .map(|&e| e as usize)
                    .sum();
                self.total_extra -= removed_extra;
                self.extra_rows
                    .splice(first..old_end, std::iter::repeat_n(0u32, new_count));
                self.sync_fenwick(was_nonzero);
                self.measured_up_to = self.measured_up_to.min(first);
            }
        }
    }

    /// Applies a [`TextChange`] by measuring the affected lines in `table` (synchronously up to
    /// [`IMMEDIATE_MEASURE_LIMIT`] lines, or deferring to [`Self::measure_chunk`] for larger edits).
    ///
    /// If `params` differ from the index's current configuration, all cached counts are
    /// invalidated and reset for the new line count.
    pub fn apply_change<F>(
        &mut self,
        change: TextChange,
        table: &PieceTable,
        params: LayoutParams,
        width: F,
    ) where
        F: Fn(u32) -> usize,
    {
        self.apply_change_inner(change, table, params, None, width);
    }

    /// Applies a [`TextChange`] using `widths`, invalidating the index automatically if either
    /// `params` or `widths.revision()` has changed.
    pub fn apply_change_with_table(
        &mut self,
        change: TextChange,
        table: &PieceTable,
        params: LayoutParams,
        widths: &CellWidthTable,
    ) {
        self.apply_change_inner(change, table, params, Some(widths.revision()), |v| {
            widths.cells(v)
        });
    }

    /// [`Self::apply_change`] with a width function standing for a width table at `width_revision`
    /// (for example a table that measures unknown scalars through a callback).
    pub fn apply_change_with_revision<F>(
        &mut self,
        change: TextChange,
        table: &PieceTable,
        params: LayoutParams,
        width_revision: Option<u64>,
        width: F,
    ) where
        F: Fn(u32) -> usize,
    {
        self.apply_change_inner(change, table, params, width_revision, width);
    }

    fn apply_change_inner<F>(
        &mut self,
        change: TextChange,
        table: &PieceTable,
        params: LayoutParams,
        width_revision: Option<u64>,
        width: F,
    ) where
        F: Fn(u32) -> usize,
    {
        let params = params.normalized();
        let new_line_count = table.line_count();
        let params_changed = self.params != Some(params);
        // A raw callback (`None`) after a table, or another table revision, is a different
        // width provider. Callers using raw callbacks must `invalidate` when theirs changes.
        let rev_changed = self.width_revision != width_revision;

        if params.wrap_columns.is_none() {
            self.reset(new_line_count);
            self.params = Some(params);
            self.width_revision = width_revision;
            self.measured_up_to = new_line_count;
            return;
        }

        if params_changed || rev_changed {
            let had_measurements =
                self.params.is_some() || self.total_extra > 0 || self.measured_up_to > 0;
            self.params = Some(params);
            self.width_revision = width_revision;
            if had_measurements {
                self.reset(new_line_count);
                return;
            }
        }

        let new_count = change.new_last_line.saturating_sub(change.first_line) + 1;
        if new_count > IMMEDIATE_MEASURE_LIMIT {
            self.apply_change_with_counts(change, new_line_count, None);
            return;
        }

        // Fast path for single-line edit with unchanged line count: no allocations, O(log N) update.
        if new_count == 1
            && change.old_last_line == change.new_last_line
            && new_line_count == self.extra_rows.len()
            && change.first_line < new_line_count
        {
            let bytes = table.line_bytes(change.first_line);
            let rows = LineLayout::count_rows(&bytes, params, width);
            self.set_row_count(change.first_line, rows);
            if self.measured_up_to == change.first_line {
                self.measured_up_to = change.first_line + 1;
            }
            return;
        }

        let fresh = measure_line_range(table, change.first_line, new_count, params, &width);
        self.apply_change_with_counts(change, new_line_count, Some(&fresh));
    }

    /// Measures up to `max_lines` lines sequentially starting from `measured_up_to`,
    /// optionally stopping once `budget` elapses. Returns the number of lines measured.
    ///
    /// Automatically invalidates stale measurements if `params` changed. Results are staged
    /// and committed atomically so a panicking `width` callback cannot leave `extra_rows` and
    /// the Fenwick tree out of sync.
    pub fn measure_chunk<F>(
        &mut self,
        table: &PieceTable,
        params: LayoutParams,
        width: F,
        max_lines: usize,
        budget: Option<Duration>,
    ) -> usize
    where
        F: Fn(u32) -> usize,
    {
        self.measure_chunk_inner(table, params, None, width, max_lines, budget)
    }

    /// Measures up to `max_lines` lines using `widths`, automatically invalidating stale
    /// measurements if either `params` or `widths.revision()` has changed.
    pub fn measure_chunk_with_table(
        &mut self,
        table: &PieceTable,
        params: LayoutParams,
        widths: &CellWidthTable,
        max_lines: usize,
        budget: Option<Duration>,
    ) -> usize {
        self.measure_chunk_inner(
            table,
            params,
            Some(widths.revision()),
            |v| widths.cells(v),
            max_lines,
            budget,
        )
    }

    /// [`Self::measure_chunk`] with a width function standing for a width table at `width_revision`.
    pub fn measure_chunk_with_revision<F>(
        &mut self,
        table: &PieceTable,
        params: LayoutParams,
        width_revision: Option<u64>,
        width: F,
        max_lines: usize,
        budget: Option<Duration>,
    ) -> usize
    where
        F: Fn(u32) -> usize,
    {
        self.measure_chunk_inner(table, params, width_revision, width, max_lines, budget)
    }

    fn sync_config_for_measure(&mut self, params: LayoutParams, width_revision: Option<u64>) {
        let params_changed = self.params != Some(params);
        // A raw callback (`None`) after a table, or another table revision, is a different
        // width provider. Callers using raw callbacks must `invalidate` when theirs changes.
        let rev_changed = self.width_revision != width_revision;
        if params_changed || rev_changed {
            if self.total_extra > 0 {
                self.extra_rows.fill(0);
                self.fenwick.fill(0);
                self.total_extra = 0;
            }
            self.measured_up_to = 0;
            self.params = Some(params);
            self.width_revision = width_revision;
        }
    }

    fn measure_chunk_inner<F>(
        &mut self,
        table: &PieceTable,
        params: LayoutParams,
        width_revision: Option<u64>,
        width: F,
        max_lines: usize,
        budget: Option<Duration>,
    ) -> usize
    where
        F: Fn(u32) -> usize,
    {
        let params = params.normalized();
        self.sync_config_for_measure(params, width_revision);

        let table_lines = table.line_count();
        if table_lines != self.extra_rows.len() {
            self.reset(table_lines);
        }
        let n = self.extra_rows.len();
        let start_line = self.measured_up_to;
        if start_line >= n || max_lines == 0 {
            return 0;
        }

        if params.wrap_columns.is_none() {
            if self.total_extra > 0 {
                let end = (start_line.saturating_add(max_lines)).min(n);
                for line in start_line..end {
                    self.set_row_count(line, 1);
                }
                self.measured_up_to = end;
                return end - start_line;
            }
            self.measured_up_to = n;
            return n - start_line;
        }

        // Elapsed time against the budget: `Instant + Duration::MAX` would overflow.
        let started = Instant::now();
        let mut line = start_line;
        let mut stopped = false;
        let mut line_buf: Vec<u8> = Vec::new();
        // Stage measured extra-row counts first so a panic in `width` leaves `self` consistent.
        let mut staged: Vec<u32> = Vec::new();

        let mut finish_line = |line_bytes: &[u8]| -> bool {
            if line >= n {
                return true;
            }
            let rows = LineLayout::count_rows(line_bytes, params, &width);
            let new_extra = rows.saturating_sub(1).min(u32::MAX as usize) as u32;
            staged.push(new_extra);
            line += 1;
            let measured = staged.len();
            if measured >= max_lines || line >= n {
                return true;
            }
            if (measured & 127) == 0 {
                if let Some(b) = budget {
                    if started.elapsed() >= b {
                        return true;
                    }
                }
            }
            false
        };

        let start_offset = table.line_start(start_line);
        table.for_each_span(start_offset..table.len(), |span| {
            let mut s = 0usize;
            while s < span.len() {
                if let Some(rel) = memchr::memchr(b'\n', &span[s..]) {
                    let j = s + rel;
                    if line_buf.is_empty() {
                        stopped = finish_line(&span[s..j]);
                    } else {
                        line_buf.extend_from_slice(&span[s..j]);
                        stopped = finish_line(&line_buf);
                        line_buf.clear();
                    }
                    s = j + 1;
                    if stopped {
                        return false;
                    }
                } else {
                    line_buf.extend_from_slice(&span[s..]);
                    s = span.len();
                }
            }
            true
        });

        // Final line (not terminated by LF).
        if !stopped {
            finish_line(&line_buf);
        }

        // All measurements succeeded without unwinding: commit extra_rows, total_extra, and Fenwick.
        let measured = staged.len();
        let rebuild_threshold = (n / 32).max(64);
        let mut pending_updates: Vec<(usize, isize)> = Vec::new();
        let mut need_rebuild = false;

        for (offset, new_extra_u32) in staged.into_iter().enumerate() {
            let idx = start_line + offset;
            let new_extra = new_extra_u32 as usize;
            let old_extra = self.extra_rows[idx] as usize;
            if new_extra != old_extra {
                self.extra_rows[idx] = new_extra_u32;
                self.total_extra = self.total_extra - old_extra + new_extra;
                if !need_rebuild {
                    if pending_updates.len() < rebuild_threshold {
                        pending_updates.push((idx, new_extra as isize - old_extra as isize));
                    } else {
                        pending_updates.clear();
                        need_rebuild = true;
                    }
                }
            }
        }

        self.measured_up_to = (start_line + measured).min(n);

        if need_rebuild {
            self.rebuild_fenwick();
        } else {
            for (idx, delta) in pending_updates {
                self.fenwick_add(idx, delta);
            }
        }

        measured
    }

    /// Measures all remaining unmeasured lines synchronously.
    pub fn measure_all<F>(&mut self, table: &PieceTable, params: LayoutParams, width: F)
    where
        F: Fn(u32) -> usize,
    {
        self.measure_chunk(table, params, width, usize::MAX, None);
    }

    /// Measures all remaining unmeasured lines synchronously using `widths`.
    pub fn measure_all_with_table(
        &mut self,
        table: &PieceTable,
        params: LayoutParams,
        widths: &CellWidthTable,
    ) {
        self.measure_chunk_with_table(table, params, widths, usize::MAX, None);
    }

    #[inline]
    fn prefix_extra(&self, n: usize) -> usize {
        let mut i = n;
        let mut s = 0usize;
        while i > 0 {
            s += self.fenwick[i];
            i -= i & i.wrapping_neg();
        }
        s
    }

    #[inline]
    fn fenwick_add(&mut self, line: usize, delta: isize) {
        let mut i = line + 1;
        let len = self.fenwick.len();
        while i < len {
            self.fenwick[i] = self.fenwick[i].wrapping_add_signed(delta);
            i += i & i.wrapping_neg();
        }
    }

    fn sync_fenwick(&mut self, was_nonzero: bool) {
        let n = self.extra_rows.len();
        if !was_nonzero && self.total_extra == 0 {
            self.fenwick.resize(n + 1, 0);
        } else if self.total_extra == 0 {
            self.fenwick.fill(0);
            self.fenwick.resize(n + 1, 0);
        } else {
            self.rebuild_fenwick();
        }
    }

    fn rebuild_fenwick(&mut self) {
        let n = self.extra_rows.len();
        self.fenwick.clear();
        self.fenwick.resize(n + 1, 0);
        if self.total_extra == 0 {
            return;
        }
        for (i, &e) in self.extra_rows.iter().enumerate() {
            self.fenwick[i + 1] = e as usize;
        }
        for i in 1..=n {
            let j = i + (i & i.wrapping_neg());
            if j <= n {
                self.fenwick[j] += self.fenwick[i];
            }
        }
    }
}

/// Measures `count` consecutive logical lines starting at `first_line` in a single span pass.
fn measure_line_range<F>(
    table: &PieceTable,
    first_line: usize,
    count: usize,
    params: LayoutParams,
    width: &F,
) -> Vec<usize>
where
    F: Fn(u32) -> usize,
{
    let mut out = Vec::with_capacity(count);
    if count == 0 {
        return out;
    }
    let last_line = (first_line + count - 1).min(table.line_count().saturating_sub(1));
    let start_offset = table.line_start(first_line);
    let end_offset = table.line_end(last_line);
    let mut line_buf: Vec<u8> = Vec::new();

    table.for_each_span(start_offset..end_offset, |span| {
        let mut s = 0usize;
        while s < span.len() {
            if let Some(rel) = memchr::memchr(b'\n', &span[s..]) {
                let j = s + rel;
                let rows = if line_buf.is_empty() {
                    LineLayout::count_rows(&span[s..j], params, width)
                } else {
                    line_buf.extend_from_slice(&span[s..j]);
                    let r = LineLayout::count_rows(&line_buf, params, width);
                    line_buf.clear();
                    r
                };
                out.push(rows);
                s = j + 1;
                if out.len() >= count {
                    return false;
                }
            } else {
                line_buf.extend_from_slice(&span[s..]);
                s = span.len();
            }
        }
        true
    });

    if out.len() < count {
        out.push(LineLayout::count_rows(&line_buf, params, width));
    }
    while out.len() < count {
        out.push(1);
    }
    out
}
