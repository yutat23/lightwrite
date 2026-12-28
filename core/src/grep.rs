//! Searching the files of a folder (Swift `GrepSearch`).
//!
//! The folder is walked on the calling thread; every 256 files the batch is searched by up to
//! eight worker threads while results stream out through a callback. Files are read in chunks
//! cut at line feeds, decoded to UTF-8 when needed, and only matching lines are kept.

use std::fs::{self, File};
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

#[path = "grep_replace.rs"]
mod replace;
pub use replace::{GrepChange, GrepReplaceFile, GrepReplacePlan};

use crate::encoding::Decoder;
use crate::load::{EncodingDetector, TextEncoding};
use crate::search::{CancelToken, Matcher, Regex, RegexError, SearchOptions};

/// What to search and where.
#[derive(Debug, Clone)]
pub struct GrepOptions {
    pub folder: PathBuf,
    /// Glob patterns for file names (`*.rs`). Empty means all files.
    pub file_patterns: Vec<String>,
    /// Glob patterns for file or folder names to skip.
    pub exclude_patterns: Vec<String>,
    pub recursive: bool,
    pub search: SearchOptions,
    /// `None` detects the encoding of each file.
    pub encoding: Option<TextEncoding>,
    pub max_hits: usize,
    /// Also search hidden files and folders (dot files, and files marked hidden).
    pub include_hidden: bool,
}

impl GrepOptions {
    pub const DEFAULT_EXCLUDES: &'static [&'static str] = &[
        ".git", ".svn", ".hg", "node_modules", ".build", "DerivedData", "Pods", "*.o", "*.a", "*.dylib", "*.so",
        "*.png", "*.jpg", "*.jpeg", "*.gif", "*.pdf", "*.zip", "*.gz", "*.dmg", "*.ico", "*.icns", ".DS_Store",
    ];

    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
            file_patterns: Vec::new(),
            exclude_patterns: Self::DEFAULT_EXCLUDES.iter().map(|s| s.to_string()).collect(),
            recursive: true,
            search: SearchOptions::default(),
            encoding: None,
            max_hits: 100_000,
            include_hidden: false,
        }
    }

    /// Parses "*.rs; *.txt" style lists (`*` and `*.*` alone mean every file).
    pub fn parse_patterns(s: &str) -> Vec<String> {
        s.split([';', ',', ' '])
            .filter(|p| !p.is_empty() && *p != "*" && *p != "*.*")
            .map(str::to_string)
            .collect()
    }
}

/// One matching line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepHit {
    pub path: PathBuf,
    /// 1-based.
    pub line: usize,
    /// 1-based, in UTF-16 code units.
    pub column: usize,
    /// The line, cut at 2,000 bytes, without a trailing CR.
    pub text: String,
    /// Match ranges in `text` in UTF-16 offsets, for highlighting.
    pub matches: Vec<Range<usize>>,
    /// Length of the first match in UTF-16 code units, not cut at the preview (to select it).
    pub match_len: usize,
    /// The first match's text, cut at [`MAX_MATCH_TEXT`] bytes (to check it is still there).
    pub match_text: String,
}

/// How much of a match [`GrepHit::match_text`] keeps.
pub const MAX_MATCH_TEXT: usize = 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct GrepSummary {
    pub files_searched: usize,
    pub files_matched: usize,
    pub hits: usize,
    pub skipped_binary: usize,
    pub errors: Vec<String>,
    pub truncated: bool,
    pub cancelled: bool,
}

pub struct GrepSearch {
    options: GrepOptions,
    regex: Arc<Regex>,
    summary: Mutex<GrepSummary>,
}

const BATCH: usize = 256;
const MAX_WORKERS: usize = 8;
const MAX_LINE_TEXT: usize = 2000;

impl GrepSearch {
    pub fn new(options: GrepOptions, pattern: &str) -> Result<Self, RegexError> {
        let regex = Arc::new(Regex::new(pattern, options.search)?);
        Ok(Self { options, regex, summary: Mutex::new(GrepSummary::default()) })
    }

    pub fn options(&self) -> &GrepOptions {
        &self.options
    }

    fn summary(&self) -> MutexGuard<'_, GrepSummary> {
        self.summary.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn limit_reached(&self) -> bool {
        self.summary().hits >= self.options.max_hits
    }

    /// Runs to the end (call it from a background thread). `on_progress` gets the number of files
    /// searched so far; `on_hits` gets each file's hits, from worker threads.
    pub fn run(
        &self,
        cancel: &CancelToken,
        on_progress: impl Fn(usize) + Sync,
        on_hits: impl Fn(Vec<GrepHit>) + Sync,
    ) -> GrepSummary {
        let mut batch: Vec<PathBuf> = Vec::with_capacity(BATCH);
        let walked = self.walk_files(cancel, |path| {
            batch.push(path);
            if batch.len() >= BATCH {
                self.search(&batch, cancel, &on_hits);
                batch.clear();
                // Not under the summary lock: the callback may block.
                let n = self.summary().files_searched;
                on_progress(n);
            }
            !cancel.is_cancelled() && !self.limit_reached()
        });
        if walked {
            self.search(&batch, cancel, &on_hits);
        }
        let n = self.summary().files_searched;
        on_progress(n);
        let mut s = self.summary();
        s.cancelled = cancel.is_cancelled();
        if s.hits >= self.options.max_hits {
            s.truncated = true;
        }
        s.clone()
    }

    fn search(&self, files: &[PathBuf], cancel: &CancelToken, on_hits: &(impl Fn(Vec<GrepHit>) + Sync)) {
        if files.is_empty() {
            return;
        }
        let next = AtomicUsize::new(0);
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        let workers = cpus.min(MAX_WORKERS).min(files.len()).max(1);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    let mut matcher = self.regex.matcher();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= files.len() || cancel.is_cancelled() || self.limit_reached() {
                            return;
                        }
                        let mut found = self.search_file(&files[i], &mut matcher, cancel);
                        {
                            let mut s = self.summary();
                            s.files_searched += 1;
                            if !found.is_empty() {
                                s.files_matched += 1;
                                let room = self.options.max_hits.saturating_sub(s.hits);
                                if found.len() > room {
                                    found.truncate(room);
                                    s.truncated = true;
                                }
                                s.hits += found.len();
                            }
                        }
                        if !found.is_empty() {
                            on_hits(found);
                        }
                    }
                });
            }
        });
    }

    /// Walks the folder calling `visit` for each candidate file; false if `visit` stopped it.
    pub fn walk_files(&self, cancel: &CancelToken, mut visit: impl FnMut(PathBuf) -> bool) -> bool {
        self.walk_dir(&self.options.folder, cancel, &mut visit)
    }

    fn walk_dir(&self, dir: &Path, cancel: &CancelToken, visit: &mut impl FnMut(PathBuf) -> bool) -> bool {
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) => {
                self.summary().errors.push(format!("{}: {e}", dir.display()));
                return true;
            }
        };
        let mut list = Vec::new();
        for e in entries {
            if cancel.is_cancelled() {
                return false;
            }
            match e {
                Ok(e) => list.push((e.file_name(), e)),
                Err(err) => self.summary().errors.push(format!("{}: {err}", dir.display())),
            }
        }
        list.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        for (name, entry) in list {
            if cancel.is_cancelled() {
                return false;
            }
            let name = name.to_string_lossy();
            // The entry's own metadata: links (and Windows junctions) are neither followed nor
            // searched, and on Windows it comes from the listing, so cloud files are not opened.
            let Ok(meta) = entry.metadata() else { continue };
            if !self.options.include_hidden && is_hidden(&name, &meta) {
                continue;
            }
            if self.options.exclude_patterns.iter().any(|p| glob(p, &name)) {
                continue;
            }
            if is_dataless(&meta) {
                continue;
            }
            let path = entry.path();
            let ft = meta.file_type();
            if ft.is_dir() {
                if self.options.recursive && !is_package(&name) && !self.walk_dir(&path, cancel, visit) {
                    return false;
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            if !self.options.file_patterns.is_empty() && !self.options.file_patterns.iter().any(|p| glob(p, &name)) {
                continue;
            }
            if !visit(path) {
                return false;
            }
        }
        true
    }

    /// Reads a file in chunks aligned to line boundaries and returns its matching lines.
    pub fn search_file(&self, path: &Path, matcher: &mut Matcher, cancel: &CancelToken) -> Vec<GrepHit> {
        let Ok(mut file) = File::open(path) else { return Vec::new() };
        let size = file.metadata().map_or(0, |m| m.len() as usize);
        // Most files are small: one read sized to the file, at most 8 MiB per read.
        let chunk_size = (size.saturating_add(1)).clamp(4096, 8 << 20);
        let mut raw = vec![0u8; chunk_size];
        let mut hits = Vec::new();
        let mut carry: Vec<u8> = Vec::new();
        let mut line_base = 1;
        let mut decoder: Option<Decoder> = None;
        let mut first = true;
        while !cancel.is_cancelled() {
            let n = match read_full(&mut file, &mut raw) {
                Ok(n) => n,
                Err(_) => break,
            };
            let last = n == 0;
            let mut data = std::mem::take(&mut carry);
            // Bytes before this were already known to hold no line feed.
            let searched = data.len();
            if !last {
                let mut start = 0;
                if first {
                    first = false;
                    let (detected, bom) = EncodingDetector::detect(&raw[..n.min(1 << 20)]);
                    let encoding = self.options.encoding.unwrap_or(detected);
                    if bom && encoding == detected {
                        start = detected.bom().len();
                    }
                    let utf16 = matches!(encoding, TextEncoding::Utf16Le | TextEncoding::Utf16Be);
                    if !utf16 && raw[..n.min(8192)].contains(&0) {
                        self.summary().skipped_binary += 1;
                        return Vec::new();
                    }
                    decoder = Decoder::new(encoding);
                }
                let slice = &raw[start..n];
                match &mut decoder {
                    Some(d) => decode_into(d, slice, false, &mut data),
                    None => data.extend_from_slice(slice),
                }
            } else if let Some(d) = &mut decoder {
                decode_into(d, &[], true, &mut data);
            }
            if !last {
                match memchr::memrchr(b'\n', &data[searched..]) {
                    Some(lf) => carry = data.split_off(searched + lf + 1),
                    None => {
                        carry = data;
                        continue;
                    }
                }
            }
            self.search_buffer(&data, path, &mut line_base, matcher, cancel, &mut hits);
            if last || hits.len() >= self.options.max_hits {
                break;
            }
        }
        hits
    }

    fn search_buffer(
        &self,
        data: &[u8],
        path: &Path,
        line_base: &mut usize,
        matcher: &mut Matcher,
        cancel: &CancelToken,
        hits: &mut Vec<GrepHit>,
    ) {
        if data.is_empty() {
            return;
        }
        let mut counted_to = 0;
        let mut line = *line_base;
        // The line of the previous match: its bounds, preview length, and the UTF-16 offset of the
        // previous match start, so dense matches on one long line cost linear time.
        let mut cur: Option<(usize, usize, usize)> = None; // (line start, line end, preview UTF-16 length)
        let mut last_pos = 0;
        let mut last_prefix = 0;
        let max_hits = self.options.max_hits;
        matcher.for_each_match(data, 0..data.len(), || cancel.is_cancelled(), |m| {
            let r = m.range();
            if r.start >= data.len() {
                return false;
            }
            line += memchr::memchr_iter(b'\n', &data[counted_to..r.start]).count();
            counted_to = r.start;
            // A match at the line feed itself (`$`, `\n`) belongs to the line it ends.
            let same_line = matches!(cur, Some((ls, le, _)) if r.start >= ls && r.start <= le);
            if !same_line {
                let ls = memchr::memrchr(b'\n', &data[..r.start]).map_or(0, |i| i + 1);
                let le = memchr::memchr(b'\n', &data[r.start..]).map_or(data.len(), |i| r.start + i);
                let mut text = &data[ls..le.min(ls + MAX_LINE_TEXT)];
                if text.last() == Some(&b'\r') {
                    text = &text[..text.len() - 1];
                }
                let shown = String::from_utf8_lossy(text).into_owned();
                let shown_len = shown.encode_utf16().count();
                last_prefix = utf16_len(&data[ls..r.start]);
                last_pos = r.start;
                hits.push(GrepHit { path: path.to_path_buf(), line, column: last_prefix + 1, text: shown, matches: Vec::new(), match_len: 0, match_text: String::new() });
                cur = Some((ls, le, shown_len));
            } else {
                last_prefix += utf16_len(&data[last_pos..r.start]);
                last_pos = r.start;
            }
            let (_, le, shown_len) = cur.expect("set above");
            let matched = utf16_len(&data[r.start..r.end.min(le)]);
            // Highlights are clipped to the preview; the column still tells where the match is.
            let start = last_prefix.min(shown_len);
            let end = (last_prefix + matched).min(shown_len);
            let hit = hits.last_mut().expect("pushed above");
            if hit.matches.is_empty() {
                hit.match_len = matched;
                let mut end = r.end.min(le).min(r.start + MAX_MATCH_TEXT);
                // Not inside a UTF-8 sequence.
                while end > r.start && end < data.len() && (data[end] & 0xC0) == 0x80 {
                    end -= 1;
                }
                hit.match_text = String::from_utf8_lossy(&data[r.start..end]).into_owned();
            }
            hit.matches.push(start..end);
            hits.len() < max_hits
        });
        *line_base = line + memchr::memchr_iter(b'\n', &data[counted_to..]).count();
    }
}

fn decode_into(d: &mut Decoder, input: &[u8], last: bool, out: &mut Vec<u8>) {
    d.decode(input, last, &mut |b: &[u8]| {
        out.extend_from_slice(b);
        Ok(())
    })
    .expect("decoding into a Vec does not fail");
}

/// Fills `buf` unless the file ends first (Swift reads with a single `read`, which for regular
/// files returns as much as asked).
fn read_full(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// UTF-16 length of bytes decoded like `String::from_utf8_lossy` (U+FFFD for bad sequences).
fn utf16_len(bytes: &[u8]) -> usize {
    let mut n = 0;
    for chunk in bytes.utf8_chunks() {
        n += chunk.valid().chars().map(char::len_utf16).sum::<usize>();
        if !chunk.invalid().is_empty() {
            n += 1;
        }
    }
    n
}

/// `fnmatch(pattern, name, FNM_CASEFOLD)` as on macOS: `*`, `?`, `[a-z]`, `[!x]`, `[[:digit:]]`
/// and `\` escapes. Case folding and the classes cover ASCII, as in the C locale; unlike there,
/// `?` matches one character rather than one byte.
pub fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().map(|c| c.to_ascii_lowercase()).collect();
    let n: Vec<char> = name.chars().map(|c| c.to_ascii_lowercase()).collect();
    glob_match(&p, &n)
}

fn glob_match(p: &[char], n: &[char]) -> bool {
    // Iterative matching with backtracking to the last `*`.
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        let step = match p.get(pi) {
            Some('*') => {
                star = Some((pi, ni));
                pi += 1;
                continue;
            }
            Some('?') => Some(pi + 1),
            Some('[') => match class(p, pi, n[ni]) {
                Some((true, end)) => Some(end),
                // Like macOS `fnmatch`, an unclosed `[` never matches.
                _ => None,
            },
            Some('\\') if pi + 1 < p.len() => (p[pi + 1] == n[ni]).then_some(pi + 2),
            Some(&c) => (c == n[ni]).then_some(pi + 1),
            None => None,
        };
        match step {
            Some(next) => {
                pi = next;
                ni += 1;
            }
            None => match star {
                Some((sp, sn)) => {
                    pi = sp + 1;
                    ni = sn + 1;
                    star = Some((sp, sn + 1));
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Matches `c` against the bracket expression at `p[start]`; returns (matched, index after `]`),
/// or `None` if it is not closed.
fn class(p: &[char], start: usize, c: char) -> Option<(bool, usize)> {
    let mut i = start + 1;
    let negate = matches!(p.get(i), Some('!') | Some('^'));
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    loop {
        let mut lo = *p.get(i)?;
        if lo == ']' && !first {
            return Some((matched != negate, i + 1));
        }
        first = false;
        if lo == '[' && p.get(i + 1) == Some(&':') {
            if let Some(len) = p[i + 2..].windows(2).position(|w| w == [':', ']']) {
                let name: String = p[i + 2..i + 2 + len].iter().collect();
                matched |= posix_class(&name, c)?;
                i += len + 4;
                continue;
            }
        }
        if lo == '\\' {
            i += 1;
            lo = *p.get(i)?;
        }
        i += 1;
        let mut hi = lo;
        if p.get(i) == Some(&'-') && p.get(i + 1).is_some_and(|&x| x != ']') {
            hi = p[i + 1];
            if hi == '\\' {
                hi = *p.get(i + 2)?;
                i += 1;
            }
            i += 2;
        }
        if lo <= c && c <= hi {
            matched = true;
        }
    }
}

/// `[:name:]` in the C locale. An unknown name makes the whole pattern fail, like `fnmatch`.
fn posix_class(name: &str, c: char) -> Option<bool> {
    Some(match name {
        "alnum" => c.is_ascii_alphanumeric(),
        "alpha" => c.is_ascii_alphabetic(),
        "blank" => c == ' ' || c == '\t',
        "cntrl" => c.is_ascii_control(),
        "digit" => c.is_ascii_digit(),
        "graph" => c.is_ascii_graphic(),
        "lower" => c.is_ascii_lowercase(),
        "print" => c.is_ascii_graphic() || c == ' ',
        "punct" => c.is_ascii_punctuation(),
        "space" => matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r'),
        "upper" => c.is_ascii_uppercase(),
        "xdigit" => c.is_ascii_hexdigit(),
        _ => return None,
    })
}

#[cfg(target_os = "macos")]
fn is_hidden(name: &str, meta: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    const UF_HIDDEN: u32 = 0x8000;
    name.starts_with('.') || meta.st_flags() & UF_HIDDEN != 0
}

#[cfg(windows)]
fn is_hidden(name: &str, meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    name.starts_with('.') || meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

#[cfg(not(any(target_os = "macos", windows)))]
fn is_hidden(name: &str, _meta: &fs::Metadata) -> bool {
    name.starts_with('.')
}

/// Files whose contents are in the cloud only: reading them would download them.
#[cfg(target_os = "macos")]
fn is_dataless(meta: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    const SF_DATALESS: u32 = 0x4000_0000;
    meta.st_flags() & SF_DATALESS != 0
}

#[cfg(windows)]
fn is_dataless(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x4_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    meta.file_attributes() & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(not(any(target_os = "macos", windows)))]
fn is_dataless(_meta: &fs::Metadata) -> bool {
    false
}

/// macOS packages (apps, bundles, …) are searched as a whole by Finder, not entered: Swift's
/// enumerator skips their contents. Recognised by extension here.
#[cfg(target_os = "macos")]
fn is_package(name: &str) -> bool {
    const PACKAGES: &[&str] = &[
        "app", "bundle", "framework", "plugin", "kext", "xpc", "appex", "pkg", "mpkg", "rtfd", "xcodeproj",
        "xcworkspace", "playground", "photoslibrary", "musiclibrary", "pages", "numbers", "key", "scptd",
    ];
    name.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && PACKAGES.iter().any(|p| ext.eq_ignore_ascii_case(p)))
}

#[cfg(not(target_os = "macos"))]
fn is_package(_name: &str) -> bool {
    false
}
