//! Regular-expression search and replace over text snapshots, on PCRE2 (UTF-8, Unicode
//! properties, multiline, JIT), as in the Swift app's `Regex.swift` / `Search.swift`.
//!
//! Offsets are byte offsets into the UTF-8 text. A [`Regex`] is shared between threads; each
//! thread matches through its own [`Matcher`].

use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::ops::Range;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::buffer::ByteBuffer;
use crate::snapshot::TextSnapshot;

#[allow(non_camel_case_types)]
mod sys {
    use std::ffi::c_void;

    pub type pcre2_code = c_void;
    pub type pcre2_compile_context = c_void;
    pub type pcre2_match_context = c_void;
    pub type pcre2_match_data = c_void;
    pub type pcre2_jit_stack = c_void;
    pub type pcre2_general_context = c_void;

    pub const PCRE2_CASELESS: u32 = 0x0000_0008;
    pub const PCRE2_MULTILINE: u32 = 0x0000_0400;
    pub const PCRE2_UCP: u32 = 0x0002_0000;
    pub const PCRE2_UTF: u32 = 0x0008_0000;
    pub const PCRE2_USE_OFFSET_LIMIT: u32 = 0x0080_0000;
    pub const PCRE2_NEVER_BACKSLASH_C: u32 = 0x0010_0000;
    pub const PCRE2_MATCH_INVALID_UTF: u32 = 0x0400_0000;
    pub const PCRE2_JIT_COMPLETE: u32 = 0x0000_0001;
    pub const PCRE2_NOTEMPTY_ATSTART: u32 = 0x0000_0008;
    pub const PCRE2_NEWLINE_ANYCRLF: u32 = 5;
    pub const PCRE2_ERROR_NOMATCH: i32 = -1;
    pub const PCRE2_ERROR_BADOFFSET: i32 = -33;
    pub const PCRE2_INFO_CAPTURECOUNT: u32 = 4;
    pub const PCRE2_INFO_NAMECOUNT: u32 = 17;
    pub const PCRE2_INFO_NAMEENTRYSIZE: u32 = 18;
    pub const PCRE2_INFO_NAMETABLE: u32 = 19;
    pub const PCRE2_UNSET: usize = usize::MAX;

    extern "C" {
        pub fn pcre2_compile_context_create_8(g: *mut pcre2_general_context) -> *mut pcre2_compile_context;
        pub fn pcre2_compile_context_free_8(c: *mut pcre2_compile_context);
        pub fn pcre2_set_newline_8(c: *mut pcre2_compile_context, newline: u32) -> i32;
        pub fn pcre2_compile_8(
            pattern: *const u8,
            length: usize,
            options: u32,
            errorcode: *mut i32,
            erroroffset: *mut usize,
            ccontext: *mut pcre2_compile_context,
        ) -> *mut pcre2_code;
        pub fn pcre2_code_free_8(code: *mut pcre2_code);
        pub fn pcre2_jit_compile_8(code: *mut pcre2_code, options: u32) -> i32;
        pub fn pcre2_pattern_info_8(code: *const pcre2_code, what: u32, where_: *mut c_void) -> i32;
        pub fn pcre2_get_error_message_8(errorcode: i32, buffer: *mut u8, bufflen: usize) -> i32;
        pub fn pcre2_match_data_create_from_pattern_8(
            code: *const pcre2_code,
            g: *mut pcre2_general_context,
        ) -> *mut pcre2_match_data;
        pub fn pcre2_match_data_free_8(m: *mut pcre2_match_data);
        pub fn pcre2_match_context_create_8(g: *mut pcre2_general_context) -> *mut pcre2_match_context;
        pub fn pcre2_match_context_free_8(m: *mut pcre2_match_context);
        pub fn pcre2_jit_stack_create_8(start: usize, max: usize, g: *mut pcre2_general_context) -> *mut pcre2_jit_stack;
        pub fn pcre2_jit_stack_free_8(s: *mut pcre2_jit_stack);
        pub fn pcre2_jit_stack_assign_8(m: *mut pcre2_match_context, callback: *const c_void, data: *mut c_void);
        pub fn pcre2_set_match_limit_8(m: *mut pcre2_match_context, limit: u32) -> i32;
        pub fn pcre2_set_depth_limit_8(m: *mut pcre2_match_context, limit: u32) -> i32;
        pub fn pcre2_set_offset_limit_8(m: *mut pcre2_match_context, limit: usize) -> i32;
        pub fn pcre2_match_8(
            code: *const pcre2_code,
            subject: *const u8,
            length: usize,
            startoffset: usize,
            options: u32,
            match_data: *mut pcre2_match_data,
            mcontext: *mut pcre2_match_context,
        ) -> i32;
        pub fn pcre2_get_ovector_pointer_8(m: *mut pcre2_match_data) -> *mut usize;
    }
}

const MATCH_LIMIT: u32 = 50_000_000;
const DEPTH_LIMIT: u32 = 1_000_000;

fn error_message(code: i32) -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is writable for its length; PCRE2 writes at most that many bytes.
    let n = unsafe { sys::pcre2_get_error_message_8(code, buf.as_mut_ptr(), buf.len()) };
    String::from_utf8_lossy(&buf[..n.max(0) as usize]).into_owned()
}

/// How the search field is interpreted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
}

/// A pattern that failed to compile: PCRE2's message and the byte offset in the pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegexError {
    pub message: String,
    pub offset: usize,
}

impl fmt::Display for RegexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RegexError {}

/// A compiled pattern.
pub struct Regex {
    code: *mut sys::pcre2_code,
    capture_count: usize,
    group_names: HashMap<String, usize>,
}

// SAFETY: a compiled PCRE2 pattern (including its JIT code) is read-only after compilation and
// documented as shareable between threads; per-match state lives in `Matcher`.
unsafe impl Send for Regex {}
unsafe impl Sync for Regex {}

impl Regex {
    /// Compiles the search field: a literal string unless `options.regex`, optionally as a whole word.
    pub fn new(pattern: &str, options: SearchOptions) -> Result<Self, RegexError> {
        let mut p = if options.regex { pattern.to_string() } else { format!("\\Q{}\\E", pattern.replace("\\E", "\\E\\\\E\\Q")) };
        if options.whole_word {
            p = format!("\\b(?:{p})\\b");
        }
        Self::from_raw(&p, !options.case_sensitive)
    }

    /// Compiles a PCRE2 pattern as is.
    pub fn from_raw(pattern: &str, caseless: bool) -> Result<Self, RegexError> {
        // `\C` (one code unit) could match inside a character, giving ranges the editor cannot edit.
        let mut flags = sys::PCRE2_UTF
            | sys::PCRE2_UCP
            | sys::PCRE2_MULTILINE
            | sys::PCRE2_USE_OFFSET_LIMIT
            | sys::PCRE2_MATCH_INVALID_UTF
            | sys::PCRE2_NEVER_BACKSLASH_C;
        if caseless {
            flags |= sys::PCRE2_CASELESS;
        }
        let mut error_code = 0i32;
        let mut error_offset = 0usize;
        // SAFETY: the context is created and freed here; the pattern pointer is valid for its length.
        let code = unsafe {
            let ctx = sys::pcre2_compile_context_create_8(ptr::null_mut());
            assert!(!ctx.is_null(), "PCRE2 could not allocate a compile context");
            sys::pcre2_set_newline_8(ctx, sys::PCRE2_NEWLINE_ANYCRLF);
            let code = sys::pcre2_compile_8(pattern.as_ptr(), pattern.len(), flags, &mut error_code, &mut error_offset, ctx);
            sys::pcre2_compile_context_free_8(ctx);
            code
        };
        if code.is_null() {
            return Err(RegexError { message: error_message(error_code), offset: error_offset });
        }
        let mut regex = Regex { code, capture_count: 0, group_names: HashMap::new() };
        // SAFETY: `code` is a valid compiled pattern; each `pattern_info` call writes the documented type.
        unsafe {
            sys::pcre2_jit_compile_8(code, sys::PCRE2_JIT_COMPLETE);
            let mut captures = 0u32;
            sys::pcre2_pattern_info_8(code, sys::PCRE2_INFO_CAPTURECOUNT, &mut captures as *mut u32 as *mut c_void);
            regex.capture_count = captures as usize;
            let (mut count, mut entry_size) = (0u32, 0u32);
            let mut table: *const u8 = ptr::null();
            sys::pcre2_pattern_info_8(code, sys::PCRE2_INFO_NAMECOUNT, &mut count as *mut u32 as *mut c_void);
            sys::pcre2_pattern_info_8(code, sys::PCRE2_INFO_NAMEENTRYSIZE, &mut entry_size as *mut u32 as *mut c_void);
            sys::pcre2_pattern_info_8(code, sys::PCRE2_INFO_NAMETABLE, &mut table as *mut *const u8 as *mut c_void);
            if !table.is_null() {
                // Each entry: a 2-byte big-endian group number, then the NUL-terminated name.
                for i in 0..count as usize {
                    let entry = std::slice::from_raw_parts(table.add(i * entry_size as usize), entry_size as usize);
                    let group = (entry[0] as usize) << 8 | entry[1] as usize;
                    let name = &entry[2..];
                    let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
                    regex.group_names.insert(String::from_utf8_lossy(name).into_owned(), group);
                }
            }
        }
        Ok(regex)
    }

    /// Number of capture groups (not counting the whole match).
    pub fn capture_count(&self) -> usize {
        self.capture_count
    }

    /// Named groups and their numbers.
    pub fn group_names(&self) -> &HashMap<String, usize> {
        &self.group_names
    }

    pub fn matcher(self: &Arc<Self>) -> Matcher {
        Matcher::new(Arc::clone(self))
    }
}

impl Drop for Regex {
    fn drop(&mut self) {
        // SAFETY: `code` came from `pcre2_compile_8` and is freed once.
        unsafe { sys::pcre2_code_free_8(self.code) }
    }
}

impl fmt::Debug for Regex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Regex").field("capture_count", &self.capture_count).finish()
    }
}

/// One match: the whole match (group 0) and the capture groups that took part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub groups: Vec<Option<Range<usize>>>,
}

impl Match {
    pub fn range(&self) -> Range<usize> {
        self.groups[0].clone().expect("group 0 is always set")
    }
}

/// Per-thread matching state (match data, JIT stack, limits).
pub struct Matcher {
    regex: Arc<Regex>,
    match_data: *mut sys::pcre2_match_data,
    context: *mut sys::pcre2_match_context,
    jit_stack: *mut sys::pcre2_jit_stack,
    last_error: Option<String>,
}

// SAFETY: the matcher owns its PCRE2 objects exclusively; moving it to another thread is fine
// (it is not `Sync`: matching needs `&mut self`).
unsafe impl Send for Matcher {}

impl Matcher {
    pub fn new(regex: Arc<Regex>) -> Self {
        // SAFETY: plain PCRE2 object creation; a null JIT stack falls back to the machine stack.
        unsafe {
            let match_data = sys::pcre2_match_data_create_from_pattern_8(regex.code, ptr::null_mut());
            let context = sys::pcre2_match_context_create_8(ptr::null_mut());
            // Like Rust's own allocations, running out of memory here is fatal.
            if match_data.is_null() || context.is_null() {
                sys::pcre2_match_data_free_8(match_data);
                sys::pcre2_match_context_free_8(context);
                panic!("PCRE2 could not allocate match data");
            }
            let jit_stack = sys::pcre2_jit_stack_create_8(64 * 1024, 8 * 1024 * 1024, ptr::null_mut());
            sys::pcre2_jit_stack_assign_8(context, ptr::null(), jit_stack);
            sys::pcre2_set_match_limit_8(context, MATCH_LIMIT);
            sys::pcre2_set_depth_limit_8(context, DEPTH_LIMIT);
            Matcher { regex, match_data, context, jit_stack, last_error: None }
        }
    }

    pub fn regex(&self) -> &Arc<Regex> {
        &self.regex
    }

    /// The error that stopped the last search early (match limit, …), if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// First match starting at or after `from` and no later than `start_limit`. `subject` is the
    /// whole text, so anchors and lookbehind see the real context.
    pub fn find_at(&mut self, subject: &[u8], from: usize, start_limit: Option<usize>, not_empty_at_start: bool) -> Option<Match> {
        let mut found = Match { groups: Vec::new() };
        let count = self.run(subject, from, start_limit, not_empty_at_start)?;
        self.read_groups(count, &mut found);
        Some(found)
    }

    /// Runs one search. The number of groups PCRE2 reports; the match itself stays in the match data.
    fn run(&mut self, subject: &[u8], from: usize, start_limit: Option<usize>, not_empty_at_start: bool) -> Option<usize> {
        self.last_error = None;
        if from > subject.len() {
            self.last_error = Some(error_message(sys::PCRE2_ERROR_BADOFFSET));
            return None;
        }
        let start_limit = start_limit.map(|l| l.min(subject.len()));
        let options = if not_empty_at_start { sys::PCRE2_NOTEMPTY_ATSTART } else { 0 };
        // SAFETY: all pointers are owned by this matcher or borrowed for the call; PCRE2 checks
        // `from` against the subject length.
        let rc = unsafe {
            sys::pcre2_set_offset_limit_8(self.context, start_limit.unwrap_or(sys::PCRE2_UNSET));
            sys::pcre2_match_8(self.regex.code, subject.as_ptr(), subject.len(), from, options, self.match_data, self.context)
        };
        if rc < 0 {
            if rc != sys::PCRE2_ERROR_NOMATCH {
                self.last_error = Some(error_message(rc));
            }
            return None;
        }
        Some(rc as usize)
    }

    /// Offsets of the last match: start and end of each group.
    fn offsets(&self) -> &[usize] {
        // SAFETY: the ovector of match data created from this pattern has room for every group.
        unsafe { std::slice::from_raw_parts(sys::pcre2_get_ovector_pointer_8(self.match_data), 2 * (self.regex.capture_count + 1)) }
    }

    fn read_groups(&self, count: usize, out: &mut Match) {
        out.groups.clear();
        out.groups.extend(self.offsets().chunks_exact(2).enumerate().map(|(i, ab)| {
            (ab[0] != sys::PCRE2_UNSET && (i == 0 || i < count)).then_some(ab[0]..ab[1])
        }));
    }

    /// Matches `range` (exact start and end byte offsets) against `subject`, preserving full
    /// subject context for anchors and lookaround. When `range` is non-empty, passes
    /// `PCRE2_NOTEMPTY_ATSTART` so a zero-width alternative at `range.start` (e.g. `(?=a)|a`)
    /// does not shadow a non-empty match covering `range`.
    pub fn find_exact(&mut self, subject: &[u8], range: Range<usize>) -> Option<Match> {
        self.last_error = None;
        if range.start > range.end || range.end > subject.len() {
            self.last_error = Some(error_message(sys::PCRE2_ERROR_BADOFFSET));
            return None;
        }
        let found = self.find_at(subject, range.start, Some(range.start), !range.is_empty())?;
        (found.range() == range).then_some(found)
    }

    /// Calls `body` for each match starting in `range` until it returns false, handling empty
    /// matches. Searches in 4 MiB windows so `should_stop` is checked regularly.
    pub fn for_each_match(&mut self, subject: &[u8], range: Range<usize>, should_stop: impl FnMut() -> bool, mut body: impl FnMut(&Match) -> bool) {
        let mut found = Match { groups: Vec::new() };
        self.walk(subject, range, should_stop, |m, count, _| {
            m.read_groups(count, &mut found);
            body(&found)
        });
    }

    /// Like [`Self::for_each_match`] for callers that need no capture groups.
    pub fn for_each_range(&mut self, subject: &[u8], range: Range<usize>, should_stop: impl FnMut() -> bool, mut body: impl FnMut(Range<usize>) -> bool) {
        self.walk(subject, range, should_stop, |_, _, r| body(r));
    }

    fn walk(&mut self, subject: &[u8], range: Range<usize>, mut should_stop: impl FnMut() -> bool, mut body: impl FnMut(&Self, usize, Range<usize>) -> bool) {
        const WINDOW: usize = 4 << 20;
        let mut pos = range.start;
        let mut not_empty = false;
        while pos <= range.end {
            if should_stop() {
                return;
            }
            let limit = range.end.min(pos + WINDOW);
            let Some(count) = self.run(subject, pos, Some(limit), not_empty) else {
                if self.last_error.is_some() || limit >= range.end {
                    return;
                }
                pos = limit;
                while pos < subject.len() && subject[pos] & 0xC0 == 0x80 {
                    pos += 1;
                }
                not_empty = false;
                continue;
            };
            let r = self.offsets()[0]..self.offsets()[1];
            if !body(self, count, r.clone()) {
                return;
            }
            not_empty = r.is_empty();
            pos = r.end;
        }
    }
}

impl Drop for Matcher {
    fn drop(&mut self) {
        // SAFETY: each object was created in `new` and is freed once.
        unsafe {
            sys::pcre2_match_data_free_8(self.match_data);
            sys::pcre2_match_context_free_8(self.context);
            if !self.jit_stack.is_null() {
                sys::pcre2_jit_stack_free_8(self.jit_stack);
            }
        }
    }
}

/// Replacement template: `$0` `$&` `$1`…`$99` `${name}` `\1`…`\9` and `\n` `\t` `\r` `\\` `\$`.
/// Without `regex` the template is literal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacementTemplate {
    parts: Vec<Part>,
    is_literal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Literal(Vec<u8>),
    Group(usize),
    Named(String),
}

impl ReplacementTemplate {
    pub fn new(template: &str, regex: bool) -> Self {
        if !regex {
            return Self { parts: vec![Part::Literal(template.as_bytes().to_vec())], is_literal: true };
        }
        let s = template.as_bytes();
        let mut parts = Vec::new();
        let mut lit = Vec::new();
        let flush = |lit: &mut Vec<u8>, parts: &mut Vec<Part>| {
            if !lit.is_empty() {
                parts.push(Part::Literal(std::mem::take(lit)));
            }
        };
        let digits = |j: usize, max: usize| -> Option<(usize, usize)> {
            let mut k = j;
            let mut v = 0;
            while k < s.len() && k - j < max && s[k].is_ascii_digit() {
                v = v * 10 + (s[k] - b'0') as usize;
                k += 1;
            }
            (k > j).then_some((v, k))
        };
        let mut i = 0;
        while i < s.len() {
            let c = s[i];
            if c == b'$' && i + 1 < s.len() {
                let n = s[i + 1];
                if n == b'&' {
                    flush(&mut lit, &mut parts);
                    parts.push(Part::Group(0));
                    i += 2;
                    continue;
                }
                if n == b'$' {
                    lit.push(c);
                    i += 2;
                    continue;
                }
                if n == b'{' {
                    if let Some(close) = s[i + 2..].iter().position(|&b| b == b'}').map(|k| k + i + 2) {
                        let name = String::from_utf8_lossy(&s[i + 2..close]).into_owned();
                        flush(&mut lit, &mut parts);
                        // Swift's `Int(name)` accepts an optional sign; group numbers are never negative.
                        parts.push(match parse_swift_int(&name) {
                            Some(g) if g >= 0 => Part::Group(g as usize),
                            Some(_) => Part::Group(usize::MAX),
                            None => Part::Named(name),
                        });
                        i = close + 1;
                        continue;
                    }
                }
                if let Some((v, k)) = digits(i + 1, 2) {
                    flush(&mut lit, &mut parts);
                    parts.push(Part::Group(v));
                    i = k;
                    continue;
                }
            } else if c == b'\\' && i + 1 < s.len() {
                let n = s[i + 1];
                match n {
                    b'n' => lit.push(10),
                    b't' => lit.push(9),
                    b'r' => lit.push(13),
                    b'\\' | b'$' => lit.push(n),
                    b'0'..=b'9' => {
                        flush(&mut lit, &mut parts);
                        parts.push(Part::Group((n - b'0') as usize));
                    }
                    _ => {
                        lit.push(c);
                        i += 1;
                        continue;
                    }
                }
                i += 2;
                continue;
            }
            lit.push(c);
            i += 1;
        }
        flush(&mut lit, &mut parts);
        let is_literal = parts.iter().all(|p| matches!(p, Part::Literal(_)));
        Self { parts, is_literal }
    }

    /// True when the replacement does not depend on the match.
    pub fn is_literal(&self) -> bool {
        self.is_literal
    }

    /// Appends the replacement for `m` (offsets into `subject`) to `out`.
    pub fn expand_into(&self, m: &Match, subject: &[u8], names: &HashMap<String, usize>, out: &mut Vec<u8>) {
        let group = |g: usize| m.groups.get(g).cloned().flatten();
        for part in &self.parts {
            let r = match part {
                Part::Literal(b) => {
                    out.extend_from_slice(b);
                    continue;
                }
                Part::Group(g) => group(*g),
                Part::Named(n) => names.get(n).and_then(|&g| group(g)),
            };
            if let Some(r) = r {
                out.extend_from_slice(&subject[r]);
            }
        }
    }

    pub fn expand(&self, m: &Match, subject: &[u8], names: &HashMap<String, usize>) -> Vec<u8> {
        let mut out = Vec::new();
        self.expand_into(m, subject, names, &mut out);
        out
    }
}

/// Swift `Int(String)`: optional `+`/`-`, then decimal digits only.
fn parse_swift_int(s: &str) -> Option<i64> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Shared cancellation flag.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Result of [`find_all`]: up to `limit` ranges, and the total count.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FindAllResult {
    pub ranges: Vec<Range<usize>>,
    pub total: usize,
    pub error: Option<String>,
}

/// First match starting at or after `from`; wraps to the top when `wrap` is set.
pub fn find_next(m: &mut Matcher, s: &TextSnapshot, from: usize, wrap: bool) -> Option<Range<usize>> {
    find_next_cancelable(m, s, from, wrap, None)
}

/// Like [`find_next`], checking `cancel` between 4 MiB search windows.
pub fn find_next_cancelable(
    m: &mut Matcher,
    s: &TextSnapshot,
    from: usize,
    wrap: bool,
    cancel: Option<&CancelToken>,
) -> Option<Range<usize>> {
    let text = s.as_bytes();
    if let Some(r) = find_first_in_range(m, text, from, text.len(), cancel) {
        return Some(r);
    }
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return None;
    }
    if from <= text.len() && m.last_error.is_some() {
        return None;
    }
    if wrap && from > 0 {
        return find_first_in_range(m, text, 0, from.min(text.len()), cancel);
    }
    None
}

/// First match whose start lies in `start..=end` (clamped to `text.len()`), scanning in 4 MiB
/// windows so cancellation is checked regularly.
fn find_first_in_range(
    m: &mut Matcher,
    text: &[u8],
    start: usize,
    end: usize,
    cancel: Option<&CancelToken>,
) -> Option<Range<usize>> {
    const WINDOW: usize = 4 << 20;
    m.last_error = None;
    if start > text.len() {
        m.last_error = Some(error_message(sys::PCRE2_ERROR_BADOFFSET));
        return None;
    }
    let end = end.min(text.len());
    if start > end {
        return None;
    }
    let mut pos = start;
    while pos <= end {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return None;
        }
        let limit = end.min(pos.saturating_add(WINDOW));
        if let Some(found) = m.find_at(text, pos, Some(limit), false) {
            return Some(found.range());
        }
        if m.last_error.is_some() || limit >= end {
            return None;
        }
        pos = limit + 1;
        while pos < text.len() && text[pos] & 0xC0 == 0x80 {
            pos += 1;
        }
    }
    None
}

/// Last match starting before `before`; wraps to the bottom when `wrap` is set.
pub fn find_previous(m: &mut Matcher, s: &TextSnapshot, before: usize, wrap: bool) -> Option<Range<usize>> {
    find_previous_cancelable(m, s, before, wrap, None)
}

/// Like [`find_previous`], checking `cancel` between windows.
pub fn find_previous_cancelable(
    m: &mut Matcher,
    s: &TextSnapshot,
    before: usize,
    wrap: bool,
    cancel: Option<&CancelToken>,
) -> Option<Range<usize>> {
    m.last_error = None;
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return None;
    }
    if let Some(r) = last_match(m, s, 0..before, cancel) {
        return Some(r);
    }
    if cancel.is_some_and(CancelToken::is_cancelled) || m.last_error.is_some() {
        return None;
    }
    if wrap && before < s.len() {
        // Up to and including the end, where an empty match (`$`) can start.
        return last_match(m, s, before..s.len() + 1, cancel);
    }
    None
}

/// Last match whose start lies in `range`, searching backwards in growing windows.
fn last_match(m: &mut Matcher, s: &TextSnapshot, range: Range<usize>, cancel: Option<&CancelToken>) -> Option<Range<usize>> {
    let text = s.as_bytes();
    // A match can start at the end of the text (an empty match), never past it.
    let range = range.start..range.end.min(text.len() + 1);
    if range.is_empty() {
        return None;
    }
    let mut window = 64 * 1024;
    let mut hi = range.end;
    loop {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return None;
        }
        let mut lo = range.start.max(hi.saturating_sub(window));
        while lo > range.start && text[lo] & 0xC0 == 0x80 {
            lo -= 1;
        }
        let mut last = None;
        m.for_each_range(text, lo..hi - 1, || cancel.is_some_and(CancelToken::is_cancelled), |r| {
            if r.start < hi {
                last = Some(r.clone());
            }
            r.start < hi
        });
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return None;
        }
        if last.is_some() {
            return last;
        }
        if lo <= range.start || m.last_error.is_some() {
            return None;
        }
        hi = lo + 1;
        window *= 2;
    }
}

/// All matches in `range` (or the whole text). Stores up to `limit` ranges but counts all.
pub fn find_all(regex: &Arc<Regex>, s: &TextSnapshot, range: Option<Range<usize>>, limit: usize, cancel: Option<&CancelToken>) -> FindAllResult {
    let mut m = regex.matcher();
    let r = range.unwrap_or(0..s.len());
    let mut out = FindAllResult::default();
    m.for_each_range(s.as_bytes(), r.clone(), || cancel.is_some_and(CancelToken::is_cancelled), |fr| {
        if fr.end > r.end {
            return false;
        }
        out.total += 1;
        if out.ranges.len() < limit {
            out.ranges.push(fr);
        }
        true
    });
    out.error = m.last_error.clone();
    out
}

/// Result of [`replace_all`]: the new text, the number of replacements, and whether any bytes
/// actually changed compared to the input snapshot.
pub struct ReplaceAllResult {
    pub buffer: ByteBuffer,
    pub count: usize,
    pub changed: bool,
}

/// Why [`replace_all`] produced no text.
#[derive(Debug)]
pub enum ReplaceAllError {
    /// The match limit or another matching error stopped the search.
    Regex(RegexError),
    Io(io::Error),
}

impl fmt::Display for ReplaceAllError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReplaceAllError::Regex(e) => e.fmt(f),
            ReplaceAllError::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ReplaceAllError {}

impl From<io::Error> for ReplaceAllError {
    fn from(e: io::Error) -> Self {
        ReplaceAllError::Io(e)
    }
}

/// Builds the replaced text (matches inside `range`, or the whole text) into a new buffer.
/// `Ok(None)` when cancelled or nothing matched. `progress` gets the fraction done every 4 MiB.
pub fn replace_all(
    regex: &Arc<Regex>,
    template: &ReplacementTemplate,
    s: &TextSnapshot,
    range: Option<Range<usize>>,
    cancel: Option<&CancelToken>,
    mut progress: impl FnMut(f64),
) -> Result<Option<ReplaceAllResult>, ReplaceAllError> {
    let mut m = regex.matcher();
    let text = s.as_bytes();
    let r = range.unwrap_or(0..s.len());
    let mut sink = SpillSink::new(text.len());
    let mut pos = 0;
    let mut count = 0;
    let mut changed = false;
    let mut scratch = Vec::new();
    let mut next_report = 4 << 20;
    let mut io_error = None;
    m.for_each_match(text, r.clone(), || cancel.is_some_and(CancelToken::is_cancelled), |found| {
        let mr = found.range();
        if mr.end > r.end {
            return false;
        }
        scratch.clear();
        template.expand_into(found, text, regex.group_names(), &mut scratch);
        if scratch.as_slice() != &text[mr.clone()] {
            changed = true;
        }
        if let Err(e) = sink.write(&text[pos..mr.start]).and_then(|_| sink.write(&scratch)) {
            io_error = Some(e);
            return false;
        }
        pos = mr.end;
        count += 1;
        if pos >= next_report {
            progress(pos as f64 / text.len().max(1) as f64);
            next_report = pos + (4 << 20);
        }
        true
    });
    if let Some(e) = io_error {
        return Err(e.into());
    }
    if cancel.is_some_and(CancelToken::is_cancelled) || count == 0 {
        return Ok(None);
    }
    if let Some(e) = m.last_error.clone() {
        return Err(ReplaceAllError::Regex(RegexError { message: e, offset: 0 }));
    }
    sink.write(&text[pos..])?;
    Ok(Some(ReplaceAllResult { buffer: sink.finish()?, count, changed }))
}

/// Output kept in memory up to 32 MiB, then in a private temporary file (Swift `OutputSink`).
struct SpillSink {
    mem: Vec<u8>,
    file: Option<io::BufWriter<File>>,
    file_len: usize,
}

impl SpillSink {
    const MEMORY_LIMIT: usize = 32 << 20;

    fn new(capacity_hint: usize) -> Self {
        Self { mem: Vec::with_capacity(capacity_hint.clamp(4096, Self::MEMORY_LIMIT)), file: None, file_len: 0 }
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if let Some(f) = &mut self.file {
            self.file_len += bytes.len();
            return f.write_all(bytes);
        }
        if self.mem.len() + bytes.len() <= Self::MEMORY_LIMIT {
            self.mem.extend_from_slice(bytes);
            return Ok(());
        }
        let mut f = io::BufWriter::with_capacity(1 << 20, tempfile::tempfile()?);
        f.write_all(&self.mem)?;
        f.write_all(bytes)?;
        self.file_len = self.mem.len() + bytes.len();
        self.mem = Vec::new();
        self.file = Some(f);
        Ok(())
    }

    fn finish(self) -> io::Result<ByteBuffer> {
        match self.file {
            None => Ok(ByteBuffer::from_vec(self.mem)),
            Some(f) => {
                let file = f.into_inner().map_err(|e| e.into_error())?;
                crate::load::map_private_file(file, 0, self.file_len)
            }
        }
    }
}
