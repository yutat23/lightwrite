//! Grep (multi-file search) top-level window (docs/WINDOWS-PORT.md stage 4f, matching Mac
//! `GrepWindowController.swift`).
//!
//! One top-level window per process. Search runs on a background thread via `core::grep::GrepSearch`
//! and streams per-file hit batches over an `mpsc` channel, coalescing UI wakeups with an atomic
//! flag and `PostMessageW(WM_APP_GREP_EVENT)`. Results are shown in a virtual ListView
//! (`LVS_OWNERDATA`, `LVS_REPORT`) with custom-drawn match highlights (`NM_CUSTOMDRAW`).
//!
//! Borrowing rule: window state (`RefCell<GrepWindow>`) is never held across any Win32 call that
//! may send messages synchronously (`SendMessageW`, `SetWindowTextW`, `GetWindowTextW`, `SetFocus`,
//! `SetWindowPos`, `EnableWindow`, dialogs).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_void, OsString};
use std::ops::Range;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lightwrite_core::grep::{GrepHit, GrepOptions, GrepReplacePlan, GrepSearch, GrepSummary};
use lightwrite_core::load::TextEncoding;
use lightwrite_core::model::Selection;
use lightwrite_core::search::{CancelToken, SearchOptions};
use lightwrite_editor::document::ALL_ENCODINGS;
use lightwrite_editor::goto::{apply_go_to, GoToTarget};
use lightwrite_editor::grep::{
    format_hit_display, format_status_finished, format_status_searching, relative_display_path, strip_verbatim_prefix,
    GrepPrefs, GrepResults, HitDisplay, ResultRow, MAX_DISPLAY_UTF16,
};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::edit::beep;
use crate::settings::{self, ThemeColors};
use crate::util::{env_flag, log, set_state, take_state, wide, with_state};
use crate::view::View;
use crate::{app, darkmode, dialog, frame, ime, view};

const CLASS: PCWSTR = w!("LightWriteGrep");
const WM_APP_GREP_EVENT: u32 = WM_APP + 20;
/// Drains the results while a search runs or a backlog remains. A timer comes after input and
/// painting (a posted message would come before them), and it also covers a wake-up whose
/// `PostMessageW` failed.
const TIMER_DRAIN: usize = 1;
const DRAIN_INTERVAL_MS: u32 = 30;
const DM_GETDEFID_MSG: u32 = WM_USER;
const DC_HASDEFID_FLAG: u32 = 0x534B;

const ID_PATTERN: u16 = 101;
const ID_FOLDER: u16 = 102;
const ID_BROWSE: u16 = 103;
const ID_FILES: u16 = 104;
const ID_EXCLUDE: u16 = 105;
const ID_REGEX: u16 = 106;
const ID_CASE: u16 = 107;
const ID_WORD: u16 = 108;
const ID_RECURSIVE: u16 = 109;
const ID_HIDDEN: u16 = 110;
const ID_ENCODING: u16 = 111;
const ID_SEARCH: u16 = IDOK.0 as u16;
const ID_STOP: u16 = 113;
const ID_STATUS: u16 = 114;
const ID_LIST: u16 = 115;
const ID_REPLACEMENT: u16 = 116;
const ID_PREVIEW: u16 = 117;
const ID_APPLY: u16 = 118;

const MIN_WIDTH_DIP: i32 = 560;
const MIN_HEIGHT_DIP: i32 = 360;
const DEFAULT_WIDTH_DIP: i32 = 860;
const DEFAULT_HEIGHT_DIP: i32 = 620;

// Static control styles (WinUser.h).
const SS_LEFT_STYLE: u32 = 0x0000;
const SS_RIGHT_STYLE: u32 = 0x0002;
const SS_NOPREFIX_STYLE: u32 = 0x0080;
const SS_CENTERIMAGE_STYLE: u32 = 0x0200;
const SS_ENDELLIPSIS_STYLE: u32 = 0x4000;

static NEXT_SEARCH_ID: AtomicU64 = AtomicU64::new(1);

/// Where a hit is: selected once its document is there (at once, or when its load finishes).
#[derive(Clone, Debug)]
pub(crate) struct PendingJump {
    pub(crate) line: usize,
    /// 1-based, in UTF-16 code units.
    pub(crate) column: usize,
    pub(crate) utf16_len: usize,
    /// The matched text, checked against the document (which may have changed since the search or
    /// been decoded differently).
    pub(crate) expected: Option<String>,
    /// `expected` is only the start of a longer match.
    pub(crate) partial: bool,
    /// The load the jump waits for: a later load (reopened with another encoding) drops it.
    pub(crate) req_id: u64,
}

thread_local! {
    static GREP_HWND: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static PENDING_JUMPS: RefCell<HashMap<u64, PendingJump>> = RefCell::new(HashMap::new());
    static PREFS_PATH_OVERRIDE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

// MARK: View helpers (kept here to avoid conflicts with stage 4g edits to view.rs)

impl View {
    /// Returns `(current_doc_folder, single_line_selection)` for seeding the Grep window.
    pub(crate) fn grep_seed(&self) -> (Option<PathBuf>, Option<String>) {
        let folder = self
            .path
            .as_deref()
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf);
        let pattern = self.model.selections().last().and_then(|sel| {
            if sel.is_empty() {
                return None;
            }
            let text = self.model.table().string_in(sel.range());
            if text.is_empty() || text.contains('\n') || text.contains('\r') {
                None
            } else {
                Some(text)
            }
        });
        (folder, pattern)
    }

    /// Selects the matched range at 1-based `(line, column)` with `utf16_length` UTF-16 units and
    /// scrolls the view so the match is visible (centered vertically when jumping off-screen).
    /// Selects a hit. When the text there is not what was found, selects the same text nearest
    /// to that column on the line; `false` when it is not on the line at all (the caret goes to
    /// the line).
    pub(crate) fn go_to_grep_hit(&mut self, j: &PendingJump) -> bool {
        self.rect = None;
        self.goal_x = None;
        self.mouse.cancel();
        let mut sel = apply_go_to(
            &mut self.model,
            GoToTarget { line: j.line as isize, column: Some(j.column as isize) },
            j.utf16_len,
        );
        let mut found = true;
        if let Some(expected) = j.expected.as_deref().filter(|e| !e.is_empty()) {
            let table = self.model.table();
            let there = if j.partial {
                let r = sel.range();
                table.string_in(r.start..(r.start + expected.len()).min(r.end)) == expected
            } else {
                table.string_in(sel.range()) == expected
            };
            if !there {
                let line = j.line.saturating_sub(1).min(table.line_count().saturating_sub(1));
                let range = table.line_range(line);
                // Only a whole match is looked for elsewhere on the line, and not on a very long line.
                let best = (!j.partial && range.len() <= 64 << 20)
                    .then(|| nearest(&table.string_in(range.clone()), expected, j.column.saturating_sub(1)))
                    .flatten();
                sel = match best {
                    Some(i) => Selection::new(range.start + i, range.start + i + expected.len()),
                    None => {
                        found = false;
                        Selection::caret(range.start)
                    }
                };
                self.model.set_selections(vec![sel]);
            }
        }
        let (row, x) = self.visual_of(sel.anchor);
        let visible = self.visible_rows();
        if row < self.scroll_row || row >= self.scroll_row + visible {
            self.scroll_row = row.saturating_sub(visible / 2).min(self.max_top_row());
            self.scroll_sub = 0.0;
        }
        if !self.wrap {
            let m = self.m();
            let px = x * m.cell as f64;
            let w = self.text_width() as f64;
            let margin = m.half as f64 * 8.0;
            if px < self.scroll_x {
                self.scroll_x = (px - margin).max(0.0);
            } else if px > self.scroll_x + w {
                self.scroll_x = px - w + margin;
            }
        } else {
            self.scroll_x = 0.0;
        }
        self.status_changed = true;
        self.scrollbars_changed = true;
        self.invalidate();
        found
    }
}

/// The message when a hit's text is no longer where the search found it.
const STALE_HIT: &str = "該当箇所が見つかりません(ファイルが変更された可能性があります)";

/// The byte offset of the occurrence of `needle` in `text` (overlapping ones included) whose
/// UTF-16 column is nearest to `want`. One pass: the columns are counted as it goes.
fn nearest(text: &str, needle: &str, want: usize) -> Option<usize> {
    let (mut best, mut from, mut counted, mut units) = (None::<(usize, usize)>, 0, 0, 0);
    while let Some(k) = text[from..].find(needle) {
        let i = from + k;
        units += text[counted..i].encode_utf16().count();
        counted = i;
        let d = units.abs_diff(want);
        if best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, i));
        } else if units > want {
            break; // further ones are only farther
        }
        from = i + text[i..].chars().next().map_or(1, char::len_utf8);
    }
    best.map(|(_, i)| i)
}

// MARK: Window state and types

#[derive(Clone, Copy)]
struct Controls {
    lbl_pattern: HWND,
    pattern: HWND,
    lbl_replacement: HWND,
    replacement: HWND,
    preview: HWND,
    apply: HWND,
    lbl_folder: HWND,
    folder: HWND,
    browse: HWND,
    lbl_files: HWND,
    files: HWND,
    lbl_exclude: HWND,
    exclude: HWND,
    regex: HWND,
    case_sensitive: HWND,
    whole_word: HWND,
    recursive: HWND,
    hidden: HWND,
    encoding: HWND,
    status: HWND,
    stop: HWND,
    search: HWND,
    list: HWND,
}

impl Controls {
    fn all_for_font(&self) -> [HWND; 23] {
        [
            self.lbl_pattern,
            self.pattern,
            self.lbl_replacement,
            self.replacement,
            self.preview,
            self.apply,
            self.lbl_folder,
            self.folder,
            self.browse,
            self.lbl_files,
            self.files,
            self.lbl_exclude,
            self.exclude,
            self.regex,
            self.case_sensitive,
            self.whole_word,
            self.recursive,
            self.hidden,
            self.encoding,
            self.status,
            self.stop,
            self.search,
            self.list,
        ]
    }

    /// Every control with the theme it takes in dark mode (`darkmode::apply_control`).
    fn themed_parts(&self) -> [(HWND, darkmode::Part); 17] {
        use darkmode::Part::{Button, ComboBox, Edit, ListView};
        [
            (self.pattern, Edit),
            (self.replacement, Edit),
            (self.preview, Button),
            (self.apply, Button),
            (self.folder, Edit),
            (self.browse, Button),
            (self.files, Edit),
            (self.exclude, Edit),
            (self.regex, Button),
            (self.case_sensitive, Button),
            (self.whole_word, Button),
            (self.recursive, Button),
            (self.hidden, Button),
            (self.encoding, ComboBox),
            (self.stop, Button),
            (self.search, Button),
            (self.list, ListView),
        ]
    }

    fn edits(&self) -> [HWND; 5] {
        [self.pattern, self.replacement, self.folder, self.files, self.exclude]
    }
}

fn apply_control_themes(c: &Controls) {
    for (h, part) in c.themed_parts() {
        darkmode::apply_control(h, part);
    }
    let header = HWND(unsafe { SendMessageW(c.list, LVM_GETHEADER, None, None).0 as *mut c_void });
    if !header.0.is_null() {
        darkmode::apply_control(header, darkmode::Part::Header);
    }
}

/// Keeps the ListView flat: its frame is drawn by the parent window (rounded, like the fields), in
/// light and dark alike.
fn update_list_border(list: HWND, _dark: bool) {
    unsafe {
        let ex = GetWindowLongW(list, GWL_EXSTYLE) as u32;
        let next = ex & !WS_EX_CLIENTEDGE.0;
        if next != ex {
            SetWindowLongW(list, GWL_EXSTYLE, next as i32);
            let _ = SetWindowPos(
                list,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

#[derive(Clone, Copy)]
struct GrepFonts {
    ui: HFONT,
    ui_bold: HFONT,
    mono: HFONT,
    mono_bold: HFONT,
}

impl GrepFonts {
    fn create(dpi: u32) -> Self {
        let ui_h = -scale_px(13, dpi);
        let mono_h = -scale_px(13, dpi);
        unsafe {
            let ui = make_font(ui_h, FW_NORMAL.0 as i32, DEFAULT_PITCH.0 | FF_DONTCARE.0, "Yu Gothic UI");
            let ui_bold =
                make_font(ui_h, FW_SEMIBOLD.0 as i32, DEFAULT_PITCH.0 | FF_DONTCARE.0, "Yu Gothic UI");
            let mono =
                make_font(mono_h, FW_NORMAL.0 as i32, FIXED_PITCH.0 | FF_MODERN.0, "BIZ UDGothic");
            let mono_bold =
                make_font(mono_h, FW_BOLD.0 as i32, FIXED_PITCH.0 | FF_MODERN.0, "BIZ UDGothic");
            Self { ui, ui_bold, mono, mono_bold }
        }
    }

    fn destroy(&mut self) {
        unsafe {
            for f in [&mut self.ui, &mut self.ui_bold, &mut self.mono, &mut self.mono_bold] {
                if !f.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                    *f = HFONT::default();
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct GrepPalette {
    is_dark: bool,
    window_bg: COLORREF,
    edit_bg: COLORREF,
    header_bg: COLORREF,
    list_bg: COLORREF,
    fg: COLORREF,
    muted: COLORREF,
    sel_bg: COLORREF,
    sel_inactive_bg: COLORREF,
    sel_fg: COLORREF,
    match_bg: COLORREF,
    match_fg: COLORREF,
    border: COLORREF,
}

impl GrepPalette {
    fn from_theme(colors: ThemeColors) -> Self {
        if darkmode::high_contrast() {
            let sys = |idx: SYS_COLOR_INDEX| COLORREF(unsafe { GetSysColor(idx) });
            let window_bg = sys(COLOR_3DFACE);
            let list_bg = sys(COLOR_WINDOW);
            let fg = sys(COLOR_WINDOWTEXT);
            let muted = sys(COLOR_GRAYTEXT);
            let sel_bg = sys(COLOR_HIGHLIGHT);
            let sel_fg = sys(COLOR_HIGHLIGHTTEXT);
            return Self {
                is_dark: false,
                window_bg,
                edit_bg: list_bg,
                header_bg: window_bg,
                list_bg,
                fg,
                muted,
                sel_bg,
                // Keep the highlight: highlight text on the face color can be unreadable.
                sel_inactive_bg: sel_bg,
                sel_fg,
                match_bg: sel_bg,
                match_fg: sel_fg,
                border: sys(COLOR_BTNSHADOW),
            };
        }
        let window_bg = d2d_to_colorref(colors.gutter_bg);
        let list_bg = d2d_to_colorref(colors.bg);
        let edit_bg = list_bg;
        let header_bg = d2d_to_colorref(colors.current_line);
        let fg = d2d_to_colorref(colors.fg);
        let muted = d2d_to_colorref(colors.gutter_fg);
        let sel_bg = d2d_to_colorref(colors.selection);
        let sel_inactive_bg = d2d_to_colorref(colors.gutter_border);
        let sel_fg = fg;
        let (match_bg, match_fg) = if colors.is_dark {
            (rgb(112, 88, 22), rgb(255, 245, 200))
        } else {
            (rgb(255, 234, 138), fg)
        };
        let border = d2d_to_colorref(colors.gutter_border);
        Self {
            is_dark: colors.is_dark,
            window_bg,
            edit_bg,
            header_bg,
            list_bg,
            fg,
            muted,
            sel_bg,
            sel_inactive_bg,
            sel_fg,
            match_bg,
            match_fg,
            border,
        }
    }
}

struct ThemeBrushes {
    palette: GrepPalette,
    window_bg: HBRUSH,
    edit_bg: HBRUSH,
    border: HBRUSH,
}

impl ThemeBrushes {
    fn create(colors: ThemeColors) -> Self {
        let palette = GrepPalette::from_theme(colors);
        unsafe {
            Self {
                window_bg: CreateSolidBrush(palette.window_bg),
                edit_bg: CreateSolidBrush(palette.edit_bg),
                border: CreateSolidBrush(palette.border),
                palette,
            }
        }
    }

    fn destroy(&mut self) {
        unsafe {
            for b in [&mut self.window_bg, &mut self.edit_bg, &mut self.border] {
                if !b.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(b.0));
                    *b = HBRUSH::default();
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepForm {
    pub pattern: String,
    pub replacement: String,
    pub folder: String,
    pub files: String,
    pub exclude: String,
    pub encoding: Option<TextEncoding>,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub recursive: bool,
    pub hidden: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Search,
    Preview,
    Apply,
}

enum Job {
    Search(GrepSearch),
    Preview(GrepSearch, GrepForm),
    Apply(Arc<GrepReplacePlan>, Vec<usize>, Vec<PathBuf>),
}

/// Two rows per change keep the replacement visible even when the original line is long.
#[derive(Clone, Copy)]
enum PreviewRow {
    File(usize),
    Change { file: usize, change: usize, after: bool },
}

struct Preview {
    plan: Arc<GrepReplacePlan>,
    form: GrepForm,
    rows: Vec<PreviewRow>,
    checked: Vec<bool>,
    selected_files: usize,
    selected_hits: usize,
}

impl Preview {
    fn new(plan: GrepReplacePlan, form: GrepForm) -> Self {
        let mut rows = Vec::new();
        for (i, f) in plan.files().iter().enumerate() {
            rows.push(PreviewRow::File(i));
            for change in 0..f.changes.len() {
                for after in [false, true] {
                    rows.push(PreviewRow::Change { file: i, change, after });
                }
            }
        }
        let selected_files = plan.files().len();
        let selected_hits = plan.summary.hits;
        Self {
            plan: Arc::new(plan), form, rows, checked: vec![true; selected_files], selected_files, selected_hits,
        }
    }

    fn toggle(&mut self, i: usize) {
        let hits = self.plan.files()[i].changes.len();
        self.checked[i] = !self.checked[i];
        if self.checked[i] {
            self.selected_files += 1;
            self.selected_hits += hits;
        } else {
            self.selected_files -= 1;
            self.selected_hits -= hits;
        }
    }

    fn selected(&self) -> Vec<usize> {
        self.checked.iter().enumerate().filter_map(|(i, on)| on.then_some(i)).collect()
    }
}

enum GrepEvent {
    Hits { search_id: u64, hits: Vec<GrepHit> },
    Progress { search_id: u64, files_searched: usize },
    Finished { search_id: u64, summary: GrepSummary, preview: Option<Box<Preview>> },
}

struct GrepWindow {
    controls: Controls,
    dpi: u32,
    fonts: GrepFonts,
    brushes: ThemeBrushes,
    list_border_rect: RECT,
    /// Frames enclosing the EDIT controls, in the order of Controls::edits.
    field_rects: [RECT; 5],
    /// The client height the layout needs at the current width (the results at their smallest).
    min_client_h: i32,
    results: GrepResults,
    operation: Operation,
    preview: Option<Box<Preview>>,
    active_search_id: u64,
    searching: bool,
    cancel: Option<CancelToken>,
    started: Option<Instant>,
    searched_files: usize,
    rx: Option<Receiver<GrepEvent>>,
    notify_pending: Arc<AtomicBool>,
    last_summary: Option<GrepSummary>,
    last_status: String,
}

impl Drop for GrepWindow {
    fn drop(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.cancel();
        }
        self.fonts.destroy();
        self.brushes.destroy();
    }
}

enum RowPaint {
    Header {
        relative_path: String,
        hit_count: usize,
        prefix: &'static str,
    },
    Hit(HitDisplay),
}

impl GrepWindow {
    fn applying(&self) -> bool {
        self.searching && self.operation == Operation::Apply
    }

    fn errors(&self) -> &[String] {
        self.last_summary.as_ref().map_or(&[], |s| s.errors.as_slice())
    }

    fn row_count(&self) -> usize {
        if self.operation == Operation::Search {
            self.results.row_count()
        } else {
            self.errors().len() + self.preview.as_ref().map_or(0, |p| p.rows.len())
        }
    }

    fn preview_row(&self, row: usize) -> Option<PreviewRow> {
        self.preview.as_ref()?.rows.get(row.checked_sub(self.errors().len())?).copied()
    }

    fn replace_status(&self) -> String {
        let Some(summary) = &self.last_summary else { return String::new() };
        let mut text = if self.operation == Operation::Apply {
            let prefix = if summary.cancelled { "中止しました ・" } else { "" };
            format!("{prefix}{} ファイルで {} 件を置換しました", summary.files_matched, summary.hits)
        } else if summary.cancelled {
            "プレビューを中止しました".to_string()
        } else if summary.truncated {
            "上限に達しました。条件を絞って再度プレビューしてください".to_string()
        } else if let Some(p) = &self.preview {
            format!("{} ファイル・{} 件を選択中（ファイル名をクリック、または Space で切り替え）",
                p.selected_files, p.selected_hits)
        } else {
            "置換する箇所はありません".to_string()
        };
        if !summary.errors.is_empty() {
            text.push_str(&format!(" ・スキップ／エラー {} 件", summary.errors.len()));
        }
        if summary.skipped_binary > 0 {
            text.push_str(&format!(" ・バイナリ {} 件をスキップ", summary.skipped_binary));
        }
        text
    }

    /// The same text is used for painting and for the virtual list's accessibility callbacks.
    fn replacement_paint(&self, row: usize) -> Option<RowPaint> {
        if let Some(error) = self.errors().get(row) {
            return Some(RowPaint::Hit(HitDisplay {
                line_prefix: "⚠  ".to_string(), text: error.clone(), matches_utf16: Vec::new(), truncated: false,
            }));
        }
        let p = self.preview.as_ref()?;
        match self.preview_row(row)? {
            PreviewRow::File(i) => {
                let f = &p.plan.files()[i];
                Some(RowPaint::Header {
                    prefix: if p.checked[i] { "☑ " } else { "☐ " },
                    relative_path: relative_display_path(&f.path, Some(Path::new(p.form.folder.trim()))),
                    hit_count: f.changes.len(),
                })
            }
            PreviewRow::Change { file, change, after } => {
                let c = &p.plan.files()[file].changes[change];
                let (kind, text) = if after { ("変更後", &c.after) } else { ("変更前", &c.before) };
                Some(RowPaint::Hit(HitDisplay {
                    line_prefix: format!("{:>6}  {kind}  ", c.line), text: text.clone(),
                    matches_utf16: Vec::new(), truncated: false,
                }))
            }
        }
    }

    fn plain_row_text(&self, row: usize) -> String {
        if self.operation == Operation::Search {
            return self.results.plain_row_text(row);
        }
        match self.replacement_paint(row) {
            Some(RowPaint::Header { prefix, relative_path, hit_count }) => format!("{prefix}{relative_path}  ({hit_count})"),
            Some(RowPaint::Hit(d)) => format!("{}{}", d.line_prefix, d.text),
            None => String::new(),
        }
    }
}

// MARK: Public API (called from app, frame, file, selftest)

pub fn register() -> Result<()> {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);

        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: crate::util::app_icon(),
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as isize as *mut _),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(Error::from_thread());
        }
        Ok(())
    }
}

/// Opens (or brings to front) the Grep window, seeding folder and pattern from `frame_hwnd`.
pub fn open_for_frame(frame_hwnd: HWND) {
    let (folder, pattern) = frame::view_of(frame_hwnd)
        .and_then(|v| view::with_view(v, |view| view.grep_seed()))
        .unwrap_or((None, None));
    if let Err(e) = open_window(folder, pattern) {
        log(&format!("failed to open grep window: {e}"));
    }
}

/// Opens the singleton Grep window (or brings the existing one to front), updating folder and
/// pattern if supplied.
pub fn open_window(folder: Option<PathBuf>, pattern: Option<String>) -> Result<HWND> {
    let existing = GREP_HWND.with(|h| h.get());
    let hwnd = if !existing.0.is_null() && unsafe { IsWindow(Some(existing)).as_bool() } {
        existing
    } else {
        create_grep_window()?
    };

    if let Some((controls, true)) = with_state(hwnd, |s: &mut GrepWindow| (s.controls, s.applying())) {
        bring_frame_to_front(hwnd);
        unsafe { let _ = SetFocus(Some(controls.stop)); }
    } else if let Some(controls) = with_state(hwnd, |s: &mut GrepWindow| s.controls) {
        if let Some(f) = folder {
            set_edit_text(controls.folder, &strip_verbatim_prefix(&f));
        }
        if get_window_text(controls.folder).trim().is_empty() {
            let saved = load_prefs();
            if !saved.folder.is_empty() {
                set_edit_text(controls.folder, &saved.folder);
            }
        }
        if let Some(p) = pattern {
            if !p.is_empty() {
                set_edit_text(controls.pattern, &p);
            }
        }
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(controls.pattern));
            SendMessageW(
                controls.pattern,
                EM_SETSEL,
                Some(WPARAM(0)),
                Some(LPARAM(-1)),
            );
        }
    }
    Ok(hwnd)
}

/// Whether the Grep window is open.
pub fn is_open() -> bool {
    let hwnd = GREP_HWND.with(|h| h.get());
    !hwnd.0.is_null() && unsafe { IsWindow(Some(hwnd)).as_bool() }
}

/// Cancels any active search and destroys the Grep window if open (called on app exit).
pub fn shutdown() {
    PENDING_JUMPS.with(|m| m.borrow_mut().clear());
    let hwnd = GREP_HWND.with(|h| h.get());
    if !hwnd.0.is_null() && unsafe { IsWindow(Some(hwnd)).as_bool() } {
        stop_search(hwnd);
        if with_state(hwnd, |s: &mut GrepWindow| s.applying()) == Some(true) {
            // Keep the message loop running until the worker has finished the current file.
            return;
        }
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    GREP_HWND.with(|h| h.set(HWND::default()));
}

/// Refreshes the Grep window colors and control themes when the system or app theme changes.
pub fn apply_theme() {
    let hwnd = GREP_HWND.with(|h| h.get());
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    let colors = settings::active_colors();
    let info = with_state(hwnd, |s: &mut GrepWindow| {
        s.brushes.destroy();
        s.brushes = ThemeBrushes::create(colors);
        (s.controls, s.brushes.palette)
    });
    let Some((controls, pal)) = info else { return };
    settings::apply_titlebar_dark_mode(hwnd, pal.is_dark);
    apply_control_themes(&controls);
    update_list_border(controls.list, darkmode::active());
    apply_list_colors(controls.list, pal);
    layout_children(hwnd);
    unsafe {
        let _ = RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME,
        );
    }
}

/// Processes dialog navigation keys (Tab, Shift+Tab, Enter, Esc) for the Grep window before
/// `TranslateMessage` / `DispatchMessageW`.
pub fn handle_dialog_message(msg: &MSG) -> bool {
    let hwnd = GREP_HWND.with(|h| h.get());
    if hwnd.0.is_null() || msg.hwnd.is_invalid() {
        return false;
    }
    unsafe {
        if msg.hwnd != hwnd && !IsChild(hwnd, msg.hwnd).as_bool() {
            return false;
        }
        // Let IME handle keys during active composition.
        if msg.message == WM_KEYDOWN && msg.wParam.0 as u16 == VK_PROCESSKEY.0 {
            return false;
        }
        let Some(controls) = with_state(hwnd, |s: &mut GrepWindow| s.controls) else {
            return false;
        };
        if msg.message == WM_KEYDOWN {
            let vk = msg.wParam.0 as u16;
            if vk == VK_ESCAPE.0 {
                // If the encoding combobox dropdown is open, let Esc close the dropdown first.
                let dropped = SendMessageW(controls.encoding, CB_GETDROPPEDSTATE, None, None).0 != 0;
                if !dropped {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    return true;
                }
            } else if vk == VK_RETURN.0 {
                if msg.hwnd == controls.list {
                    open_selected_row(hwnd);
                    return true;
                }
                if msg.hwnd == controls.replacement {
                    start_preview(hwnd);
                    return true;
                }
                let is_push_btn = [controls.browse, controls.stop, controls.search, controls.preview, controls.apply]
                    .contains(&msg.hwnd);
                if !is_push_btn {
                    let dropped =
                        msg.hwnd == controls.encoding
                            && SendMessageW(controls.encoding, CB_GETDROPPEDSTATE, None, None).0 != 0;
                    if !dropped {
                        let _ = start_search(hwnd);
                        return true;
                    }
                }
            } else if vk == VK_SPACE.0 && msg.hwnd == controls.list {
                if let Some(row) = selected_list_row(controls.list) {
                    if toggle_preview_file(hwnd, row) {
                        return true;
                    }
                }
            } else if (vk == VK_LEFT.0 || vk == VK_RIGHT.0) && msg.hwnd == controls.list {
                if let Some(sel) = selected_list_row(controls.list) {
                    let expand = vk == VK_RIGHT.0;
                    if change_rows(hwnd, controls.list, |r| r.set_header_expanded(sel, expand)) {
                        return true;
                    }
                }
            }
        }
        IsDialogMessageW(hwnd, msg).as_bool()
    }
}

/// Called by `file::drain_load_results` when the background load `req_id` completes.
pub fn on_document_loaded(doc_id: u64, req_id: u64, frame_hwnd: HWND, view_hwnd: HWND) {
    let jump = PENDING_JUMPS.with(|m| m.borrow_mut().remove(&doc_id));
    let Some(j) = jump.filter(|j| j.req_id == req_id) else { return };
    if view::with_view(view_hwnd, |v| v.go_to_grep_hit(&j)) == Some(false) {
        frame::flash_status(frame_hwnd, STALE_HIT);
    }
    // The focus moves only if the user is still in that window (the load may take a while).
    unsafe {
        if GetForegroundWindow() == frame_hwnd {
            let _ = SetFocus(Some(view_hwnd));
        }
    }
}

/// Drops any pending jump for a failed load.
pub fn clear_pending_jump(doc_id: u64) {
    PENDING_JUMPS.with(|m| m.borrow_mut().remove(&doc_id));
}

// MARK: Window creation and layout

fn create_grep_window() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!("Grep"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(instance.into()),
            None,
        )?;

        let dpi = GetDpiForWindow(hwnd).max(96);
        let fonts = GrepFonts::create(dpi);
        let colors = settings::active_colors();
        let brushes = ThemeBrushes::create(colors);
        let palette = brushes.palette;
        settings::apply_titlebar_dark_mode(hwnd, palette.is_dark);

        let controls = match create_children(hwnd, instance.into()) {
            Ok(c) => c,
            Err(e) => {
                // Undo what was made so far: the fonts and brushes, and the window with the
                // children it has (destroying a parent destroys its children).
                let (mut fonts, mut brushes) = (fonts, brushes);
                fonts.destroy();
                brushes.destroy();
                let _ = DestroyWindow(hwnd);
                return Err(e);
            }
        };
        set_state(
            hwnd,
            GrepWindow {
                controls,
                dpi,
                fonts,
                brushes,
                list_border_rect: RECT::default(),
                field_rects: [RECT::default(); 5],
                min_client_h: 0,
                results: GrepResults::new(),
                operation: Operation::Search,
                preview: None,
                active_search_id: 0,
                searching: false,
                cancel: None,
                started: None,
                searched_files: 0,
                rx: None,
                notify_pending: Arc::new(AtomicBool::new(false)),
                last_summary: None,
                last_status: String::new(),
            },
        );
        GREP_HWND.with(|h| h.set(hwnd));

        apply_fonts_to_children(controls, fonts.ui);
        configure_children(controls, palette);
        apply_control_themes(&controls);
        update_list_border(controls.list, darkmode::active());
        let prefs = load_prefs();
        apply_prefs_to_controls(controls, &prefs);

        let w = scale_px(DEFAULT_WIDTH_DIP, dpi);
        let h = scale_px(DEFAULT_HEIGHT_DIP, dpi);
        let _ = SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER);
        layout_children(hwnd);
        Ok(hwnd)
    }
}

unsafe fn create_children(parent: HWND, instance: HINSTANCE) -> Result<Controls> {
    let mk = |class: PCWSTR,
              text: &str,
              style: WINDOW_STYLE,
              ex: WINDOW_EX_STYLE,
              id: u16|
     -> Result<HWND> {
        let t = wide(text);
        let menu = if id != 0 {
            Some(HMENU(id as usize as *mut c_void))
        } else {
            None
        };
        CreateWindowExW(
            ex,
            class,
            PCWSTR(t.as_ptr()),
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            100,
            24,
            Some(parent),
            menu,
            Some(instance),
            None,
        )
    };

    let lbl_style = WINDOW_STYLE(SS_RIGHT_STYLE | SS_CENTERIMAGE_STYLE);
    let edit_style = WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_TABSTOP;
    let check_style = WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP;
    let btn_style = WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP;
    let def_btn_style = WINDOW_STYLE(BS_DEFPUSHBUTTON as u32) | WS_TABSTOP;

    let lbl_pattern = mk(w!("STATIC"), "検索:", lbl_style, WINDOW_EX_STYLE::default(), 0)?;
    // The fields' frames are drawn by the window (`paint`), Windows 11 style: no client edges.
    let pattern = mk(w!("EDIT"), "", edit_style, WINDOW_EX_STYLE::default(), ID_PATTERN)?;
    let lbl_replacement = mk(w!("STATIC"), "置換:", lbl_style, WINDOW_EX_STYLE::default(), 0)?;
    let replacement = mk(w!("EDIT"), "", edit_style, WINDOW_EX_STYLE::default(), ID_REPLACEMENT)?;
    let preview = mk(w!("BUTTON"), "置換プレビュー", btn_style, WINDOW_EX_STYLE::default(), ID_PREVIEW)?;
    let apply = mk(w!("BUTTON"), "置換を実行…", btn_style, WINDOW_EX_STYLE::default(), ID_APPLY)?;
    let lbl_folder = mk(w!("STATIC"), "フォルダー:", lbl_style, WINDOW_EX_STYLE::default(), 0)?;
    let folder = mk(w!("EDIT"), "", edit_style, WINDOW_EX_STYLE::default(), ID_FOLDER)?;
    let browse = mk(w!("BUTTON"), "参照...", btn_style, WINDOW_EX_STYLE::default(), ID_BROWSE)?;
    let lbl_files = mk(w!("STATIC"), "ファイル:", lbl_style, WINDOW_EX_STYLE::default(), 0)?;
    let files = mk(w!("EDIT"), "*", edit_style, WINDOW_EX_STYLE::default(), ID_FILES)?;
    let lbl_exclude = mk(w!("STATIC"), "除外:", lbl_style, WINDOW_EX_STYLE::default(), 0)?;
    let exclude = mk(w!("EDIT"), "", edit_style, WINDOW_EX_STYLE::default(), ID_EXCLUDE)?;

    let regex = mk(w!("BUTTON"), "正規表現", check_style, WINDOW_EX_STYLE::default(), ID_REGEX)?;
    let case_sensitive = mk(
        w!("BUTTON"),
        "大文字と小文字を区別",
        check_style,
        WINDOW_EX_STYLE::default(),
        ID_CASE,
    )?;
    let whole_word =
        mk(w!("BUTTON"), "単語単位", check_style, WINDOW_EX_STYLE::default(), ID_WORD)?;
    let recursive = mk(
        w!("BUTTON"),
        "サブフォルダーも検索",
        check_style,
        WINDOW_EX_STYLE::default(),
        ID_RECURSIVE,
    )?;
    let hidden = mk(
        w!("BUTTON"),
        "隠しファイルも検索",
        check_style,
        WINDOW_EX_STYLE::default(),
        ID_HIDDEN,
    )?;
    let encoding = mk(
        w!("COMBOBOX"),
        "",
        WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_VSCROLL | WS_TABSTOP,
        WINDOW_EX_STYLE::default(),
        ID_ENCODING,
    )?;

    let status = mk(
        w!("STATIC"),
        "",
        WINDOW_STYLE(SS_LEFT_STYLE | SS_CENTERIMAGE_STYLE | SS_ENDELLIPSIS_STYLE | SS_NOPREFIX_STYLE),
        WINDOW_EX_STYLE::default(),
        ID_STATUS,
    )?;
    let stop = mk(w!("BUTTON"), "中止", btn_style, WINDOW_EX_STYLE::default(), ID_STOP)?;
    let search = mk(w!("BUTTON"), "検索", def_btn_style, WINDOW_EX_STYLE::default(), ID_SEARCH)?;

    let list_style = WINDOW_STYLE(
        LVS_REPORT
            | LVS_OWNERDATA
            | LVS_SINGLESEL
            | LVS_SHOWSELALWAYS
            | LVS_NOCOLUMNHEADER,
    ) | WS_TABSTOP;
    let list = mk(WC_LISTVIEWW, "", list_style, WINDOW_EX_STYLE::default(), ID_LIST)?;

    Ok(Controls {
        lbl_pattern,
        pattern,
        lbl_replacement,
        replacement,
        preview,
        apply,
        lbl_folder,
        folder,
        browse,
        lbl_files,
        files,
        lbl_exclude,
        exclude,
        regex,
        case_sensitive,
        whole_word,
        recursive,
        hidden,
        encoding,
        status,
        stop,
        search,
        list,
    })
}

fn configure_children(c: Controls, pal: GrepPalette) {
    unsafe {
        set_cue_banner(c.pattern, "検索する文字列");
        set_cue_banner(c.replacement, "置換後の文字列（空欄で削除）");
        set_cue_banner(c.folder, "検索するフォルダー");
        set_cue_banner(c.files, "*.rs; *.txt（空欄または * ですべて）");
        set_cue_banner(c.exclude, ".git; node_modules");

        // Populate encoding dropdown: index 0 = Auto, 1..=N = ALL_ENCODINGS.
        let auto_label = wide("文字コード: 自動判別");
        SendMessageW(
            c.encoding,
            CB_ADDSTRING,
            None,
            Some(LPARAM(auto_label.as_ptr() as isize)),
        );
        for enc in ALL_ENCODINGS {
            let label = wide(enc.display_name());
            SendMessageW(
                c.encoding,
                CB_ADDSTRING,
                None,
                Some(LPARAM(label.as_ptr() as isize)),
            );
        }
        SendMessageW(c.encoding, CB_SETCURSEL, Some(WPARAM(0)), None);

        let _ = EnableWindow(c.stop, false);
        let _ = EnableWindow(c.apply, false);

        // Configure virtual ListView.
        let ex = (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize;
        SendMessageW(
            c.list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(ex as usize)),
            Some(LPARAM(ex)),
        );
        let mut col_text = wide("結果");
        let col = LVCOLUMNW {
            mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT,
            fmt: LVCFMT_LEFT,
            cx: 400,
            pszText: PWSTR(col_text.as_mut_ptr()),
            ..Default::default()
        };
        SendMessageW(
            c.list,
            LVM_INSERTCOLUMNW,
            Some(WPARAM(0)),
            Some(LPARAM(&col as *const _ as isize)),
        );
        apply_list_colors(c.list, pal);
        if let Ok(parent) = GetParent(c.list) {
            let _ = SetWindowSubclass(c.list, Some(list_subclass), 1, parent.0 as usize);
        }
    }
}

fn apply_list_colors(list: HWND, pal: GrepPalette) {
    unsafe {
        SendMessageW(list, LVM_SETBKCOLOR, None, Some(LPARAM(pal.list_bg.0 as isize)));
        SendMessageW(list, LVM_SETTEXTBKCOLOR, None, Some(LPARAM(pal.list_bg.0 as isize)));
        SendMessageW(list, LVM_SETTEXTCOLOR, None, Some(LPARAM(pal.fg.0 as isize)));
    }
}

fn apply_fonts_to_children(c: Controls, font: HFONT) {
    unsafe {
        for h in c.all_for_font() {
            SendMessageW(h, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        }
    }
}

/// The EDIT inside a field frame: inset from its sides, as tall as a line of text, centered.
fn edit_in_field(field: RECT, text_h: i32, dpi: u32) -> RECT {
    let inset = scale_px(8, dpi);
    let h = (text_h + 2).min(field.bottom - field.top - 2).max(1);
    let top = field.top + (field.bottom - field.top - h) / 2;
    RECT { left: field.left + inset, top, right: (field.right - inset).max(field.left + inset + 1), bottom: top + h }
}

/// The width of a check box with `hwnd`'s text in `font`: the box, the gap and the text.
fn check_width(hwnd: HWND, font: HFONT, dpi: u32) -> i32 {
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(hwnd, &mut buf) as usize;
        let hdc = GetDC(Some(hwnd));
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, &buf[..n], &mut size);
        SelectObject(hdc, old);
        ReleaseDC(Some(hwnd), hdc);
        size.cx + scale_px(28, dpi)
    }
}

fn text_height(hwnd: HWND, font: HFONT) -> i32 {
    unsafe {
        let hdc = GetDC(Some(hwnd));
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let mut tm = TEXTMETRICW::default();
        let _ = GetTextMetricsW(hdc, &mut tm);
        SelectObject(hdc, old);
        ReleaseDC(Some(hwnd), hdc);
        tm.tmHeight
    }
}

/// Places the controls:
///
/// ```text
///   検索:      [                                        ]
///   置換:      [                  ] [置換プレビュー] [置換を実行…]
///   フォルダー: [                              ] [参照...]
///   ファイル:   [                                        ]
///   除外:      [                                        ]
///   □ 正規表現  □ 大文字と…  □ 単語単位  □ サブフォルダー…  □ 隠し…   (wraps when narrow)
///   [文字コード ▾]                                   [中止] [検索]
///   status…
///   ╭ results ──────────────────────────────────────────╮
/// ```
fn layout_children(hwnd: HWND) {
    let Some((c, dpi, font)) = with_state(hwnd, |s: &mut GrepWindow| (s.controls, s.dpi, s.fonts.ui)) else {
        return;
    };
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let w = (rc.right - rc.left).max(0);
        let h = (rc.bottom - rc.top).max(0);

        let px = |dip: i32| scale_px(dip, dpi);
        let pad = px(16);
        let gap = px(8);
        let label_w = px(76);
        let row_h = px(30);
        let btn_w = px(88);
        let edit_x = pad + label_w + gap;
        let full_edit_w = (w - edit_x - pad).max(px(120));
        let text_h = text_height(hwnd, font);

        let mut y = pad;
        let mut fields = [RECT::default(); 5];
        let preview_w = px(124);
        let apply_w = px(108);
        let rows = [
            (c.lbl_pattern, c.pattern, 0),
            (c.lbl_replacement, c.replacement, preview_w + apply_w + gap * 2),
            (c.lbl_folder, c.folder, btn_w + gap),
            (c.lbl_files, c.files, 0),
            (c.lbl_exclude, c.exclude, 0),
        ];
        for (i, (label, edit, reserved)) in rows.into_iter().enumerate() {
            let field_w = (full_edit_w - reserved).max(px(80));
            let field = RECT { left: edit_x, top: y, right: edit_x + field_w, bottom: y + row_h };
            let e = edit_in_field(field, text_h, dpi);
            let _ = MoveWindow(label, pad, y, label_w, row_h, true);
            let _ = MoveWindow(edit, e.left, e.top, e.right - e.left, e.bottom - e.top, true);
            if edit == c.folder {
                let _ = MoveWindow(c.browse, field.right + gap, y, btn_w, row_h, true);
            } else if edit == c.replacement {
                let _ = MoveWindow(c.preview, field.right + gap, y, preview_w, row_h, true);
                let _ = MoveWindow(c.apply, field.right + gap * 2 + preview_w, y, apply_w, row_h, true);
            }
            fields[i] = field;
            y += row_h + gap;
        }
        y += px(4);

        // Options: each check box as wide as its text, wrapped when the window is narrow.
        let check_h = px(24);
        let right_edge = (w - pad).max(pad + px(160));
        let mut x = pad;
        for ctrl in [c.regex, c.case_sensitive, c.whole_word, c.recursive, c.hidden] {
            let cw = check_width(ctrl, font, dpi);
            if x > pad && x + cw > right_edge {
                x = pad;
                y += check_h + px(4);
            }
            let _ = MoveWindow(ctrl, x, y, cw, check_h, true);
            x += cw + px(20);
        }
        y += check_h + px(12);

        // The status has a full line for preview counts and errors, even in a narrow window.
        let combo_w = px(200);
        let _ = MoveWindow(c.encoding, pad, y + (row_h - px(26)) / 2, combo_w, px(240), true);
        let search_x = (w - pad - btn_w).max(pad);
        let stop_x = (search_x - gap - btn_w).max(pad);
        let _ = MoveWindow(c.stop, stop_x, y, btn_w, row_h, true);
        let _ = MoveWindow(c.search, search_x, y, btn_w, row_h, true);
        y += row_h;
        let _ = MoveWindow(c.status, pad, y, (w - pad * 2).max(1), row_h, true);
        y += row_h;

        // The results, inside a rounded frame drawn by the window (2px in, clear of its corners).
        let min_client_h = y + px(80) + pad;
        let list_h = (h - y - pad).max(px(60));
        let list_w = (w - pad * 2).max(px(120));
        let border_rc = RECT { left: pad, top: y, right: pad + list_w, bottom: y + list_h };
        with_state(hwnd, |s: &mut GrepWindow| {
            s.list_border_rect = border_rc;
            s.field_rects = fields;
            s.min_client_h = min_client_h;
        });
        let inset = px(2).max(2);
        let _ = MoveWindow(
            c.list,
            border_rc.left + inset,
            border_rc.top + inset,
            (list_w - inset * 2).max(1),
            (list_h - inset * 2).max(1),
            true,
        );
        let _ = InvalidateRect(Some(hwnd), None, false);

        let mut list_rc = RECT::default();
        let _ = GetClientRect(c.list, &mut list_rc);
        let col_w = (list_rc.right - list_rc.left).max(px(120));
        SendMessageW(
            c.list,
            LVM_SETCOLUMNWIDTH,
            Some(WPARAM(0)),
            Some(LPARAM(col_w as isize)),
        );
    }
}

/// Paints the window's background, the fields' frames (the focused one with the accent line) and
/// the results' frame. Without Direct2D, plain GDI frames.
unsafe fn paint(hwnd: HWND, hdc: HDC, update: &RECT) {
    let Some((bg, border, list_rc, fields, dpi, c)) = with_state(hwnd, |s: &mut GrepWindow| {
        (s.brushes.window_bg, s.brushes.border, s.list_border_rect, s.field_rects, s.dpi, s.controls)
    }) else {
        return;
    };
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let focus = GetFocus();
    let edits = c.edits();
    let pal = crate::chrome::Palette::from_theme(&settings::active_colors());
    let painted = crate::chrome::paint(hdc, &client, dpi, |cv| {
        use crate::chrome::rect_f;
        let f = |r: &RECT| rect_f(r.left as f32, r.top as f32, r.right as f32, r.bottom as f32);
        cv.fill(f(&client), pal.bg);
        for (r, e) in fields.iter().zip(edits) {
            if r.right > r.left {
                crate::chrome::draw_field(cv, f(r), focus == e, &pal);
            }
        }
        if list_rc.right > list_rc.left {
            let radius = cv.px(4.0);
            cv.fill_round(f(&list_rc), radius, pal.field);
            cv.stroke_round(f(&list_rc), radius, cv.px(1.0), pal.border);
        }
    });
    if painted != crate::chrome::Painted::Yes {
        let _ = FillRect(hdc, update, bg);
        for r in fields.iter().chain(std::iter::once(&list_rc)) {
            if r.right > r.left {
                let _ = FrameRect(hdc, r, border);
            }
        }
        // The focused field: a second frame inside the first.
        for (r, e) in fields.iter().zip(edits) {
            if focus == e && r.right > r.left {
                let inner = RECT { left: r.left + 1, top: r.top + 1, right: r.right - 1, bottom: r.bottom - 1 };
                let _ = FrameRect(hdc, &inner, border);
            }
        }
        if painted == crate::chrome::Painted::Retry {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

// MARK: Preferences persistence

fn default_prefs_path() -> Option<PathBuf> {
    if let Some(override_path) = PREFS_PATH_OVERRIDE.with(|p| p.borrow().clone()) {
        return Some(override_path);
    }
    if env_flag("LIGHTWRITE_SELFTEST") || std::env::var_os("LIGHTWRITE_BENCH_FILE").is_some() {
        return None;
    }
    settings::app_data_dir().map(|d| d.join("grep.json"))
}

fn load_prefs() -> GrepPrefs {
    match default_prefs_path() {
        Some(p) => GrepPrefs::load_from_file(&p),
        None => GrepPrefs::default(),
    }
}

fn save_prefs(prefs: &GrepPrefs) {
    if let Some(p) = default_prefs_path() {
        if let Err(e) = prefs.save_to_file(&p) {
            log(&format!("failed to save grep.json: {e}"));
        }
    }
}

fn apply_prefs_to_controls(c: Controls, prefs: &GrepPrefs) {
    set_edit_text(c.files, &prefs.files);
    set_edit_text(c.exclude, &prefs.exclude);
    set_check(c.regex, prefs.regex);
    set_check(c.case_sensitive, prefs.case_sensitive);
    set_check(c.whole_word, prefs.whole_word);
    set_check(c.recursive, prefs.recursive);
    set_check(c.hidden, prefs.hidden);
    if !prefs.folder.is_empty() {
        set_edit_text(c.folder, &prefs.folder);
    }
}

// MARK: Folder picker (`IFileOpenDialog` + `FOS_PICKFOLDERS`)

fn choose_folder(hwnd: HWND) {
    let Some(controls) = with_state(hwnd, |s: &mut GrepWindow| s.controls) else {
        return;
    };
    let current = get_window_text(controls.folder);
    match run_folder_dialog(hwnd, current.trim()) {
        Ok(Some(path)) => set_edit_text(controls.folder, &strip_verbatim_prefix(&path)),
        Ok(None) => {}
        Err(e) => log(&format!("folder picker failed: {e}")),
    }
}

fn run_folder_dialog(owner: HWND, current: &str) -> Result<Option<PathBuf>> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let opts = dialog.GetOptions()?;
        dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)?;
        let _ = dialog.SetTitle(w!("検索するフォルダーを選択"));
        if !current.is_empty() {
            let p = Path::new(current);
            if p.is_dir() {
                let w = wide(&strip_verbatim_prefix(p));
                if let Ok(item) =
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&item);
                }
            }
        }
        match dialog.Show(Some(owner)) {
            Ok(()) => {}
            Err(e) if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => return Ok(None),
            Err(e) => return Err(e),
        }
        let item = dialog.GetResult()?;
        Ok(shell_item_path(&item))
    }
}

unsafe fn shell_item_path(item: &IShellItem) -> Option<PathBuf> {
    let pwstr = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH).ok()? };
    let path = if pwstr.is_null() {
        None
    } else {
        let slice = unsafe { pwstr.as_wide() };
        Some(PathBuf::from(OsString::from_wide(slice)))
    };
    unsafe { CoTaskMemFree(Some(pwstr.0 as *const c_void)) };
    path
}

// MARK: Search execution & streaming results

fn set_status_text(hwnd: HWND, text: &str) {
    let ctrl = with_state(hwnd, |s: &mut GrepWindow| {
        s.last_status = text.to_string();
        s.controls.status
    });
    if let Some(status) = ctrl {
        set_edit_text(status, text);
    }
}

pub fn get_form_values(hwnd: HWND) -> Option<GrepForm> {
    let c = with_state(hwnd, |s: &mut GrepWindow| s.controls)?;
    let enc_idx = get_combo_sel(c.encoding);
    let encoding = enc_idx.and_then(|i| if i == 0 { None } else { ALL_ENCODINGS.get(i - 1).copied() });
    Some(GrepForm {
        pattern: get_window_text(c.pattern),
        replacement: get_window_text(c.replacement),
        folder: get_window_text(c.folder),
        files: get_window_text(c.files),
        exclude: get_window_text(c.exclude),
        encoding,
        regex: get_check(c.regex),
        case_sensitive: get_check(c.case_sensitive),
        whole_word: get_check(c.whole_word),
        recursive: get_check(c.recursive),
        hidden: get_check(c.hidden),
    })
}

pub fn start_search(hwnd: HWND) -> bool {
    start_lookup(hwnd, false)
}

pub fn start_preview(hwnd: HWND) -> bool {
    start_lookup(hwnd, true)
}

fn start_lookup(hwnd: HWND, preview: bool) -> bool {
    if with_state(hwnd, |s: &mut GrepWindow| s.applying()) != Some(false) {
        return false;
    }
    let Some(form) = get_form_values(hwnd) else { return false };
    if form.pattern.is_empty() {
        beep();
        return false;
    }
    let folder = form.folder.trim();
    let folder_path = PathBuf::from(folder);
    if folder.is_empty() || !folder_path.is_dir() {
        set_status_text(hwnd, "フォルダーが見つかりません");
        return false;
    }
    save_prefs(&GrepPrefs {
        files: form.files.clone(),
        exclude: form.exclude.clone(),
        regex: form.regex,
        case_sensitive: form.case_sensitive,
        whole_word: form.whole_word,
        recursive: form.recursive,
        hidden: form.hidden,
        folder: strip_verbatim_prefix(&folder_path),
    });
    let options = GrepOptions {
        folder: folder_path.clone(),
        file_patterns: GrepOptions::parse_patterns(&form.files),
        exclude_patterns: GrepOptions::parse_patterns(&form.exclude),
        recursive: form.recursive,
        search: SearchOptions { regex: form.regex, case_sensitive: form.case_sensitive, whole_word: form.whole_word },
        encoding: form.encoding,
        max_hits: 100_000,
        include_hidden: form.hidden,
    };
    let search = match GrepSearch::new(options, &form.pattern) {
        Ok(s) => s,
        Err(err) => {
            set_status_text(hwnd, &format!("⚠︎ {err}"));
            return false;
        }
    };
    let job = if preview { Job::Preview(search, form) } else { Job::Search(search) };
    start_job(hwnd, job, Some(folder_path))
}

/// Confirmation runs a nested message loop. Revalidate both the form and the exact preview
/// (including its checked files) afterwards, then take the snapshot of open and loading paths.
pub(crate) fn apply_preview(hwnd: HWND, confirm: impl FnOnce(&str, &str) -> bool) -> bool {
    let Some((id, form, selected, hits)) = with_state(hwnd, |s: &mut GrepWindow| {
        let p = s.preview.as_ref()?;
        (p.selected_files > 0).then(|| (s.active_search_id, p.form.clone(), p.selected(), p.selected_hits))
    }).flatten() else { return false };
    if get_form_values(hwnd).as_ref() != Some(&form) {
        invalidate_preview(hwnd);
        return false;
    }
    let question = format!("{} ファイルの {hits} 件を置換しますか？", selected.len());
    let mut detail = format!("対象フォルダー: {}\n", form.folder.trim());
    if form.replacement.is_empty() {
        detail.push_str("置換後の文字列が空のため、一致した部分を削除します。\n");
    }
    detail.push_str("元ファイルと同じ場所に .lightwrite.bak のバックアップを作成します。開いているファイルやプレビュー後に変更されたファイルはスキップします。中止しても処理済みの変更は残ります。");
    if !confirm(&question, &detail) || get_form_values(hwnd).as_ref() != Some(&form) {
        return false;
    }
    let plan = with_state(hwnd, |s: &mut GrepWindow| {
        let p = s.preview.as_ref()?;
        (s.active_search_id == id && p.selected() == selected).then(|| Arc::clone(&p.plan))
    }).flatten();
    let Some(plan) = plan else { return false };
    let open_paths = app::open_frames().into_iter().filter_map(frame::view_of).flat_map(view::open_paths).collect();
    start_job(hwnd, Job::Apply(plan, selected, open_paths), None)
}

/// Changes to any option discard even an in-flight preview. The worker's old receiver goes
/// away, so its result cannot enable Apply again when it arrives later.
fn invalidate_preview(hwnd: HWND) {
    let controls = with_state(hwnd, |s: &mut GrepWindow| {
        if s.operation != Operation::Preview {
            return None;
        }
        if let Some(token) = s.cancel.take() {
            token.cancel();
        }
        s.preview = None;
        s.operation = Operation::Search;
        s.searching = false;
        s.last_summary = None;
        s.rx = None;
        Some(s.controls)
    }).flatten();
    let Some(c) = controls else { return };
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_DRAIN);
        let _ = EnableWindow(c.apply, false);
        let _ = EnableWindow(c.stop, false);
    }
    set_list_item_count(c.list, 0, false);
    set_status_text(hwnd, "条件が変わりました。もう一度プレビューしてください");
}

fn set_form_enabled(c: Controls, enabled: bool) {
    for ctrl in c.edits().into_iter().chain([
        c.browse, c.regex, c.case_sensitive, c.whole_word, c.recursive, c.hidden,
        c.encoding, c.preview, c.search,
    ]) {
        unsafe { let _ = EnableWindow(ctrl, enabled); }
    }
}

fn start_job(hwnd: HWND, job: Job, root: Option<PathBuf>) -> bool {
    let Some(c) = with_state(hwnd, |s: &mut GrepWindow| (!s.applying()).then_some(s.controls)).flatten() else {
        return false;
    };
    let (operation, status) = match &job {
        Job::Search(_) => (Operation::Search, "検索中…"),
        Job::Preview(..) => (Operation::Preview, "置換のプレビューを作成中…"),
        Job::Apply(..) => (Operation::Apply, "置換中…"),
    };
    // Cancel any previous search and reset state for the new search.
    let search_id = NEXT_SEARCH_ID.fetch_add(1, Ordering::Relaxed);
    let cancel = CancelToken::new();
    let (tx, rx) = mpsc::channel::<GrepEvent>();
    let notify_pending = Arc::new(AtomicBool::new(false));

    let installed = with_state(hwnd, |s: &mut GrepWindow| {
        if let Some(prev) = s.cancel.take() {
            prev.cancel();
        }
        s.results.clear(root);
        s.operation = operation;
        s.preview = None;
        s.active_search_id = search_id;
        s.searching = true;
        s.cancel = Some(cancel.clone());
        s.started = Some(Instant::now());
        s.searched_files = 0;
        s.rx = Some(rx);
        s.notify_pending = Arc::clone(&notify_pending);
        s.last_summary = None;
        s.last_status = status.to_string();
    })
    .is_some();

    if !installed {
        return false;
    }

    set_list_item_count(c.list, 0, false);
    set_edit_text(c.status, status);
    if operation == Operation::Apply {
        set_form_enabled(c, false);
    }
    unsafe {
        let _ = InvalidateRect(Some(c.list), None, true);
    }
    unsafe {
        let _ = EnableWindow(c.stop, true);
        let _ = EnableWindow(c.apply, false);
        if operation == Operation::Apply {
            let _ = SetFocus(Some(c.stop));
        }
        SetTimer(Some(hwnd), TIMER_DRAIN, DRAIN_INTERVAL_MS, None);
    }

    let hwnd_raw = hwnd.0 as usize;
    let notify = Arc::clone(&notify_pending);
    std::thread::spawn(move || {
        let wake = || {
            if !notify.swap(true, Ordering::AcqRel) {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_APP_GREP_EVENT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        };
        let (summary, preview) = match job {
            Job::Search(search) => {
                let tx_prog = tx.clone();
                let tx_hits = tx.clone();
                let summary = search.run(
                    &cancel,
                    |files_searched| {
                        if tx_prog.send(GrepEvent::Progress { search_id, files_searched }).is_ok() {
                            wake();
                        }
                    },
                    |hits| {
                        if tx_hits.send(GrepEvent::Hits { search_id, hits }).is_ok() {
                            wake();
                        }
                    },
                );
                (summary, None)
            }
            Job::Preview(search, form) => {
                let plan = search.preview_replace(&form.replacement, &cancel);
                let summary = plan.summary.clone();
                let preview = (!summary.truncated && !summary.cancelled && !plan.files().is_empty())
                    .then(|| Box::new(Preview::new(plan, form)));
                (summary, preview)
            }
            Job::Apply(plan, selected, open_paths) => (plan.apply(&selected, &open_paths, &cancel), None),
        };
        // Nobody listens any more (a newer search or the window closed): nothing to wake.
        if tx.send(GrepEvent::Finished { search_id, summary, preview }).is_err() {
            return;
        }
        // Always ensure a wakeup for Finished even if a prior drain raced with swap (the drain
        // timer picks it up should the post fail).
        notify.store(true, Ordering::Release);
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut c_void)),
                WM_APP_GREP_EVENT,
                WPARAM(0),
                LPARAM(0),
            );
        }
    });

    true
}

pub fn stop_search(hwnd: HWND) {
    let stop_btn = with_state(hwnd, |s: &mut GrepWindow| {
        if let Some(c) = &s.cancel {
            c.cancel();
        }
        s.controls.stop
    });
    if let Some(btn) = stop_btn {
        unsafe {
            let _ = EnableWindow(btn, false);
        }
    }
}

struct DrainOutcome {
    remap: Option<[Option<usize>; 2]>,
    list: HWND,
    status_hwnd: HWND,
    stop_btn: HWND,
    row_count: Option<usize>,
    reset_list: bool,
    status_text: Option<String>,
    finished: bool,
    more_pending: bool,
}

/// Drains queued worker events on the UI thread in a time-bounded slice so the UI never freezes.
pub fn drain_events(hwnd: HWND) {
    let Some(list) = with_state(hwnd, |s: &mut GrepWindow| s.controls.list) else { return };
    let marks = list_marks(list);
    let outcome = with_state(hwnd, |s: &mut GrepWindow| {
        let keys = marks.map(|i| i.and_then(|i| s.results.row_key(i)));
        // Clear pending flag BEFORE draining so any event sent afterwards re-arms PostMessageW.
        s.notify_pending.store(false, Ordering::Release);

        let budget = Duration::from_millis(15);
        let t0 = Instant::now();
        let mut received_hits = false;
        let mut received_progress = false;
        let mut finished_summary: Option<GrepSummary> = None;
        let mut worker_error = None;
        let mut more_pending = false;
        let mut processed = 0usize;

        while let Some(rx) = &s.rx {
            match rx.try_recv() {
                Ok(ev) => {
                    processed += 1;
                    match ev {
                        GrepEvent::Hits { search_id, hits } => {
                            if search_id == s.active_search_id {
                                s.results.push_hits(hits);
                                received_hits = true;
                            }
                        }
                        GrepEvent::Progress { search_id, files_searched } => {
                            if search_id == s.active_search_id {
                                s.searched_files = files_searched;
                                received_progress = true;
                            }
                        }
                        GrepEvent::Finished { search_id, mut summary, preview } => {
                            if search_id == s.active_search_id {
                                if s.operation == Operation::Preview && s.cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
                                    summary.cancelled = true;
                                } else {
                                    s.preview = preview;
                                }
                                finished_summary = Some(summary);
                                break;
                            }
                        }
                    }
                    if processed >= 256 || t0.elapsed() >= budget {
                        more_pending = true;
                        break;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    // A worker that exited without a summary must not leave the window
                    // permanently locked in Apply, or claim that no files were changed.
                    let message = if s.applying() {
                        "置換結果を取得できませんでした。対象のファイルとバックアップを確認してください。"
                    } else {
                        "検索結果を取得できませんでした。"
                    };
                    worker_error = Some(message);
                    finished_summary = Some(GrepSummary {
                        cancelled: true,
                        errors: vec![message.to_string()],
                        ..Default::default()
                    });
                    break;
                }
            }
        }

        let mut status_text = None;
        let mut row_count = None;
        let mut reset_list = false;
        let mut finished = false;

        if let Some(summary) = finished_summary {
            s.results.finish_and_sort();
            s.searching = false;
            s.cancel = None;
            s.rx = None;
            s.searched_files = summary.files_searched;
            let elapsed = s.started.map_or(0.0, |st| st.elapsed().as_secs_f64());
            s.last_summary = Some(summary);
            let text = if let Some(error) = worker_error {
                error.to_string()
            } else if s.operation == Operation::Search {
                format_status_finished(s.last_summary.as_ref().unwrap(), elapsed)
            } else {
                s.replace_status()
            };
            s.last_status = text.clone();
            status_text = Some(text);
            row_count = Some(s.row_count());
            reset_list = true;
            finished = true;
            more_pending = false;
        } else if received_hits || received_progress {
            let text = format_status_searching(s.results.total_hits(), s.searched_files);
            s.last_status = text.clone();
            status_text = Some(text);
            if received_hits {
                row_count = Some(s.results.row_count());
            }
        }

        // Sorting, and new hits for a file already listed, move rows: keep the marks on their results.
        let remap = row_count.map(|_| keys.map(|k| k.and_then(|k| s.results.find_row(&k))));
        DrainOutcome {
            remap,
            list: s.controls.list,
            status_hwnd: s.controls.status,
            stop_btn: s.controls.stop,
            row_count,
            reset_list,
            status_text,
            finished,
            more_pending,
        }
    });

    let Some(out) = outcome else { return };
    if let Some(count) = out.row_count {
        set_list_item_count(out.list, count, !out.reset_list);
        if let Some(rows) = out.remap {
            set_list_marks(out.list, marks, rows);
        }
        if out.reset_list {
            unsafe {
                let _ = InvalidateRect(Some(out.list), None, false);
            }
        }
    }
    if let Some(text) = out.status_text {
        set_edit_text(out.status_hwnd, &text);
    }
    if out.finished {
        if let Some((c, operation, can_apply)) = with_state(hwnd, |s: &mut GrepWindow| {
            (s.controls, s.operation, s.preview.is_some())
        }) {
            if operation == Operation::Apply {
                set_form_enabled(c, true);
            }
            unsafe { let _ = EnableWindow(c.apply, can_apply); }
        }
        unsafe {
            let _ = EnableWindow(out.stop_btn, false);
            // The empty list's text changes with the outcome.
            let _ = InvalidateRect(Some(out.list), None, true);
        }
    }
    // A backlog waits for the timer, so input and painting get their turn in between.
    if out.finished && !out.more_pending {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_DRAIN);
        }
    }
}

/// The selected and the focused row of the list.
fn list_marks(list: HWND) -> [Option<usize>; 2] {
    let next = |flag: u32| {
        let idx = unsafe { SendMessageW(list, LVM_GETNEXTITEM, Some(WPARAM(usize::MAX)), Some(LPARAM(flag as isize))).0 };
        (idx >= 0).then_some(idx as usize)
    };
    [next(LVNI_SELECTED), next(LVNI_FOCUSED)]
}

/// Moves the selection and focus marks from rows `old` to rows `new` (the same results, moved).
fn set_list_marks(list: HWND, old: [Option<usize>; 2], new: [Option<usize>; 2]) {
    if old == new {
        return;
    }
    let set = |idx: usize, mask: LIST_VIEW_ITEM_STATE_FLAGS, state: LIST_VIEW_ITEM_STATE_FLAGS| {
        let item = LVITEMW { stateMask: mask, state, ..Default::default() };
        unsafe {
            SendMessageW(list, LVM_SETITEMSTATE, Some(WPARAM(idx)), Some(LPARAM(&item as *const _ as isize)));
        }
    };
    // Clear every row (-1), then mark the rows the results moved to.
    set(usize::MAX, LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0), LIST_VIEW_ITEM_STATE_FLAGS(0));
    if let Some(i) = new[0] {
        set(i, LVIS_SELECTED, LVIS_SELECTED);
    }
    if let Some(i) = new[1] {
        set(i, LVIS_FOCUSED, LVIS_FOCUSED);
    }
}

/// Changes the rows (folding), keeping the selection and focus on their results.
fn change_rows(hwnd: HWND, list: HWND, change: impl FnOnce(&mut GrepResults) -> bool) -> bool {
    let marks = list_marks(list);
    let changed = with_state(hwnd, |s: &mut GrepWindow| {
        let keys = marks.map(|i| i.and_then(|i| s.results.row_key(i)));
        change(&mut s.results).then(|| (s.results.row_count(), keys.map(|k| k.and_then(|k| s.results.find_row(&k)))))
    })
    .flatten();
    let Some((count, rows)) = changed else { return false };
    set_list_item_count(list, count, false);
    set_list_marks(list, marks, rows);
    true
}

// MARK: Opening hits / headers in document windows

fn open_selected_row(hwnd: HWND) {
    let Some(list) = with_state(hwnd, |s: &mut GrepWindow| s.controls.list) else {
        return;
    };
    if let Some(idx) = selected_list_row(list) {
        let _ = activate_row(hwnd, idx);
    }
}

fn toggle_preview_file(hwnd: HWND, row: usize) -> bool {
    let changed = with_state(hwnd, |s: &mut GrepWindow| {
        let PreviewRow::File(i) = s.preview_row(row)? else { return None };
        let p = s.preview.as_mut()?;
        p.toggle(i);
        let enabled = p.selected_files != 0;
        Some((s.controls, enabled, s.replace_status()))
    }).flatten();
    let Some((c, enabled, status)) = changed else { return false };
    unsafe {
        let _ = EnableWindow(c.apply, enabled);
        let _ = InvalidateRect(Some(c.list), None, false);
    }
    set_status_text(hwnd, &status);
    true
}

/// Enter and double-click show the full row, including long paths and text clipped by the list.
fn show_replace_detail(hwnd: HWND, row: usize) {
    let detail = with_state(hwnd, |s: &mut GrepWindow| {
        if let Some(error) = s.errors().get(row) {
            return Some(error.clone());
        }
        let PreviewRow::Change { file, change, .. } = s.preview_row(row)? else { return None };
        let f = &s.preview.as_ref()?.plan.files()[file];
        let c = &f.changes[change];
        Some(format!("{}（{} 行目）\n\n変更前\n{}\n\n変更後\n{}", strip_verbatim_prefix(&f.path), c.line, c.before, c.after))
    }).flatten();
    if let Some(text) = detail {
        let text = wide(&text);
        unsafe { let _ = MessageBoxW(Some(hwnd), PCWSTR(text.as_ptr()), w!("Grep 置換"), MB_OK); }
    }
}

/// Activates row `row_idx` (double-click or Enter): header opens/focuses the file; hit opens or
/// focuses the file and selects & scrolls to the match. Returns the target frame HWND if opened.
pub fn activate_row(hwnd: HWND, row_idx: usize) -> Option<HWND> {
    if with_state(hwnd, |s: &mut GrepWindow| s.operation)? != Operation::Search {
        if !toggle_preview_file(hwnd, row_idx) {
            show_replace_detail(hwnd, row_idx);
        }
        return None;
    }
    let target = with_state(hwnd, |s: &mut GrepWindow| match s.results.row(row_idx)? {
        ResultRow::FileHeader { file_idx } => {
            let path = s.results.file(file_idx)?.path.clone();
            Some((path, None))
        }
        ResultRow::Hit { file_idx, hit_idx } => {
            let hit = s.results.hit(file_idx, hit_idx)?;
            // A long match is kept only in part: then only its start is checked.
            let partial = hit.match_text.encode_utf16().count() < hit.match_len;
            let expected = (!hit.match_text.is_empty()).then(|| hit.match_text.clone());
            let jump = PendingJump { line: hit.line, column: hit.column, utf16_len: hit.match_len, expected, partial, req_id: 0 };
            Some((hit.path.clone(), Some(jump)))
        }
    })
    .flatten()?;

    open_path_and_maybe_jump(target.0, target.1)
}

fn open_path_and_maybe_jump(path: PathBuf, jump: Option<PendingJump>) -> Option<HWND> {
    if let Some(existing_frame) = crate::file::find_open_frame_for_path(&path) {
        bring_frame_to_front(existing_frame);
        if let Some(view_hwnd) = frame::view_of(existing_frame) {
            if let Some(j) = jump {
                if view::is_loading(view_hwnd) {
                    if let Some((doc_id, req_id)) = view::with_view(view_hwnd, |v| (v.doc_id, v.load_req_id)) {
                        PENDING_JUMPS.with(|m| m.borrow_mut().insert(doc_id, PendingJump { req_id, ..j }));
                    }
                } else {
                    if ime::has_comp(view_hwnd) {
                        ime::complete_composition(view_hwnd);
                    }
                    if view::with_view(view_hwnd, |v| v.go_to_grep_hit(&j)) == Some(false) {
                        frame::flash_status(existing_frame, STALE_HIT);
                    }
                }
            }
            unsafe {
                let _ = SetFocus(Some(view_hwnd));
            }
        }
        return Some(existing_frame);
    }

    let frame_hwnd = frame::open(Some(path)).ok()?;
    if let Some(j) = jump {
        if let Some(view_hwnd) = frame::view_of(frame_hwnd) {
            if let Some((doc_id, req_id)) = view::with_view(view_hwnd, |v| (v.doc_id, v.load_req_id)) {
                PENDING_JUMPS.with(|m| m.borrow_mut().insert(doc_id, PendingJump { req_id, ..j }));
            }
        }
    }
    Some(frame_hwnd)
}

fn bring_frame_to_front(frame_hwnd: HWND) {
    unsafe {
        if IsIconic(frame_hwnd).as_bool() {
            let _ = ShowWindow(frame_hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(frame_hwnd);
    }
}

// MARK: ListView notifications (`LVN_GETDISPINFOW`, `NM_CUSTOMDRAW`, clicks)

/// Draws the empty list's text over the list, after the list has painted itself. (The list's own
/// empty text, `LVN_GETEMPTYMARKUP`, is asked for once and not again when the search ends.)
unsafe extern "system" fn list_subclass(
    list: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    parent: usize,
) -> LRESULT {
    let r = DefSubclassProc(list, msg, wparam, lparam);
    if msg == WM_PAINT && SendMessageW(list, LVM_GETITEMCOUNT, None, None).0 == 0 {
        let parent = HWND(parent as *mut c_void);
        let Some((text, font, color)) = with_state(parent, |s: &mut GrepWindow| {
            let text = if s.operation == Operation::Search {
                empty_text(s.searching, s.last_summary.as_ref()).to_string()
            } else {
                s.last_status.clone()
            };
            (text, s.fonts.ui, s.brushes.palette.muted)
        }) else {
            return r;
        };
        let hdc = GetDC(Some(list));
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        let mut rc = RECT::default();
        let _ = GetClientRect(list, &mut rc);
        let mut units: Vec<u16> = text.encode_utf16().collect();
        let flags = DT_CENTER | DT_WORDBREAK | DT_NOPREFIX;
        let mut measure = RECT { left: rc.left + 16, top: 0, right: rc.right - 16, bottom: 0 };
        DrawTextW(hdc, &mut units, &mut measure, flags | DT_CALCRECT);
        let h = measure.bottom - measure.top;
        let mut target = RECT { left: rc.left + 16, top: (rc.bottom - h) / 2, right: rc.right - 16, bottom: (rc.bottom + h) / 2 };
        DrawTextW(hdc, &mut units, &mut target, flags);
        SelectObject(hdc, old);
        ReleaseDC(Some(list), hdc);
    }
    if msg == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(list, Some(list_subclass), 1);
    }
    r
}

/// The text shown in the results list while it is empty.
fn empty_text(searching: bool, last: Option<&GrepSummary>) -> &'static str {
    match (searching, last) {
        (true, _) => "検索しています…",
        (false, Some(s)) if s.cancelled => "中止しました。",
        (false, Some(_)) => "見つかりませんでした。",
        (false, None) => "検索する文字列とフォルダーを入れて、Enter で検索します。",
    }
}

unsafe fn handle_notify(hwnd: HWND, lparam: LPARAM) -> Option<LRESULT> {
    let ptr = lparam.0 as *const NMHDR;
    if ptr.is_null() {
        return None;
    }
    let hdr = unsafe { &*ptr };
    if hdr.idFrom != ID_LIST as usize {
        if hdr.code == NM_CUSTOMDRAW {
            // The default button (Enter) is filled: Search, or the push button that has the focus.
            let is_default = || unsafe { GetWindowLongW(hdr.hwndFrom, GWL_STYLE) } as u32 & 0xF == BS_DEFPUSHBUTTON as u32;
            let look = match hdr.idFrom as u16 {
                ID_SEARCH | ID_STOP | ID_BROWSE | ID_PREVIEW | ID_APPLY if is_default() => Some(crate::chrome::Look::Primary),
                ID_SEARCH | ID_STOP | ID_BROWSE | ID_PREVIEW | ID_APPLY => Some(crate::chrome::Look::Push),
                _ => None,
            };
            if let Some(look) = look {
                let dpi = with_state(hwnd, |s: &mut GrepWindow| s.dpi).unwrap_or(96);
                let pal = crate::chrome::Palette::from_theme(&settings::active_colors());
                return Some(unsafe {
                    crate::chrome::draw_button_sized(lparam.0 as *const NMCUSTOMDRAW, look, &pal, dpi, 13.0)
                });
            }
            // Check box text in dark mode (themes ignore `WM_CTLCOLORBTN`'s text color).
            return unsafe { darkmode::custom_draw_button(lparam.0 as *const NMCUSTOMDRAW) };
        }
        return None;
    }
    match hdr.code {
        LVN_GETDISPINFOW => {
            let disp = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
            if (disp.item.mask.0 & LVIF_TEXT.0) != 0 && disp.item.iItem >= 0 && disp.item.cchTextMax > 0
            {
                let idx = disp.item.iItem as usize;
                let text = with_state(hwnd, |s: &mut GrepWindow| s.plain_row_text(idx))
                    .unwrap_or_default();
                let max = disp.item.cchTextMax as usize;
                let dst = disp.item.pszText.0;
                if !dst.is_null() {
                    // Whole characters only (no lone high surrogate before the terminator), written
                    // through the pointer: the buffer past what is written may be uninitialized.
                    let mut written = 0usize;
                    let mut buf = [0u16; 2];
                    for ch in text.chars() {
                        let units = ch.encode_utf16(&mut buf);
                        if written + units.len() + 1 > max {
                            break;
                        }
                        for &u in units.iter() {
                            unsafe { dst.add(written).write(u) };
                            written += 1;
                        }
                    }
                    unsafe { dst.add(written).write(0) };
                }
            }
            Some(LRESULT(0))
        }
        NM_CUSTOMDRAW => Some(unsafe { handle_custom_draw(hwnd, lparam.0 as *mut NMLVCUSTOMDRAW) }),
        NM_DBLCLK => {
            let act = unsafe { &*(lparam.0 as *const NMITEMACTIVATE) };
            if act.iItem >= 0 {
                let idx = act.iItem as usize;
                // File check marks already responded to the first click.
                let header = with_state(hwnd, |s: &mut GrepWindow| matches!(s.preview_row(idx), Some(PreviewRow::File(_))));
                if header != Some(true) {
                    let _ = activate_row(hwnd, idx);
                }
            }
            Some(LRESULT(0))
        }
        NM_CLICK => {
            let act = unsafe { &*(lparam.0 as *const NMITEMACTIVATE) };
            if act.iItem >= 0 {
                let idx = act.iItem as usize;
                if toggle_preview_file(hwnd, idx) {
                    return Some(LRESULT(0));
                }
                let on_arrow = with_state(hwnd, |s: &mut GrepWindow| (act.ptAction.x <= scale_px(22, s.dpi), s.controls.list));
                if let Some((true, list)) = on_arrow {
                    change_rows(hwnd, list, |r| r.toggle_header(idx));
                }
            }
            Some(LRESULT(0))
        }
        _ => None,
    }
}

unsafe fn handle_custom_draw(hwnd: HWND, cd: *mut NMLVCUSTOMDRAW) -> LRESULT {
    if cd.is_null() {
        return LRESULT(CDRF_DODEFAULT as isize);
    }
    let stage = unsafe { (*cd).nmcd.dwDrawStage };
    if stage == CDDS_PREPAINT {
        return LRESULT(CDRF_NOTIFYITEMDRAW as isize);
    }
    if stage != CDDS_ITEMPREPAINT {
        return LRESULT(CDRF_DODEFAULT as isize);
    }

    let row_idx = unsafe { (*cd).nmcd.dwItemSpec };
    let hdc = unsafe { (*cd).nmcd.hdc };
    let mut rc = unsafe { (*cd).nmcd.rc };

    // Snapshot all data needed for painting and release the window state borrow immediately.
    let snap = with_state(hwnd, |s: &mut GrepWindow| {
        if s.operation != Operation::Search {
            return Some((s.replacement_paint(row_idx)?, s.controls.list, s.fonts, s.brushes.palette, s.dpi));
        }
        let paint = match s.results.row(row_idx)? {
            ResultRow::FileHeader { file_idx } => {
                let f = s.results.file(file_idx)?;
                RowPaint::Header {
                    relative_path: f.relative_path.clone(),
                    hit_count: f.hits.len(),
                    prefix: if f.expanded { "▾ " } else { "▸ " },
                }
            }
            ResultRow::Hit { file_idx, hit_idx } => {
                let hit = s.results.hit(file_idx, hit_idx)?;
                RowPaint::Hit(format_hit_display(hit, MAX_DISPLAY_UTF16))
            }
        };
        Some((paint, s.controls.list, s.fonts, s.brushes.palette, s.dpi))
    })
    .flatten();

    let Some((paint, list, fonts, pal, dpi)) = snap else {
        return LRESULT(CDRF_DODEFAULT as isize);
    };

    unsafe {
        if rc.right <= rc.left || rc.bottom <= rc.top {
            rc.left = LVIR_BOUNDS as i32;
            SendMessageW(
                list,
                LVM_GETITEMRECT,
                Some(WPARAM(row_idx)),
                Some(LPARAM(&mut rc as *mut RECT as isize)),
            );
        }
        let state_bits = SendMessageW(
            list,
            LVM_GETITEMSTATE,
            Some(WPARAM(row_idx)),
            Some(LPARAM(LVIS_SELECTED.0 as isize)),
        )
        .0 as u32;
        let selected = (state_bits & LVIS_SELECTED.0) != 0;
        let focused = GetFocus() == list;

        let bg_color = if selected {
            if focused { pal.sel_bg } else { pal.sel_inactive_bg }
        } else {
            match paint {
                RowPaint::Header { .. } => pal.header_bg,
                RowPaint::Hit(_) => pal.list_bg,
            }
        };
        let bg_brush = CreateSolidBrush(bg_color);
        let _ = FillRect(hdc, &rc, bg_brush);
        let _ = DeleteObject(HGDIOBJ(bg_brush.0));

        let old_bk = SetBkMode(hdc, TRANSPARENT);
        let old_font = SelectObject(hdc, HGDIOBJ(fonts.ui.0));
        let pad_x = scale_px(6, dpi);
        let row_h = (rc.bottom - rc.top).max(1);

        match paint {
            RowPaint::Header { relative_path, hit_count, prefix } => {
                let mut x = rc.left + pad_x;
                let arrow_w: Vec<u16> = prefix.encode_utf16().collect();
                let mut sz = SIZE::default();
                let _ = GetTextExtentPoint32W(hdc, &arrow_w, &mut sz);
                let y = rc.top + (row_h - sz.cy) / 2;
                SetTextColor(hdc, pal.muted);
                draw_wide(hdc, x, y, &rc, &arrow_w);
                x += sz.cx;

                SelectObject(hdc, HGDIOBJ(fonts.ui_bold.0));
                let path_w: Vec<u16> = relative_path.encode_utf16().collect();
                let _ = GetTextExtentPoint32W(hdc, &path_w, &mut sz);
                let y_path = rc.top + (row_h - sz.cy) / 2;
                SetTextColor(hdc, if selected { pal.sel_fg } else { pal.fg });
                draw_wide(hdc, x, y_path, &rc, &path_w);
                x += sz.cx;

                SelectObject(hdc, HGDIOBJ(fonts.ui.0));
                let count_str = format!("  {hit_count}");
                let count_w: Vec<u16> = count_str.encode_utf16().collect();
                let _ = GetTextExtentPoint32W(hdc, &count_w, &mut sz);
                let y_cnt = rc.top + (row_h - sz.cy) / 2;
                SetTextColor(hdc, pal.muted);
                draw_wide(hdc, x, y_cnt, &rc, &count_w);

                let line_rc = RECT {
                    left: rc.left,
                    top: (rc.bottom - 1).max(rc.top),
                    right: rc.right,
                    bottom: rc.bottom,
                };
                let border_brush = CreateSolidBrush(pal.border);
                let _ = FillRect(hdc, &line_rc, border_brush);
                let _ = DeleteObject(HGDIOBJ(border_brush.0));
            }
            RowPaint::Hit(disp) => {
                SelectObject(hdc, HGDIOBJ(fonts.mono.0));
                let mut x = rc.left + pad_x;
                let prefix_w: Vec<u16> = disp.line_prefix.encode_utf16().collect();
                let mut sz = SIZE::default();
                let _ = GetTextExtentPoint32W(hdc, &prefix_w, &mut sz);
                let y = rc.top + (row_h - sz.cy) / 2;

                SetTextColor(hdc, pal.muted);
                draw_wide(hdc, x, y, &rc, &prefix_w);
                x += sz.cx;

                let text_w: Vec<u16> = disp.text.encode_utf16().collect();
                let text_color = if selected { pal.sel_fg } else { pal.fg };
                let hl_brush = CreateSolidBrush(pal.match_bg);

                // Draw segments split by match highlights so each match gets background + bold.
                let mut cursor = 0usize;
                let mut cur_x = x;
                for m in &disp.matches_utf16 {
                    let s = m.start.min(text_w.len());
                    let e = m.end.min(text_w.len());
                    if s < cursor || s >= e {
                        continue;
                    }
                    if s > cursor {
                        let seg = &text_w[cursor..s];
                        SelectObject(hdc, HGDIOBJ(fonts.mono.0));
                        SetTextColor(hdc, text_color);
                        draw_wide(hdc, cur_x, y, &rc, seg);
                        let _ = GetTextExtentPoint32W(hdc, seg, &mut sz);
                        cur_x += sz.cx;
                    }
                    let matched = &text_w[s..e];
                    SelectObject(hdc, HGDIOBJ(fonts.mono_bold.0));
                    let _ = GetTextExtentPoint32W(hdc, matched, &mut sz);
                    let hl_rc = RECT {
                        left: cur_x.max(rc.left),
                        top: (rc.top + 1).min(rc.bottom),
                        right: (cur_x + sz.cx).min(rc.right),
                        bottom: (rc.bottom - 1).max(rc.top),
                    };
                    if hl_rc.right > hl_rc.left && hl_rc.bottom > hl_rc.top {
                        let _ = FillRect(hdc, &hl_rc, hl_brush);
                    }
                    SetTextColor(hdc, pal.match_fg);
                    draw_wide(hdc, cur_x, y, &rc, matched);
                    cur_x += sz.cx;
                    cursor = e;
                    if cur_x >= rc.right {
                        break;
                    }
                }
                if cursor < text_w.len() && cur_x < rc.right {
                    let tail = &text_w[cursor..];
                    SelectObject(hdc, HGDIOBJ(fonts.mono.0));
                    SetTextColor(hdc, text_color);
                    draw_wide(hdc, cur_x, y, &rc, tail);
                }
                let _ = DeleteObject(HGDIOBJ(hl_brush.0));
            }
        }

        SelectObject(hdc, old_font);
        if old_bk != 0 {
            SetBkMode(hdc, BACKGROUND_MODE(old_bk as u32));
        }
        LRESULT(CDRF_SKIPDEFAULT as isize)
    }
}

unsafe fn draw_wide(hdc: HDC, x: i32, y: i32, rc: &RECT, slice: &[u16]) {
    if slice.is_empty() {
        return;
    }
    unsafe {
        let _ = ExtTextOutW(
            hdc,
            x,
            y,
            ETO_CLIPPED,
            Some(rc),
            PCWSTR(slice.as_ptr()),
            slice.len() as u32,
            None,
        );
    }
}

// MARK: Window procedure

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE => {
                layout_children(hwnd);
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                let (dpi, need) = with_state(hwnd, |s: &mut GrepWindow| (s.dpi, s.min_client_h)).unwrap_or((96, 0));
                mmi.ptMinTrackSize.x = scale_px(MIN_WIDTH_DIP, dpi);
                // Tall enough for the fields, the options (wrapped when narrow) and some results.
                let mut frame = RECT { left: 0, top: 0, right: 0, bottom: need };
                let style = WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32);
                let ex = WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32);
                let _ = windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi(&mut frame, style, false, ex, dpi);
                mmi.ptMinTrackSize.y = scale_px(MIN_HEIGHT_DIP, dpi).max(frame.bottom - frame.top);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let new_dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
                let r = &*(lparam.0 as *const RECT);
                let font_update = with_state(hwnd, |s: &mut GrepWindow| {
                    s.dpi = new_dpi;
                    s.fonts.destroy();
                    s.fonts = GrepFonts::create(new_dpi);
                    (s.controls, s.fonts.ui)
                });
                if let Some((c, ui_font)) = font_update {
                    apply_fonts_to_children(c, ui_font);
                }
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                layout_children(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_LBUTTONDOWN => {
                // A click inside a field's frame (outside its EDIT, which is inset) goes to the field.
                let pt = POINT { x: crate::util::lo(lparam.0), y: crate::util::hi(lparam.0) };
                let target = with_state(hwnd, |s: &mut GrepWindow| {
                    let edits = s.controls.edits();
                    s.field_rects.iter().zip(edits).find(|(r, _)| PtInRect(*r, pt).as_bool()).map(|(_, e)| e)
                })
                .flatten();
                if let Some(edit) = target {
                    let _ = SetFocus(Some(edit));
                    // The caret where the click was, left or right of the text.
                    let mut er = RECT::default();
                    let _ = GetWindowRect(edit, &mut er);
                    let mut origin = POINT { x: er.left, y: er.top };
                    let _ = ScreenToClient(hwnd, &mut origin);
                    let end = if pt.x < origin.x { 0 } else { GetWindowTextLengthW(edit).max(0) as usize };
                    SendMessageW(edit, EM_SETSEL, Some(WPARAM(end)), Some(LPARAM(end as isize)));
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint(hwnd, hdc, &ps.rcPaint);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                if darkmode::high_contrast() {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let info = with_state(hwnd, |s: &mut GrepWindow| {
                    (s.brushes.palette.fg, s.brushes.palette.window_bg, s.brushes.window_bg)
                });
                if let Some((fg, bg, brush)) = info {
                    let hdc = HDC(wparam.0 as *mut c_void);
                    SetTextColor(hdc, fg);
                    SetBkColor(hdc, bg);
                    SetBkMode(hdc, OPAQUE);
                    return LRESULT(brush.0 as isize);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                if darkmode::high_contrast() {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let info = with_state(hwnd, |s: &mut GrepWindow| {
                    (s.brushes.palette.fg, s.brushes.palette.edit_bg, s.brushes.edit_bg)
                });
                if let Some((fg, bg, brush)) = info {
                    let hdc = HDC(wparam.0 as *mut c_void);
                    SetTextColor(hdc, fg);
                    SetBkColor(hdc, bg);
                    SetBkMode(hdc, OPAQUE);
                    return LRESULT(brush.0 as isize);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as u16;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                let edit = matches!(id, ID_PATTERN | ID_REPLACEMENT | ID_FOLDER | ID_FILES | ID_EXCLUDE);
                if edit && (code == EN_SETFOCUS || code == EN_KILLFOCUS) {
                    // The focused field's frame has the accent line.
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    return LRESULT(0);
                }
                if (edit && code == EN_CHANGE)
                    || (id == ID_ENCODING && code == CBN_SELCHANGE)
                    || (matches!(id, ID_CASE | ID_REGEX | ID_WORD | ID_RECURSIVE | ID_HIDDEN) && code == BN_CLICKED)
                {
                    invalidate_preview(hwnd);
                    return LRESULT(0);
                }
                if code == BN_CLICKED || code == 0 {
                    match id {
                        ID_PREVIEW => {
                            start_preview(hwnd);
                            return LRESULT(0);
                        }
                        ID_APPLY => {
                            apply_preview(hwnd, |question, detail| dialog::confirm(hwnd, question, detail, "置換を実行(&R)"));
                            return LRESULT(0);
                        }
                        ID_SEARCH => {
                            let _ = start_search(hwnd);
                            return LRESULT(0);
                        }
                        ID_STOP => {
                            stop_search(hwnd);
                            return LRESULT(0);
                        }
                        ID_BROWSE => {
                            choose_folder(hwnd);
                            return LRESULT(0);
                        }
                        x if x == IDCANCEL.0 as u16 => {
                            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_NOTIFY => handle_notify(hwnd, lparam)
                .unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam)),
            DM_GETDEFID_MSG => {
                LRESULT(((DC_HASDEFID_FLAG << 16) | (ID_SEARCH as u32)) as isize)
            }
            WM_APP_GREP_EVENT => {
                drain_events(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_DRAIN => {
                drain_events(hwnd);
                LRESULT(0)
            }
            WM_SYSCOLORCHANGE => {
                // A contrast theme changed (or was switched on or off): the system colors are new.
                darkmode::refresh_high_contrast();
                app::refresh_theme_all_frames();
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_SETTINGCHANGE => {
                let contrast = darkmode::refresh_high_contrast();
                if settings::refresh_system_dark() | contrast {
                    app::refresh_theme_all_frames();
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CLOSE => {
                stop_search(hwnd);
                if with_state(hwnd, |s: &mut GrepWindow| s.applying()) == Some(true) {
                    set_status_text(hwnd, "中止しています。処理済みの変更は残ります…");
                    return LRESULT(0);
                }
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                stop_search(hwnd);
                if GREP_HWND.with(|h| h.get()) == hwnd {
                    GREP_HWND.with(|h| h.set(HWND::default()));
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                let _ = take_state::<GrepWindow>(hwnd);
                let r = DefWindowProcW(hwnd, msg, wparam, lparam);
                // The last window: quit (the editor windows may all be closed already).
                app::quit_if_no_windows();
                r
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// MARK: Win32 control helpers (always called with window state NOT borrowed)

fn scale_px(dip: i32, dpi: u32) -> i32 {
    ((dip as f32) * (dpi as f32) / 96.0).round() as i32
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

fn d2d_to_colorref(c: D2D1_COLOR_F) -> COLORREF {
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    rgb(to_u8(c.r), to_u8(c.g), to_u8(c.b))
}

unsafe fn make_font(height: i32, weight: i32, pitch_and_family: u8, face: &str) -> HFONT {
    let w = wide(face);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            pitch_and_family as u32,
            PCWSTR(w.as_ptr()),
        )
    }
}

fn set_cue_banner(edit: HWND, text: &str) {
    let w = wide(text);
    unsafe {
        SendMessageW(
            edit,
            EM_SETCUEBANNER,
            Some(WPARAM(0)),
            Some(LPARAM(w.as_ptr() as isize)),
        );
    }
}

fn get_window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let got = GetWindowTextW(hwnd, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..got.min(buf.len())])
    }
}

fn set_edit_text(hwnd: HWND, text: &str) {
    let w = wide(text);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}

fn get_check(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None).0 as u32 == BST_CHECKED.0 }
}

fn set_check(hwnd: HWND, on: bool) {
    let state = if on { BST_CHECKED.0 } else { BST_UNCHECKED.0 };
    unsafe {
        SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(state as usize)), None);
    }
}

fn get_combo_sel(hwnd: HWND) -> Option<usize> {
    let idx = unsafe { SendMessageW(hwnd, CB_GETCURSEL, None, None).0 };
    if idx >= 0 { Some(idx as usize) } else { None }
}

fn set_combo_sel(hwnd: HWND, idx: usize) {
    unsafe {
        SendMessageW(hwnd, CB_SETCURSEL, Some(WPARAM(idx)), None);
    }
}

fn set_list_item_count(list: HWND, count: usize, preserve_scroll: bool) {
    let flags = if preserve_scroll {
        (LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL) as isize
    } else {
        0
    };
    unsafe {
        SendMessageW(
            list,
            LVM_SETITEMCOUNT,
            Some(WPARAM(count.min(i32::MAX as usize))),
            Some(LPARAM(flags)),
        );
    }
}

fn selected_list_row(list: HWND) -> Option<usize> {
    let idx = unsafe {
        SendMessageW(
            list,
            LVM_GETNEXTITEM,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(LVNI_SELECTED as isize)),
        )
        .0
    };
    if idx >= 0 { Some(idx as usize) } else { None }
}

// MARK: Selftest inspection & control helpers

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestResultRow {
    Header {
        relative_path: String,
        hit_count: usize,
    },
    Hit {
        relative_path: String,
        line: usize,
        column: usize,
        text: String,
        matches: Vec<Range<usize>>,
    },
}

pub fn set_prefs_path_override(path: Option<PathBuf>) {
    PREFS_PATH_OVERRIDE.with(|p| *p.borrow_mut() = path);
}

/// What is wrong with the window's layout (for the self-test): a sunken edge on a field or the
/// list, a field's EDIT outside its frame, options overlapping or past the right edge, the
/// encoding, status and buttons overlapping.
pub fn layout_problems(hwnd: HWND) -> Vec<String> {
    let Some((c, fields, list_rc)) = with_state(hwnd, |s: &mut GrepWindow| (s.controls, s.field_rects, s.list_border_rect)) else {
        return vec!["no state".to_string()];
    };
    let mut problems = Vec::new();
    let rect_of = |h: HWND| unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(h, &mut r);
        let mut pts = [POINT { x: r.left, y: r.top }, POINT { x: r.right, y: r.bottom }];
        MapWindowPoints(None, Some(hwnd), &mut pts);
        RECT { left: pts[0].x, top: pts[0].y, right: pts[1].x, bottom: pts[1].y }
    };
    let inside = |a: &RECT, b: &RECT| a.left >= b.left && a.top >= b.top && a.right <= b.right && a.bottom <= b.bottom;
    let overlap = |a: &RECT, b: &RECT| a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
    let edits = [("pattern", c.pattern), ("replacement", c.replacement), ("folder", c.folder), ("files", c.files), ("exclude", c.exclude)];
    for ((name, e), field) in edits.iter().zip(&fields) {
        let ex = unsafe { GetWindowLongW(*e, GWL_EXSTYLE) } as u32;
        if ex & WS_EX_CLIENTEDGE.0 != 0 {
            problems.push(format!("{name}: client edge"));
        }
        if !inside(&rect_of(*e), field) {
            problems.push(format!("{name}: EDIT outside its frame"));
        }
    }
    if unsafe { GetWindowLongW(c.list, GWL_EXSTYLE) } as u32 & WS_EX_CLIENTEDGE.0 != 0 {
        problems.push("list: client edge".to_string());
    }
    if !inside(&rect_of(c.list), &list_rc) {
        problems.push("list: outside its frame".to_string());
    }
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let options = [c.regex, c.case_sensitive, c.whole_word, c.recursive, c.hidden].map(rect_of);
    for (i, a) in options.iter().enumerate() {
        if a.right > client.right {
            problems.push(format!("option {i}: past the right edge"));
        }
        for b in &options[i + 1..] {
            if overlap(a, b) {
                problems.push(format!("option {i}: overlaps another"));
            }
        }
    }
    let row = [
        ("encoding", c.encoding), ("status", c.status), ("stop", c.stop), ("search", c.search),
        ("replacement", c.replacement), ("preview", c.preview), ("apply", c.apply),
    ];
    for (i, (na, a)) in row.iter().enumerate() {
        for (nb, b) in &row[i + 1..] {
            // The combo's rectangle includes its drop-down list: compare the closed box only.
            let mut ra = rect_of(*a);
            if *na == "encoding" {
                ra.bottom = ra.top + 1;
            }
            if overlap(&ra, &rect_of(*b)) {
                problems.push(format!("{na} overlaps {nb}"));
            }
        }
    }
    problems
}

/// The empty results list's text before any search (for the self-test).
pub fn empty_hint() -> &'static str {
    empty_text(false, None)
}

pub fn displayed_rows(hwnd: HWND) -> Vec<String> {
    with_state(hwnd, |s: &mut GrepWindow| (0..s.row_count()).map(|i| s.plain_row_text(i)).collect()).unwrap_or_default()
}

pub fn apply_enabled(hwnd: HWND) -> bool {
    with_state(hwnd, |s: &mut GrepWindow| s.controls.apply)
        .is_some_and(|apply| unsafe { IsWindowEnabled(apply).as_bool() })
}

pub fn set_form_values(hwnd: HWND, v: &GrepForm) {
    let Some(c) = with_state(hwnd, |s: &mut GrepWindow| s.controls) else { return };
    set_edit_text(c.pattern, &v.pattern);
    set_edit_text(c.replacement, &v.replacement);
    set_edit_text(c.folder, &v.folder);
    set_edit_text(c.files, &v.files);
    set_edit_text(c.exclude, &v.exclude);
    let idx = match v.encoding {
        None => 0,
        Some(e) => ALL_ENCODINGS.iter().position(|&x| x == e).map_or(0, |i| i + 1),
    };
    set_combo_sel(c.encoding, idx);
    set_check(c.regex, v.regex);
    set_check(c.case_sensitive, v.case_sensitive);
    set_check(c.whole_word, v.whole_word);
    set_check(c.recursive, v.recursive);
    set_check(c.hidden, v.hidden);
}

pub fn is_searching(hwnd: HWND) -> bool {
    with_state(hwnd, |s: &mut GrepWindow| s.searching) == Some(true)
}

pub fn last_summary(hwnd: HWND) -> Option<GrepSummary> {
    with_state(hwnd, |s: &mut GrepWindow| s.last_summary.clone()).flatten()
}

pub fn last_status(hwnd: HWND) -> String {
    with_state(hwnd, |s: &mut GrepWindow| s.last_status.clone()).unwrap_or_default()
}

pub fn snapshot_rows(hwnd: HWND) -> Vec<TestResultRow> {
    with_state(hwnd, |s: &mut GrepWindow| {
        let mut out = Vec::with_capacity(s.results.row_count());
        for i in 0..s.results.row_count() {
            match s.results.row(i) {
                Some(ResultRow::FileHeader { file_idx }) => {
                    if let Some(f) = s.results.file(file_idx) {
                        out.push(TestResultRow::Header {
                            relative_path: f.relative_path.clone(),
                            hit_count: f.hits.len(),
                        });
                    }
                }
                Some(ResultRow::Hit { file_idx, hit_idx }) => {
                    if let (Some(f), Some(h)) = (s.results.file(file_idx), s.results.hit(file_idx, hit_idx)) {
                        out.push(TestResultRow::Hit {
                            relative_path: f.relative_path.clone(),
                            line: h.line,
                            column: h.column,
                            text: h.text.clone(),
                            matches: h.matches.clone(),
                        });
                    }
                }
                None => {}
            }
        }
        out
    })
    .unwrap_or_default()
}

/// Selects (and focuses) row `row` of the list, as a click would.
pub fn select_row_for_test(hwnd: HWND, row: usize) {
    if let Some(list) = with_state(hwnd, |s: &mut GrepWindow| s.controls.list) {
        set_list_marks(list, [None, None], [Some(row), Some(row)]);
    }
}

/// The selected row of the list.
pub fn selected_row_for_test(hwnd: HWND) -> Option<usize> {
    with_state(hwnd, |s: &mut GrepWindow| s.controls.list).and_then(selected_list_row)
}

/// Folds or unfolds the file of header row `row`, as a click on its arrow would.
pub fn toggle_row_for_test(hwnd: HWND, row: usize) -> bool {
    let Some(list) = with_state(hwnd, |s: &mut GrepWindow| s.controls.list) else { return false };
    change_rows(hwnd, list, |r| r.toggle_header(row))
}

pub fn list_item_count(hwnd: HWND) -> usize {
    let Some(list) = with_state(hwnd, |s: &mut GrepWindow| s.controls.list) else {
        return 0;
    };
    unsafe { SendMessageW(list, LVM_GETITEMCOUNT, None, None).0.max(0) as usize }
}
