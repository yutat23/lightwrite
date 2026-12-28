//! Per-document visual layout (Swift `EditorLayout`): cached line layouts and the wrapped-row index.
//!
//! Widths come from a [`Widths`]: the core's width table, asked first, and the app's measuring
//! function (font advances) for scalars it does not know yet, once each. The caller schedules
//! progressive wrap measuring ([`EditorLayout::measure_step`]) on its UI thread, as the Mac app does.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use lightwrite_core::layout::{CellWidthTable, LayoutParams, LineLayout, Mark};
use lightwrite_core::model::TextChange;
use lightwrite_core::rows::{RowIndex, RowPosition};
use lightwrite_core::PieceTable;

/// Character widths in cells: the core's table, then the app's measuring function for scalars the
/// table does not know (registered, so each is measured once).
pub struct Widths {
    table: RefCell<CellWidthTable>,
    full_width_grid: bool,
    measure: Option<Box<dyn Fn(u32) -> usize>>,
}

impl Widths {
    /// `measure` gives the width of a scalar the core rules do not settle (it must not use this table).
    pub fn new(full_width_grid: bool, measure: Option<Box<dyn Fn(u32) -> usize>>) -> Self {
        Self { table: RefCell::new(CellWidthTable::new(full_width_grid)), full_width_grid, measure }
    }

    /// The measuring function applies the optional grid to wide characters.
    pub fn proportional(space: usize, full_width_grid: bool, measure: Box<dyn Fn(u32) -> usize>) -> Self {
        Self { table: RefCell::new(CellWidthTable::proportional(space)), full_width_grid, measure: Some(measure) }
    }

    pub fn full_width_grid(&self) -> bool {
        self.full_width_grid
    }

    /// Changes when a width that layouts may have used changes.
    pub fn revision(&self) -> u64 {
        self.table.borrow().revision()
    }

    pub fn cells(&self, v: u32) -> usize {
        if let Some(c) = self.table.borrow().known_cells(v) {
            return c;
        }
        match &self.measure {
            Some(m) => {
                let c = m(v);
                let mut t = self.table.borrow_mut();
                t.register(v, c);
                t.known_cells(v).unwrap_or(c)
            }
            None => self.table.borrow().cells(v),
        }
    }
}

/// One line laid out: its bytes (without the LF, with the IME overlay if any) and layout.
pub struct LineEntry {
    pub layout: LineLayout,
    pub bytes: Vec<u8>,
}

/// Marked (IME) text shown inside a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlay {
    pub line: usize,
    /// Byte offset in the line.
    pub at: usize,
    pub bytes: Vec<u8>,
}

pub struct EditorLayout {
    params: LayoutParams,
    cache: HashMap<usize, Rc<LineEntry>>,
    cache_bytes: usize,
    overlay: Option<Overlay>,
    /// Wrap index (only when wrapping).
    rows: Option<RowIndex>,
    /// Widest line seen so far (cells), for the horizontal scroll range.
    max_cells: usize,
}

const MAX_CACHED_LINES: usize = 6000;
const MAX_CACHED_BYTES: usize = 96 << 20;
/// Documents up to this size are measured for wrapping at once; larger ones progressively.
const MEASURE_AT_ONCE: usize = 4 << 20;

impl EditorLayout {
    pub fn new(params: LayoutParams, table: &PieceTable, widths: &Widths) -> Self {
        let mut l =
            Self { params, cache: HashMap::new(), cache_bytes: 0, overlay: None, rows: None, max_cells: 0 };
        l.rebuild_wrap_index(table, widths);
        l
    }

    pub fn params(&self) -> LayoutParams {
        self.params
    }

    pub fn is_wrapping(&self) -> bool {
        self.params.wrap_columns.is_some()
    }

    /// True while wrapped rows are still being measured (call [`Self::measure_step`]).
    pub fn is_measuring_wrap(&self, table: &PieceTable) -> bool {
        self.rows.as_ref().is_some_and(|r| r.measured_up_to() < table.line_count())
    }

    pub fn max_cells(&self) -> usize {
        self.max_cells
    }

    pub fn overlay(&self) -> Option<&Overlay> {
        self.overlay.as_ref()
    }

    /// New parameters or widths (`widths_changed`: another width table). Forgets everything if
    /// either changed.
    pub fn configure(&mut self, params: LayoutParams, widths_changed: bool, table: &PieceTable, widths: &Widths) {
        if params == self.params && !widths_changed {
            return;
        }
        self.params = params;
        self.clear_cache();
        self.max_cells = 0;
        self.rebuild_wrap_index(table, widths);
    }

    /// Forgets the cached layout of `lines` (changed without a [`TextChange`] reaching
    /// [`Self::apply`]) and counts their rows again.
    pub fn invalidate_lines(&mut self, lines: std::ops::RangeInclusive<usize>, table: &PieceTable, widths: &Widths) {
        for line in lines {
            if line >= table.line_count() {
                break;
            }
            self.cache.remove(&line);
            let _ = self.entry(line, table, widths);
        }
    }

    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.cache_bytes = 0;
    }

    // MARK: Lines

    pub fn entry(&mut self, line: usize, table: &PieceTable, widths: &Widths) -> Rc<LineEntry> {
        if self.overlay.as_ref().is_some_and(|o| o.line == line) {
            return self.make_entry(line, table, widths);
        }
        if let Some(e) = self.cache.get(&line) {
            return Rc::clone(e);
        }
        let e = self.make_entry(line, table, widths);
        if self.cache.len() > MAX_CACHED_LINES || self.cache_bytes > MAX_CACHED_BYTES {
            self.clear_cache();
        }
        self.cache_bytes += e.bytes.len() + 64;
        self.cache.insert(line, Rc::clone(&e));
        e
    }

    fn make_entry(&mut self, line: usize, table: &PieceTable, widths: &Widths) -> Rc<LineEntry> {
        let mut bytes = if line < table.line_count() { table.line_bytes(line) } else { Vec::new() };
        let overlaid = self.overlay.as_ref().filter(|o| o.line == line);
        if let Some(o) = overlaid {
            let at = o.at.min(bytes.len());
            bytes.splice(at..at, o.bytes.iter().copied());
        }
        let layout = LineLayout::new(&bytes, self.params, |v| widths.cells(v));
        self.max_cells = self.max_cells.max(layout.total_cells());
        // The wrap index counts the rows as shown, the composition included.
        if line < table.line_count() {
            if let Some(rows) = &mut self.rows {
                if rows.row_count(line) != layout.row_count() {
                    rows.set_row_count(line, layout.row_count());
                }
            }
        }
        Rc::new(LineEntry { layout, bytes })
    }

    /// Shows `overlay` (IME text) in its line, or none. The wrap index follows: the line's rows
    /// are counted with the overlay, and recounted without it when it goes.
    pub fn set_overlay(&mut self, overlay: Option<Overlay>, table: &PieceTable, widths: &Widths) {
        let old = self.overlay.take().map(|o| o.line);
        let new = overlay.as_ref().map(|o| o.line);
        for line in [old, new].into_iter().flatten() {
            self.cache.remove(&line);
        }
        self.overlay = overlay;
        for line in [old, new].into_iter().flatten() {
            if line < table.line_count() {
                let _ = self.entry(line, table, widths);
            }
        }
    }

    /// Updates the caches after a text change (`table` is the text after it).
    pub fn apply(&mut self, change: TextChange, table: &PieceTable, widths: &Widths) {
        let delta = change.line_delta();
        let old = std::mem::take(&mut self.cache);
        self.cache_bytes = 0;
        for (line, e) in old {
            let new_line = if line < change.first_line {
                line
            } else if line > change.old_last_line {
                (line as isize + delta) as usize
            } else {
                continue;
            };
            self.cache_bytes += e.bytes.len() + 64;
            self.cache.insert(new_line, e);
        }
        if let Some(rows) = &mut self.rows {
            let revision = Some(widths.revision());
            rows.apply_change_with_revision(change, table, self.params, revision, |v| widths.cells(v));
        }
        self.recount_overlay(table, widths);
    }

    // MARK: Rows

    pub fn total_rows(&self, table: &PieceTable) -> usize {
        self.rows.as_ref().map_or(table.line_count(), RowIndex::total_rows)
    }

    pub fn row_count(&self, line: usize) -> usize {
        self.rows.as_ref().map_or(1, |r| r.row_count(line))
    }

    pub fn first_row(&self, line: usize) -> usize {
        self.rows.as_ref().map_or(line, |r| r.first_row(line))
    }

    /// (line, sub-row) of a visual row.
    pub fn position(&self, row: usize, table: &PieceTable) -> RowPosition {
        match &self.rows {
            Some(r) => r.position_of_row(row),
            None => RowPosition::new(row.min(table.line_feeds()), 0),
        }
    }

    fn rebuild_wrap_index(&mut self, table: &PieceTable, widths: &Widths) {
        if !self.is_wrapping() {
            self.rows = None;
            return;
        }
        let mut index = RowIndex::new(table.line_count());
        // Configured before use, so counts set while drawing before the first measuring are kept.
        index.configure(self.params, Some(widths.revision()));
        if table.len() < MEASURE_AT_ONCE {
            index.measure_chunk_with_revision(table, self.params, Some(widths.revision()), |v| widths.cells(v), usize::MAX, None);
        }
        self.rows = Some(index);
        self.recount_overlay(table, widths);
    }

    /// Measures wrapped rows for about `budget`. Returns true if more remain.
    pub fn measure_step(&mut self, table: &PieceTable, widths: &Widths, budget: Duration) -> bool {
        let Some(rows) = &mut self.rows else { return false };
        let revision = Some(widths.revision());
        rows.measure_chunk_with_revision(table, self.params, revision, |v| widths.cells(v), usize::MAX, Some(budget));
        let more = rows.measured_up_to() < table.line_count();
        // Measuring counts the document's text: the line under the overlay is counted as shown.
        self.recount_overlay(table, widths);
        more
    }

    fn recount_overlay(&mut self, table: &PieceTable, widths: &Widths) {
        if let Some(line) = self.overlay.as_ref().map(|o| o.line) {
            if line < table.line_count() {
                self.cache.remove(&line);
                let _ = self.entry(line, table, widths);
            }
        }
    }

    // MARK: Geometry

    /// Cell (absolute within the line) and sub-row of byte `rel` in a line entry.
    pub fn cell_and_row(&self, e: &LineEntry, rel: usize, widths: &Widths) -> (usize, usize) {
        e.layout.cell_and_row(&e.bytes, self.params, |v| widths.cells(v), rel)
    }

    /// Byte in the line closest to (fractional) `cell` within sub-row `row`.
    pub fn byte_at(&self, e: &LineEntry, row: usize, cell: f64, widths: &Widths) -> usize {
        e.layout.byte_at_row_cell(&e.bytes, self.params, |v| widths.cells(v), row, cell)
    }

    /// Byte range covering cells `c0..c1` of a line, with partly covered characters.
    pub fn byte_range(&self, e: &LineEntry, c0: usize, c1: usize, widths: &Widths) -> (Range<usize>, usize, usize) {
        e.layout.byte_range_for_cells(&e.bytes, self.params, |v| widths.cells(v), c0, c1)
    }

    /// Mark (byte, cell) at the start of sub-row `row` of a line entry.
    pub fn row_start(e: &LineEntry, row: usize) -> Mark {
        e.layout.rows()[row.min(e.layout.row_count() - 1)]
    }
}
