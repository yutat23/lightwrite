//! Loading files into tables, and encoding / saving tables.

use std::ffi::c_void;
use std::path::PathBuf;

use lightwrite_core::save::{encode_table, save_file, unencodable_count, SaveError, SaveOptions};
use lightwrite_core::{load_bytes, load_file_with_options, LineEnding, LoadError, LoadOptions, LoadedText, PieceTable, TextEncoding};

use crate::*;

/// Facts about a loaded file. Codes follow the order of the Swift `TextEncoding` / `LineEnding` cases.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct LWLoadInfo {
    /// `LW_ENCODING_*`
    pub encoding: u8,
    pub has_bom: bool,
    /// `LW_LINE_ENDING_*`
    pub line_ending: u8,
    pub mixed_line_endings: bool,
    /// Byte sequences replaced with U+FFFD while decoding.
    pub invalid_sequences: u64,
}

/// How to encode a table.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct LWSaveOptions {
    /// `LW_ENCODING_*`
    pub encoding: u8,
    /// Write a byte order mark (ignored for encodings without one).
    pub bom: bool,
    /// `LW_LINE_ENDING_*`
    pub line_ending: u8,
    /// Save even when some characters become `?`.
    pub allow_lossy: bool,
}

/// Receives a borrowed byte view, valid only during the call.
pub type LWBytesCallback = Option<unsafe extern "C" fn(ctx: *mut c_void, bytes: *const u8, len: usize)>;

pub const LW_ENCODING_UTF8: u8 = 0;
pub const LW_ENCODING_UTF16LE: u8 = 1;
pub const LW_ENCODING_UTF16BE: u8 = 2;
pub const LW_ENCODING_SHIFT_JIS: u8 = 3;
pub const LW_ENCODING_EUC_JP: u8 = 4;
pub const LW_ENCODING_ISO2022JP: u8 = 5;
pub const LW_ENCODING_WINDOWS1252: u8 = 6;
/// No forced encoding: detect it.
pub const LW_ENCODING_DETECT: u8 = 255;

pub const LW_LINE_ENDING_LF: u8 = 0;
pub const LW_LINE_ENDING_CRLF: u8 = 1;
pub const LW_LINE_ENDING_CR: u8 = 2;

const ENCODINGS: [TextEncoding; 7] = [
    TextEncoding::Utf8,
    TextEncoding::Utf16Le,
    TextEncoding::Utf16Be,
    TextEncoding::ShiftJis,
    TextEncoding::EucJp,
    TextEncoding::Iso2022Jp,
    TextEncoding::Windows1252,
];
const LINE_ENDINGS: [LineEnding; 3] = [LineEnding::Lf, LineEnding::Crlf, LineEnding::Cr];

fn encoding_code(e: TextEncoding) -> u8 {
    ENCODINGS.iter().position(|&x| x == e).unwrap_or(0) as u8
}

pub(crate) fn encoding_from(code: u8) -> Option<TextEncoding> {
    ENCODINGS.get(code as usize).copied()
}

fn save_options(o: &LWSaveOptions) -> Option<SaveOptions> {
    let encoding = encoding_from(o.encoding)?;
    let line_ending = *LINE_ENDINGS.get(o.line_ending as usize)?;
    Some(SaveOptions { encoding, bom: o.bom, line_ending, allow_lossy: o.allow_lossy })
}

/// A path from UTF-8 (Windows) or raw bytes (Unix).
pub(crate) fn path_from(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes).ok().map(PathBuf::from)
    }
}

fn io_status(e: &std::io::Error) -> LWStatus {
    set_error_os(e.to_string(), e.raw_os_error().unwrap_or(0));
    LW_STATUS_IO
}

/// Publishes a load result through `out` / `info`.
///
/// # Safety
/// `out` and `info` must be writable (or NULL).
unsafe fn finish_load(result: Result<LoadedText, LoadError>, out: *mut *mut LWTable, info: *mut LWLoadInfo) -> LWStatus {
    match result {
        Ok(text) => {
            let i = LWLoadInfo {
                encoding: encoding_code(text.encoding),
                has_bom: text.has_bom,
                line_ending: LINE_ENDINGS.iter().position(|&x| x == text.line_ending).unwrap_or(0) as u8,
                mixed_line_endings: text.mixed_line_endings,
                invalid_sequences: text.invalid_sequences as u64,
            };
            let table = if text.buffer.is_empty() { PieceTable::new() } else { PieceTable::from_buffer(std::sync::Arc::new(text.buffer)) };
            unsafe {
                put(info, i);
                put(out, new_table(table));
            }
            LW_STATUS_OK
        }
        Err(LoadError::Io(e)) => io_status(&e),
        Err(e @ LoadError::UnsupportedEncoding(_)) => {
            set_error(e.to_string());
            LW_STATUS_UNSUPPORTED_ENCODING
        }
        Err(e @ LoadError::ModifiedDuringLoad) => {
            set_error(e.to_string());
            LW_STATUS_MODIFIED_DURING_LOAD
        }
    }
}

fn forced(code: u8) -> Result<Option<TextEncoding>, LWStatus> {
    match code {
        LW_ENCODING_DETECT => Ok(None),
        c => encoding_from(c).map(Some).ok_or_else(|| invalid(format!("unknown encoding {c}"))),
    }
}

/// Loads a file into a new table (decoded to UTF-8, line endings normalised to LF, BOM removed).
/// `path` is `path_len` bytes, not NUL-terminated (UTF-8 on Windows). `encoding` is `LW_ENCODING_DETECT` or a forced encoding.
///
/// # Safety
/// `path` must point to `path_len` bytes; `out` and `info` must be writable.
#[no_mangle]
pub unsafe extern "C" fn lw_load_file(path: *const u8, path_len: usize, encoding: u8, out: *mut *mut LWTable, info: *mut LWLoadInfo) -> LWStatus {
    guard(|| {
        if out.is_null() {
            return invalid("null argument");
        }
        unsafe { put(out, std::ptr::null_mut()) };
        let Some(path) = (unsafe { slice(path, path_len) }).and_then(path_from) else { return invalid("invalid path") };
        let forced = match forced(encoding) {
            Ok(f) => f,
            Err(s) => return s,
        };
        let options = LoadOptions { forced_encoding: forced, ..LoadOptions::default() };
        unsafe { finish_load(load_file_with_options(&path, options), out, info) }
    })
}

/// Decodes bytes in memory into a new table (as `lw_load_file`).
///
/// # Safety
/// `bytes` must point to `len` bytes (NULL when 0); `out` and `info` must be writable.
#[no_mangle]
pub unsafe extern "C" fn lw_load_bytes(bytes: *const u8, len: usize, encoding: u8, out: *mut *mut LWTable, info: *mut LWLoadInfo) -> LWStatus {
    guard(|| {
        if out.is_null() {
            return invalid("null argument");
        }
        unsafe { put(out, std::ptr::null_mut()) };
        let Some(data) = (unsafe { slice(bytes, len) }) else { return invalid("invalid byte buffer") };
        let forced = match forced(encoding) {
            Ok(f) => f,
            Err(s) => return s,
        };
        unsafe { finish_load(load_bytes(data, forced), out, info) }
    })
}

/// Saves `table` to `path` (replacing the file safely; links are followed). Characters that do not
/// fit the encoding fail with `LW_STATUS_UNENCODABLE` and their count in `*unencodable`, writing
/// nothing, unless `allow_lossy` is set. `LW_STATUS_INTERRUPTED`: the original may be changed; the
/// message names where the new contents (and the original) are.
///
/// # Safety
/// `table` must be a live table; `path` must point to `path_len` bytes; `options` readable; `unencodable` writable (or NULL).
#[no_mangle]
pub unsafe extern "C" fn lw_save_file(
    table: *const LWTable,
    path: *const u8,
    path_len: usize,
    options: *const LWSaveOptions,
    unencodable: *mut usize,
) -> LWStatus {
    guard(|| {
        unsafe { put(unencodable, 0) };
        let (Some(t), Some(o)) = (unsafe { table_ref(table) }, unsafe { options.as_ref() }) else { return invalid("null argument") };
        let Some(path) = (unsafe { slice(path, path_len) }).and_then(path_from) else { return invalid("invalid path") };
        let Some(o) = save_options(o) else { return invalid("unknown encoding or line ending") };
        match save_file(t, &path, &o) {
            Ok(()) => LW_STATUS_OK,
            Err(SaveError::Unencodable { count, .. }) => {
                unsafe { put(unencodable, count) };
                set_error(format!("{count} characters cannot be encoded"));
                LW_STATUS_UNENCODABLE
            }
            Err(SaveError::Io(e)) => io_status(&e),
            Err(e @ SaveError::Interrupted { .. }) => {
                let code = std::error::Error::source(&e).and_then(|s| s.downcast_ref::<std::io::Error>()).and_then(|e| e.raw_os_error());
                set_error_os(e.to_string(), code.unwrap_or(0));
                LW_STATUS_INTERRUPTED
            }
        }
    })
}

/// Encodes `table` as `options` says, passing the bytes to `cb` in chunks of about 1 MiB.
/// `*unencodable` gets the number of characters written as `?` (`allow_lossy` is ignored).
///
/// # Safety
/// `table` must be a live table; `options` readable; `cb` must not keep the pointers; `unencodable` writable (or NULL).
#[no_mangle]
pub unsafe extern "C" fn lw_encode(
    table: *const LWTable,
    options: *const LWSaveOptions,
    ctx: *mut c_void,
    cb: LWBytesCallback,
    unencodable: *mut usize,
) -> LWStatus {
    guard(|| {
        unsafe { put(unencodable, 0) };
        let (Some(t), Some(o), Some(cb)) = (unsafe { table_ref(table) }, unsafe { options.as_ref() }, cb) else {
            return invalid("null argument");
        };
        let Some(o) = save_options(o) else { return invalid("unknown encoding or line ending") };
        let result = encode_table(t, &o, |bytes| {
            // SAFETY: `bytes` outlives the call; the callback contract forbids keeping it.
            unsafe { cb(ctx, bytes.as_ptr(), bytes.len()) };
            Ok(())
        });
        match result {
            Ok(n) => {
                unsafe { put(unencodable, n) };
                LW_STATUS_OK
            }
            Err(e) => io_status(&e),
        }
    })
}

/// Number of characters of `table` that cannot be represented in `encoding` (0 for UTF-8 / UTF-16).
///
/// # Safety
/// `table` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_unencodable_count(table: *const LWTable, encoding: u8) -> usize {
    guard_value(0, || match (unsafe { table_ref(table) }, encoding_from(encoding)) {
        (Some(t), Some(e)) => unencodable_count(t, e),
        _ => 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn load_save_and_encode() {
        let dir = std::env::temp_dir().join(format!("lw-ffi-io-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(&path, "一行目\r\nsecond\r\n").unwrap();
        let p = path.to_str().unwrap();
        let mut t = ptr::null_mut();
        let mut info = LWLoadInfo::default();
        unsafe {
            assert_eq!(lw_load_file(p.as_ptr(), p.len(), LW_ENCODING_DETECT, &mut t, &mut info), LW_STATUS_OK);
            assert_eq!((info.encoding, info.line_ending), (LW_ENCODING_UTF8, LW_LINE_ENDING_CRLF));
            assert_eq!(lw_table_info(t).line_feeds, 2);

            // Shift_JIS cannot hold the emoji: the save fails and reports the count.
            let mut e = ptr::null_mut();
            let s = "x😀y";
            assert_eq!(lw_table_from_bytes(s.as_ptr(), s.len(), &mut e), LW_STATUS_OK);
            assert_eq!(lw_unencodable_count(e, LW_ENCODING_SHIFT_JIS), 1);
            let o = LWSaveOptions { encoding: LW_ENCODING_SHIFT_JIS, bom: false, line_ending: LW_LINE_ENDING_LF, allow_lossy: false };
            let out = dir.join("b.txt");
            let q = out.to_str().unwrap();
            let mut n = 0;
            assert_eq!(lw_save_file(e, q.as_ptr(), q.len(), &o, &mut n), LW_STATUS_UNENCODABLE);
            assert_eq!(n, 1);
            assert!(!out.exists());

            // Encoding through the callback.
            unsafe extern "C" fn collect(ctx: *mut c_void, bytes: *const u8, len: usize) {
                let v = unsafe { &mut *(ctx as *mut Vec<u8>) };
                v.extend_from_slice(unsafe { std::slice::from_raw_parts(bytes, len) });
            }
            let mut v: Vec<u8> = Vec::new();
            assert_eq!(lw_encode(e, &o, &mut v as *mut Vec<u8> as *mut c_void, Some(collect), &mut n), LW_STATUS_OK);
            assert_eq!((v.as_slice(), n), (&b"x?y"[..], 1));

            let o = LWSaveOptions { encoding: LW_ENCODING_UTF8, bom: true, line_ending: LW_LINE_ENDING_CRLF, allow_lossy: false };
            assert_eq!(lw_save_file(t, q.as_ptr(), q.len(), &o, &mut n), LW_STATUS_OK);
            assert_eq!(std::fs::read(&out).unwrap(), "\u{feff}一行目\r\nsecond\r\n".as_bytes());
            lw_table_free(e);
            lw_table_free(t);

            let missing = dir.join("missing.txt");
            let m = missing.to_str().unwrap();
            assert_eq!(lw_load_file(m.as_ptr(), m.len(), LW_ENCODING_DETECT, &mut t, &mut info), LW_STATUS_IO);
            assert!(t.is_null());
            assert_eq!(lw_last_error_os_code(), 2);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
