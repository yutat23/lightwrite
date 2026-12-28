//! Syntax highlighting: the language registry (one per process), languages and per-document highlighters.

use std::ffi::c_void;
use std::sync::{Arc, LazyLock, RwLock};
use std::time::Duration;

use lightwrite_core::syntax::{Language, LanguageDefinition, LanguageRegistry, SyntaxHighlighter, TokenType};
use lightwrite_core::TextChange;

use crate::model::LWChange;
use crate::table::table_ref;
use crate::{free_handle, guard, guard_value, into_handle, invalid, put, slice, LWBytesCallback, LWStatus, LWTable, LW_STATUS_OK};

static REGISTRY: LazyLock<RwLock<LanguageRegistry>> = LazyLock::new(|| RwLock::new(LanguageRegistry::new()));

fn registry<R>(f: impl FnOnce(&LanguageRegistry) -> R) -> R {
    f(&REGISTRY.read().unwrap_or_else(|e| e.into_inner()))
}

/// A compiled language (shared, immutable).
pub struct LWLanguage {
    language: Arc<Language>,
}

/// Per-document line-state cache and tokenizer. Use from one thread at a time.
pub struct LWHighlighter {
    highlighter: SyntaxHighlighter,
}

/// A token of one line: byte offsets from the line start, and the index of its type in
/// `TokenType` declaration order (Swift `TokenType.allCases`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LWToken {
    pub start: usize,
    pub end: usize,
    pub token_type: u8,
}

/// Receives all tokens of one line, lent for the duration of the call.
pub type LWTokensCallback = Option<unsafe extern "C" fn(ctx: *mut c_void, tokens: *const LWToken, count: usize)>;

/// # Safety
/// `(p, len)` must be readable or `(NULL, 0)`.
unsafe fn utf8<'a>(p: *const u8, len: usize) -> Option<&'a str> {
    unsafe { slice(p, len) }.and_then(|b| std::str::from_utf8(b).ok())
}

fn language_handle(language: Option<Arc<Language>>) -> *mut LWLanguage {
    language.map_or(std::ptr::null_mut(), |language| into_handle(LWLanguage { language }))
}

fn token_index(t: TokenType) -> u8 {
    TokenType::ALL.iter().position(|&x| x == t).unwrap_or(0) as u8
}

/// Adds user definitions (a JSON array of definitions), replacing any with the same name.
/// Languages and highlighters made before keep working with the old definitions.
///
/// # Safety
/// `(json, len)` must be readable UTF-8 bytes or `(NULL, 0)`.
#[no_mangle]
pub unsafe extern "C" fn lw_languages_register_json(json: *const u8, len: usize) -> LWStatus {
    guard(|| {
        let Some(json) = (unsafe { utf8(json, len) }) else { return invalid("definitions are not UTF-8") };
        let defs: Vec<LanguageDefinition> = match serde_json::from_str(json) {
            Ok(d) => d,
            Err(e) => return invalid(format!("invalid language definitions: {e}")),
        };
        REGISTRY.write().unwrap_or_else(|e| e.into_inner()).register(defs);
        LW_STATUS_OK
    })
}

/// Calls `cb` once with all definitions (built-in, then user) as a JSON array.
///
/// # Safety
/// `cb` must not keep the bytes.
#[no_mangle]
pub unsafe extern "C" fn lw_languages_json(ctx: *mut c_void, cb: LWBytesCallback) -> LWStatus {
    guard(|| {
        let Some(cb) = cb else { return invalid("no callback") };
        let json = registry(|r| serde_json::to_vec(r.definitions())).expect("definitions serialize");
        unsafe { cb(ctx, json.as_ptr(), json.len()) };
        LW_STATUS_OK
    })
}

/// The language with this name, or NULL.
///
/// # Safety
/// `(name, len)` must be readable or `(NULL, 0)`.
#[no_mangle]
pub unsafe extern "C" fn lw_language_named(name: *const u8, len: usize) -> *mut LWLanguage {
    guard_value(std::ptr::null_mut(), || {
        let Some(name) = (unsafe { utf8(name, len) }) else { return std::ptr::null_mut() };
        language_handle(registry(|r| r.language(name)))
    })
}

/// Picks a language by file name, extension, shebang or XML declaration, or NULL.
///
/// # Safety
/// Both strings must be readable or `(NULL, 0)`.
#[no_mangle]
pub unsafe extern "C" fn lw_language_detect(
    filename: *const u8,
    filename_len: usize,
    first_line: *const u8,
    first_line_len: usize,
) -> *mut LWLanguage {
    guard_value(std::ptr::null_mut(), || {
        let (Some(f), Some(l)) = (unsafe { utf8(filename, filename_len) }, unsafe { utf8(first_line, first_line_len) }) else {
            return std::ptr::null_mut();
        };
        language_handle(registry(|r| r.detect(f, l)))
    })
}

/// # Safety
/// `l` must come from this library and not be used afterwards (NULL is allowed).
#[no_mangle]
pub unsafe extern "C" fn lw_language_free(l: *mut LWLanguage) {
    unsafe { free_handle(l) }
}

/// Calls `cb` once with the language's definition as a JSON object.
///
/// # Safety
/// `l` must be a live language; `cb` must not keep the bytes.
#[no_mangle]
pub unsafe extern "C" fn lw_language_definition_json(l: *const LWLanguage, ctx: *mut c_void, cb: LWBytesCallback) -> LWStatus {
    guard(|| {
        let (Some(l), Some(cb)) = (unsafe { l.as_ref() }, cb) else { return invalid("NULL language or callback") };
        let json = serde_json::to_vec(l.language.definition()).expect("definition serializes");
        unsafe { cb(ctx, json.as_ptr(), json.len()) };
        LW_STATUS_OK
    })
}

/// A highlighter for one document; NULL if `l` is NULL.
///
/// # Safety
/// `l` must be a live language or NULL.
#[no_mangle]
pub unsafe extern "C" fn lw_highlighter_new(l: *const LWLanguage) -> *mut LWHighlighter {
    guard_value(std::ptr::null_mut(), || match unsafe { l.as_ref() } {
        Some(l) => into_handle(LWHighlighter { highlighter: SyntaxHighlighter::new(Arc::clone(&l.language)) }),
        None => std::ptr::null_mut(),
    })
}

/// # Safety
/// `h` must come from this library and not be used afterwards (NULL is allowed).
#[no_mangle]
pub unsafe extern "C" fn lw_highlighter_free(h: *mut LWHighlighter) {
    unsafe { free_handle(h) }
}

/// Number of lines whose start state is known.
///
/// # Safety
/// `h` must be a live highlighter.
#[no_mangle]
pub unsafe extern "C" fn lw_highlighter_valid_lines(h: *const LWHighlighter) -> usize {
    guard_value(0, || unsafe { h.as_ref() }.map_or(0, |h| h.highlighter.valid_lines()))
}

/// Tells the highlighter about an edit: the states after its first line are computed again as
/// needed.
///
/// # Safety
/// `h` must be a live highlighter not used elsewhere during the call.
#[no_mangle]
pub unsafe extern "C" fn lw_highlighter_apply(h: *mut LWHighlighter, change: LWChange) {
    guard_value((), || {
        if let Some(h) = unsafe { h.as_mut() } {
            let LWChange { first_line, old_last_line, new_last_line } = change;
            h.highlighter.apply(&TextChange { first_line, old_last_line, new_last_line });
        }
    })
}

/// Forgets every state.
///
/// # Safety
/// `h` must be a live highlighter not used elsewhere during the call.
#[no_mangle]
pub unsafe extern "C" fn lw_highlighter_reset(h: *mut LWHighlighter) {
    guard_value((), || {
        if let Some(h) = unsafe { h.as_mut() } {
            h.highlighter.reset();
        }
    })
}

/// Advances the state cache towards `line`, spending at most `budget_seconds`. True if reached.
///
/// # Safety
/// `h` must be a live highlighter not used elsewhere during the call; `t` a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_highlighter_advance(h: *mut LWHighlighter, t: *const LWTable, line: usize, budget_seconds: f64) -> bool {
    guard_value(false, || {
        let (Some(h), Some(t)) = (unsafe { h.as_mut() }, unsafe { table_ref(t) }) else { return false };
        let budget = Duration::try_from_secs_f64(budget_seconds).unwrap_or(Duration::ZERO);
        h.highlighter.advance(t, line, budget)
    })
}

/// Writes the start state of `line` to `out` and returns true if it is known.
///
/// # Safety
/// `h` must be a live highlighter; `out` NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn lw_highlighter_state_at_line(h: *const LWHighlighter, line: usize, out: *mut u8) -> bool {
    guard_value(false, || match unsafe { h.as_ref() }.and_then(|h| h.highlighter.state_at_line(line)) {
        Some(state) => {
            unsafe { put(out, state) };
            true
        }
        None => false,
    })
}

/// Tokenizes `line` (its bytes without the LF) from its cached start state (0 if unknown) and
/// calls `cb` once with the tokens. Lines over 64 KiB get none.
///
/// # Safety
/// `h` must be a live highlighter not used elsewhere during the call; `(bytes, len)` readable or
/// `(NULL, 0)`; `cb` must not keep the pointer.
#[no_mangle]
pub unsafe extern "C" fn lw_highlighter_tokens(
    h: *mut LWHighlighter,
    bytes: *const u8,
    len: usize,
    line: usize,
    ctx: *mut c_void,
    cb: LWTokensCallback,
) -> LWStatus {
    guard(|| {
        let (Some(bytes), Some(cb)) = (unsafe { slice(bytes, len) }, cb) else { return invalid("invalid line or callback") };
        let tokens: Vec<LWToken> = {
            let Some(h) = (unsafe { h.as_mut() }) else { return invalid("NULL highlighter") };
            h.highlighter
                .tokens(bytes, line)
                .into_iter()
                .map(|t| LWToken { start: t.range.start, end: t.range.end, token_type: token_index(t.token_type) })
                .collect()
        };
        // The highlighter is no longer borrowed, so the callback may use it again.
        unsafe { cb(ctx, tokens.as_ptr(), tokens.len()) };
        LW_STATUS_OK
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    unsafe extern "C" fn collect_bytes(ctx: *mut c_void, p: *const u8, n: usize) {
        let out = unsafe { &mut *(ctx as *mut Vec<u8>) };
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(p, n) });
    }

    unsafe extern "C" fn collect_tokens(ctx: *mut c_void, p: *const LWToken, n: usize) {
        let out = unsafe { &mut *(ctx as *mut Vec<(usize, usize, u8)>) };
        for t in unsafe { std::slice::from_raw_parts(p, n) } {
            out.push((t.start, t.end, t.token_type));
        }
    }

    #[test]
    fn highlight_through_the_c_abi() {
        unsafe {
            let name = "Swift";
            let l = lw_language_named(name.as_ptr(), name.len());
            assert!(!l.is_null());
            let h = lw_highlighter_new(l);
            let text = b"let x = 1 /* a\nb */ // c\n";
            let mut t = ptr::null_mut();
            assert_eq!(crate::lw_table_from_bytes(text.as_ptr(), text.len(), &mut t), 0);
            assert!(lw_highlighter_advance(h, t, 2, 1.0));
            let mut state = 9;
            assert!(lw_highlighter_state_at_line(h, 1, &mut state));
            assert_eq!(state, 1);
            let mut toks: Vec<(usize, usize, u8)> = Vec::new();
            let line = b"b */ // c";
            assert_eq!(lw_highlighter_tokens(h, line.as_ptr(), line.len(), 1, &mut toks as *mut _ as *mut c_void, Some(collect_tokens)), 0);
            let comment = token_index(TokenType::Comment);
            assert_eq!(toks, vec![(0, 4, comment), (5, 9, comment)]);
            lw_highlighter_apply(h, LWChange::default());
            assert_eq!(lw_highlighter_valid_lines(h), 1);

            let mut json: Vec<u8> = Vec::new();
            assert_eq!(lw_language_definition_json(l, &mut json as *mut _ as *mut c_void, Some(collect_bytes)), 0);
            assert!(std::str::from_utf8(&json).unwrap().contains("\"name\":\"Swift\""));

            let f = "Makefile";
            let d = lw_language_detect(f.as_ptr(), f.len(), ptr::null(), 0);
            assert!(!d.is_null());
            lw_language_free(d);

            let defs = r##"[{"name":"FFI Test Lang","extensions":["ffitest"],"spans":[{"begin":"#","end":"","token":"comment"}],"commentPrefix":"#"}]"##;
            assert_eq!(lw_languages_register_json(defs.as_ptr(), defs.len()), 0);
            let f = "a.ffitest";
            let d = lw_language_detect(f.as_ptr(), f.len(), ptr::null(), 0);
            assert!(!d.is_null());
            lw_language_free(d);
            assert_eq!(lw_languages_register_json(b"{".as_ptr(), 1), crate::LW_STATUS_INVALID_ARGUMENT);

            let mut all: Vec<u8> = Vec::new();
            assert_eq!(lw_languages_json(&mut all as *mut _ as *mut c_void, Some(collect_bytes)), 0);
            let all: Vec<LanguageDefinition> = serde_json::from_slice(&all).unwrap();
            assert!(all.iter().any(|d| d.name == "FFI Test Lang"));

            crate::lw_table_free(t);
            lw_highlighter_free(h);
            lw_language_free(l);
        }
    }
}
