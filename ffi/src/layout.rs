//! Line layout: character widths, wrapped rows of one line, and walking a line cell by cell.
//!
//! Widths come from an `LWWidthSource`: a width table, asked first, and a measure callback for
//! scalars the table does not know (the result is registered in the table, so each scalar is
//! measured once). Proportional layouts also measure printable ASCII.

use std::cell::RefCell;
use std::ffi::c_void;

use lightwrite_core::layout::{CellWalker, CellWidthTable, LayoutParams, LineLayout, Mark};

use crate::*;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LWLayoutParams {
    pub tab_width: usize,
    /// Wrap width in cells; 0 for no wrapping.
    pub wrap_columns: usize,
    /// Width of one space (also the unit for tab stops).
    pub ascii_width: usize,
    /// Measure printable ASCII individually.
    pub proportional: bool,
}

impl From<LWLayoutParams> for LayoutParams {
    fn from(p: LWLayoutParams) -> Self {
        LayoutParams::new(p.tab_width, (p.wrap_columns > 0).then_some(p.wrap_columns), p.ascii_width)
            .with_proportional(p.proportional)
    }
}

/// A (byte, cell) position relative to the start of a line.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct LWMark {
    pub byte: usize,
    pub cell: usize,
}

impl From<Mark> for LWMark {
    fn from(m: Mark) -> Self {
        Self { byte: m.byte, cell: m.cell }
    }
}

impl From<LWMark> for Mark {
    fn from(m: LWMark) -> Self {
        Mark::new(m.byte, m.cell)
    }
}

/// One character of a line: its scalar, UTF-8 length and width in cells.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct LWCellStep {
    pub scalar: u32,
    pub len: u32,
    pub width: usize,
}

/// Returns the width in cells of `scalar`.
pub type LWMeasureCallback = Option<unsafe extern "C" fn(ctx: *mut c_void, scalar: u32) -> usize>;

/// Per-scalar cell widths (Rust `CellWidthTable`). Use from one thread at a time. While a call
/// measures through it, other calls on the table are refused and freeing it waits for that call.
pub struct LWWidths {
    table: CellWidthTable,
    in_use: InUse,
}

impl Marked for LWWidths {
    unsafe fn in_use<'a>(this: *const Self) -> &'a InUse {
        // SAFETY: the caller's contract; only the mark is borrowed.
        unsafe { &*std::ptr::addr_of!((*this).in_use) }
    }
}

/// Where widths come from. `widths` may be NULL (then `measure` gives every non-ASCII width);
/// at least one of the two must be set. A call taking a source refuses it (invalid argument) when
/// its table is already in use by an outer call, for example from inside `measure`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LWWidthSource {
    pub widths: *mut LWWidths,
    pub ctx: *mut c_void,
    pub measure: LWMeasureCallback,
}

/// A width function over a source, valid while the source's table and callback are.
pub(crate) struct Widths<'a> {
    table: Option<RefCell<&'a mut CellWidthTable>>,
    ctx: *mut c_void,
    measure: Option<unsafe extern "C" fn(*mut c_void, u32) -> usize>,
    // Dropped after `table`: the table's mark, held for the whole call.
    _busy: Option<Busy<LWWidths>>,
}

impl Widths<'_> {
    /// Revision of the table, if there is one.
    pub(crate) fn revision(&self) -> Option<u64> {
        self.table.as_ref().map(|t| t.borrow().revision())
    }

    /// None if the source has neither table nor callback, or its table is in use by an outer call.
    ///
    /// # Safety
    /// `src.widths` must be a live table or NULL, used by no other thread during the borrow.
    unsafe fn new(src: &LWWidthSource) -> Option<Self> {
        if src.widths.is_null() && src.measure.is_none() {
            return None;
        }
        let busy = if src.widths.is_null() { None } else { Some(unsafe { Busy::acquire(src.widths) }?) };
        // SAFETY: marked, so no other call borrows the table until `busy` drops (after `table`).
        let table = busy.as_ref().map(|b| RefCell::new(unsafe { &mut *std::ptr::addr_of_mut!((*b.handle()).table) }));
        Some(Self { table, ctx: src.ctx, measure: src.measure, _busy: busy })
    }

    pub(crate) fn cells(&self, v: u32) -> usize {
        let Some(table) = &self.table else {
            // SAFETY: the callback's contract.
            return self.measure.map_or(0, |m| unsafe { m(self.ctx, v) });
        };
        if let Some(c) = table.borrow().known_cells(v) {
            return c;
        }
        match self.measure {
            Some(m) => {
                // SAFETY: the callback's contract (it must not use this table).
                let c = unsafe { m(self.ctx, v) };
                let mut t = table.borrow_mut();
                t.register(v, c);
                t.known_cells(v).unwrap_or(c)
            }
            None => table.borrow().cells(v),
        }
    }
}

/// # Safety
/// `p` readable and `src` valid as for [`Widths::new`].
pub(crate) unsafe fn source<'a>(src: *const LWWidthSource) -> Option<Widths<'a>> {
    unsafe { Widths::new(src.as_ref()?) }
}

pub(crate) fn params(p: *const LWLayoutParams) -> Option<LayoutParams> {
    // SAFETY: callers pass NULL or a readable struct.
    unsafe { p.as_ref() }.map(|p| (*p).into())
}

#[no_mangle]
pub extern "C" fn lw_widths_new(full_width_grid: bool) -> *mut LWWidths {
    guard_value(std::ptr::null_mut(), || into_handle(LWWidths { table: CellWidthTable::new(full_width_grid), in_use: InUse::default() }))
}

/// Creates a proportional width cache. Use the same space width as in LWLayoutParams.
#[no_mangle]
pub extern "C" fn lw_widths_new_proportional(space: usize) -> *mut LWWidths {
    guard_value(std::ptr::null_mut(), || into_handle(LWWidths {
        table: CellWidthTable::proportional(space),
        in_use: InUse::default(),
    }))
}

/// Inside a measure callback of a call using `w`, the table is freed when that call ends.
///
/// # Safety
/// `w` must come from this library and not be used afterwards (NULL is allowed).
#[no_mangle]
pub unsafe extern "C" fn lw_widths_free(w: *mut LWWidths) {
    unsafe { free_marked(w) }
}

/// Changes when a width that layouts may have used changes (see `CellWidthTable::revision`).
/// 0 while a call is measuring through `w`.
///
/// # Safety
/// `w` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_widths_revision(w: *const LWWidths) -> u64 {
    guard_value(0, || {
        if unsafe { is_busy(w) } {
            return 0;
        }
        unsafe { w.as_ref() }.map_or(0, |w| w.table.revision())
    })
}

/// Forgets every measured width (not while a call is measuring through `w`).
///
/// # Safety
/// `w` must be a live table not used by another thread during the call.
#[no_mangle]
pub unsafe extern "C" fn lw_widths_clear_measured(w: *mut LWWidths) {
    guard_value((), || {
        if let Some(b) = unsafe { Busy::acquire(w) } {
            // SAFETY: marked for this call.
            unsafe { &mut *std::ptr::addr_of_mut!((*b.handle()).table) }.clear_measured();
        }
    })
}

/// Width of `scalar` in cells from `src` (measuring it if needed).
///
/// # Safety
/// `src` valid as described at `LWWidthSource`; its table not used elsewhere during the call.
#[no_mangle]
pub unsafe extern "C" fn lw_widths_cells(src: *const LWWidthSource, scalar: u32) -> usize {
    guard_value(0, || unsafe { source(src) }.map_or(0, |w| w.cells(scalar)))
}

/// Wrapped rows and checkpoints of one line.
pub struct LWLineLayout {
    layout: LineLayout,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct LWLineLayoutInfo {
    pub byte_length: usize,
    pub total_cells: usize,
    pub row_count: usize,
}

/// Lays out one line (its bytes without the LF); NULL on invalid arguments.
///
/// # Safety
/// `(bytes, len)` readable or `(NULL, 0)`; `params` readable; `src` valid (see `LWWidthSource`).
#[no_mangle]
pub unsafe extern "C" fn lw_line_layout_new(
    bytes: *const u8,
    len: usize,
    params: *const LWLayoutParams,
    src: *const LWWidthSource,
) -> *mut LWLineLayout {
    guard_value(std::ptr::null_mut(), || {
        let (Some(bytes), Some(p), Some(w)) = (unsafe { slice(bytes, len) }, crate::layout::params(params), unsafe { source(src) })
        else {
            set_error("invalid line layout arguments");
            return std::ptr::null_mut();
        };
        into_handle(LWLineLayout { layout: LineLayout::new(bytes, p, |v| w.cells(v)) })
    })
}

/// # Safety
/// `l` must come from this library and not be used afterwards (NULL is allowed).
#[no_mangle]
pub unsafe extern "C" fn lw_line_layout_free(l: *mut LWLineLayout) {
    unsafe { free_handle(l) }
}

/// # Safety
/// `l` must be a live layout.
#[no_mangle]
pub unsafe extern "C" fn lw_line_layout_info(l: *const LWLineLayout) -> LWLineLayoutInfo {
    guard_value(LWLineLayoutInfo::default(), || {
        unsafe { l.as_ref() }.map_or(LWLineLayoutInfo::default(), |l| LWLineLayoutInfo {
            byte_length: l.layout.byte_length(),
            total_cells: l.layout.total_cells(),
            row_count: l.layout.row_count(),
        })
    })
}

/// Copies the start of each row (at most `capacity`); returns the number of rows.
///
/// # Safety
/// `l` must be a live layout; `out` writable for `capacity` marks (or NULL with 0).
#[no_mangle]
pub unsafe extern "C" fn lw_line_layout_rows(l: *const LWLineLayout, out: *mut LWMark, capacity: usize) -> usize {
    guard_value(0, || {
        let (Some(l), Some(out)) = (unsafe { l.as_ref() }, unsafe { out_slice(out, capacity) }) else { return 0 };
        let rows = l.layout.rows();
        for (o, r) in out.iter_mut().zip(rows) {
            o.write((*r).into());
        }
        rows.len()
    })
}

/// Copies the checkpoints (sorted (byte, cell) marks of long lines, at most `capacity`);
/// returns their number.
///
/// # Safety
/// `l` must be a live layout; `out` writable for `capacity` marks (or NULL with 0).
#[no_mangle]
pub unsafe extern "C" fn lw_line_layout_checkpoints(l: *const LWLineLayout, out: *mut LWMark, capacity: usize) -> usize {
    guard_value(0, || {
        let (Some(l), Some(out)) = (unsafe { l.as_ref() }, unsafe { out_slice(out, capacity) }) else { return 0 };
        let marks = l.layout.checkpoints();
        for (o, m) in out.iter_mut().zip(marks) {
            o.write((*m).into());
        }
        marks.len()
    })
}

/// Sub-row containing relative byte `b`.
///
/// # Safety
/// `l` must be a live layout.
#[no_mangle]
pub unsafe extern "C" fn lw_line_layout_row_for_byte(l: *const LWLineLayout, b: usize) -> usize {
    guard_value(0, || unsafe { l.as_ref() }.map_or(0, |l| l.layout.row_for_byte(b)))
}

/// Nearest known (byte, cell) at or before byte `b`.
///
/// # Safety
/// `l` must be a live layout.
#[no_mangle]
pub unsafe extern "C" fn lw_line_layout_mark_before_byte(l: *const LWLineLayout, b: usize) -> LWMark {
    guard_value(LWMark::default(), || unsafe { l.as_ref() }.map_or(LWMark::default(), |l| l.layout.mark_before_byte(b).into()))
}

/// Nearest known (byte, cell) at or before cell `c`, within sub-row `row` (or the whole line if
/// `row` is `SIZE_MAX`).
///
/// # Safety
/// `l` must be a live layout.
#[no_mangle]
pub unsafe extern "C" fn lw_line_layout_mark_before_cell(l: *const LWLineLayout, c: usize, row: usize) -> LWMark {
    guard_value(LWMark::default(), || {
        unsafe { l.as_ref() }.map_or(LWMark::default(), |l| {
            if row == usize::MAX { l.layout.mark_before_cell(c) } else { l.layout.mark_before_cell_in_row(c, row) }.into()
        })
    })
}

/// Cell and sub-row of relative byte `rel` (`bytes` is the line the layout was made from).
///
/// # Safety
/// As `lw_line_layout_new`, plus `l` live and `cell`/`row` writable.
#[no_mangle]
pub unsafe extern "C" fn lw_line_layout_cell_and_row(
    l: *const LWLineLayout,
    bytes: *const u8,
    len: usize,
    params: *const LWLayoutParams,
    src: *const LWWidthSource,
    rel: usize,
    cell: *mut usize,
    row: *mut usize,
) -> LWStatus {
    guard(|| {
        let (Some(l), Some(bytes), Some(p), Some(w)) =
            (unsafe { l.as_ref() }, unsafe { slice(bytes, len) }, crate::layout::params(params), unsafe { source(src) })
        else {
            return invalid("invalid layout arguments");
        };
        let (c, r) = l.layout.cell_and_row(bytes, p, |v| w.cells(v), rel.min(bytes.len()));
        unsafe {
            put(cell, c);
            put(row, r);
        }
        LW_STATUS_OK
    })
}

/// Relative byte closest to the (fractional) cell `cell` in sub-row `row`.
///
/// # Safety
/// As `lw_line_layout_cell_and_row`.
#[no_mangle]
pub unsafe extern "C" fn lw_line_layout_byte_at_row_cell(
    l: *const LWLineLayout,
    bytes: *const u8,
    len: usize,
    params: *const LWLayoutParams,
    src: *const LWWidthSource,
    row: usize,
    cell: f64,
) -> usize {
    guard_value(0, || {
        let (Some(l), Some(bytes), Some(p), Some(w)) =
            (unsafe { l.as_ref() }, unsafe { slice(bytes, len) }, crate::layout::params(params), unsafe { source(src) })
        else {
            return 0;
        };
        let row = row.min(l.layout.row_count() - 1);
        l.layout.byte_at_row_cell(bytes, p, |v| w.cells(v), row, cell)
    })
}

/// Relative byte range covering cells `[c0, c1)`, including partly covered characters, and the
/// cells where it starts and ends.
///
/// # Safety
/// As `lw_line_layout_cell_and_row`; `range`, `start_cell`, `end_cell` writable.
#[no_mangle]
pub unsafe extern "C" fn lw_line_layout_byte_range_for_cells(
    l: *const LWLineLayout,
    bytes: *const u8,
    len: usize,
    params: *const LWLayoutParams,
    src: *const LWWidthSource,
    c0: usize,
    c1: usize,
    range: *mut LWRange,
    start_cell: *mut usize,
    end_cell: *mut usize,
) -> LWStatus {
    guard(|| {
        let (Some(l), Some(bytes), Some(p), Some(w)) =
            (unsafe { l.as_ref() }, unsafe { slice(bytes, len) }, crate::layout::params(params), unsafe { source(src) })
        else {
            return invalid("invalid layout arguments");
        };
        let (r, s, e) = l.layout.byte_range_for_cells(bytes, p, |v| w.cells(v), c0, c1);
        unsafe {
            put(range, LWRange { start: r.start, end: r.end });
            put(start_cell, s);
            put(end_cell, e);
        }
        LW_STATUS_OK
    })
}

/// Number of wrapped rows of a line, without keeping its layout.
///
/// # Safety
/// As `lw_line_layout_new`.
#[no_mangle]
pub unsafe extern "C" fn lw_layout_count_rows(
    bytes: *const u8,
    len: usize,
    params: *const LWLayoutParams,
    src: *const LWWidthSource,
) -> usize {
    guard_value(1, || {
        let (Some(bytes), Some(p), Some(w)) = (unsafe { slice(bytes, len) }, crate::layout::params(params), unsafe { source(src) })
        else {
            return 1;
        };
        LineLayout::count_rows(bytes, p, |v| w.cells(v))
    })
}

/// The character at byte `i` of a line when it starts at `cell`.
///
/// # Safety
/// As `lw_line_layout_new`; `i < len`.
#[no_mangle]
pub unsafe extern "C" fn lw_walk_step(
    bytes: *const u8,
    len: usize,
    params: *const LWLayoutParams,
    src: *const LWWidthSource,
    i: usize,
    cell: usize,
) -> LWCellStep {
    guard_value(LWCellStep::default(), || {
        let (Some(bytes), Some(p), Some(w)) = (unsafe { slice(bytes, len) }, crate::layout::params(params), unsafe { source(src) })
        else {
            return LWCellStep::default();
        };
        if i >= bytes.len() {
            return LWCellStep::default();
        }
        let s = CellWalker::with_params(bytes, p, |v| w.cells(v)).step(i, cell);
        LWCellStep { scalar: s.scalar, len: s.len as u32, width: s.width }
    })
}

/// Cell at byte `target`, walking from `from`.
///
/// # Safety
/// As `lw_line_layout_new`.
#[no_mangle]
pub unsafe extern "C" fn lw_walk_cell_at_byte(
    bytes: *const u8,
    len: usize,
    params: *const LWLayoutParams,
    src: *const LWWidthSource,
    target: usize,
    from: LWMark,
) -> usize {
    guard_value(from.cell, || {
        let (Some(bytes), Some(p), Some(w)) = (unsafe { slice(bytes, len) }, crate::layout::params(params), unsafe { source(src) })
        else {
            return from.cell;
        };
        if from.byte > bytes.len() {
            return from.cell;
        }
        CellWalker::with_params(bytes, p, |v| w.cells(v)).cell_at_byte(target, from.into())
    })
}

/// Character boundary closest to the (fractional) `target_cell`, walking from `from` up to `limit`.
///
/// # Safety
/// As `lw_line_layout_new`.
#[no_mangle]
pub unsafe extern "C" fn lw_walk_byte_nearest_cell(
    bytes: *const u8,
    len: usize,
    params: *const LWLayoutParams,
    src: *const LWWidthSource,
    target_cell: f64,
    from: LWMark,
    limit: usize,
) -> usize {
    guard_value(from.byte, || {
        let (Some(bytes), Some(p), Some(w)) = (unsafe { slice(bytes, len) }, crate::layout::params(params), unsafe { source(src) })
        else {
            return from.byte;
        };
        if from.byte > bytes.len() {
            return from.byte;
        }
        CellWalker::with_params(bytes, p, |v| w.cells(v)).byte_nearest_cell(target_cell, from.into(), limit)
    })
}

/// First character boundary from `from` (up to `limit`) whose end cell is past `target_cell`.
///
/// # Safety
/// As `lw_line_layout_new`.
#[no_mangle]
pub unsafe extern "C" fn lw_walk_byte_at_or_after_cell(
    bytes: *const u8,
    len: usize,
    params: *const LWLayoutParams,
    src: *const LWWidthSource,
    target_cell: usize,
    from: LWMark,
    limit: usize,
) -> LWMark {
    guard_value(from, || {
        let (Some(bytes), Some(p), Some(w)) = (unsafe { slice(bytes, len) }, crate::layout::params(params), unsafe { source(src) })
        else {
            return from;
        };
        if from.byte > bytes.len() {
            return from;
        }
        CellWalker::with_params(bytes, p, |v| w.cells(v)).byte_at_or_after_cell(target_cell, from.into(), limit).into()
    })
}

/// Walks the characters from `from` up to byte `end`, writing one step per character (at most
/// `capacity`; `end - from.byte` is always enough). Returns the number written.
///
/// # Safety
/// As `lw_line_layout_new`; `out` writable for `capacity` steps (or NULL with 0).
#[no_mangle]
pub unsafe extern "C" fn lw_walk_row(
    bytes: *const u8,
    len: usize,
    params: *const LWLayoutParams,
    src: *const LWWidthSource,
    from: LWMark,
    end: usize,
    out: *mut LWCellStep,
    capacity: usize,
) -> usize {
    guard_value(0, || {
        let (Some(bytes), Some(p), Some(w), Some(out)) =
            (unsafe { slice(bytes, len) }, crate::layout::params(params), unsafe { source(src) }, unsafe { out_slice(out, capacity) })
        else {
            return 0;
        };
        let walker = CellWalker::with_params(bytes, p, |v| w.cells(v));
        let end = end.min(bytes.len());
        let (mut i, mut cell, mut n) = (from.byte, from.cell, 0);
        while i < end && n < out.len() {
            let s = walker.step(i, cell);
            out[n].write(LWCellStep { scalar: s.scalar, len: s.len as u32, width: s.width });
            n += 1;
            cell = cell.saturating_add(s.width);
            i += s.len;
        }
        n
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn half_or_full(ctx: *mut c_void, v: u32) -> usize {
        let calls = unsafe { &mut *(ctx as *mut usize) };
        *calls += 1;
        if v >= 0x3000 { 12 } else { 6 }
    }

    #[test]
    fn proportional_ascii_is_measured_once_per_scalar_across_calls() {
        unsafe extern "C" fn advance(ctx: *mut c_void, v: u32) -> usize {
            unsafe { *(ctx as *mut usize) += 1 };
            if v == 'i' as u32 { 264 } else { 834 }
        }
        unsafe {
            let widths = lw_widths_new_proportional(280);
            let mut calls = 0usize;
            let src = LWWidthSource { widths, ctx: &mut calls as *mut usize as *mut c_void, measure: Some(advance) };
            let p = LWLayoutParams { tab_width: 4, wrap_columns: 0, ascii_width: 280, proportional: true };
            let text = b"WWWiiiWW\t i";
            let layout = lw_line_layout_new(text.as_ptr(), text.len(), &p, &src);
            assert!(!layout.is_null());
            assert_eq!(lw_line_layout_info(layout).total_cells, 5600 + 280 + 264);
            let mut steps = [LWCellStep::default(); 11];
            let n = lw_walk_row(text.as_ptr(), text.len(), &p, &src, LWMark::default(), text.len(), steps.as_mut_ptr(), 11);
            assert_eq!(n, text.len());
            assert_eq!((steps[0].width, steps[3].width, steps[8].width), (834, 264, 638));
            assert_eq!(calls, 2);
            lw_line_layout_free(layout);
            lw_widths_free(widths);
        }
    }

    #[test]
    fn layout_measures_each_unknown_scalar_once() {
        unsafe {
            let w = lw_widths_new(false);
            let mut calls = 0usize;
            let src = LWWidthSource { widths: w, ctx: &mut calls as *mut usize as *mut c_void, measure: Some(half_or_full) };
            let p = LWLayoutParams { tab_width: 4, wrap_columns: 8 * 6, ascii_width: 6, proportional: false };
            let line = "ab\u{3042}\u{3042}\u{3044}cdefgh\tx".as_bytes();
            let rev = lw_widths_revision(w);
            let l = lw_line_layout_new(line.as_ptr(), line.len(), &p, &src);
            assert!(!l.is_null());
            assert_eq!(calls, 2, "あ and い measured once each");
            assert_eq!(lw_widths_revision(w), rev, "first registrations keep the revision");
            let info = lw_line_layout_info(l);
            assert_eq!(info.byte_length, line.len());
            assert_eq!(info.row_count, 3, "ab+あああい = 48 | cdefgh+tab = 48 | x");
            let mut rows = [LWMark::default(); 4];
            assert_eq!(lw_line_layout_rows(l, rows.as_mut_ptr(), 4), 3);
            assert_eq!((rows[0].byte, rows[1].byte, rows[2].byte), (0, 11, 18));

            let (mut cell, mut row) = (0, 0);
            assert_eq!(lw_line_layout_cell_and_row(l, line.as_ptr(), line.len(), &p, &src, 5, &mut cell, &mut row), 0);
            assert_eq!((cell, row), (24, 0));
            assert_eq!(lw_line_layout_byte_at_row_cell(l, line.as_ptr(), line.len(), &p, &src, 0, 25.0), 5);

            let mut steps = [LWCellStep::default(); 32];
            let n = lw_walk_row(line.as_ptr(), line.len(), &p, &src, LWMark::default(), line.len(), steps.as_mut_ptr(), 32);
            assert_eq!(n, 13);
            assert_eq!((steps[2].scalar, steps[2].len, steps[2].width), (0x3042, 3, 12));
            assert_eq!(steps[12].scalar, 'x' as u32);
            // The tab starts at cell 84: to the next multiple of 24.
            assert_eq!((steps[11].scalar, steps[11].width), (9, 12));
            assert_eq!(calls, 2);

            assert_eq!(lw_layout_count_rows(line.as_ptr(), line.len(), &p, &src), 3);
            let no_table = LWWidthSource { widths: std::ptr::null_mut(), ctx: &mut calls as *mut usize as *mut c_void, measure: Some(half_or_full) };
            assert_eq!(lw_widths_cells(&no_table, 0x3042), 12);
            lw_line_layout_free(l);
            lw_widths_free(w);
        }
    }
}
