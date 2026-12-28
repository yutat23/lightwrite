//! Native Markdown readers request just the current page of an immutable parse.
use crate::*;
use lightwrite_core::{
    markdown::{edit, Preview},
    Selection,
};
use std::ffi::c_void;

pub struct LWMarkdown(Preview);

/// # Safety
/// Both strings must be live UTF-8. The callback receives borrowed image bytes.
#[no_mangle]
pub unsafe extern "C" fn lw_markdown_image(
    document: LWStr,
    src: LWStr,
    clicked: bool,
    ctx: *mut c_void,
    cb: LWBytesCallback,
) -> LWStatus {
    guard(|| {
        let (Some(doc), Some(src)) = (unsafe { text(document) }, unsafe { text(src) }) else {
            return invalid("invalid image request");
        };
        match lightwrite_core::markdown::image::read(Some(std::path::Path::new(doc)), src, clicked) {
            Some(bytes) => send(&bytes, ctx, cb),
            None => invalid("画像を読み込めません。"),
        }
    })
}

#[no_mangle]
pub extern "C" fn lw_markdown_auto_limit() -> usize {
    lightwrite_core::markdown::AUTO_LIMIT
}

#[no_mangle]
pub extern "C" fn lw_markdown_max_bytes() -> usize {
    lightwrite_core::markdown::MAX_BYTES
}

/// # Safety
/// The table and cancellation token must be live, and out writable. Free once with lw_markdown_free.
#[no_mangle]
pub unsafe extern "C" fn lw_markdown_parse(
    table: *const LWTable,
    cancel: *const LWCancel,
    out: *mut *mut LWMarkdown,
) -> LWStatus {
    guard(|| {
        let (Some(t), Some(c)) = (unsafe { table_ref(table) }, unsafe { cancel_ref(cancel) }) else {
            return invalid("invalid argument");
        };
        if out.is_null() {
            return invalid("no output");
        }
        match Preview::from_table(t, c) {
            Ok(doc) => {
                unsafe { put(out, into_handle(LWMarkdown(doc))) };
                LW_STATUS_OK
            }
            Err(e) => invalid(e),
        }
    })
}

/// # Safety
/// The document must be live. The callback receives borrowed JSON.
#[no_mangle]
pub unsafe extern "C" fn lw_markdown_page(
    doc: *const LWMarkdown,
    index: usize,
    ctx: *mut c_void,
    cb: LWBytesCallback,
) -> LWStatus {
    guard(|| {
        let Some(d) = (unsafe { doc.as_ref() }) else {
            return invalid("invalid document");
        };
        send(&serde_json::to_vec(&d.0.page(index)).unwrap(), ctx, cb)
    })
}

/// # Safety
/// The document must be live.
#[no_mangle]
pub unsafe extern "C" fn lw_markdown_page_index(doc: *const LWMarkdown, source: usize) -> usize {
    guard_value(0, || unsafe { doc.as_ref() }.map_or(0, |d| d.0.page_index(source)))
}

/// # Safety
/// The document must be live.
#[no_mangle]
pub unsafe extern "C" fn lw_markdown_heading_count(doc: *const LWMarkdown) -> usize {
    guard_value(0, || unsafe { doc.as_ref() }.map_or(0, |d| d.0.heading_count()))
}

/// # Safety
/// The document must be live. The callback receives borrowed JSON.
#[no_mangle]
pub unsafe extern "C" fn lw_markdown_outline(
    doc: *const LWMarkdown,
    first: usize,
    step: usize,
    limit: usize,
    ctx: *mut c_void,
    cb: LWBytesCallback,
) -> LWStatus {
    guard(|| {
        let Some(d) = (unsafe { doc.as_ref() }) else {
            return invalid("invalid document");
        };
        send(&serde_json::to_vec(&d.0.outline(first, step, limit)).unwrap(), ctx, cb)
    })
}

/// # Safety
/// The document and UTF-8 query must be live. The callback receives borrowed JSON.
#[no_mangle]
pub unsafe extern "C" fn lw_markdown_find(
    doc: *const LWMarkdown,
    query: LWStr,
    source: usize,
    offset: usize,
    backwards: bool,
    ctx: *mut c_void,
    cb: LWBytesCallback,
) -> LWStatus {
    guard(|| {
        let (Some(d), Some(q)) = (unsafe { doc.as_ref() }, unsafe { text(query) }) else {
            return invalid("invalid search");
        };
        send(
            &serde_json::to_vec(&d.0.find(q, source, offset, backwards)).unwrap(),
            ctx,
            cb,
        )
    })
}

/// # Safety
/// Free once after all uses of the document. NULL is allowed.
#[no_mangle]
pub unsafe extern "C" fn lw_markdown_free(doc: *mut LWMarkdown) {
    unsafe { free_handle(doc) }
}

/// # Safety
/// Table, selection array and UTF-8 command must be live. The callback receives borrowed JSON.
#[no_mangle]
pub unsafe extern "C" fn lw_markdown_format(
    table: *const LWTable,
    items: *const LWSelection,
    count: usize,
    command: LWStr,
    ctx: *mut c_void,
    cb: LWBytesCallback,
) -> LWStatus {
    guard(|| {
        let (Some(t), Some(sels), Some(name)) = (unsafe { table_ref(table) }, unsafe { slice(items, count) }, unsafe {
            text(command)
        }) else {
            return invalid("invalid argument");
        };
        let s = sels
            .iter()
            .map(|s| Selection::new(s.anchor, s.head))
            .collect::<Vec<_>>();
        match edit::format(t, &s, name) {
            Ok(plan) => send(&serde_json::to_vec(&plan).unwrap(), ctx, cb),
            Err(e) => invalid(e),
        }
    })
}
