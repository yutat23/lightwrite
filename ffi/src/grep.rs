//! Searching the files of a folder. Workers send results through a bounded channel, and every
//! callback runs on the thread that called `lw_grep_run`, one file's hits at a time.

use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;

use lightwrite_core::grep::{GrepHit, GrepOptions, GrepSearch};
use lightwrite_core::search::{CancelToken, SearchOptions};

use crate::*;

/// A string or path given by the caller: `len` bytes at `ptr`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LWStr {
    pub ptr: *const u8,
    pub len: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LWGrepOptions {
    /// The folder (file system representation).
    pub folder: LWStr,
    /// Glob patterns for file names; none means every file.
    pub file_patterns: *const LWStr,
    pub file_pattern_count: usize,
    /// Glob patterns for file or folder names to skip.
    pub exclude_patterns: *const LWStr,
    pub exclude_pattern_count: usize,
    pub recursive: bool,
    pub include_hidden: bool,
    pub search: LWSearchOptions,
    /// `LW_ENCODING_*`, or `LW_ENCODING_DETECT` for each file.
    pub encoding: u8,
    pub max_hits: usize,
}

/// One matching line. `text` and `matches` are lent for the duration of the callback.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LWGrepHit {
    /// 1-based.
    pub line: usize,
    /// 1-based, in UTF-16 code units.
    pub column: usize,
    /// The line (UTF-8), cut at 2,000 bytes, without a trailing CR.
    pub text: *const u8,
    pub text_len: usize,
    /// Match ranges in `text`, in UTF-16 offsets.
    pub matches: *const LWRange,
    pub match_count: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct LWGrepSummary {
    pub files_searched: usize,
    pub files_matched: usize,
    pub hits: usize,
    pub skipped_binary: usize,
    /// Messages passed to the error callback.
    pub error_count: usize,
    pub truncated: bool,
    pub cancelled: bool,
}

/// A prepared folder search.
pub struct LWGrep {
    pub(crate) search: GrepSearch,
    /// Set while `lw_grep_run` runs, to refuse a second run (from a callback or another thread).
    running: AtomicBool,
}

/// Receives the hits of one file (path in its file system representation).
pub type LWGrepHitsCallback =
    Option<unsafe extern "C" fn(ctx: *mut c_void, path: *const u8, path_len: usize, hits: *const LWGrepHit, count: usize)>;
/// Receives the number of files searched so far.
pub type LWGrepProgressCallback = Option<unsafe extern "C" fn(ctx: *mut c_void, files_searched: usize)>;

/// # Safety
/// `s.ptr` must point to `s.len` readable bytes, or be NULL with `len` 0.
unsafe fn string(s: LWStr) -> Option<String> {
    unsafe { slice(s.ptr, s.len) }.and_then(|b| std::str::from_utf8(b).ok()).map(str::to_string)
}

/// # Safety
/// `p` must point to `n` readable `LWStr` (each valid as for [`string`]), or `(NULL, 0)`.
unsafe fn strings(p: *const LWStr, n: usize) -> Option<Vec<String>> {
    unsafe { slice(p, n) }?.iter().map(|&s| unsafe { string(s) }).collect()
}

fn path_bytes(p: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        p.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        p.to_string_lossy().into_owned().into_bytes()
    }
}

fn each_string<'a>(items: impl IntoIterator<Item = &'a str>, ctx: *mut c_void, cb: LWBytesCallback) -> LWStatus {
    let Some(cb) = cb else { return invalid("no callback") };
    for s in items {
        // SAFETY: the bytes stay valid for the call.
        unsafe { cb(ctx, s.as_ptr(), s.len()) };
    }
    LW_STATUS_OK
}

/// Calls `cb` once per default exclude pattern.
///
/// # Safety
/// `cb` must not keep the bytes.
#[no_mangle]
pub unsafe extern "C" fn lw_grep_default_excludes(ctx: *mut c_void, cb: LWBytesCallback) -> LWStatus {
    guard(|| each_string(GrepOptions::DEFAULT_EXCLUDES.iter().copied(), ctx, cb))
}

/// Splits a "*.rs; *.txt" style list and calls `cb` once per pattern (`*` and `*.*` alone are dropped).
///
/// # Safety
/// `(s, len)` must be readable UTF-8 or `(NULL, 0)`; `cb` must not keep the bytes.
#[no_mangle]
pub unsafe extern "C" fn lw_grep_parse_patterns(s: *const u8, len: usize, ctx: *mut c_void, cb: LWBytesCallback) -> LWStatus {
    guard(|| {
        let Some(s) = (unsafe { string(LWStr { ptr: s, len }) }) else { return invalid("patterns are not UTF-8") };
        let patterns = GrepOptions::parse_patterns(&s);
        each_string(patterns.iter().map(String::as_str), ctx, cb)
    })
}

/// Prepares a search. On a bad pattern returns `LW_STATUS_REGEX` with PCRE2's message and
/// `*error_offset`.
///
/// # Safety
/// `options` and everything it points to must be readable; `pattern` must point to `len` bytes of
/// UTF-8; `out` and `error_offset` writable (`error_offset` may be NULL).
#[no_mangle]
pub unsafe extern "C" fn lw_grep_new(
    options: *const LWGrepOptions,
    pattern: *const u8,
    len: usize,
    out: *mut *mut LWGrep,
    error_offset: *mut usize,
) -> LWStatus {
    guard(|| {
        if out.is_null() {
            return invalid("null argument");
        }
        unsafe { put(out, std::ptr::null_mut()) };
        let Some(o) = (unsafe { options.as_ref() }) else { return invalid("null argument") };
        let Some(folder) = (unsafe { slice(o.folder.ptr, o.folder.len) }).and_then(path_from) else {
            return invalid("invalid folder");
        };
        let (Some(file_patterns), Some(exclude_patterns)) = (unsafe { strings(o.file_patterns, o.file_pattern_count) }, unsafe {
            strings(o.exclude_patterns, o.exclude_pattern_count)
        }) else {
            return invalid("patterns are not UTF-8");
        };
        let Some(pattern) = (unsafe { string(LWStr { ptr: pattern, len }) }) else { return invalid("pattern is not UTF-8") };
        let encoding = if o.encoding == LW_ENCODING_DETECT {
            None
        } else {
            match encoding_from(o.encoding) {
                Some(e) => Some(e),
                None => return invalid("unknown encoding"),
            }
        };
        let options = GrepOptions {
            folder,
            file_patterns,
            exclude_patterns,
            recursive: o.recursive,
            search: SearchOptions { regex: o.search.regex, case_sensitive: o.search.case_sensitive, whole_word: o.search.whole_word },
            encoding,
            max_hits: o.max_hits,
            include_hidden: o.include_hidden,
        };
        match GrepSearch::new(options, &pattern) {
            Ok(search) => {
                unsafe { put(out, into_handle(LWGrep { search, running: AtomicBool::new(false) })) };
                LW_STATUS_OK
            }
            Err(e) => {
                unsafe { put(error_offset, e.offset) };
                set_error(e.message);
                LW_STATUS_REGEX
            }
        }
    })
}

/// # Safety
/// `g` must come from this library and not be used afterwards (NULL is allowed).
#[no_mangle]
pub unsafe extern "C" fn lw_grep_free(g: *mut LWGrep) {
    unsafe { free_handle(g) }
}

enum Event {
    Progress(usize),
    Hits(Vec<GrepHit>),
}

fn deliver(hits: &[GrepHit], ctx: *mut c_void, cb: unsafe extern "C" fn(*mut c_void, *const u8, usize, *const LWGrepHit, usize)) {
    let Some(first) = hits.first() else { return };
    let ranges: Vec<Vec<LWRange>> =
        hits.iter().map(|h| h.matches.iter().map(|r| LWRange { start: r.start, end: r.end }).collect()).collect();
    let items: Vec<LWGrepHit> = hits
        .iter()
        .zip(&ranges)
        .map(|(h, m)| LWGrepHit {
            line: h.line,
            column: h.column,
            text: h.text.as_ptr(),
            text_len: h.text.len(),
            matches: m.as_ptr(),
            match_count: m.len(),
        })
        .collect();
    let path = path_bytes(&first.path);
    // SAFETY: every pointer stays valid for the call.
    unsafe { cb(ctx, path.as_ptr(), path.len(), items.as_ptr(), items.len()) };
}

/// Runs the search to the end, blocking (call it from a background thread). Workers search the
/// files; `on_hits` (one file at a time, in no particular file order), `on_progress` and
/// `on_error` (one message each, after the search) are called on this thread.
/// Run each search once.
///
/// # Safety
/// `g` must be a live search not used elsewhere during the call; `cancel` a live token or NULL;
/// callbacks must not keep the pointers they receive; `summary` writable or NULL.
#[no_mangle]
pub unsafe extern "C" fn lw_grep_run(
    g: *const LWGrep,
    cancel: *const LWCancel,
    ctx: *mut c_void,
    on_progress: LWGrepProgressCallback,
    on_hits: LWGrepHitsCallback,
    on_error: LWBytesCallback,
    summary: *mut LWGrepSummary,
) -> LWStatus {
    guard(|| {
        let Some(g) = (unsafe { g.as_ref() }) else { return invalid("null search") };
        let Some(on_hits) = on_hits else { return invalid("no hits callback") };
        if g.running.swap(true, Ordering::Acquire) {
            return invalid("this search is already running");
        }
        struct Done<'a>(&'a AtomicBool);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _done = Done(&g.running);
        let own_cancel;
        let cancel = match unsafe { cancel_ref(cancel) } {
            Some(c) => c,
            None => {
                own_cancel = CancelToken::new();
                &own_cancel
            }
        };
        let (tx, rx) = sync_channel::<Event>(64);
        let result = std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                let progress = tx.clone();
                g.search.run(
                    cancel,
                    move |n| {
                        let _ = progress.send(Event::Progress(n));
                    },
                    move |hits| {
                        let _ = tx.send(Event::Hits(hits));
                    },
                )
            });
            // Ends when the worker has finished and dropped every sender.
            for event in rx {
                match event {
                    Event::Progress(n) => {
                        if let Some(cb) = on_progress {
                            unsafe { cb(ctx, n) };
                        }
                    }
                    Event::Hits(hits) => deliver(&hits, ctx, on_hits),
                }
            }
            worker.join()
        });
        let mut s = match result {
            Ok(s) => s,
            Err(payload) => std::panic::resume_unwind(payload),
        };
        // A callback may have cancelled after the worker last looked (as Swift read the token last).
        s.cancelled |= cancel.is_cancelled();
        if let Some(cb) = on_error {
            for e in &s.errors {
                unsafe { cb(ctx, e.as_ptr(), e.len()) };
            }
        }
        unsafe {
            put(
                summary,
                LWGrepSummary {
                    files_searched: s.files_searched,
                    files_matched: s.files_matched,
                    hits: s.hits,
                    skipped_binary: s.skipped_binary,
                    error_count: s.errors.len(),
                    truncated: s.truncated,
                    cancelled: s.cancelled,
                },
            )
        };
        LW_STATUS_OK
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::thread::ThreadId;

    /// (line, column, text, match ranges)
    type Hit = (usize, usize, String, Vec<(usize, usize)>);

    struct Collected {
        thread: ThreadId,
        other_thread: bool,
        files: Vec<(String, Vec<Hit>)>,
        progress: usize,
    }

    unsafe extern "C" fn on_hits(ctx: *mut c_void, path: *const u8, len: usize, hits: *const LWGrepHit, n: usize) {
        let c = unsafe { &mut *(ctx as *mut Collected) };
        c.other_thread |= std::thread::current().id() != c.thread;
        let path = String::from_utf8(unsafe { std::slice::from_raw_parts(path, len) }.to_vec()).unwrap();
        let hits = unsafe { std::slice::from_raw_parts(hits, n) }
            .iter()
            .map(|h| {
                let text = String::from_utf8(unsafe { std::slice::from_raw_parts(h.text, h.text_len) }.to_vec()).unwrap();
                let m = unsafe { std::slice::from_raw_parts(h.matches, h.match_count) }.iter().map(|r| (r.start, r.end)).collect();
                (h.line, h.column, text, m)
            })
            .collect();
        c.files.push((path, hits));
    }

    unsafe extern "C" fn on_progress(ctx: *mut c_void, n: usize) {
        let c = unsafe { &mut *(ctx as *mut Collected) };
        c.other_thread |= std::thread::current().id() != c.thread;
        c.progress = n;
    }

    #[test]
    fn grep_through_the_c_abi_calls_back_on_the_calling_thread() {
        let dir = std::env::temp_dir().join(format!("lw-ffi-grep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        for i in 0..300 {
            fs::write(dir.join(format!("sub/f{i}.txt")), if i % 3 == 0 { "x\nneedle needle\n" } else { "nothing\n" }).unwrap();
        }
        fs::write(dir.join("a.swift"), "needle\n").unwrap();
        let folder = dir.to_str().unwrap();
        let swift = "*.txt";
        let patterns = [LWStr { ptr: swift.as_ptr(), len: swift.len() }];
        let o = LWGrepOptions {
            folder: LWStr { ptr: folder.as_ptr(), len: folder.len() },
            file_patterns: patterns.as_ptr(),
            file_pattern_count: 1,
            exclude_patterns: std::ptr::null(),
            exclude_pattern_count: 0,
            recursive: true,
            include_hidden: false,
            search: LWSearchOptions { regex: false, case_sensitive: true, whole_word: false },
            encoding: LW_ENCODING_DETECT,
            max_hits: 100_000,
        };
        unsafe {
            let mut g = std::ptr::null_mut();
            let pattern = "needle";
            assert_eq!(lw_grep_new(&o, pattern.as_ptr(), pattern.len(), &mut g, std::ptr::null_mut()), LW_STATUS_OK);
            let mut c = Collected { thread: std::thread::current().id(), other_thread: false, files: Vec::new(), progress: 0 };
            let mut s = LWGrepSummary::default();
            let status = lw_grep_run(
                g,
                std::ptr::null(),
                &mut c as *mut _ as *mut c_void,
                Some(on_progress),
                Some(on_hits),
                None,
                &mut s,
            );
            assert_eq!(status, LW_STATUS_OK);
            assert!(!c.other_thread);
            assert_eq!(c.progress, 300);
            assert_eq!((s.files_searched, s.files_matched, s.hits), (300, 100, 100));
            assert_eq!(c.files.len(), 100);
            let (path, hits) = &c.files[0];
            assert!(path.ends_with(".txt"));
            assert_eq!(hits, &vec![(2, 1, "needle needle".to_string(), vec![(0, 6), (7, 13)])]);
            lw_grep_free(g);

            let bad = "(";
            let mut off = 0;
            let mut o2 = o;
            o2.search.regex = true;
            assert_eq!(lw_grep_new(&o2, bad.as_ptr(), bad.len(), &mut g, &mut off), LW_STATUS_REGEX);
            assert!(g.is_null());
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
