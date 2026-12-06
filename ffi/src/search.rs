//! Regular expressions (PCRE2), document snapshots and find / replace.
//!
//! Regex, snapshot and cancel handles may be shared between threads; a matcher is used by one
//! thread at a time.

use std::ffi::c_void;
use std::sync::Arc;

use lightwrite_core::search::{self, CancelToken, Matcher, Regex, RegexError, ReplacementTemplate, SearchOptions};
use lightwrite_core::TextSnapshot;

use crate::*;

/// A compiled pattern (opaque, shareable). Free with `lw_regex_free`.
pub struct LWRegex {
    regex: Arc<Regex>,
}

/// Matching state for one thread (opaque). Free with `lw_matcher_free`.
pub struct LWMatcher {
    matcher: Matcher,
}

/// A contiguous, immutable copy of (or view on) one text (opaque, shareable). Free with `lw_snapshot_free`.
pub struct LWSnapshot {
    snapshot: TextSnapshot,
}

/// A cancellation flag (opaque, shareable). Free with `lw_cancel_free`.
pub struct LWCancel {
    token: CancelToken,
}

/// # Safety
/// `c` must be a live cancel token or NULL.
pub(crate) unsafe fn cancel_ref<'a>(c: *const LWCancel) -> Option<&'a CancelToken> {
    unsafe { c.as_ref() }.map(|c| &c.token)
}

/// A byte range; a capture group that did not take part is `{SIZE_MAX, SIZE_MAX}`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LWRange {
    pub start: usize,
    pub end: usize,
}

/// How the find text is read.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct LWSearchOptions {
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
}

/// Receives a group name (UTF-8, `len` bytes, valid only during the call) and its group number.
pub type LWGroupNameCallback = Option<unsafe extern "C" fn(ctx: *mut c_void, name: *const u8, len: usize, group: usize)>;
/// Receives ranges, valid only during the call.
pub type LWRangesCallback = Option<unsafe extern "C" fn(ctx: *mut c_void, ranges: *const LWRange, count: usize)>;
/// Receives the fraction of the work done (0…1).
pub type LWProgressCallback = Option<unsafe extern "C" fn(ctx: *mut c_void, fraction: f64)>;

/// A pattern did not compile, or a search was stopped by a matching error (match limit, …);
/// the message says which.
pub const LW_STATUS_REGEX: LWStatus = 7;

/// Result of `lw_matcher_find` / `lw_find_*`.
pub const LW_FOUND: i32 = 1;
pub const LW_NOT_FOUND: i32 = 0;
/// Matching stopped with an error (message in `lw_last_error_message`).
pub const LW_MATCH_ERROR: i32 = -1;

const UNSET: LWRange = LWRange { start: usize::MAX, end: usize::MAX };

fn compiled(result: Result<Regex, RegexError>, out: *mut *mut LWRegex, error_offset: *mut usize) -> LWStatus {
    match result {
        Ok(r) => {
            unsafe { put(out, into_handle(LWRegex { regex: Arc::new(r) })) };
            LW_STATUS_OK
        }
        Err(e) => {
            unsafe { put(error_offset, e.offset) };
            set_error(e.message);
            LW_STATUS_REGEX
        }
    }
}

/// Compiles the find text: literal unless `options.regex`, whole words, case. On a bad pattern
/// returns `LW_STATUS_REGEX` with PCRE2's message and `*error_offset` (byte offset in the pattern).
///
/// # Safety
/// `pattern` must point to `len` bytes of UTF-8; `options` readable; `out` and `error_offset` writable.
#[no_mangle]
pub unsafe extern "C" fn lw_regex_new(
    pattern: *const u8,
    len: usize,
    options: *const LWSearchOptions,
    out: *mut *mut LWRegex,
    error_offset: *mut usize,
) -> LWStatus {
    guard(|| {
        if out.is_null() {
            return invalid("null argument");
        }
        unsafe { put(out, std::ptr::null_mut()) };
        let Some(o) = (unsafe { options.as_ref() }) else { return invalid("null argument") };
        let Some(p) = (unsafe { slice(pattern, len) }).and_then(|b| std::str::from_utf8(b).ok()) else {
            return invalid("pattern is not UTF-8");
        };
        let options = SearchOptions { regex: o.regex, case_sensitive: o.case_sensitive, whole_word: o.whole_word };
        compiled(Regex::new(p, options), out, error_offset)
    })
}

/// Compiles a PCRE2 pattern as is (UTF, Unicode properties, multiline).
///
/// # Safety
/// As `lw_regex_new`.
#[no_mangle]
pub unsafe extern "C" fn lw_regex_new_raw(pattern: *const u8, len: usize, caseless: bool, out: *mut *mut LWRegex, error_offset: *mut usize) -> LWStatus {
    guard(|| {
        if out.is_null() {
            return invalid("null argument");
        }
        unsafe { put(out, std::ptr::null_mut()) };
        let Some(p) = (unsafe { slice(pattern, len) }).and_then(|b| std::str::from_utf8(b).ok()) else {
            return invalid("pattern is not UTF-8");
        };
        compiled(Regex::from_raw(p, caseless), out, error_offset)
    })
}

/// # Safety
/// `r` must come from this library and not be used afterwards (NULL is allowed).
#[no_mangle]
pub unsafe extern "C" fn lw_regex_free(r: *mut LWRegex) {
    unsafe { free_handle(r) }
}

/// Number of capture groups (not counting group 0).
///
/// # Safety
/// `r` must be a live regex.
#[no_mangle]
pub unsafe extern "C" fn lw_regex_capture_count(r: *const LWRegex) -> usize {
    guard_value(0, || unsafe { r.as_ref() }.map_or(0, |r| r.regex.capture_count()))
}

/// Calls `cb` once per named group.
///
/// # Safety
/// `r` must be a live regex; `cb` must not keep the name pointer.
#[no_mangle]
pub unsafe extern "C" fn lw_regex_group_names(r: *const LWRegex, ctx: *mut c_void, cb: LWGroupNameCallback) {
    guard_value((), || {
        let (Some(r), Some(cb)) = (unsafe { r.as_ref() }, cb) else { return };
        // Our own reference: the names stay valid even if the callback frees the handle.
        let regex = Arc::clone(&r.regex);
        for (name, &group) in regex.group_names() {
            // SAFETY: `name` outlives the call; the callback contract forbids keeping it.
            unsafe { cb(ctx, name.as_ptr(), name.len(), group) };
        }
    })
}

/// A matcher for `r` (keeps the regex alive).
///
/// # Safety
/// `r` must be a live regex.
#[no_mangle]
pub unsafe extern "C" fn lw_matcher_new(r: *const LWRegex) -> *mut LWMatcher {
    guard_value(std::ptr::null_mut(), || match unsafe { r.as_ref() } {
        Some(r) => into_handle(LWMatcher { matcher: r.regex.matcher() }),
        None => std::ptr::null_mut(),
    })
}

/// # Safety
/// `m` must come from this library and not be used afterwards (NULL is allowed).
#[no_mangle]
pub unsafe extern "C" fn lw_matcher_free(m: *mut LWMatcher) {
    unsafe { free_handle(m) }
}

/// First match starting at or after `from` and no later than `start_limit` (`SIZE_MAX`: no limit).
/// `subject` is the whole text, so anchors and lookbehind see the real context. On a match, writes
/// up to `capacity` groups (group 0 first) to `groups`. Returns `LW_FOUND`, `LW_NOT_FOUND` or `LW_MATCH_ERROR`.
///
/// # Safety
/// `m` must be a live matcher used by no other thread; `subject` must point to `len` bytes; `groups` writable for `capacity`.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn lw_matcher_find(
    m: *mut LWMatcher,
    subject: *const u8,
    len: usize,
    from: usize,
    start_limit: usize,
    not_empty_at_start: bool,
    groups: *mut LWRange,
    capacity: usize,
) -> i32 {
    guard_value(LW_MATCH_ERROR, || {
        let Some(m) = (unsafe { m.as_mut() }) else {
            set_error("null argument");
            return LW_MATCH_ERROR;
        };
        if capacity > 0 && (groups.is_null() || !groups.is_aligned()) {
            set_error("invalid buffer");
            return LW_MATCH_ERROR;
        }
        let Some(subject) = (unsafe { slice(subject, len) }) else {
            set_error("invalid buffer");
            return LW_MATCH_ERROR;
        };
        let limit = (start_limit != usize::MAX).then_some(start_limit);
        let found = m.matcher.find_at(subject, from, limit, not_empty_at_start);
        // The subject is no longer borrowed, so the output may even share its memory.
        match found {
            Some(found) => {
                let Some(out) = (unsafe { out_slice(groups, capacity) }) else { return LW_MATCH_ERROR };
                for (o, g) in out.iter_mut().zip(&found.groups) {
                    o.write(g.as_ref().map_or(UNSET, |r| LWRange { start: r.start, end: r.end }));
                }
                LW_FOUND
            }
            None => not_found(&m.matcher),
        }
    })
}

fn not_found(m: &Matcher) -> i32 {
    match m.last_error() {
        Some(e) => {
            set_error(e);
            LW_MATCH_ERROR
        }
        None => LW_NOT_FOUND,
    }
}

/// A snapshot of `table`: unedited text is shared, edited text is copied once (to a private
/// temporary file when large, or to memory if that fails).
///
/// # Safety
/// `table` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_snapshot_new(table: *const LWTable) -> *mut LWSnapshot {
    guard_value(std::ptr::null_mut(), || match unsafe { table_ref(table) } {
        Some(t) => {
            let snapshot = TextSnapshot::new(t).unwrap_or_else(|_| TextSnapshot::in_memory(t));
            into_handle(LWSnapshot { snapshot })
        }
        None => std::ptr::null_mut(),
    })
}

/// # Safety
/// `s` must come from this library and not be used afterwards (NULL is allowed).
#[no_mangle]
pub unsafe extern "C" fn lw_snapshot_free(s: *mut LWSnapshot) {
    unsafe { free_handle(s) }
}

/// Lends the snapshot's bytes: valid while the snapshot handle lives. Empty text gives a non-NULL pointer.
///
/// # Safety
/// `s` must be a live snapshot; `bytes` and `len` writable.
#[no_mangle]
pub unsafe extern "C" fn lw_snapshot_bytes(s: *const LWSnapshot, bytes: *mut *const u8, len: *mut usize) {
    let (p, n) = guard_value((std::ptr::NonNull::<u8>::dangling().as_ptr().cast_const(), 0), || match unsafe { s.as_ref() } {
        Some(s) if !s.snapshot.is_empty() => (s.snapshot.as_bytes().as_ptr(), s.snapshot.len()),
        _ => (std::ptr::NonNull::<u8>::dangling().as_ptr().cast_const(), 0),
    });
    unsafe {
        put(bytes, p);
        put(len, n);
    }
}

#[no_mangle]
pub extern "C" fn lw_cancel_new() -> *mut LWCancel {
    guard_value(std::ptr::null_mut(), || into_handle(LWCancel { token: CancelToken::new() }))
}

/// # Safety
/// `c` must come from this library and not be used afterwards (NULL is allowed).
#[no_mangle]
pub unsafe extern "C" fn lw_cancel_free(c: *mut LWCancel) {
    unsafe { free_handle(c) }
}

/// # Safety
/// `c` must be a live cancel token.
#[no_mangle]
pub unsafe extern "C" fn lw_cancel(c: *const LWCancel) {
    if let Some(c) = unsafe { c.as_ref() } {
        c.token.cancel()
    }
}

/// # Safety
/// `c` must be a live cancel token.
#[no_mangle]
pub unsafe extern "C" fn lw_cancel_is_cancelled(c: *const LWCancel) -> bool {
    unsafe { c.as_ref() }.is_some_and(|c| c.token.is_cancelled())
}

/// # Safety
/// `m` live and unshared; `s` live; `start` / `end` writable.
unsafe fn find(
    m: *mut LWMatcher,
    s: *const LWSnapshot,
    start: *mut usize,
    end: *mut usize,
    f: impl FnOnce(&mut Matcher, &TextSnapshot) -> Option<std::ops::Range<usize>>,
) -> i32 {
    guard_value(LW_MATCH_ERROR, || {
        let (Some(m), Some(s)) = (unsafe { m.as_mut() }, unsafe { s.as_ref() }) else {
            set_error("null argument");
            return LW_MATCH_ERROR;
        };
        match f(&mut m.matcher, &s.snapshot) {
            Some(r) => {
                unsafe {
                    put(start, r.start);
                    put(end, r.end);
                }
                LW_FOUND
            }
            None => not_found(&m.matcher),
        }
    })
}

/// First match at or after `from`; with `wrap`, then from the top. Returns `LW_FOUND` (range in `*start..*end`),
/// `LW_NOT_FOUND` or `LW_MATCH_ERROR`.
///
/// # Safety
/// `m` must be a live matcher used by no other thread; `s` a live snapshot; `start` / `end` writable.
#[no_mangle]
pub unsafe extern "C" fn lw_find_next(m: *mut LWMatcher, s: *const LWSnapshot, from: usize, wrap: bool, start: *mut usize, end: *mut usize) -> i32 {
    unsafe { find(m, s, start, end, |m, s| search::find_next(m, s, from, wrap)) }
}

/// Last match starting before `before`; with `wrap`, then from the bottom. Results as `lw_find_next`.
///
/// # Safety
/// As `lw_find_next`.
#[no_mangle]
pub unsafe extern "C" fn lw_find_previous(m: *mut LWMatcher, s: *const LWSnapshot, before: usize, wrap: bool, start: *mut usize, end: *mut usize) -> i32 {
    unsafe { find(m, s, start, end, |m, s| search::find_previous(m, s, before.min(s.len()), wrap)) }
}

/// All matches inside `start..end` (or the whole text without `has_range`). Passes up to `limit`
/// ranges to `cb` (once, before returning), counts all in `*total`. `*error` is set when a matching
/// error stopped the search early (message in `lw_last_error_message`). `cancel` may be NULL.
///
/// # Safety
/// `r` a live regex, `s` a live snapshot, `cancel` NULL or live; `cb` must not keep the pointer; outputs writable.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn lw_find_all(
    r: *const LWRegex,
    s: *const LWSnapshot,
    has_range: bool,
    start: usize,
    end: usize,
    limit: usize,
    cancel: *const LWCancel,
    ctx: *mut c_void,
    cb: LWRangesCallback,
    total: *mut usize,
    error: *mut bool,
) -> LWStatus {
    guard(|| {
        unsafe {
            put(total, 0);
            put(error, false);
        }
        let (Some(r), Some(s), Some(cb)) = (unsafe { r.as_ref() }, unsafe { s.as_ref() }, cb) else { return invalid("null argument") };
        let cancel = unsafe { cancel.as_ref() }.map(|c| &c.token);
        let len = s.snapshot.len();
        if has_range && start > len {
            // A scope past the end holds nothing (not even an empty match at the end).
            unsafe { cb(ctx, std::ptr::null(), 0) };
            return LW_STATUS_OK;
        }
        let range = has_range.then(|| start..end.min(len).max(start));
        let result = search::find_all(&r.regex, &s.snapshot, range, limit, cancel);
        let ranges: Vec<LWRange> = result.ranges.iter().map(|r| LWRange { start: r.start, end: r.end }).collect();
        // SAFETY: `ranges` outlives the call; the callback contract forbids keeping it.
        unsafe { cb(ctx, ranges.as_ptr(), ranges.len()) };
        unsafe { put(total, result.total) };
        if let Some(e) = result.error {
            set_error(e);
            unsafe { put(error, true) };
        }
        LW_STATUS_OK
    })
}

/// Builds the text with every match inside `start..end` (or everywhere) replaced by `template`
/// (`$1`, `${name}`, `\n`… when `template_regex`; literal otherwise). On success `*out` is the new
/// table and `*count` the number of replacements; `*out` stays NULL when cancelled or nothing matched.
/// `LW_STATUS_REGEX` when a matching error stopped it. `progress` (may be NULL) gets the fraction done every 4 MiB.
/// Callbacks must not free or use `r`, `s` or `cancel` (other than `lw_cancel`).
///
/// # Safety
/// `r` a live regex, `s` a live snapshot, `cancel` NULL or live, `template` `template_len` bytes of UTF-8; outputs writable.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn lw_replace_all(
    r: *const LWRegex,
    template: *const u8,
    template_len: usize,
    template_regex: bool,
    s: *const LWSnapshot,
    has_range: bool,
    start: usize,
    end: usize,
    cancel: *const LWCancel,
    ctx: *mut c_void,
    progress: LWProgressCallback,
    out: *mut *mut LWTable,
    count: *mut usize,
) -> LWStatus {
    guard(|| {
        unsafe {
            put(out, std::ptr::null_mut());
            put(count, 0);
        }
        let (Some(r), Some(s)) = (unsafe { r.as_ref() }, unsafe { s.as_ref() }) else { return invalid("null argument") };
        let Some(t) = (unsafe { slice(template, template_len) }).and_then(|b| std::str::from_utf8(b).ok()) else {
            return invalid("template is not UTF-8");
        };
        let template = ReplacementTemplate::new(t, template_regex);
        let cancel = unsafe { cancel.as_ref() }.map(|c| &c.token);
        let len = s.snapshot.len();
        if has_range && start > len {
            return LW_STATUS_OK;
        }
        let range = has_range.then(|| start..end.min(len).max(start));
        let report = |f: f64| {
            if let Some(p) = progress {
                // SAFETY: plain callback.
                unsafe { p(ctx, f) }
            }
        };
        match search::replace_all(&r.regex, &template, &s.snapshot, range, cancel, report) {
            Ok(Some(result)) => {
                let table = if result.buffer.is_empty() {
                    lightwrite_core::PieceTable::new()
                } else {
                    lightwrite_core::PieceTable::from_buffer(Arc::new(result.buffer))
                };
                unsafe {
                    put(count, result.count);
                    put(out, new_table(table));
                }
                LW_STATUS_OK
            }
            Ok(None) => LW_STATUS_OK,
            Err(search::ReplaceAllError::Regex(e)) => {
                set_error(e.message);
                LW_STATUS_REGEX
            }
            Err(search::ReplaceAllError::Io(e)) => {
                set_error_os(e.to_string(), e.raw_os_error().unwrap_or(0));
                LW_STATUS_IO
            }
        }
    })
}

/// Sends to `cb`, once, `template` expanded for one match: `groups` (`group_count` of them, group 0
/// first, unset groups as `SIZE_MAX..SIZE_MAX`) are byte ranges in `subject`; `r` resolves `${name}`.
///
/// # Safety
/// `r` a live regex, `template` `template_len` bytes, `subject` `len` bytes, `groups` readable for `group_count`.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn lw_template_expand(
    r: *const LWRegex,
    template: *const u8,
    template_len: usize,
    template_regex: bool,
    subject: *const u8,
    len: usize,
    groups: *const LWRange,
    group_count: usize,
    ctx: *mut c_void,
    cb: LWBytesCallback,
) -> LWStatus {
    guard(|| {
        let (Some(r), Some(cb)) = (unsafe { r.as_ref() }, cb) else { return invalid("null argument") };
        let Some(t) = (unsafe { slice(template, template_len) }).and_then(|b| std::str::from_utf8(b).ok()) else {
            return invalid("template is not UTF-8");
        };
        let (Some(subject), Some(groups)) = (unsafe { slice(subject, len) }, unsafe { slice(groups, group_count) }) else {
            return invalid("invalid buffer");
        };
        let mut m = search::Match { groups: Vec::with_capacity(groups.len()) };
        for g in groups {
            if g.start == usize::MAX && g.end == usize::MAX {
                m.groups.push(None);
            } else if g.start <= g.end && g.end <= subject.len() {
                m.groups.push(Some(g.start..g.end));
            } else {
                return invalid("group outside the subject");
            }
        }
        let out = ReplacementTemplate::new(t, template_regex).expand(&m, subject, r.regex.group_names());
        // SAFETY: plain callback; `out` is ours.
        unsafe { cb(ctx, out.as_ptr(), out.len()) };
        LW_STATUS_OK
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn find_and_replace() {
        let text = "a1 b22 c333";
        let mut t = ptr::null_mut();
        unsafe {
            assert_eq!(lw_table_from_bytes(text.as_ptr(), text.len(), &mut t), LW_STATUS_OK);
            let mut r = ptr::null_mut();
            let mut off = 0;
            let o = LWSearchOptions { regex: true, case_sensitive: true, whole_word: false };
            assert_eq!(lw_regex_new("(".as_ptr(), 1, &o, &mut r, &mut off), LW_STATUS_REGEX);
            assert!(r.is_null());
            let p = "(?<d>\\d+)";
            assert_eq!(lw_regex_new(p.as_ptr(), p.len(), &o, &mut r, &mut off), LW_STATUS_OK);
            assert_eq!(lw_regex_capture_count(r), 1);

            let s = lw_snapshot_new(t);
            let m = lw_matcher_new(r);
            let (mut a, mut b) = (0, 0);
            assert_eq!(lw_find_next(m, s, 3, false, &mut a, &mut b), LW_FOUND);
            assert_eq!((a, b), (4, 6));
            assert_eq!(lw_find_previous(m, s, 4, false, &mut a, &mut b), LW_FOUND);
            assert_eq!((a, b), (1, 2));
            let mut g = [UNSET; 2];
            assert_eq!(lw_matcher_find(m, text.as_ptr(), text.len(), 0, usize::MAX, false, g.as_mut_ptr(), 2), LW_FOUND);
            assert_eq!((g[1].start, g[1].end), (1, 2));
            assert_eq!(lw_matcher_find(m, text.as_ptr(), text.len(), 99, usize::MAX, false, g.as_mut_ptr(), 2), LW_MATCH_ERROR);

            unsafe extern "C" fn collect(ctx: *mut c_void, ranges: *const LWRange, n: usize) {
                let v = unsafe { &mut *(ctx as *mut Vec<(usize, usize)>) };
                v.extend(unsafe { std::slice::from_raw_parts(ranges, n) }.iter().map(|r| (r.start, r.end)));
            }
            let mut v: Vec<(usize, usize)> = Vec::new();
            let (mut total, mut err) = (0, false);
            let st = lw_find_all(r, s, false, 0, 0, 2, ptr::null(), &mut v as *mut _ as *mut c_void, Some(collect), &mut total, &mut err);
            assert_eq!((st, total, err), (LW_STATUS_OK, 3, false));
            assert_eq!(v, vec![(1, 2), (4, 6)]);

            let tpl = "<${d}>";
            let (mut out, mut n) = (ptr::null_mut(), 0);
            let st = lw_replace_all(r, tpl.as_ptr(), tpl.len(), true, s, false, 0, 0, ptr::null(), ptr::null_mut(), None, &mut out, &mut n);
            assert_eq!((st, n), (LW_STATUS_OK, 3));
            let info = lw_table_info(out);
            let mut buf = vec![0u8; info.length];
            lw_table_copy(out, 0, usize::MAX, buf.as_mut_ptr(), buf.len());
            assert_eq!(buf, b"a<1> b<22> c<333>");

            // Cancelled before starting: no table.
            let c = lw_cancel_new();
            lw_cancel(c);
            let (mut out2, mut n2) = (ptr::null_mut(), 0);
            let st = lw_replace_all(r, tpl.as_ptr(), tpl.len(), true, s, false, 0, 0, c, ptr::null_mut(), None, &mut out2, &mut n2);
            assert_eq!((st, n2), (LW_STATUS_OK, 0));
            assert!(out2.is_null());

            unsafe extern "C" fn bytes(ctx: *mut c_void, p: *const u8, n: usize) {
                let v = unsafe { &mut *(ctx as *mut Vec<u8>) };
                v.extend_from_slice(unsafe { std::slice::from_raw_parts(p, n) });
            }
            let g = [LWRange { start: 3, end: 6 }, LWRange { start: 4, end: 6 }];
            let tpl = "[${d}|$1|$2|\\t]";
            let mut e: Vec<u8> = Vec::new();
            let ctx = &mut e as *mut _ as *mut c_void;
            let st = lw_template_expand(r, tpl.as_ptr(), tpl.len(), true, text.as_ptr(), text.len(), g.as_ptr(), 2, ctx, Some(bytes));
            assert_eq!((st, e.as_slice()), (LW_STATUS_OK, &b"[22|22||\t]"[..]));
            e.clear();
            let st = lw_template_expand(r, tpl.as_ptr(), tpl.len(), false, text.as_ptr(), text.len(), g.as_ptr(), 2, ctx, Some(bytes));
            assert_eq!((st, e.as_slice()), (LW_STATUS_OK, tpl.as_bytes()));
            let unset = [LWRange { start: 3, end: 6 }, UNSET];
            e.clear();
            let st = lw_template_expand(r, tpl.as_ptr(), tpl.len(), true, text.as_ptr(), text.len(), unset.as_ptr(), 2, ctx, Some(bytes));
            assert_eq!((st, e.as_slice()), (LW_STATUS_OK, &b"[|||\t]"[..]));
            let bad = [LWRange { start: 3, end: 99 }];
            let st = lw_template_expand(r, tpl.as_ptr(), tpl.len(), true, text.as_ptr(), text.len(), bad.as_ptr(), 1, ctx, Some(bytes));
            assert_eq!(st, LW_STATUS_INVALID_ARGUMENT);

            lw_cancel_free(c);
            lw_table_free(out);
            lw_matcher_free(m);
            lw_snapshot_free(s);
            lw_regex_free(r);
            lw_table_free(t);
        }
    }
}
