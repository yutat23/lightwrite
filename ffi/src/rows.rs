//! The wrapped-row index of a document (line <-> visual row), for word wrapping.

use std::time::Duration;

use lightwrite_core::rows::RowIndex;
use lightwrite_core::TextChange;

use crate::layout::{params, source};
use crate::table::table_ref;
use crate::*;

/// Row counts per line and a Fenwick tree over them. Use from one thread at a time.
pub struct LWRowIndex {
    index: RowIndex,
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
    guard_value(std::ptr::null_mut(), || into_handle(LWRowIndex { index: RowIndex::new(line_count) }))
}

/// # Safety
/// `r` must come from this library and not be used afterwards (NULL is allowed).
#[no_mangle]
pub unsafe extern "C" fn lw_rows_free(r: *mut LWRowIndex) {
    unsafe { free_handle(r) }
}

/// # Safety
/// `r` must be a live index.
unsafe fn index<'a>(r: *const LWRowIndex) -> Option<&'a RowIndex> {
    unsafe { r.as_ref() }.map(|r| &r.index)
}

/// # Safety
/// `r` must be a live index not used elsewhere during the call.
unsafe fn index_mut<'a>(r: *mut LWRowIndex) -> Option<&'a mut RowIndex> {
    unsafe { r.as_mut() }.map(|r| &mut r.index)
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
        if let Some(i) = unsafe { index_mut(r) } {
            i.set_row_count(line, count);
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
        if let Some(i) = unsafe { index_mut(r) } {
            i.reset(line_count);
        }
    })
}

/// Follows an edit of `t` (the text after it): the changed lines are measured now (up to 20,000),
/// or left to `lw_rows_measure` beyond that. A change of layout parameters or width revision
/// starts over.
///
/// # Safety
/// `r` a live index and `src` (see `LWWidthSource`) not used elsewhere during the call; `t` a live
/// table; `p` readable.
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
        let (Some(i), Some(t), Some(p), Some(w)) = (unsafe { index_mut(r) }, unsafe { table_ref(t) }, params(p), unsafe { source(src) })
        else {
            return invalid("invalid row index arguments");
        };
        let change = TextChange { first_line, old_last_line, new_last_line };
        let revision = w.revision();
        i.apply_change_with_revision(change, t, p, revision, |v| w.cells(v));
        LW_STATUS_OK
    })
}

/// Measures lines from `lw_rows_measured_up_to`, at most `max_lines` and for about `budget_seconds`
/// (negative: no limit). Returns the number of lines measured.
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
        let (Some(i), Some(t), Some(p), Some(w)) = (unsafe { index_mut(r) }, unsafe { table_ref(t) }, params(p), unsafe { source(src) })
        else {
            return 0;
        };
        let budget = (budget_seconds >= 0.0).then(|| Duration::try_from_secs_f64(budget_seconds).unwrap_or(Duration::MAX));
        let revision = w.revision();
        i.measure_chunk_with_revision(t, p, revision, |v| w.cells(v), max_lines, budget)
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
            let p = LWLayoutParams { tab_width: 4, wrap_columns: 24, ascii_width: 6 };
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
}
