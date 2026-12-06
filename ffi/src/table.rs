//! Immutable text tables (`PieceTable`) and caret navigation over them.
//!
//! A table handle never changes after creation, so any thread may read it.
//! Offsets and line numbers past the end are clamped (as the Swift `PieceTable` does).

use std::ffi::c_void;

use lightwrite_core::{nav, PieceTable};

use crate::*;

/// An immutable text (opaque). Free with `lw_table_free`.
pub struct LWTable {
    pub(crate) table: PieceTable,
}

/// Sizes of a table.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct LWTableInfo {
    /// Bytes (UTF-8).
    pub length: usize,
    pub line_feeds: usize,
    /// UTF-16 code units.
    pub utf16_length: usize,
}

/// Receives a borrowed byte span, valid only during the call. Return false to stop.
pub type LWSpanCallback = Option<unsafe extern "C" fn(ctx: *mut c_void, bytes: *const u8, len: usize) -> bool>;

/// # Safety
/// `t` must be NULL or a live table.
pub(crate) unsafe fn table_ref<'a>(t: *const LWTable) -> Option<&'a PieceTable> {
    // SAFETY: the caller's contract.
    unsafe { t.as_ref() }.map(|t| &t.table)
}

pub(crate) fn new_table(table: PieceTable) -> *mut LWTable {
    into_handle(LWTable { table })
}

/// An empty table.
#[no_mangle]
pub extern "C" fn lw_table_new_empty() -> *mut LWTable {
    guard_value(std::ptr::null_mut(), || new_table(PieceTable::new()))
}

/// A table holding a copy of `len` bytes (expected to be UTF-8; not checked).
///
/// # Safety
/// `bytes` must point to `len` readable bytes (NULL is allowed when `len` is 0); `out` must be writable.
#[no_mangle]
pub unsafe extern "C" fn lw_table_from_bytes(bytes: *const u8, len: usize, out: *mut *mut LWTable) -> LWStatus {
    guard(|| {
        if out.is_null() {
            return invalid("null argument");
        }
        unsafe { put(out, std::ptr::null_mut()) };
        // SAFETY: the caller's contract.
        let Some(b) = (unsafe { slice(bytes, len) }) else { return invalid("invalid byte buffer") };
        let table = if b.is_empty() { PieceTable::new() } else { PieceTable::from_buffer(std::sync::Arc::new(lightwrite_core::ByteBuffer::from_slice(b))) };
        unsafe { put(out, new_table(table)) };
        LW_STATUS_OK
    })
}

/// Another handle to the same text (cheap: shares pieces).
///
/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_table_clone(t: *const LWTable) -> *mut LWTable {
    guard_value(std::ptr::null_mut(), || match unsafe { table_ref(t) } {
        Some(t) => new_table(t.clone()),
        None => std::ptr::null_mut(),
    })
}

/// Frees a table (NULL is allowed).
///
/// # Safety
/// `t` must come from this library and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn lw_table_free(t: *mut LWTable) {
    unsafe { free_handle(t) }
}

/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_table_info(t: *const LWTable) -> LWTableInfo {
    guard_value(LWTableInfo::default(), || match unsafe { table_ref(t) } {
        Some(t) => LWTableInfo { length: t.len(), line_feeds: t.line_feeds(), utf16_length: t.utf16_len() },
        None => LWTableInfo::default(),
    })
}

/// Runs `f` on the table, or returns `fallback` for NULL or a panic.
///
/// # Safety
/// `t` must be NULL or a live table.
unsafe fn with_table<R>(t: *const LWTable, fallback: R, f: impl FnOnce(&PieceTable) -> R) -> R
where
    R: Copy,
{
    guard_value(fallback, || match unsafe { table_ref(t) } {
        Some(t) => f(t),
        None => fallback,
    })
}

/// 0-based line containing byte `offset` (the last line for offsets past the end).
///
/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_table_line_at(t: *const LWTable, offset: usize) -> usize {
    unsafe { with_table(t, 0, |t| t.line_at(offset)) }
}

/// Byte offset where `line` starts (the text length past the last line).
///
/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_table_line_start(t: *const LWTable, line: usize) -> usize {
    unsafe { with_table(t, 0, |t| t.line_start(line)) }
}

/// Byte offset where `line` ends, excluding its LF (the text length past the last line).
///
/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_table_line_end(t: *const LWTable, line: usize) -> usize {
    unsafe { with_table(t, 0, |t| t.line_end(line)) }
}

/// Start and end of `line` in one lookup.
///
/// # Safety
/// `t` must be a live table; `start` and `end` must be writable (or NULL).
#[no_mangle]
pub unsafe extern "C" fn lw_table_line_range(t: *const LWTable, line: usize, start: *mut usize, end: *mut usize) {
    let (s, e) = unsafe {
        with_table(t, (0, 0), |t| (t.line_start(line), t.line_end(line)))
    };
    unsafe {
        put(start, s);
        put(end, e);
    }
}

/// UTF-16 offset of byte `offset` (the UTF-16 length past the end).
///
/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_table_utf16_offset_at(t: *const LWTable, offset: usize) -> usize {
    unsafe { with_table(t, 0, |t| t.utf16_offset_at(offset)) }
}

/// Byte offset after `units` UTF-16 code units (the length past the end).
///
/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_table_offset_at_utf16(t: *const LWTable, units: usize) -> usize {
    unsafe { with_table(t, 0, |t| t.offset_at_utf16(units)) }
}

/// The byte at `offset`, or 0 past the end.
///
/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_table_byte_at(t: *const LWTable, offset: usize) -> u8 {
    unsafe { with_table(t, 0, |t| if offset < t.len() { t.byte_at(offset) } else { 0 }) }
}

/// Clamps `start..end` to the text.
fn clamp(t: &PieceTable, start: usize, end: usize) -> std::ops::Range<usize> {
    let e = end.min(t.len());
    start.min(e)..e
}

/// Copies the bytes of `start..end` (clamped to the text) into `dst`, at most `capacity` bytes.
/// Returns the number of bytes written.
///
/// # Safety
/// `t` must be a live table; `dst` must be writable for `capacity` bytes (NULL when `capacity` is 0).
#[no_mangle]
pub unsafe extern "C" fn lw_table_copy(t: *const LWTable, start: usize, end: usize, dst: *mut u8, capacity: usize) -> usize {
    guard_value(0, || {
        let Some(t) = (unsafe { table_ref(t) }) else { return 0 };
        // SAFETY: the caller's contract.
        let Some(dst) = (unsafe { out_slice(dst, capacity) }) else { return 0 };
        let r = clamp(t, start, end);
        let r = r.start..r.end.min(r.start + dst.len());
        let mut n = 0;
        t.for_each_span(r, |span| {
            let d = &mut dst[n..n + span.len()];
            // SAFETY: `d` is exactly `span.len()` writable bytes, distinct from `span` (Swift's buffer).
            unsafe { std::ptr::copy_nonoverlapping(span.as_ptr(), d.as_mut_ptr().cast::<u8>(), span.len()) };
            n += span.len();
            true
        });
        n
    })
}

/// Calls `cb` with the contiguous spans covering `start..end` (clamped), in order, until it returns false.
///
/// # Safety
/// `t` must be a live table; `cb` must not keep the pointers after returning.
#[no_mangle]
pub unsafe extern "C" fn lw_table_for_each_span(t: *const LWTable, start: usize, end: usize, ctx: *mut c_void, cb: LWSpanCallback) -> LWStatus {
    guard(|| {
        let (Some(t), Some(cb)) = (unsafe { table_ref(t) }, cb) else { return invalid("null argument") };
        t.for_each_span(clamp(t, start, end), |span| {
            // SAFETY: the span outlives the call; the callback contract forbids keeping it.
            unsafe { cb(ctx, span.as_ptr(), span.len()) }
        });
        LW_STATUS_OK
    })
}

/// If the whole text is one contiguous span, lends it: valid while this table handle lives.
///
/// # Safety
/// `t` must be a live table; `bytes` and `len` must be writable.
#[no_mangle]
pub unsafe extern "C" fn lw_table_single_span(t: *const LWTable, bytes: *mut *const u8, len: *mut usize) -> bool {
    let span = unsafe {
        with_table(t, None, |t| {
            if t.piece_count() != 1 {
                return None;
            }
            let mut out = None;
            t.for_each_span(0..t.len(), |s| {
                out = Some((s.as_ptr(), s.len()));
                false
            });
            out
        })
    };
    let Some((p, n)) = span else { return false };
    unsafe {
        put(bytes, p);
        put(len, n);
    }
    true
}

// --- Navigation (grapheme clusters and words) ---

/// Start of the character (grapheme cluster) after the one at `offset`.
///
/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_nav_next_character(t: *const LWTable, offset: usize) -> usize {
    unsafe { with_table(t, 0, |t| nav::next_character(t, offset.min(t.len()))) }
}

/// Start of the character (grapheme cluster) before `offset`.
///
/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_nav_previous_character(t: *const LWTable, offset: usize) -> usize {
    unsafe { with_table(t, 0, |t| nav::previous_character(t, offset.min(t.len()))) }
}

/// Nearest character boundary at or before `offset`.
///
/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_nav_snap_to_character(t: *const LWTable, offset: usize) -> usize {
    unsafe { with_table(t, 0, |t| nav::snap_to_character(t, offset.min(t.len()))) }
}

/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_nav_next_word(t: *const LWTable, offset: usize) -> usize {
    unsafe { with_table(t, 0, |t| nav::next_word(t, offset.min(t.len()))) }
}

/// # Safety
/// `t` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_nav_previous_word(t: *const LWTable, offset: usize) -> usize {
    unsafe { with_table(t, 0, |t| nav::previous_word(t, offset.min(t.len()))) }
}

/// The word (or run of spaces / symbols) around `offset`.
///
/// # Safety
/// `t` must be a live table; `start` and `end` must be writable (or NULL).
#[no_mangle]
pub unsafe extern "C" fn lw_nav_word_range(t: *const LWTable, offset: usize, start: *mut usize, end: *mut usize) {
    let (s, e) = unsafe {
        with_table(t, (0, 0), |t| {
            let r = nav::word_range(t, offset.min(t.len()));
            (r.start, r.end)
        })
    };
    unsafe {
        put(start, s);
        put(end, e);
    }
}
