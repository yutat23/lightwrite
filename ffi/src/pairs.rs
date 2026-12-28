//! Brackets, typing in pairs, and other edits planned by the core.
use std::ffi::c_void;

use lightwrite_core::lines;
use lightwrite_core::pairs::{self, BracketPair};
use lightwrite_core::PlannedEdits;

use crate::model::{selections_from, LWSelection};
use crate::*;

/// Byte ranges of an opening bracket and the one closing it.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LWBracketPair {
    pub open_start: usize,
    pub open_end: usize,
    pub close_start: usize,
    pub close_end: usize,
}

unsafe fn put_pair(pair: Option<BracketPair>, out: *mut LWBracketPair) -> bool {
    let Some(BracketPair { open, close }) = pair else { return false };
    unsafe { put(out, LWBracketPair { open_start: open.start, open_end: open.end, close_start: close.start, close_end: close.end }) };
    true
}

/// The pair one of whose brackets touches `caret`, searching up to `limit` bytes. False if none.
///
/// # Safety
/// `t` must be a live table; `out` NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn lw_pairs_matching(t: *const LWTable, caret: usize, limit: usize, out: *mut LWBracketPair) -> bool {
    guard_value(false, || unsafe { table_ref(t) }.is_some_and(|t| unsafe { put_pair(pairs::matching(t, caret, limit), out) }))
}

/// The innermost pair with `start..end` between its brackets, searching up to `limit` bytes each
/// way. False if none.
///
/// # Safety
/// `t` must be a live table; `out` NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn lw_pairs_enclosing(t: *const LWTable, start: usize, end: usize, limit: usize, out: *mut LWBracketPair) -> bool {
    guard_value(false, || unsafe { table_ref(t) }.is_some_and(|t| unsafe { put_pair(pairs::enclosing(t, start..end.max(start), limit), out) }))
}

fn send_plan(plan: Option<PlannedEdits>, ctx: *mut c_void, cb: LWBytesCallback) -> LWStatus {
    let json = plan.map(|PlannedEdits { edits, selections }| {
        serde_json::json!({
            "edits": edits.iter().map(|e| (e.range.start, e.range.end, &e.text)).collect::<Vec<_>>(),
            "selections": selections.iter().map(|s| (s.anchor, s.head)).collect::<Vec<_>>(),
        })
    });
    send(&serde_json::to_vec(&json).unwrap(), ctx, cb)
}

/// Joins the selected lines, or each caret's line with the next: JSON as for `lw_pairs_type`,
/// `null` if there is nothing to join.
///
/// # Safety
/// `t` must be a live table; `(items, count)` readable; `cb` must not keep the pointer.
#[no_mangle]
pub unsafe extern "C" fn lw_lines_join(t: *const LWTable, items: *const LWSelection, count: usize, ctx: *mut c_void, cb: LWBytesCallback) -> LWStatus {
    guard(|| {
        let (Some(t), Some(items)) = (unsafe { table_ref(t) }, unsafe { slice(items, count) }) else {
            return invalid("invalid argument");
        };
        send_plan(lines::join(t, &selections_from(items)), ctx, cb)
    })
}

/// Removes the blanks at the ends of lines (`trim`) and ends the text with a line break
/// (`final_newline`): JSON as for `lw_pairs_type`, `null` if the text is already so.
///
/// # Safety
/// `t` must be a live table; `(items, count)` readable; `cb` must not keep the pointer.
#[no_mangle]
pub unsafe extern "C" fn lw_lines_tidy(
    t: *const LWTable,
    items: *const LWSelection,
    count: usize,
    trim: bool,
    final_newline: bool,
    ctx: *mut c_void,
    cb: LWBytesCallback,
) -> LWStatus {
    guard(|| {
        let (Some(t), Some(items)) = (unsafe { table_ref(t) }, unsafe { slice(items, count) }) else {
            return invalid("invalid argument");
        };
        send_plan(lines::tidy_plan(t, &selections_from(items), trim, final_newline), ctx, cb)
    })
}

/// What typing `typed` does with automatic pairs, or backspace if it is empty: JSON
/// `{"edits": [[start, end, text]…], "selections": [[anchor, head]…]}`, or `null` for the usual edit.
///
/// # Safety
/// `t` must be a live table; `(items, count)` readable; `typed` UTF-8; `cb` must not keep the pointer.
#[no_mangle]
pub unsafe extern "C" fn lw_pairs_type(
    t: *const LWTable,
    items: *const LWSelection,
    count: usize,
    typed: LWStr,
    ctx: *mut c_void,
    cb: LWBytesCallback,
) -> LWStatus {
    guard(|| {
        let (Some(t), Some(items), Some(typed)) = (unsafe { table_ref(t) }, unsafe { slice(items, count) }, unsafe { text(typed) }) else {
            return invalid("invalid argument");
        };
        let sels = selections_from(items);
        let plan = if typed.is_empty() { pairs::delete_backward(t, &sels) } else { pairs::type_text(t, &sels, typed) };
        send_plan(plan, ctx, cb)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    unsafe extern "C" fn collect(ctx: *mut c_void, p: *const u8, n: usize) {
        unsafe { &mut *(ctx as *mut Vec<u8>) }.extend_from_slice(unsafe { std::slice::from_raw_parts(p, n) });
    }

    #[test]
    fn pairs_through_the_c_interface() {
        // SAFETY: every pointer below is live for its call.
        unsafe {
            let s = "f(a) ";
            let mut t = ptr::null_mut();
            assert_eq!(crate::lw_table_from_bytes(s.as_ptr(), s.len(), &mut t), 0);
            let mut p = LWBracketPair::default();
            assert!(lw_pairs_matching(t, 1, 100, &mut p));
            assert_eq!((p.open_start, p.close_end), (1, 4));
            assert!(lw_pairs_enclosing(t, 2, 3, 100, &mut p));
            assert!(!lw_pairs_enclosing(t, 5, 5, 100, &mut p) && !lw_pairs_matching(ptr::null(), 0, 1, &mut p));
            let sel = [LWSelection { anchor: 5, head: 5 }];
            let run = |typed: &str| {
                let mut out: Vec<u8> = Vec::new();
                let typed = LWStr { ptr: typed.as_ptr(), len: typed.len() };
                assert_eq!(lw_pairs_type(t, sel.as_ptr(), 1, typed, &mut out as *mut _ as *mut c_void, Some(collect)), LW_STATUS_OK);
                String::from_utf8(out).unwrap()
            };
            assert_eq!(run("["), r#"{"edits":[[5,5,"[]"]],"selections":[[6,6]]}"#);
            assert_eq!(run("x"), "null");
            assert_eq!(run(""), "null");
            crate::lw_table_free(t);
        }
    }
}
