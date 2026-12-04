//! Read-only loaded document (stage 1b); replaced by tables in stage 3b2.

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;

use lightwrite_core::{load_file, LineEnding, LoadError, LoadedText, TextEncoding};

use crate::*;

/// Loaded document text (read-only for now).
pub struct LWDocument {
    text: LoadedText,
}

/// Facts about a loaded file. Enum values match the order of the Swift `TextEncoding` / `LineEnding` cases.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct LWLoadInfo {
    /// 0 UTF-8, 1 UTF-16 LE, 2 UTF-16 BE, 3 Shift_JIS, 4 EUC-JP, 5 ISO-2022-JP, 6 Windows-1252
    pub encoding: u8,
    pub has_bom: bool,
    /// 0 LF, 1 CRLF, 2 CR
    pub line_ending: u8,
    pub mixed_line_endings: bool,
    pub invalid_sequences: u64,
}

/// Receives a borrowed byte view; `bytes` is valid only during the call.
pub type LWBytesCallback = Option<unsafe extern "C" fn(ctx: *mut c_void, bytes: *const u8, len: usize)>;

pub(crate) fn encoding_code(e: TextEncoding) -> u8 {
    match e {
        TextEncoding::Utf8 => 0,
        TextEncoding::Utf16Le => 1,
        TextEncoding::Utf16Be => 2,
        TextEncoding::ShiftJis => 3,
        TextEncoding::EucJp => 4,
        TextEncoding::Iso2022Jp => 5,
        TextEncoding::Windows1252 => 6,
    }
}

pub(crate) fn line_ending_code(e: LineEnding) -> u8 {
    match e {
        LineEnding::Lf => 0,
        LineEnding::Crlf => 1,
        LineEnding::Cr => 2,
    }
}

/// Loads a file. `path` is UTF-8 (not NUL-terminated) of `path_len` bytes.
///
/// # Safety
/// `path` must point to `path_len` readable bytes; `out` must be a valid pointer.
#[no_mangle]
pub unsafe extern "C" fn lw_document_load_file(path: *const u8, path_len: usize, out: *mut *mut LWDocument) -> LWStatus {
    guard(|| {
        if path.is_null() || out.is_null() {
            set_error("null argument");
            return LW_STATUS_INVALID_ARGUMENT;
        }
        // SAFETY: the caller guarantees `path` points to `path_len` bytes and `out` is writable.
        let bytes = unsafe { std::slice::from_raw_parts(path, path_len) };
        unsafe { *out = ptr::null_mut() };
        let Ok(s) = std::str::from_utf8(bytes) else {
            set_error("path is not UTF-8");
            return LW_STATUS_INVALID_ARGUMENT;
        };
        match load_file(PathBuf::from(s)) {
            Ok(text) => {
                unsafe { *out = Box::into_raw(Box::new(LWDocument { text })) };
                LW_STATUS_OK
            }
            Err(e) => {
                set_error(e.to_string());
                match e {
                    LoadError::Io(_) => LW_STATUS_IO,
                    LoadError::UnsupportedEncoding(_) => LW_STATUS_UNSUPPORTED_ENCODING,
                    LoadError::ModifiedDuringLoad => LW_STATUS_MODIFIED_DURING_LOAD,
                }
            }
        }
    })
}

/// Frees a document (NULL is allowed).
///
/// # Safety
/// `doc` must come from `lw_document_load_file` and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn lw_document_free(doc: *mut LWDocument) {
    if !doc.is_null() {
        // SAFETY: `doc` was created by `Box::into_raw` in `lw_document_load_file`.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(doc) })));
    }
}

/// # Safety
/// `doc` must be a live document.
#[no_mangle]
pub unsafe extern "C" fn lw_document_info(doc: *const LWDocument) -> LWLoadInfo {
    // SAFETY: the caller guarantees `doc` is live.
    let Some(d) = (unsafe { doc.as_ref() }) else { return LWLoadInfo::default() };
    LWLoadInfo {
        encoding: encoding_code(d.text.encoding),
        has_bom: d.text.has_bom,
        line_ending: line_ending_code(d.text.line_ending),
        mixed_line_endings: d.text.mixed_line_endings,
        invalid_sequences: d.text.invalid_sequences as u64,
    }
}

/// Text length in bytes (UTF-8, newlines normalized to LF, BOM excluded).
///
/// # Safety
/// `doc` must be a live document.
#[no_mangle]
pub unsafe extern "C" fn lw_document_length(doc: *const LWDocument) -> usize {
    // SAFETY: the caller guarantees `doc` is live.
    unsafe { doc.as_ref() }.map_or(0, |d| d.text.buffer.len())
}

/// Number of lines (line feeds + 1).
///
/// # Safety
/// `doc` must be a live document.
#[no_mangle]
pub unsafe extern "C" fn lw_document_line_count(doc: *const LWDocument) -> usize {
    // SAFETY: the caller guarantees `doc` is live.
    unsafe { doc.as_ref() }.map_or(0, |d| d.text.buffer.line_count())
}

/// Calls `cb` once with the bytes of 0-based `line` (without its LF).
///
/// # Safety
/// `doc` must be a live document; `cb` must not keep the pointer after returning.
#[no_mangle]
pub unsafe extern "C" fn lw_document_with_line(doc: *const LWDocument, line: usize, ctx: *mut c_void, cb: LWBytesCallback) -> LWStatus {
    guard(|| {
        // SAFETY: the caller guarantees `doc` is live.
        let (Some(d), Some(cb)) = (unsafe { doc.as_ref() }, cb) else {
            set_error("null argument");
            return LW_STATUS_INVALID_ARGUMENT;
        };
        if line >= d.text.buffer.line_count() {
            set_error(format!("line {line} out of range"));
            return LW_STATUS_INVALID_ARGUMENT;
        }
        let bytes = d.text.buffer.line_bytes(line);
        // SAFETY: `bytes` outlives the call; the callback contract forbids keeping the pointer.
        unsafe { cb(ctx, bytes.as_ptr(), bytes.len()) };
        LW_STATUS_OK
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn collect(ctx: *mut c_void, bytes: *const u8, len: usize) {
        let out = unsafe { &mut *(ctx as *mut Vec<u8>) };
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(bytes, len) });
    }

    #[test]
    fn load_and_read_lines() {
        let dir = std::env::temp_dir().join(format!("lw-ffi-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(&path, "一行目\r\nsecond\r\n").unwrap();
        let p = path.to_str().unwrap();
        let mut doc = ptr::null_mut();
        unsafe {
            assert_eq!(lw_document_load_file(p.as_ptr(), p.len(), &mut doc), LW_STATUS_OK);
            assert_eq!(lw_document_line_count(doc), 3);
            let info = lw_document_info(doc);
            assert_eq!((info.encoding, info.line_ending), (0, 1));
            let mut line = Vec::new();
            assert_eq!(lw_document_with_line(doc, 0, &mut line as *mut Vec<u8> as *mut c_void, Some(collect)), LW_STATUS_OK);
            assert_eq!(line, "一行目".as_bytes());
            assert_eq!(lw_document_with_line(doc, 9, ptr::null_mut(), Some(collect)), LW_STATUS_INVALID_ARGUMENT);
            lw_document_free(doc);
        }
        let missing = dir.join("missing.txt");
        let m = missing.to_str().unwrap();
        let mut doc = ptr::null_mut();
        unsafe {
            assert_eq!(lw_document_load_file(m.as_ptr(), m.len(), &mut doc), LW_STATUS_IO);
            assert!(doc.is_null());
            assert!(!lw_last_error_message().is_null());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
