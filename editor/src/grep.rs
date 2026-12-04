//! OS-independent Grep preferences, result grouping, virtual-list row indexing, and display
//! formatting (matching Mac `GrepWindowController.swift`).

use std::collections::HashMap;
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use lightwrite_core::grep::{GrepHit, GrepOptions, GrepSummary};
use serde::{Deserialize, Serialize};

/// Maximum UTF-16 code units kept from a hit line for single-line list display.
pub const MAX_DISPLAY_UTF16: usize = 300;

fn default_files() -> String {
    "*".to_string()
}

fn default_exclude() -> String {
    GrepOptions::DEFAULT_EXCLUDES.join("; ")
}

fn default_true() -> bool {
    true
}

/// Persisted Grep search conditions (`%APPDATA%\LightWrite\grep.json`), matching Mac
/// `UserDefaults` keys `grep.files`, `grep.exclude`, `grep.regex`, `grep.case`, `grep.word`,
/// `grep.recursive`, `grep.hidden`, and `grep.folder`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrepPrefs {
    #[serde(default = "default_files")]
    pub files: String,
    #[serde(default = "default_exclude")]
    pub exclude: String,
    #[serde(default)]
    pub regex: bool,
    #[serde(rename = "case", default)]
    pub case_sensitive: bool,
    #[serde(rename = "word", default)]
    pub whole_word: bool,
    #[serde(default = "default_true")]
    pub recursive: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub folder: String,
}

impl Default for GrepPrefs {
    fn default() -> Self {
        Self {
            files: default_files(),
            exclude: default_exclude(),
            regex: false,
            case_sensitive: false,
            whole_word: false,
            recursive: true,
            hidden: false,
            folder: String::new(),
        }
    }
}

impl GrepPrefs {
    /// Decodes `grep.json` bytes, filling missing fields with defaults and falling back to
    /// [`Default`] on malformed JSON.
    pub fn from_json_bytes(bytes: &[u8]) -> Self {
        serde_json::from_slice::<Self>(bytes).unwrap_or_default()
    }

    pub fn to_json_pretty(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(self)
    }

    pub fn load_from_file(path: &Path) -> Self {
        match fs::read(path) {
            Ok(bytes) => Self::from_json_bytes(&bytes),
            Err(_) => Self::default(),
        }
    }

    pub fn save_to_file(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let json = self
            .to_json_pretty()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        // A unique sibling, then an atomic replace: an interrupted write keeps the old file.
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
        tmp_name.push(format!(".{}-{n}.tmp", std::process::id()));
        let tmp = path.with_file_name(tmp_name);
        let result = (|| {
            use std::io::Write;
            let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
            f.write_all(json.as_bytes())?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

/// Formats the progress status text while a Grep search is running.
pub fn format_status_searching(hits: usize, files_searched: usize) -> String {
    format!("検索中… {hits} 件（{files_searched} ファイル）")
}

/// Formats the final status text when a Grep search completes (matching Mac
/// `GrepWindowController.finished`).
pub fn format_status_finished(summary: &GrepSummary, elapsed_secs: f64) -> String {
    let mut text = format!(
        "{} 件（{} / {} ファイル） {:.2} 秒",
        summary.hits, summary.files_matched, summary.files_searched, elapsed_secs
    );
    if summary.truncated {
        text.push_str(" ・上限に達しました");
    }
    if summary.cancelled {
        text.push_str(" ・中止しました");
    }
    if summary.skipped_binary > 0 {
        text.push_str(&format!(" ・バイナリ {} 件をスキップ", summary.skipped_binary));
    }
    if !summary.errors.is_empty() {
        text.push_str(&format!(" ・エラー {} 件", summary.errors.len()));
    }
    text
}

/// One matched file and its matching lines.
#[derive(Debug, Clone)]
pub struct FileGroup {
    pub path: PathBuf,
    pub relative_path: String,
    pub hits: Vec<GrepHit>,
    pub expanded: bool,
}

/// One row in the flattened virtual list (`LVS_OWNERDATA`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultRow {
    FileHeader { file_idx: usize },
    Hit { file_idx: usize, hit_idx: usize },
}

/// Formatted single-line hit ready for drawing (plain text + UTF-16 match ranges).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HitDisplay {
    pub line_prefix: String,
    pub text: String,
    pub matches_utf16: Vec<Range<usize>>,
    pub truncated: bool,
}

/// Formats a [`GrepHit`] for single-line display: right-aligned 6-column line number, leading
/// spaces/tabs trimmed, control characters replaced with spaces, capped at `max_utf16` code units
/// (appending `…` if cut), and highlight ranges adjusted into the displayed text's UTF-16 offsets.
pub fn format_hit_display(hit: &GrepHit, max_utf16: usize) -> HitDisplay {
    let line_prefix = format!("{:>6}  ", hit.line);
    let bytes = hit.text.as_bytes();
    let mut trim = 0usize;
    while trim < bytes.len() && matches!(bytes[trim], b' ' | b'\t') {
        trim += 1;
    }
    // Each trimmed byte is ASCII space or tab, so UTF-8 byte count == UTF-16 unit count.
    let trim_u16 = trim;
    let rest = &hit.text[trim..];

    let mut shown = String::new();
    let mut shown_u16 = 0usize;
    let mut truncated = false;
    for ch in rest.chars() {
        let len16 = ch.len_utf16();
        if shown_u16 + len16 > max_utf16 {
            truncated = true;
            break;
        }
        if ch == '\t' || ch == '\r' || ch == '\n' {
            shown.push(' ');
        } else {
            shown.push(ch);
        }
        shown_u16 += len16;
    }

    let mut matches_utf16 = Vec::new();
    for m in &hit.matches {
        // The ranges are in order: none after the shown text can be drawn (a long line of
        // matches has one per match).
        if m.start >= trim_u16 + shown_u16 {
            break;
        }
        if m.end <= trim_u16 {
            continue;
        }
        let s = m.start.saturating_sub(trim_u16).min(shown_u16);
        let e = m.end.saturating_sub(trim_u16).min(shown_u16);
        if s < e {
            matches_utf16.push(s..e);
        }
    }

    if truncated {
        shown.push('…');
    }

    HitDisplay { line_prefix, text: shown, matches_utf16, truncated }
}

/// Strips Windows verbatim prefixes (`\\?\C:` and `\\?\UNC\`) for clean UI display and comparison.
/// Other verbatim paths (`\\?\Volume{…}\`) have no other spelling and are kept as they are.
pub fn strip_verbatim_prefix(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\").filter(|r| {
        let b = r.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    }) {
        rest.to_string()
    } else {
        s.into_owned()
    }
}

/// Computes a display path relative to `root` when `path` is inside `root`.
pub fn relative_display_path(path: &Path, root: Option<&Path>) -> String {
    let full = strip_verbatim_prefix(path);
    let Some(root) = root else {
        return full;
    };
    if let Ok(rel) = path.strip_prefix(root) {
        let s = rel.to_string_lossy();
        if !s.is_empty() {
            return s.into_owned();
        }
    }
    let root_clean = strip_verbatim_prefix(root);
    let root_trimmed = root_clean.trim_end_matches(['\\', '/']);
    if root_trimmed.is_empty() {
        return full;
    }
    let full_norm = full.replace('/', "\\");
    let root_norm = root_trimmed.replace('/', "\\");
    // Byte offsets from `root_norm` are only used where they fall on character boundaries.
    let n = root_norm.len();
    if full_norm.len() > n && full_norm.is_char_boundary(n) && full_norm.as_bytes()[n] == b'\\' {
        if let (Some(prefix), Some(rest)) = (full_norm.get(..n), full.get(n + 1..)) {
            if prefix.eq_ignore_ascii_case(&root_norm) {
                return rest.to_string();
            }
        }
    }
    full
}

/// A row's result, which stays the same when sorting or folding moves the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKey {
    Header(PathBuf),
    /// A matching line (1-based) of a file.
    Hit(PathBuf, usize),
}

/// Grouped and flattened Grep result store backing a virtual ListView.
#[derive(Debug, Default)]
pub struct GrepResults {
    root_folder: Option<PathBuf>,
    files: Vec<FileGroup>,
    by_path: HashMap<PathBuf, usize>,
    rows: Vec<ResultRow>,
    total_hits: usize,
}

impl GrepResults {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self, root_folder: Option<PathBuf>) {
        self.root_folder = root_folder;
        self.files.clear();
        self.by_path.clear();
        self.rows.clear();
        self.total_hits = 0;
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn total_hits(&self) -> usize {
        self.total_hits
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn row(&self, index: usize) -> Option<ResultRow> {
        self.rows.get(index).copied()
    }

    pub fn file(&self, file_idx: usize) -> Option<&FileGroup> {
        self.files.get(file_idx)
    }

    pub fn hit(&self, file_idx: usize, hit_idx: usize) -> Option<&GrepHit> {
        self.files.get(file_idx)?.hits.get(hit_idx)
    }

    /// Appends a batch of hits (normally all hits from one file).
    pub fn push_hits(&mut self, hits: Vec<GrepHit>) {
        if hits.is_empty() {
            return;
        }
        let mut need_rebuild = false;
        for hit in hits {
            self.total_hits += 1;
            if let Some(&file_idx) = self.by_path.get(&hit.path) {
                let hit_idx = self.files[file_idx].hits.len();
                self.files[file_idx].hits.push(hit);
                if file_idx + 1 == self.files.len() && self.files[file_idx].expanded && !need_rebuild {
                    self.rows.push(ResultRow::Hit { file_idx, hit_idx });
                } else {
                    need_rebuild = true;
                }
            } else {
                let file_idx = self.files.len();
                let relative_path = relative_display_path(&hit.path, self.root_folder.as_deref());
                self.by_path.insert(hit.path.clone(), file_idx);
                self.files.push(FileGroup {
                    path: hit.path.clone(),
                    relative_path,
                    hits: vec![hit],
                    expanded: true,
                });
                if !need_rebuild {
                    self.rows.push(ResultRow::FileHeader { file_idx });
                    self.rows.push(ResultRow::Hit { file_idx, hit_idx: 0 });
                }
            }
        }
        if need_rebuild {
            self.rebuild_rows();
        }
    }

    /// Sorts files by relative path and hits within each file by `(line, column)`, then rebuilds
    /// the flattened row index.
    pub fn finish_and_sort(&mut self) {
        self.files.sort_by(|a, b| {
            let al = a.relative_path.to_lowercase();
            let bl = b.relative_path.to_lowercase();
            al.cmp(&bl).then_with(|| a.relative_path.cmp(&b.relative_path))
        });
        self.by_path.clear();
        for (i, f) in self.files.iter_mut().enumerate() {
            f.hits.sort_by_key(|h| (h.line, h.column));
            self.by_path.insert(f.path.clone(), i);
        }
        self.rebuild_rows();
    }

    /// Toggles collapse/expand on a file header row. Returns `true` if the row list changed.
    pub fn toggle_header(&mut self, row_idx: usize) -> bool {
        let Some(ResultRow::FileHeader { file_idx }) = self.row(row_idx) else {
            return false;
        };
        self.files[file_idx].expanded = !self.files[file_idx].expanded;
        self.rebuild_rows();
        true
    }

    /// Sets collapse/expand on a file header row. Returns `true` if the row list changed.
    pub fn set_header_expanded(&mut self, row_idx: usize, expanded: bool) -> bool {
        let Some(ResultRow::FileHeader { file_idx }) = self.row(row_idx) else {
            return false;
        };
        if self.files[file_idx].expanded == expanded {
            return false;
        }
        self.files[file_idx].expanded = expanded;
        self.rebuild_rows();
        true
    }

    /// Plain single-line summary text for a row (used by `LVN_GETDISPINFOW` / accessibility).
    pub fn plain_row_text(&self, row_idx: usize) -> String {
        match self.row(row_idx) {
            Some(ResultRow::FileHeader { file_idx }) => {
                let f = &self.files[file_idx];
                let arrow = if f.expanded { '▾' } else { '▸' };
                format!("{arrow} {}  ({})", f.relative_path, f.hits.len())
            }
            Some(ResultRow::Hit { file_idx, hit_idx }) => {
                let d = format_hit_display(&self.files[file_idx].hits[hit_idx], MAX_DISPLAY_UTF16);
                format!("{}{}", d.line_prefix, d.text)
            }
            None => String::new(),
        }
    }

    /// The result shown on row `row_idx`.
    pub fn row_key(&self, row_idx: usize) -> Option<RowKey> {
        match self.row(row_idx)? {
            ResultRow::FileHeader { file_idx } => Some(RowKey::Header(self.files[file_idx].path.clone())),
            ResultRow::Hit { file_idx, hit_idx } => {
                let f = &self.files[file_idx];
                Some(RowKey::Hit(f.path.clone(), f.hits[hit_idx].line))
            }
        }
    }

    /// The row now showing `key`: its line, or its file's header when the file is folded.
    pub fn find_row(&self, key: &RowKey) -> Option<usize> {
        let (path, line) = match key {
            RowKey::Header(p) => (p, None),
            RowKey::Hit(p, line) => (p, Some(*line)),
        };
        let file = *self.by_path.get(path)?;
        let header = self.rows.iter().position(|r| *r == ResultRow::FileHeader { file_idx: file })?;
        let Some(line) = line.filter(|_| self.files[file].expanded) else { return Some(header) };
        let hit = self.files[file].hits.iter().position(|h| h.line == line)?;
        self.rows[header + 1..]
            .iter()
            .position(|r| *r == ResultRow::Hit { file_idx: file, hit_idx: hit })
            .map(|i| header + 1 + i)
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        for (file_idx, f) in self.files.iter().enumerate() {
            self.rows.push(ResultRow::FileHeader { file_idx });
            if f.expanded {
                for hit_idx in 0..f.hits.len() {
                    self.rows.push(ResultRow::Hit { file_idx, hit_idx });
                }
            }
        }
    }
}
