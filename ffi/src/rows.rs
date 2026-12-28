//! The wrapped-row index of a document (line <-> visual row), for word wrapping.

use std::time::Duration;

use lightwrite_core::rows::RowIndex;
use lightwrite_core::TextChange;

use crate::layout::{params, source, Widths};
use crate::table::table_ref;
use crate::*;

/// Row counts per line and a Fenwick tree over them. Use from one thread at a time. While
/// `lw_rows_apply_change` or `lw_rows_measure` runs, other calls on the index (from its width
/// callback) are refused and freeing it waits for that call.
pub struct LWRowIndex {
    index: RowIndex,
    in_use: InUse,
}

impl Marked for LWRowIndex {
    unsafe fn in_use<'a>(this: *const Self) -> &'a InUse {
        // SAFETY: the caller's contract; only the mark is borrowed.
        unsafe { &*std::ptr::addr_of!((*this).in_use) }
    }
}

/// Position of a visual row: logical line and sub-row.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct LWRowPosition {
    pub line: usize,
    pub sub: usize,
}

/// An index of `line_count` lines, each one row until measured.
#[no_mangle]
pub extern "C" fn lw_rows_new(line_count: usize) -> *mut LWRowIndex {
    guard_value(std::ptr::null_mut(), || into_handle(LWRowIndex { index: RowIndex::new(line_count), in_use: InUse::default() }))
}

/// # Safety
/// `r` must come from this library and not be used afterwards (NULL is allowed).
#[no_mangle]
pub unsafe extern "C" fn lw_rows_free(r: *mut LWRowIndex) {
    unsafe { free_marked(r) }
}

/// None when NULL or in use by an outer call.
///
/// # Safety
/// `r` must be NULL or a live index.
unsafe fn index<'a>(r: *const LWRowIndex) -> Option<&'a RowIndex> {
    if unsafe { is_busy(r) } {
        return None;
    }
    unsafe { r.as_ref() }.map(|r| &r.index)
}

/// The index, borrowed for as long as `b` is held.
///
/// # Safety
/// `b` must mark a live index.
unsafe fn index_mut<'a>(b: &Busy<LWRowIndex>) -> &'a mut RowIndex {
    unsafe { &mut *std::ptr::addr_of_mut!((*b.handle()).index) }
}

/// Total visual rows.
///
/// # Safety
/// `r` must be a live index.
#[no_mangle]
pub unsafe extern "C" fn lw_rows_total(r: *const LWRowIndex) -> usize {
    guard_value(0, || unsafe { index(r) }.map_or(0, RowIndex::total_rows))
}

/// Lines measured so far, in order from the top (lines after it count as one row unless set).
///
/// # Safety
/// `r` must be a live index.
#[no_mangle]
pub unsafe extern "C" fn lw_rows_measured_up_to(r: *const LWRowIndex) -> usize {
    guard_value(0, || unsafe { index(r) }.map_or(0, RowIndex::measured_up_to))
}

/// Rows of `line` (clamped to the last line).
///
/// # Safety
/// `r` must be a live index.
#[no_mangle]
pub unsafe extern "C" fn lw_rows_row_count(r: *const LWRowIndex, line: usize) -> usize {
    guard_value(1, || unsafe { index(r) }.map_or(1, |i| i.row_count(line)))
}

/// First visual row of `line`.
///
/// # Safety
/// `r` must be a live index.
#[no_mangle]
pub unsafe extern "C" fn lw_rows_first_row(r: *const LWRowIndex, line: usize) -> usize {
    guard_value(0, || unsafe { index(r) }.map_or(0, |i| i.first_row(line)))
}

/// Line and sub-row of visual `row` (past the end: the last row).
///
/// # Safety
/// `r` must be a live index.
#[no_mangle]
pub unsafe extern "C" fn lw_rows_position(r: *const LWRowIndex, row: usize) -> LWRowPosition {
    guard_value(LWRowPosition::default(), || {
        unsafe { index(r) }.map_or(LWRowPosition::default(), |i| {
            let p = i.position_of_row(row);
            LWRowPosition { line: p.line, sub: p.sub }
        })
    })
}

/// Sets the row count of one line (for example from a layout made for drawing).
///
/// # Safety
/// `r` must be a live index not used elsewhere during the call.
#[no_mangle]
pub unsafe extern "C" fn lw_rows_set_row_count(r: *mut LWRowIndex, line: usize, count: usize) {
    guard_value((), || {
        if let Some(b) = unsafe { Busy::acquire(r) } {
            unsafe { index_mut(&b) }.set_row_count(line, count);
        }
    })
}

/// Forgets every count: `line_count` lines of one row, nothing measured.
///
/// # Safety
/// `r` must be a live index not used elsewhere during the call.
#[no_mangle]
pub unsafe extern "C" fn lw_rows_reset(r: *mut LWRowIndex, line_count: usize) {
    guard_value((), || {
        if let Some(b) = unsafe { Busy::acquire(r) } {
            unsafe { index_mut(&b) }.reset(line_count);
        }
    })
}

/// Sets the layout parameters and width revision the counts are for, so counts set before the first
/// measuring (`lw_rows_set_row_count`) are kept. Forgets every count if they differ from before.
/// Returns true if they did.
///
/// # Safety
/// `r` a live index and `src` (see `LWWidthSource`) used by no other thread during the call; `p` readable.
#[no_mangle]
pub unsafe extern "C" fn lw_rows_configure(r: *mut LWRowIndex, p: *const LWLayoutParams, src: *const LWWidthSource) -> bool {
    guard_value(false, || {
        let Some(b) = (unsafe { Busy::acquire(r) }) else { return false };
        let (Some(p), Some(w)) = (params(p), unsafe { source(src) }) else {
            set_error("invalid row index arguments");
            return false;
        };
        unsafe { index_mut(&b) }.configure(p, w.revision())
    })
}

/// If the widths changed while `i` was being measured (a scalar estimated by an earlier call without
/// a callback measured differently now), its counts mix both: start over at the new revision.
fn restart_if_widths_changed(i: &mut RowIndex, p: lightwrite_core::layout::LayoutParams, before: Option<u64>, w: &Widths) -> bool {
    let after = w.revision();
    after != before && i.configure(p, after)
}

/// Follows an edit of `t` (the text after it): the changed lines are measured now (up to 20,000),
/// or left to `lw_rows_measure` beyond that. A change of layout parameters or width revision
/// starts over.
///
/// # Safety
/// `r` a live index and `src` (see `LWWidthSource`) used by no other thread during the call; `t` a
/// live table; `p` readable.
#[no_mangle]
pub unsafe extern "C" fn lw_rows_apply_change(
    r: *mut LWRowIndex,
    first_line: usize,
    old_last_line: usize,
    new_last_line: usize,
    t: *const LWTable,
    p: *const LWLayoutParams,
    src: *const LWWidthSource,
) -> LWStatus {
    guard(|| {
        let Some(b) = (unsafe { Busy::acquire(r) }) else { return LW_STATUS_INVALID_ARGUMENT };
        let (Some(t), Some(p), Some(w)) = (unsafe { table_ref(t) }, params(p), unsafe { source(src) }) else {
            return invalid("invalid row index arguments");
        };
        let i = unsafe { index_mut(&b) };
        let change = TextChange { first_line, old_last_line, new_last_line };
        let revision = w.revision();
        i.apply_change_with_revision(change, t, p, revision, |v| w.cells(v));
        restart_if_widths_changed(i, p, revision, &w);
        LW_STATUS_OK
    })
}

/// Measures lines from `lw_rows_measured_up_to`, at most `max_lines` and for about `budget_seconds`
/// (negative: no limit). Returns the number of lines measured (0 if the widths changed during the
/// call, which starts the measuring over).
///
/// # Safety
/// As `lw_rows_apply_change`.
#[no_mangle]
pub unsafe extern "C" fn lw_rows_measure(
    r: *mut LWRowIndex,
    t: *const LWTable,
    p: *const LWLayoutParams,
    src: *const LWWidthSource,
    max_lines: usize,
    budget_seconds: f64,
) -> usize {
    guard_value(0, || {
        let Some(b) = (unsafe { Busy::acquire(r) }) else { return 0 };
        let (Some(t), Some(p), Some(w)) = (unsafe { table_ref(t) }, params(p), unsafe { source(src) }) else {
            set_error("invalid row index arguments");
            return 0;
        };
        let i = unsafe { index_mut(&b) };
        let budget = (budget_seconds >= 0.0).then(|| Duration::try_from_secs_f64(budget_seconds).unwrap_or(Duration::MAX));
        let revision = w.revision();
        let n = i.measure_chunk_with_revision(t, p, revision, |v| w.cells(v), max_lines, budget);
        if restart_if_widths_changed(i, p, revision, &w) { 0 } else { n }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;

    unsafe extern "C" fn wide(_: *mut c_void, v: u32) -> usize {
        if v >= 0x3000 { 12 } else { 6 }
    }

    #[test]
    fn rows_through_the_c_abi() {
        unsafe {
            let text = "ab\n\u{3042}\u{3042}\u{3042}\u{3042}\u{3042}\nc";
            let mut t = std::ptr::null_mut();
            assert_eq!(lw_table_from_bytes(text.as_ptr(), text.len(), &mut t), LW_STATUS_OK);
            let w = lw_widths_new(false);
            let src = LWWidthSource { widths: w, ctx: std::ptr::null_mut(), measure: Some(wide) };
            let p = LWLayoutParams { tab_width: 4, wrap_columns: 24, ascii_width: 6, proportional: false };
            let r = lw_rows_new(3);
            assert_eq!(lw_rows_measure(r, t, &p, &src, usize::MAX, -1.0), 3);
            assert_eq!(lw_rows_measured_up_to(r), 3);
            assert_eq!(lw_rows_total(r), 1 + 3 + 1);
            assert_eq!(lw_rows_row_count(r, 1), 3);
            assert_eq!(lw_rows_first_row(r, 2), 4);
            let pos = lw_rows_position(r, 3);
            assert_eq!((pos.line, pos.sub), (1, 2));

            // Edit: line 0 becomes two lines of three あ each.
            let text2 = "\u{3042}\u{3042}\u{3042}\n\u{3042}\n\u{3042}\u{3042}\u{3042}\u{3042}\u{3042}\nc";
            let mut t2 = std::ptr::null_mut();
            assert_eq!(lw_table_from_bytes(text2.as_ptr(), text2.len(), &mut t2), LW_STATUS_OK);
            assert_eq!(lw_rows_apply_change(r, 0, 0, 1, t2, &p, &src), LW_STATUS_OK);
            assert_eq!(lw_rows_total(r), 2 + 1 + 3 + 1);
            lw_rows_set_row_count(r, 3, 4);
            assert_eq!(lw_rows_total(r), 2 + 1 + 3 + 4);
            lw_rows_reset(r, 4);
            assert_eq!((lw_rows_total(r), lw_rows_measured_up_to(r)), (4, 0));

            lw_rows_free(r);
            lw_widths_free(w);
            lw_table_free(t);
            lw_table_free(t2);
        }
    }

    /// What the callback does to the handles of the outer call.
    struct Reentry {
        w: *mut LWWidths,
        r: *mut LWRowIndex,
        p: LWLayoutParams,
        t: *const LWTable,
        free: bool,
        seen: Vec<(u64, usize, usize, bool, usize)>,
    }

    unsafe extern "C" fn reenter(ctx: *mut c_void, v: u32) -> usize {
        let e = unsafe { &mut *(ctx as *mut Reentry) };
        unsafe {
            let src = LWWidthSource { widths: e.w, ctx, measure: Some(reenter) };
            let nested = lw_widths_cells(&src, v);
            lw_widths_clear_measured(e.w);
            lw_rows_set_row_count(e.r, 0, 9);
            let configured = lw_rows_configure(e.r, &e.p, &src);
            let measured = lw_rows_measure(e.r, e.t, &e.p, &src, usize::MAX, -1.0);
            e.seen.push((lw_widths_revision(e.w), lw_rows_total(e.r), nested, configured, measured));
            if e.free {
                lw_rows_free(e.r);
                lw_widths_free(e.w);
                e.free = false;
            }
        }
        12
    }

    #[test]
    fn callbacks_cannot_reach_the_handles_of_the_outer_call() {
        unsafe {
            let text = "\u{3042}\u{3042}\u{3042}";
            let mut t = std::ptr::null_mut();
            assert_eq!(lw_table_from_bytes(text.as_ptr(), text.len(), &mut t), LW_STATUS_OK);
            let p = LWLayoutParams { tab_width: 4, wrap_columns: 24, ascii_width: 6, proportional: false };
            let mut e = Reentry { w: lw_widths_new(false), r: lw_rows_new(1), p, t, free: false, seen: Vec::new() };
            let src = LWWidthSource { widths: e.w, ctx: &mut e as *mut _ as *mut c_void, measure: Some(reenter) };
            assert_eq!(lw_rows_measure(e.r, t, &p, &src, usize::MAX, -1.0), 1);
            // One measure (あ, then known); every nested call was refused and changed nothing.
            assert_eq!(e.seen, vec![(0, 0, 0, false, 0)]);
            assert_eq!(lw_rows_total(e.r), 2);
            assert_ne!(lw_widths_revision(e.w), 0);

            // Freeing both from the callback: they go when the outer call ends (no use after free).
            lw_widths_clear_measured(e.w);
            e.free = true;
            e.seen.clear();
            let ctx = &mut e as *mut _ as *mut c_void;
            let src = LWWidthSource { widths: e.w, ctx, measure: Some(reenter) };
            assert_eq!(lw_rows_measure(e.r, t, &p, &src, usize::MAX, -1.0), 1);
            assert_eq!(e.seen.len(), 1);
            lw_table_free(t);
        }
    }

    #[test]
    fn widths_changing_during_a_call_start_the_measuring_over() {
        unsafe {
            // Two lines of ββ, wrap at 12 cells: β is estimated at 6 cells first, then measured at 12.
            let text = "\u{3b2}\u{3b2}\n\u{3b2}\u{3b2}";
            let mut t = std::ptr::null_mut();
            assert_eq!(lw_table_from_bytes(text.as_ptr(), text.len(), &mut t), LW_STATUS_OK);
            let w = lw_widths_new(false);
            let p = LWLayoutParams { tab_width: 4, wrap_columns: 12, ascii_width: 6, proportional: false };
            let r = lw_rows_new(2);
            let estimate = LWWidthSource { widths: w, ctx: std::ptr::null_mut(), measure: None };
            assert_eq!(lw_rows_measure(r, t, &p, &estimate, 1, -1.0), 1);
            assert_eq!(lw_rows_row_count(r, 0), 1);
            let measured = LWWidthSource { widths: w, ctx: std::ptr::null_mut(), measure: Some(wide_greek) };
            assert_eq!(lw_rows_measure(r, t, &p, &measured, usize::MAX, -1.0), 0);
            assert_eq!(lw_rows_measured_up_to(r), 0);
            assert_eq!(lw_rows_measure(r, t, &p, &measured, usize::MAX, -1.0), 2);
            assert_eq!((lw_rows_row_count(r, 0), lw_rows_row_count(r, 1)), (2, 2));

            // Counts set before the first measuring survive configuring with the same widths.
            let r2 = lw_rows_new(2);
            assert!(lw_rows_configure(r2, &p, &measured));
            lw_rows_set_row_count(r2, 1, 2);
            assert!(!lw_rows_configure(r2, &p, &measured));
            assert_eq!(lw_rows_measure(r2, t, &p, &measured, 1, -1.0), 1);
            assert_eq!(lw_rows_total(r2), 4);

            lw_rows_free(r);
            lw_rows_free(r2);
            lw_widths_free(w);
            lw_table_free(t);
        }
    }

    unsafe extern "C" fn wide_greek(_: *mut c_void, _: u32) -> usize {
        12
    }
}
