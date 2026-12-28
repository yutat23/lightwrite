//! Cross-platform document tools and batched Grep replacement.
use crate::*;
use lightwrite_core::grep::GrepReplacePlan;
use lightwrite_core::tools::{transform, Tool};
use std::ffi::c_void;
use std::path::PathBuf;

pub(crate) unsafe fn text<'a>(s: LWStr) -> Option<&'a str> {
    std::str::from_utf8(unsafe { slice(s.ptr, s.len) }?).ok()
}

pub(crate) fn send(bytes: &[u8], ctx: *mut c_void, cb: LWBytesCallback) -> LWStatus {
    let Some(cb) = cb else { return invalid("no callback") };
    unsafe { cb(ctx, bytes.as_ptr(), bytes.len()) };
    LW_STATUS_OK
}

/// # Safety
/// All strings must be readable UTF-8, the callback must not retain the bytes.
#[no_mangle]
pub unsafe extern "C" fn lw_transform(
    name: LWStr,
    input: LWStr,
    pattern: LWStr,
    replacement: LWStr,
    opts: LWSearchOptions,
    ctx: *mut c_void,
    cb: LWBytesCallback,
) -> LWStatus {
    guard(|| {
        let (Some(name), Some(input), Some(pattern), Some(replacement)) = (
            unsafe { text(name) },
            unsafe { text(input) },
            unsafe { text(pattern) },
            unsafe { text(replacement) },
        ) else {
            return invalid("invalid text");
        };
        let tool = match name {
            "filter" => Tool::Filter,
            "filterNumbered" => Tool::FilterNumbered,
            "exclude" => Tool::Exclude,
            "extract" => Tool::Extract,
            "count" => Tool::Count,
            "csvToTsv" => Tool::CsvToTsv,
            "tsvToCsv" => Tool::TsvToCsv,
            "csvColumn" => Tool::CsvColumn,
            "prettyJson" => Tool::PrettyJson,
            "minifyJson" => Tool::MinifyJson,
            "diff" => Tool::Diff,
            _ => return invalid("unknown operation"),
        };
        let options = lightwrite_core::search::SearchOptions {
            regex: opts.regex,
            case_sensitive: opts.case_sensitive,
            whole_word: opts.whole_word,
        };
        match transform(tool, input, pattern, replacement, options) {
            Ok(output) => send(output.as_bytes(), ctx, cb),
            Err(e) => invalid(e),
        }
    })
}

pub struct LWReplacePlan(GrepReplacePlan);

/// # Safety
/// Search and cancel must be live, out writable, replacement readable UTF-8.
/// The callback receives borrowed JSON and must not reenter this search.
#[no_mangle]
pub unsafe extern "C" fn lw_grep_preview(
    search: *const LWGrep,
    replacement: LWStr,
    cancel: *const LWCancel,
    out: *mut *mut LWReplacePlan,
    ctx: *mut c_void,
    cb: LWBytesCallback,
) -> LWStatus {
    guard(|| {
        let (Some(g), Some(s), Some(c)) = (unsafe { search.as_ref() }, unsafe { text(replacement) }, unsafe {
            cancel_ref(cancel)
        }) else {
            return invalid("invalid argument");
        };
        if out.is_null() || cb.is_none() {
            return invalid("no output");
        }
        let plan = g.search.preview_replace(s, c);
        let rows: Vec<_> = plan
            .files()
            .iter()
            .map(|f| serde_json::json!({"path":f.path.to_string_lossy(),"changes":f.changes}))
            .collect();
        let data = serde_json::json!({"files":rows,"summary":plan.summary}).to_string();
        unsafe { put(out, into_handle(LWReplacePlan(plan))) };
        send(data.as_bytes(), ctx, cb)
    })
}

/// # Safety
/// Plan and cancel must be live. Indices and the JSON array of open paths are borrowed
/// for this call. The callback must not retain the result or access the plan.
#[no_mangle]
pub unsafe extern "C" fn lw_grep_apply(
    plan: *const LWReplacePlan,
    indices: *const usize,
    len: usize,
    paths: LWStr,
    cancel: *const LWCancel,
    ctx: *mut c_void,
    cb: LWBytesCallback,
) -> LWStatus {
    guard(|| {
        let (Some(p), Some(ids), Some(json), Some(c)) = (
            unsafe { plan.as_ref() },
            unsafe { slice(indices, len) },
            unsafe { text(paths) },
            unsafe { cancel_ref(cancel) },
        ) else {
            return invalid("invalid argument");
        };
        let Ok(open) = serde_json::from_str::<Vec<PathBuf>>(json) else {
            return invalid("invalid paths");
        };
        if cb.is_none() {
            return invalid("no output");
        }
        let summary = p.0.apply(ids, &open, c);
        send(serde_json::to_string(&summary).unwrap().as_bytes(), ctx, cb)
    })
}

/// # Safety
/// Free once after all uses of the plan. NULL is allowed.
#[no_mangle]
pub unsafe extern "C" fn lw_grep_plan_free(plan: *mut LWReplacePlan) {
    unsafe { free_handle(plan) }
}
