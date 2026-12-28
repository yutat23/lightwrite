//! Inline find / replace bar and Go To Line dialog (docs/WINDOWS-PORT.md stage 4e, matching Mac
//! `FindBar.swift` and `EditorWindowController.goToLine`).
//!
//! Each document frame owns one child find bar (`LightWriteFindBar`) positioned at the top of the
//! client area (height 0 when hidden). Query, replacement text, search options and "in selection"
//! are shared across all open windows (`SharedFindState`).
//!
//! Heavy operations (full match counting via `find_all` and `replace_all`) run on worker threads
//! with `CancelToken` and deliver results through `mpsc` channels plus `PostMessageW`, tagged with
//! `doc_id`, `req_id`, and `TextModel::generation` so stale or cancelled results are discarded.
//!
//! Borrowing rule: window state (`RefCell<FindBarState>` / `RefCell<GoToDialog>` / `RefCell<View>`)
//! is never held across any Win32 call that may send messages synchronously.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

use lightwrite_core::layout::{CellWalker, Mark};
use lightwrite_core::model::{EditKind, Selection, TextEdit};
use lightwrite_core::search::{
    self as core_search, CancelToken, FindAllResult, Regex, ReplacementTemplate, SearchOptions,
};
use lightwrite_core::snapshot::TextSnapshot;
use lightwrite_core::PieceTable;
use lightwrite_editor::find::{
    clamp_to_char_boundary, compute_findbar_layout, find_next_in_ranges, format_find_count,
    format_find_error, format_replace_count, forward_search_start, match_index_in_ranges,
    matches_in_range, query_from_use_selection, seed_query_from_selection, CtrlRect, FindKey,
    FIND_ALL_LIMIT, FIND_ROW_H_DIP, REPLACE_ROW_H_DIP, SYNC_FIND_THRESHOLD,
};
use lightwrite_editor::goto::{apply_go_to, go_to_line_prompt, parse_line_column, GoToTarget};
use lightwrite_editor::layout::LineEntry;
use lightwrite_editor::theme::Rgba;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::{
    ID2D1RenderTarget, ID2D1SolidColorBrush, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::edit::beep;
use crate::settings::{self, ThemeColors};
use crate::util::{color, log, rect, set_state, take_state, wide, with_state};
use crate::view::{utf8_len, View};
use crate::{chrome, darkmode, frame, ime, view};

const BAR_CLASS: PCWSTR = w!("LightWriteFindBar");
const GOTO_CLASS: PCWSTR = w!("LightWriteGoTo");

const WM_APP_FINDBAR_FIND_DONE: u32 = WM_APP + 30;
const WM_APP_FINDBAR_REPLACE_DONE: u32 = WM_APP + 31;
const WM_APP_FINDBAR_STEP_DONE: u32 = WM_APP + 32;
const EM_SETCUEBANNER_MSG: u32 = 0x1501;

const TIMER_DEBOUNCE_QUERY: usize = 1;
const TIMER_DEBOUNCE_TEXT: usize = 2;
const QUERY_DEBOUNCE_MS: u32 = 120;
const TEXT_DEBOUNCE_MS: u32 = 250;

// Control IDs in the find bar.
const ID_MODE: u16 = 201;
const ID_FIND_EDIT: u16 = 202;
const ID_REPLACE_EDIT: u16 = 203;
const ID_CASE: u16 = 204;
const ID_WORD: u16 = 205;
const ID_REGEX: u16 = 206;
const ID_COUNT: u16 = 207;
const ID_PREV: u16 = 208;
const ID_NEXT: u16 = 209;
const ID_CLOSE: u16 = 210;
const ID_REPLACE_ONE: u16 = 211;
const ID_REPLACE_ALL: u16 = 212;
const ID_IN_SELECTION: u16 = 213;

// Control IDs in the Go To Line dialog.
const ID_GOTO_EDIT: u16 = 301;
const ID_GOTO_OK: u16 = IDOK.0 as u16;
const ID_GOTO_CANCEL: u16 = IDCANCEL.0 as u16;

// Layout dimensions in DIPs.
const GOTO_CLIENT_W_DIP: i32 = 344;
const GOTO_CLIENT_H_DIP: i32 = 128;

// Static control styles (WinUser.h).
const SS_LEFT_STYLE: u32 = 0x0000;
const SS_NOPREFIX_STYLE: u32 = 0x0080;
const SS_CENTERIMAGE_STYLE: u32 = 0x0200;
const SS_ENDELLIPSIS_STYLE: u32 = 0x4000;

/// Find/replace state shared across all document windows (Mac `SharedFindState`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SharedFindState {
    pub query: String,
    pub replacement: String,
    pub options: SearchOptions,
    pub in_selection: bool,
}

thread_local! {
    static HISTORY: RefCell<Vec<SharedFindState>> = const { RefCell::new(Vec::new()) };
    static SHARED: RefCell<SharedFindState> = RefCell::new(SharedFindState::default());
    static GOTO_HWND: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

const HISTORY_BASE: u16 = 1500;
const HISTORY_CLEAR: u16 = 1520;

/// Remember complete operations, never the intermediate keystrokes. History stays in memory.
pub(crate) fn remember() {
    let state = shared_state();
    if state.query.is_empty() || state.query.len() + state.replacement.len() > 64 << 10 { return; }
    HISTORY.with(|items| {
        let mut history = items.borrow_mut();
        history.retain(|item| *item != state);
        history.insert(0, state);
        history.truncate(usize::from(HISTORY_CLEAR - HISTORY_BASE));
    });
}

pub fn update_history_menu(menu: HMENU) {
    let items = HISTORY.with(|items| items.borrow().clone());
    unsafe {
        while GetMenuItemCount(Some(menu)) > 0 {
            let _ = DeleteMenu(menu, 0, MF_BYPOSITION);
        }
        if items.is_empty() {
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w!("(なし)"));
            return;
        }
        for (i, item) in items.iter().enumerate() {
            let short = |s: &str| s.chars().take(36).collect::<String>().replace('&', "&&").replace(['\n','\t','\r'], " ");
            let flags = [(" .*", item.options.regex), (" Aa", item.options.case_sensitive), (" W", item.options.whole_word)]
                .into_iter().filter_map(|(label, on)| on.then_some(label)).collect::<String>();
            let label = wide(&format!("{} → {}{}", short(&item.query), short(&item.replacement), flags));
            let _ = AppendMenuW(menu, MF_STRING, HISTORY_BASE as usize + i, PCWSTR(label.as_ptr()));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, HISTORY_CLEAR as usize, w!("履歴を消去"));
    }
}

pub fn choose_history(frame: HWND, id: u16) -> bool {
    if id == HISTORY_CLEAR {
        HISTORY.with(|items| items.borrow_mut().clear());
        return true;
    }
    if !(HISTORY_BASE..HISTORY_CLEAR).contains(&id) { return false; }
    let entry = HISTORY.with(|h| h.borrow().get(usize::from(id - HISTORY_BASE)).cloned());
    if let (Some(state), Some(fb)) = (entry, frame::findbar_of(frame)) {
        // The selection used to seed a new search must not override a history entry.
        show(fb, true);
        SHARED.with(|s| *s.borrow_mut() = state);
        sync_ui(fb);
        recompute(fb, false);
    }
    true
}

pub fn shared_state() -> SharedFindState {
    SHARED.with(|s| s.borrow().clone())
}

pub fn shared_query() -> String {
    SHARED.with(|s| s.borrow().query.clone())
}

fn current_find_key() -> FindKey {
    SHARED.with(|s| {
        let st = s.borrow();
        FindKey::new(st.query.clone(), st.options)
    })
}

pub fn set_shared_state(
    query: &str,
    replacement: &str,
    options: SearchOptions,
    in_selection: bool,
) {
    SHARED.with(|s| {
        let mut st = s.borrow_mut();
        st.query = query.to_string();
        st.replacement = replacement.to_string();
        st.options = options;
        st.in_selection = in_selection;
    });
}

// MARK: View helpers (kept here to keep view.rs changes minimal)

impl View {
    /// Clears cached find match highlights.
    pub(crate) fn clear_find_matches(&mut self) {
        if !self.find_matches.is_empty()
            || self.find_generation.is_some()
            || self.current_find_match.is_some()
        {
            self.find_matches.clear();
            self.find_generation = None;
            self.current_find_match = None;
            self.invalidate();
        }
    }

    /// Replaces the cached find match ranges for `generation`.
    pub(crate) fn set_find_matches(&mut self, ranges: Vec<Range<usize>>, generation: u64) {
        self.find_matches = ranges;
        self.find_generation = Some(generation);
        self.invalidate();
    }

    /// Selects a found range, scrolls it into view, and returns its index in `find_matches` if
    /// `matches_valid` is true and the cached match list is still valid for the current generation.
    pub(crate) fn select_find_match(
        &mut self,
        range: Range<usize>,
        matches_valid: bool,
    ) -> Option<usize> {
        let table = self.model.table();
        let start = clamp_to_char_boundary(table, range.start);
        let end = clamp_to_char_boundary(table, range.end).max(start);
        let clamped = start..end;
        self.rect = None;
        self.goal_x = None;
        self.mouse.cancel();
        self.current_find_match = Some(clamped.clone());
        self.model.set_selections(vec![Selection::from_range(clamped.clone())]);
        self.model.break_undo_coalescing();
        self.scroll_to_offset(clamped.start, false);
        self.status_changed = true;
        if matches_valid && self.find_generation == Some(self.model.generation()) {
            match_index_in_ranges(&self.find_matches, &clamped)
        } else {
            None
        }
    }

    /// Resolves and jumps to a Go To Line target, centering the destination vertically.
    pub(crate) fn go_to_target(&mut self, target: GoToTarget) -> Selection {
        self.rect = None;
        self.goal_x = None;
        self.mouse.cancel();
        let sel = apply_go_to(&mut self.model, target, 0);
        self.scroll_to_offset(sel.anchor, true);
        self.status_changed = true;
        sel
    }

    /// Scrolls minimally so `offset` is visible, or centers it vertically when `center` is true
    /// or the target is more than 10 rows outside the current viewport (Mac `scrollToVisible`).
    pub(crate) fn scroll_to_offset(&mut self, offset: usize, center: bool) {
        let off = offset.min(self.model.table().len());
        let (row, x) = self.visual_of(off);
        let visible = self.visible_rows();
        let far_above = row + 10 < self.scroll_row;
        let far_below = row > self.scroll_row.saturating_add(visible).saturating_add(10);
        if center || far_above || far_below {
            self.scroll_row = row.saturating_sub(visible / 2).min(self.max_top_row());
            self.scroll_sub = 0.0;
        } else if row < self.scroll_row || (row == self.scroll_row && self.scroll_sub > 0.0) {
            self.scroll_row = row;
            self.scroll_sub = 0.0;
        } else if row >= self.scroll_row + visible {
            self.scroll_row = (row + 1 - visible).min(self.max_top_row());
            self.scroll_sub = 0.0;
        }
        if !self.wrap {
            let m = self.m();
            let px = x * m.cell as f64;
            let w = self.text_width() as f64;
            let margin = m.half as f64 * 8.0;
            if px < self.scroll_x {
                self.scroll_x = (px - margin).max(0.0);
            } else if px > self.scroll_x + w - m.half as f64 * 2.0 {
                self.scroll_x = (px - w + margin).max(0.0);
            }
        } else {
            self.scroll_x = 0.0;
        }
        self.reset_blink();
        self.scrollbars_changed = true;
        self.invalidate();
    }

    /// Draws find match highlights for one visual row (called from `View::render`).
    ///
    /// Binary-searches `self.find_matches` for only the matches intersecting this visual row's
    /// visible byte window and advances a monotonic cell cursor across them in `O(log n + visible)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_find_matches<F, W>(
        &self,
        rt: &ID2D1RenderTarget,
        brush: &ID2D1SolidColorBrush,
        match_color: D2D1_COLOR_F,
        current_color: D2D1_COLOR_F,
        line: usize,
        sub: usize,
        entry: &LineEntry,
        row_range: Range<usize>,
        from: Mark,
        to: Mark,
        walker: &CellWalker<'_, W>,
        xs: F,
        y: f32,
        lh: f32,
        last_cell: usize,
    ) where
        F: Fn(usize) -> f32,
        W: Fn(u32) -> usize,
    {
        if self.find_generation != Some(self.model.generation()) || self.find_matches.is_empty() {
            return;
        }
        let table = self.model.table();
        let line_start = table.line_start(line);
        let line_len = table.line_range(line).len();
        let line_end = line_start + line_len;

        let comp_shift = self
            .comp
            .as_ref()
            .filter(|c| c.line == line)
            .map(|c| (c.at, utf8_len(&c.text)));
        let disp_start = row_range.start.max(from.byte);
        let disp_end = row_range.end.min(to.byte);
        let (win_start, win_end) = match comp_shift {
            None => (line_start + disp_start, (line_start + disp_end).min(line_end)),
            Some((at, len)) => {
                let to_model = |d: usize| -> usize {
                    if d < at {
                        d
                    } else if d < at + len {
                        at
                    } else {
                        d - len
                    }
                };
                // A match ending at `at` shifts to `at + len` in display coordinates; include it
                // when `disp_start` lands inside the composition overlay.
                let s = if disp_start >= at && disp_start < at + len {
                    at.saturating_sub(1)
                } else {
                    to_model(disp_start)
                };
                let e = to_model(disp_end);
                (line_start + s, (line_start + e).min(line_end))
            }
        };

        let visible_matches = matches_in_range(&self.find_matches, win_start, win_end);
        if visible_matches.is_empty() {
            return;
        }

        let display_byte = |model_off: usize| -> usize {
            let mut rel = model_off.saturating_sub(line_start);
            if let Some((at, len)) = comp_shift {
                if rel >= at {
                    rel += len;
                }
            }
            rel
        };

        let half = self.m().half;
        let is_last_row = sub + 1 == entry.layout.row_count();
        let mut cursor = from;
        for m in visible_matches {
            if m.start > line_end {
                break;
            }
            let da = display_byte(m.start.max(line_start));
            let db = display_byte(m.end.min(line_end));
            let lo_b = da.max(row_range.start);
            let hi_b = db.min(row_range.end);
            let past_end = m.end > line_end && is_last_row;
            if lo_b > hi_b || (lo_b == hi_b && !m.is_empty() && !past_end) {
                continue;
            }
            if lo_b > to.byte && to.byte < row_range.end {
                continue;
            }
            if hi_b <= from.byte && !m.is_empty() && !past_end && lo_b < from.byte {
                continue;
            }
            let c0 = if lo_b <= from.byte {
                from.cell
            } else if lo_b >= cursor.byte {
                if lo_b > cursor.byte {
                    cursor = Mark { byte: lo_b, cell: walker.cell_at_byte(lo_b, cursor) };
                }
                cursor.cell
            } else {
                walker.cell_at_byte(lo_b, from)
            };
            let c1 = if hi_b <= from.byte {
                from.cell
            } else if hi_b >= to.byte {
                if hi_b > to.byte {
                    last_cell.max(to.cell)
                } else {
                    to.cell
                }
            } else if hi_b >= cursor.byte {
                if hi_b > cursor.byte {
                    cursor = Mark { byte: hi_b, cell: walker.cell_at_byte(hi_b, cursor) };
                }
                cursor.cell
            } else {
                walker.cell_at_byte(hi_b, from)
            };
            let x0 = xs(c0);
            let mut x1 = xs(c1);
            if past_end {
                x1 += half * 0.5;
            }
            let x1 = x1.max(x0 + 2.0);
            let is_current = self.current_find_match.as_ref() == Some(m);
            let col = if is_current { &current_color } else { &match_color };
            let rr = D2D1_ROUNDED_RECT {
                rect: rect(x0, y + 1.0, x1, y + lh - 1.0),
                radiusX: 2.5,
                radiusY: 2.5,
            };
            unsafe {
                brush.SetColor(col);
                rt.FillRoundedRectangle(&rr, brush);
            }
        }
    }
}

/// Resolves the active theme's match and current-match highlight colors once per paint frame.
pub(crate) fn match_colors() -> (D2D1_COLOR_F, D2D1_COLOR_F) {
    let theme = settings::active_theme();
    (
        parse_theme_color(&theme.find_match, 0xFDE047),
        parse_theme_color(&theme.find_current, 0xFB923C),
    )
}

fn parse_theme_color(hex: &str, fallback: u32) -> D2D1_COLOR_F {
    match Rgba::parse_hex(hex) {
        Some(c) => {
            let [r, g, b, a] = c.to_f32_rgba();
            D2D1_COLOR_F { r, g, b, a }
        }
        None => color(fallback),
    }
}

// MARK: Theme brushes and GDI fonts

#[derive(Clone, Copy)]
struct BarPalette {
    is_dark: bool,
    bar_bg: COLORREF,
    edit_bg: COLORREF,
    /// Text on `edit_bg` (high contrast pairs it with the window color, not the button face).
    edit_fg: COLORREF,
    fg: COLORREF,
    muted: COLORREF,
    error_fg: COLORREF,
    border: COLORREF,
}

impl BarPalette {
    fn from_theme(colors: ThemeColors, chrome: &chrome::Palette) -> Self {
        let error_fg = if colors.is_dark { rgb(248, 113, 113) } else { rgb(220, 38, 38) };
        Self {
            is_dark: colors.is_dark,
            bar_bg: d2d_to_colorref(chrome.bg),
            edit_bg: d2d_to_colorref(chrome.field),
            edit_fg: d2d_to_colorref(chrome.field_fg),
            fg: d2d_to_colorref(chrome.fg),
            muted: d2d_to_colorref(if chrome.high_contrast { chrome.fg } else { colors.gutter_current }),
            error_fg: if chrome.high_contrast { d2d_to_colorref(chrome.fg) } else { error_fg },
            border: d2d_to_colorref(chrome.separator),
        }
    }
}

struct BarBrushes {
    palette: BarPalette,
    /// The colors the custom-drawn parts use (`chrome`).
    chrome: chrome::Palette,
    bar_bg: HBRUSH,
    edit_bg: HBRUSH,
    border: HBRUSH,
}

impl BarBrushes {
    fn create(colors: ThemeColors) -> Self {
        let chrome = chrome::Palette::from_theme(&colors);
        let palette = BarPalette::from_theme(colors, &chrome);
        unsafe {
            Self {
                chrome,
                bar_bg: CreateSolidBrush(palette.bar_bg),
                edit_bg: CreateSolidBrush(palette.edit_bg),
                border: CreateSolidBrush(palette.border),
                palette,
            }
        }
    }

    fn destroy(&mut self) {
        unsafe {
            for b in [&mut self.bar_bg, &mut self.edit_bg, &mut self.border] {
                if !b.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(b.0));
                    *b = HBRUSH::default();
                }
            }
        }
    }
}

impl Drop for BarBrushes {
    fn drop(&mut self) {
        self.destroy();
    }
}

struct BarFonts {
    ui: HFONT,
    toggle: HFONT,
}

impl BarFonts {
    fn create(dpi: u32) -> Self {
        let ui_h = -scale_px(13, dpi);
        let toggle_h = -scale_px(12, dpi);
        unsafe {
            let ui = make_font(ui_h, FW_NORMAL.0 as i32, DEFAULT_PITCH.0 | FF_DONTCARE.0, "Yu Gothic UI");
            let toggle = make_font(toggle_h, FW_SEMIBOLD.0 as i32, FIXED_PITCH.0 | FF_MODERN.0, "Consolas");
            Self { ui, toggle }
        }
    }

    fn handles(&self) -> (HFONT, HFONT) {
        (self.ui, self.toggle)
    }

    fn destroy(&mut self) {
        unsafe {
            for f in [&mut self.ui, &mut self.toggle] {
                if !f.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                    *f = HFONT::default();
                }
            }
        }
    }
}

impl Drop for BarFonts {
    fn drop(&mut self) {
        self.destroy();
    }
}

struct OwnedFont(HFONT);

impl OwnedFont {
    fn handle(&self) -> HFONT {
        self.0
    }

    fn destroy(&mut self) {
        unsafe {
            if !self.0.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
                self.0 = HFONT::default();
            }
        }
    }
}

impl Drop for OwnedFont {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// RAII cleanup guard for window/child creation: if a later `CreateWindowExW` fails, destroys
/// every already-created child HWND in creation order and then destroys the parent window.
struct WindowCreateGuard {
    parent: Option<HWND>,
    children: Vec<HWND>,
}

impl WindowCreateGuard {
    fn new(parent: HWND) -> Self {
        Self { parent: Some(parent), children: Vec::new() }
    }

    fn push_child(&mut self, child: HWND) -> HWND {
        self.children.push(child);
        child
    }

    fn disarm(mut self) -> HWND {
        self.children.clear();
        self.parent.take().expect("guard parent")
    }
}

impl Drop for WindowCreateGuard {
    fn drop(&mut self) {
        unsafe {
            for h in self.children.drain(..) {
                if !h.0.is_null() && IsWindow(Some(h)).as_bool() {
                    let _ = DestroyWindow(h);
                }
            }
            if let Some(p) = self.parent.take() {
                if !p.0.is_null() && IsWindow(Some(p)).as_bool() {
                    let _ = DestroyWindow(p);
                }
            }
        }
    }
}

// MARK: Find bar state & worker messages

#[derive(Clone, Copy)]
struct FindControls {
    mode: HWND,
    find_edit: HWND,
    replace_edit: HWND,
    case_btn: HWND,
    word_btn: HWND,
    regex_btn: HWND,
    count_label: HWND,
    prev_btn: HWND,
    next_btn: HWND,
    close_btn: HWND,
    replace_btn: HWND,
    replace_all_btn: HWND,
    in_selection: HWND,
}

impl FindControls {
    fn ui_font_targets(&self) -> [HWND; 10] {
        [
            self.mode,
            self.find_edit,
            self.replace_edit,
            self.count_label,
            self.prev_btn,
            self.next_btn,
            self.close_btn,
            self.replace_btn,
            self.replace_all_btn,
            self.in_selection,
        ]
    }

    fn toggle_font_targets(&self) -> [HWND; 3] {
        [self.case_btn, self.word_btn, self.regex_btn]
    }

    /// Every control with the theme it takes in dark mode (`darkmode::apply_control`).
    fn themed_parts(&self) -> [(HWND, darkmode::Part); 12] {
        use darkmode::Part::{Button, Edit};
        [
            (self.mode, Button),
            (self.find_edit, Edit),
            (self.replace_edit, Edit),
            (self.case_btn, Button),
            (self.word_btn, Button),
            (self.regex_btn, Button),
            (self.prev_btn, Button),
            (self.next_btn, Button),
            (self.close_btn, Button),
            (self.replace_btn, Button),
            (self.replace_all_btn, Button),
            (self.in_selection, Button),
        ]
    }
}

/// The mode button's name (its accessible name and tooltip; the chevron is drawn).
const MODE_SHOW_REPLACE: &str = "置換を表示";
const MODE_HIDE_REPLACE: &str = "置換を隠す";

fn mode_name(shows_replace: bool) -> &'static str {
    if shows_replace { MODE_HIDE_REPLACE } else { MODE_SHOW_REPLACE }
}

/// Names the mode button after what it does now (and redraws its chevron).
fn set_mode_name(fb: HWND, shows_replace: bool) {
    let Some((mode, tt)) = with_state(fb, |s: &mut FindBarState| (s.controls.mode, s.tooltip)) else {
        return;
    };
    let name = mode_name(shows_replace);
    set_window_text(mode, name);
    if !tt.is_invalid() {
        chrome::set_tooltip_text(tt, fb, mode, name);
    }
}

fn apply_control_themes(c: &FindControls) {
    for (h, part) in c.themed_parts() {
        darkmode::apply_control(h, part);
    }
}

struct FindAllMsg {
    doc_id: u64,
    req_id: u64,
    generation: u64,
    key: FindKey,
    select: bool,
    result: std::result::Result<(TextSnapshot, FindAllResult), String>,
}

struct FindStepMsg {
    doc_id: u64,
    req_id: u64,
    generation: u64,
    key: FindKey,
    result: std::result::Result<(TextSnapshot, Option<Range<usize>>), String>,
}

enum ReplaceAllOutcome {
    NotFound,
    NoChange { count: usize },
    Replaced { table: PieceTable, count: usize },
}

struct ReplaceAllMsg {
    doc_id: u64,
    req_id: u64,
    generation: u64,
    key: FindKey,
    caret: usize,
    outcome: std::result::Result<ReplaceAllOutcome, String>,
}

struct FindBarState {
    frame: HWND,
    view: HWND,
    /// Names of the icon and toggle buttons (`chrome::create_tooltip`; may be invalid).
    tooltip: HWND,
    alive: Arc<AtomicBool>,
    controls: FindControls,
    dpi: u32,
    fonts: BarFonts,
    brushes: BarBrushes,
    visible: bool,
    shows_replace: bool,
    syncing: bool,
    suppress_next_text_change: bool,
    count_is_error: bool,
    status_text: String,

    origin_offset: usize,
    snapshot: Option<(TextSnapshot, u64)>,
    regex: Option<Arc<Regex>>,
    compiled_for: Option<(String, SearchOptions)>,
    regex_error: Option<String>,
    /// Document generation and search criteria for which `View::find_matches`, `total`, and
    /// `truncated` are valid.
    matches_key: Option<(u64, FindKey)>,
    total: usize,
    truncated: bool,

    find_req_id: u64,
    find_cancel: Option<CancelToken>,
    find_rx: Option<Receiver<FindAllMsg>>,
    find_running: bool,
    find_running_key: Option<(u64, FindKey)>,

    step_req_id: u64,
    step_cancel: Option<CancelToken>,
    step_rx: Option<Receiver<FindStepMsg>>,
    step_running: bool,

    replace_req_id: u64,
    replace_cancel: Option<CancelToken>,
    replace_rx: Option<Receiver<ReplaceAllMsg>>,
    replace_running: bool,
}

impl Drop for FindBarState {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        if let Some(c) = self.find_cancel.take() {
            c.cancel();
        }
        if let Some(c) = self.step_cancel.take() {
            c.cancel();
        }
        if let Some(c) = self.replace_cancel.take() {
            c.cancel();
        }
        self.find_rx = None;
        self.step_rx = None;
        self.replace_rx = None;
        self.fonts.destroy();
        self.brushes.destroy();
    }
}

impl FindBarState {
    fn compile_for(&mut self, query: &str, options: SearchOptions) -> Option<Arc<Regex>> {
        self.regex = None;
        self.regex_error = None;
        self.compiled_for = Some((query.to_string(), options));
        if query.is_empty() {
            return None;
        }
        match Regex::new(query, options) {
            Ok(r) => {
                let arc = Arc::new(r);
                self.regex = Some(Arc::clone(&arc));
                Some(arc)
            }
            Err(e) => {
                self.regex_error = Some(e.message);
                None
            }
        }
    }

    fn current_regex(&mut self, query: &str, options: SearchOptions) -> Option<Arc<Regex>> {
        if let Some((ref q, o)) = self.compiled_for {
            if q == query && o == options {
                return self.regex.as_ref().map(Arc::clone);
            }
        }
        self.compile_for(query, options)
    }
}

// MARK: Registration and creation

pub fn register() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let bar_wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(bar_wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: BAR_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&bar_wc) == 0 {
            return Err(Error::from_thread());
        }

        let goto_wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(goto_wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: crate::util::app_icon(),
            lpszClassName: GOTO_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&goto_wc) == 0 {
            return Err(Error::from_thread());
        }
        Ok(())
    }
}

pub fn create(parent_frame: HWND, view_hwnd: HWND) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            BAR_CLASS,
            w!(""),
            WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            0,
            0,
            100,
            FIND_ROW_H_DIP,
            Some(parent_frame),
            None,
            Some(instance.into()),
            None,
        )?;
        let mut guard = WindowCreateGuard::new(hwnd);
        let dpi = GetDpiForWindow(hwnd).max(96);
        let fonts = BarFonts::create(dpi);
        let font_handles = fonts.handles();
        let brushes = BarBrushes::create(settings::active_colors());
        let controls = create_bar_children(hwnd, instance.into(), &mut guard)?;
        set_state(
            hwnd,
            FindBarState {
                frame: parent_frame,
                view: view_hwnd,
                tooltip: HWND::default(),
                alive: Arc::new(AtomicBool::new(true)),
                controls,
                dpi,
                fonts,
                brushes,
                visible: false,
                shows_replace: false,
                syncing: false,
                suppress_next_text_change: false,
                count_is_error: false,
                status_text: String::new(),
                origin_offset: 0,
                snapshot: None,
                regex: None,
                compiled_for: None,
                regex_error: None,
                matches_key: None,
                total: 0,
                truncated: false,
                find_req_id: 0,
                find_cancel: None,
                find_rx: None,
                find_running: false,
                find_running_key: None,
                step_req_id: 0,
                step_cancel: None,
                step_rx: None,
                step_running: false,
                replace_req_id: 0,
                replace_cancel: None,
                replace_rx: None,
                replace_running: false,
            },
        );
        let hwnd = guard.disarm();
        apply_bar_fonts(controls, font_handles);
        set_cue_banner(controls.find_edit, "検索");
        set_cue_banner(controls.replace_edit, "置換後の文字列（正規表現では $1, \\n など）");
        layout_bar_children(hwnd);
        apply_control_themes(&controls);
        if let Some(tt) = chrome::create_tooltip(hwnd) {
            for b in [controls.mode, controls.case_btn, controls.word_btn, controls.regex_btn, controls.prev_btn, controls.next_btn, controls.close_btn] {
                chrome::add_tooltip(tt, hwnd, b, &get_window_text(b));
            }
            with_state(hwnd, |s: &mut FindBarState| s.tooltip = tt);
        }
        Ok(hwnd)
    }
}

unsafe fn create_bar_children(
    parent: HWND,
    instance: HINSTANCE,
    guard: &mut WindowCreateGuard,
) -> Result<FindControls> {
    let edit_style = WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_TABSTOP;
    let toggle_style = WINDOW_STYLE((BS_AUTOCHECKBOX | BS_PUSHLIKE) as u32) | WS_TABSTOP;
    let check_style = WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP;
    let btn_style = WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP;
    let static_style = WINDOW_STYLE(
        SS_LEFT_STYLE | SS_NOPREFIX_STYLE | SS_CENTERIMAGE_STYLE | SS_ENDELLIPSIS_STYLE,
    );

    // Tab order: find_edit -> replace_edit (when visible) -> Aa -> W -> .* -> prev -> next ->
    // replace -> replace_all -> in_selection -> close -> mode toggle.
    let find_edit = guard.push_child(create_ctrl(
        parent,
        instance,
        "EDIT",
        "",
        edit_style,
        WINDOW_EX_STYLE::default(),
        ID_FIND_EDIT,
    )?);
    let replace_edit = guard.push_child(create_ctrl_hidden(
        parent,
        instance,
        "EDIT",
        "",
        edit_style,
        WINDOW_EX_STYLE::default(),
        ID_REPLACE_EDIT,
    )?);
    let case_btn = guard.push_child(create_ctrl(
        parent,
        instance,
        "BUTTON",
        "大文字と小文字を区別",
        toggle_style,
        WINDOW_EX_STYLE::default(),
        ID_CASE,
    )?);
    let word_btn = guard.push_child(create_ctrl(
        parent,
        instance,
        "BUTTON",
        "単語単位",
        toggle_style,
        WINDOW_EX_STYLE::default(),
        ID_WORD,
    )?);
    let regex_btn = guard.push_child(create_ctrl(
        parent,
        instance,
        "BUTTON",
        "正規表現",
        toggle_style,
        WINDOW_EX_STYLE::default(),
        ID_REGEX,
    )?);
    let count_label = guard.push_child(create_ctrl(
        parent,
        instance,
        "STATIC",
        "",
        static_style,
        WINDOW_EX_STYLE::default(),
        ID_COUNT,
    )?);
    let prev_btn = guard.push_child(create_ctrl(
        parent,
        instance,
        "BUTTON",
        "前を検索 (Shift+F3)",
        btn_style,
        WINDOW_EX_STYLE::default(),
        ID_PREV,
    )?);
    let next_btn = guard.push_child(create_ctrl(
        parent,
        instance,
        "BUTTON",
        "次を検索 (F3)",
        btn_style,
        WINDOW_EX_STYLE::default(),
        ID_NEXT,
    )?);
    let replace_btn = guard.push_child(create_ctrl_hidden(
        parent,
        instance,
        "BUTTON",
        "置換",
        btn_style,
        WINDOW_EX_STYLE::default(),
        ID_REPLACE_ONE,
    )?);
    let replace_all_btn = guard.push_child(create_ctrl_hidden(
        parent,
        instance,
        "BUTTON",
        "すべて置換",
        btn_style,
        WINDOW_EX_STYLE::default(),
        ID_REPLACE_ALL,
    )?);
    let in_selection = guard.push_child(create_ctrl_hidden(
        parent,
        instance,
        "BUTTON",
        "選択範囲内",
        check_style,
        WINDOW_EX_STYLE::default(),
        ID_IN_SELECTION,
    )?);
    let close_btn = guard.push_child(create_ctrl(
        parent,
        instance,
        "BUTTON",
        "閉じる (Esc)",
        btn_style,
        WINDOW_EX_STYLE::default(),
        ID_CLOSE,
    )?);
    let mode = guard.push_child(create_ctrl(
        parent,
        instance,
        "BUTTON",
        MODE_SHOW_REPLACE,
        btn_style,
        WINDOW_EX_STYLE::default(),
        ID_MODE,
    )?);

    Ok(FindControls {
        mode,
        find_edit,
        replace_edit,
        case_btn,
        word_btn,
        regex_btn,
        count_label,
        prev_btn,
        next_btn,
        close_btn,
        replace_btn,
        replace_all_btn,
        in_selection,
    })
}

unsafe fn create_ctrl(
    parent: HWND,
    instance: HINSTANCE,
    class: &str,
    text: &str,
    style: WINDOW_STYLE,
    ex: WINDOW_EX_STYLE,
    id: u16,
) -> Result<HWND> {
    let cls = wide(class);
    let txt = wide(text);
    CreateWindowExW(
        ex,
        PCWSTR(cls.as_ptr()),
        PCWSTR(txt.as_ptr()),
        WS_CHILD | WS_VISIBLE | style,
        0,
        0,
        10,
        10,
        Some(parent),
        Some(HMENU(id as usize as *mut c_void)),
        Some(instance),
        None,
    )
}

unsafe fn create_ctrl_hidden(
    parent: HWND,
    instance: HINSTANCE,
    class: &str,
    text: &str,
    style: WINDOW_STYLE,
    ex: WINDOW_EX_STYLE,
    id: u16,
) -> Result<HWND> {
    let cls = wide(class);
    let txt = wide(text);
    CreateWindowExW(
        ex,
        PCWSTR(cls.as_ptr()),
        PCWSTR(txt.as_ptr()),
        WS_CHILD | style,
        0,
        0,
        10,
        10,
        Some(parent),
        Some(HMENU(id as usize as *mut c_void)),
        Some(instance),
        None,
    )
}

fn apply_bar_fonts(c: FindControls, (ui_font, toggle_font): (HFONT, HFONT)) {
    unsafe {
        for h in c.ui_font_targets() {
            SendMessageW(h, WM_SETFONT, Some(WPARAM(ui_font.0 as usize)), Some(LPARAM(1)));
        }
        for h in c.toggle_font_targets() {
            SendMessageW(h, WM_SETFONT, Some(WPARAM(toggle_font.0 as usize)), Some(LPARAM(1)));
        }
    }
}

fn set_cue_banner(edit: HWND, text: &str) {
    let w = wide(text);
    unsafe {
        // wParam = 1 shows the cue banner even while the edit has focus (until text is typed).
        SendMessageW(edit, EM_SETCUEBANNER_MSG, Some(WPARAM(1)), Some(LPARAM(w.as_ptr() as isize)));
    }
}

// MARK: Layout & theme

pub fn is_visible(fb: HWND) -> bool {
    with_state(fb, |s: &mut FindBarState| s.visible) == Some(true)
}

pub fn shows_replace(fb: HWND) -> bool {
    with_state(fb, |s: &mut FindBarState| s.shows_replace) == Some(true)
}

/// Desired pixel height of the find bar (0 when hidden).
pub fn height_px(fb: HWND) -> i32 {
    let Some((visible, shows_replace)) =
        with_state(fb, |s: &mut FindBarState| (s.visible, s.shows_replace))
    else {
        return 0;
    };
    if !visible {
        return 0;
    }
    let dpi = unsafe { GetDpiForWindow(fb) }.max(96);
    let dip = if shows_replace {
        FIND_ROW_H_DIP + REPLACE_ROW_H_DIP + 1
    } else {
        FIND_ROW_H_DIP + 1
    };
    scale_px(dip, dpi)
}

pub fn apply_theme(fb: HWND) {
    let colors = settings::active_colors();
    let updated = with_state(fb, |s: &mut FindBarState| {
        s.brushes.destroy();
        s.brushes = BarBrushes::create(colors);
        s.controls
    });
    if let Some(c) = updated {
        apply_control_themes(&c);
        unsafe {
            let _ = InvalidateRect(Some(fb), None, true);
            for h in c.ui_font_targets() {
                let _ = InvalidateRect(Some(h), None, true);
            }
            for h in c.toggle_font_targets() {
                let _ = InvalidateRect(Some(h), None, true);
            }
        }
    }
    apply_theme_goto(colors);
}

fn apply_ctrl_rect(hwnd: HWND, placement: Option<CtrlRect>) {
    unsafe {
        match placement {
            Some(r) => {
                let _ = MoveWindow(hwnd, r.x, r.y, r.w, r.h, true);
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            None => {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }
}

fn layout_bar_children(fb: HWND) {
    let Some((c, dpi, shows_replace)) =
        with_state(fb, |s: &mut FindBarState| (s.controls, s.dpi, s.shows_replace))
    else {
        return;
    };
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(fb, &mut rc);
    }
    let w = (rc.right - rc.left).max(0);
    let layout = compute_findbar_layout(w, dpi, shows_replace);
    apply_ctrl_rect(c.mode, layout.mode);
    apply_ctrl_rect(c.find_edit, layout.find_edit.map(|r| field_inner(r, dpi, true)));
    apply_ctrl_rect(c.case_btn, layout.case_btn);
    apply_ctrl_rect(c.word_btn, layout.word_btn);
    apply_ctrl_rect(c.regex_btn, layout.regex_btn);
    apply_ctrl_rect(c.count_label, layout.count_label);
    apply_ctrl_rect(c.prev_btn, layout.prev_btn);
    apply_ctrl_rect(c.next_btn, layout.next_btn);
    apply_ctrl_rect(c.close_btn, layout.close_btn);
    apply_ctrl_rect(c.replace_edit, layout.replace_edit.map(|r| field_inner(r, dpi, false)));
    apply_ctrl_rect(c.replace_btn, layout.replace_btn);
    apply_ctrl_rect(c.replace_all_btn, layout.replace_all_btn);
    apply_ctrl_rect(c.in_selection, layout.in_selection);
    // The field frames are painted by the bar.
    unsafe {
        let _ = InvalidateRect(Some(fb), None, false);
    }
}

/// Where the borderless EDIT goes inside a field drawn by [`paint_bar`]: after the search icon
/// (find field), vertically centered.
fn field_inner(field: CtrlRect, dpi: u32, with_icon: bool) -> CtrlRect {
    let left = scale_px(if with_icon { FIELD_ICON_W_DIP } else { 8 }, dpi);
    let right = scale_px(6, dpi);
    let h = scale_px(18, dpi).min(field.h);
    CtrlRect { x: field.x + left, y: field.y + (field.h - h) / 2, w: (field.w - left - right).max(0), h }
}

/// Width of the search icon at the left of the find field.
const FIELD_ICON_W_DIP: i32 = 26;

/// Paints the bar: background, the bottom separator, and the frames of the visible text fields.
fn paint_bar(fb: HWND, hdc: HDC) {
    let Some((c, dpi, shows_replace, palette, gdi)) = with_state(fb, |s: &mut FindBarState| {
        (s.controls, s.dpi, s.shows_replace, s.brushes.chrome, (s.brushes.bar_bg, s.brushes.edit_bg, s.brushes.border))
    }) else {
        return;
    };
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(fb, &mut rc);
    }
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    let layout = compute_findbar_layout(w, dpi, shows_replace);
    let focus = unsafe { GetFocus() };
    let painted = chrome::paint(hdc, &rc, dpi, |cv| {
        cv.fill(chrome::rect_f(0.0, 0.0, w as f32, h as f32), palette.bg);
        cv.fill(chrome::rect_f(0.0, (h - 1) as f32, w as f32, h as f32), palette.separator);
        for (field, edit, icon) in [(layout.find_edit, c.find_edit, true), (layout.replace_edit, c.replace_edit, false)] {
            let Some(r) = field else { continue };
            let fr = chrome::rect_f(r.x as f32, r.y as f32, r.right() as f32, (r.y + r.h) as f32);
            chrome::draw_field(cv, fr, focus == edit, &palette);
            if icon {
                let ir = chrome::rect_f(fr.left, fr.top, fr.left + cv.px(FIELD_ICON_W_DIP as f32), fr.bottom);
                cv.icon(ir, chrome::glyph::SEARCH, 12.0, palette.muted);
            }
        }
    });
    if painted != chrome::Painted::Yes {
        // Without Direct2D: flat GDI fills, so the fields can still be seen.
        let (bar_bg, edit_bg, border) = gdi;
        unsafe {
            FillRect(hdc, &rc, bar_bg);
            FillRect(hdc, &RECT { top: rc.bottom - 1, ..rc }, border);
            for r in [layout.find_edit, layout.replace_edit].into_iter().flatten() {
                let fr = RECT { left: r.x, top: r.y, right: r.right(), bottom: r.y + r.h };
                FillRect(hdc, &fr, edit_bg);
                FrameRect(hdc, &fr, border);
            }
            if painted == chrome::Painted::Retry {
                let _ = InvalidateRect(Some(fb), None, false);
            }
        }
    }
}

/// How the bar draws one of its buttons (in high contrast too, with the system colors), or `None`
/// for the 選択範囲内 check box, which is left to the system and `darkmode`.
fn button_look(fb: HWND, button: HWND) -> Option<(chrome::Look<'static>, chrome::Palette, u32)> {
    use chrome::{glyph, Look};
    let (c, palette, dpi, shows_replace) =
        with_state(fb, |s: &mut FindBarState| (s.controls, s.brushes.chrome, s.dpi, s.shows_replace))?;
    let look = match button {
        b if b == c.mode => Look::Icon(if shows_replace { glyph::CHEVRON_DOWN } else { glyph::CHEVRON_RIGHT }),
        b if b == c.prev_btn => Look::Icon(glyph::CHEVRON_UP),
        b if b == c.next_btn => Look::Icon(glyph::CHEVRON_DOWN),
        b if b == c.close_btn => Look::Icon(glyph::CLOSE),
        b if b == c.case_btn => Look::Toggle("Aa"),
        b if b == c.word_btn => Look::Toggle("W"),
        b if b == c.regex_btn => Look::Toggle(".*"),
        b if b == c.replace_btn || b == c.replace_all_btn => Look::Push,
        _ => return None,
    };
    Some((look, palette, dpi))
}

// MARK: Public frame-level operations

pub fn show_for_frame(frame_hwnd: HWND, replace: bool) {
    if let Some(fb) = frame::findbar_of(frame_hwnd) {
        show(fb, replace);
    }
}

pub fn hide_for_frame(frame_hwnd: HWND) {
    if let Some(fb) = frame::findbar_of(frame_hwnd) {
        hide(fb);
    }
}

/// Closes the find bar if it is currently visible (used when Esc in the editor has nothing else
/// to cancel).
pub fn hide_if_visible_for_view(view_hwnd: HWND) -> bool {
    let Ok(frame_hwnd) = (unsafe { GetParent(view_hwnd) }) else {
        return false;
    };
    let Some(fb) = frame::findbar_of(frame_hwnd) else {
        return false;
    };
    if is_visible(fb) {
        hide(fb);
        true
    } else {
        false
    }
}

pub fn find_next_for_frame(frame_hwnd: HWND, backwards: bool) -> bool {
    frame::findbar_of(frame_hwnd).is_some_and(|fb| find_next(fb, backwards))
}

pub fn replace_one_for_frame(frame_hwnd: HWND) -> bool {
    frame::findbar_of(frame_hwnd).is_some_and(replace_one)
}

pub fn replace_all_for_frame(frame_hwnd: HWND) -> bool {
    frame::findbar_of(frame_hwnd).is_some_and(replace_all)
}

pub fn use_selection_for_frame(frame_hwnd: HWND) {
    if let Some(fb) = frame::findbar_of(frame_hwnd) {
        use_selection(fb);
    }
}

pub fn on_text_changed(fb: HWND) {
    let schedule = with_state(fb, |s: &mut FindBarState| {
        s.snapshot = None;
        s.matches_key = None;
        if let Some(c) = s.step_cancel.take() {
            c.cancel();
        }
        s.step_rx = None;
        s.step_running = false;
        if s.suppress_next_text_change {
            s.suppress_next_text_change = false;
            return false;
        }
        s.visible
    }) == Some(true);

    if schedule && !shared_query().is_empty() {
        unsafe {
            let _ = SetTimer(Some(fb), TIMER_DEBOUNCE_TEXT, TEXT_DEBOUNCE_MS, None);
        }
    }
}

// MARK: Core find / replace logic

pub fn show(fb: HWND, replace: bool) {
    let Some((frame_hwnd, view_hwnd, controls)) =
        with_state(fb, |s: &mut FindBarState| (s.frame, s.view, s.controls))
    else {
        return;
    };

    // Seed query from a short single-line selection (matching FindBar.swift).
    let (seed, origin) = view::with_view(view_hwnd, |v| {
        let sel = v.model.selections().last().copied().unwrap_or(Selection::caret(0));
        let text = if sel.is_empty() {
            String::new()
        } else {
            v.model.table().string_in(sel.range())
        };
        (text, sel.range().start)
    })
    .unwrap_or_default();

    let regex_mode = SHARED.with(|s| s.borrow().options.regex);
    if let Some(q) = seed_query_from_selection(&seed, regex_mode) {
        SHARED.with(|s| s.borrow_mut().query = q);
    }

    let shows_rep = with_state(fb, |s: &mut FindBarState| {
        let keep_replace = s.shows_replace && s.visible;
        s.shows_replace = replace || keep_replace;
        s.visible = true;
        s.origin_offset = origin;
        s.shows_replace
    })
    .unwrap_or(replace);

    set_mode_name(fb, shows_rep);
    sync_ui(fb);
    frame::relayout(frame_hwnd);
    layout_bar_children(fb);

    unsafe {
        let _ = SetFocus(Some(controls.find_edit));
        SendMessageW(controls.find_edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
    }
    recompute(fb, false);
}

pub fn hide(fb: HWND) {
    if is_visible(fb) { remember(); }
    unsafe {
        let _ = KillTimer(Some(fb), TIMER_DEBOUNCE_QUERY);
        let _ = KillTimer(Some(fb), TIMER_DEBOUNCE_TEXT);
    }
    let Some((frame_hwnd, view_hwnd)) = with_state(fb, |s: &mut FindBarState| {
        if let Some(c) = s.find_cancel.take() {
            c.cancel();
        }
        s.find_rx = None;
        s.find_running = false;
        s.find_running_key = None;
        if let Some(c) = s.step_cancel.take() {
            c.cancel();
        }
        s.step_rx = None;
        s.step_running = false;
        s.matches_key = None;
        s.visible = false;
        (s.frame, s.view)
    }) else {
        return;
    };
    view::with_view(view_hwnd, |v| v.clear_find_matches());
    frame::relayout(frame_hwnd);
    unsafe {
        let _ = SetFocus(Some(view_hwnd));
    }
}

fn toggle_replace_mode(fb: HWND) {
    let Some((frame_hwnd, shows_rep)) = with_state(fb, |s: &mut FindBarState| {
        s.shows_replace = !s.shows_replace;
        (s.frame, s.shows_replace)
    }) else {
        return;
    };
    set_mode_name(fb, shows_rep);
    frame::relayout(frame_hwnd);
    layout_bar_children(fb);
}

/// Copies `SharedFindState` into the bar's Win32 controls without re-triggering `EN_CHANGE`.
pub fn sync_ui(fb: HWND) {
    let shared = shared_state();
    let Some(c) = with_state(fb, |s: &mut FindBarState| {
        s.syncing = true;
        s.controls
    }) else {
        return;
    };
    if get_window_text(c.find_edit) != shared.query {
        set_window_text(c.find_edit, &shared.query);
    }
    if get_window_text(c.replace_edit) != shared.replacement {
        set_window_text(c.replace_edit, &shared.replacement);
    }
    set_checked(c.case_btn, shared.options.case_sensitive);
    set_checked(c.word_btn, shared.options.whole_word);
    set_checked(c.regex_btn, shared.options.regex);
    set_checked(c.in_selection, shared.in_selection);
    with_state(fb, |s: &mut FindBarState| {
        s.syncing = false;
    });
}

fn on_find_edit_changed(fb: HWND) {
    let Some((syncing, edit)) =
        with_state(fb, |s: &mut FindBarState| (s.syncing, s.controls.find_edit))
    else {
        return;
    };
    if syncing {
        return;
    }
    let query = get_window_text(edit);
    SHARED.with(|s| s.borrow_mut().query = query);
    with_state(fb, |s: &mut FindBarState| {
        // Cancel any in-flight search for the previous query so stale results never overwrite.
        if let Some(c) = s.find_cancel.take() {
            c.cancel();
        }
        s.find_rx = None;
        s.find_running = false;
        s.find_running_key = None;
        if let Some(c) = s.step_cancel.take() {
            c.cancel();
        }
        s.step_rx = None;
        s.step_running = false;
    });
    unsafe {
        let _ = KillTimer(Some(fb), TIMER_DEBOUNCE_QUERY);
        let _ = SetTimer(Some(fb), TIMER_DEBOUNCE_QUERY, QUERY_DEBOUNCE_MS, None);
    }
}

fn on_replace_edit_changed(fb: HWND) {
    let Some((syncing, edit)) =
        with_state(fb, |s: &mut FindBarState| (s.syncing, s.controls.replace_edit))
    else {
        return;
    };
    if syncing {
        return;
    }
    let replacement = get_window_text(edit);
    SHARED.with(|s| s.borrow_mut().replacement = replacement);
}

fn on_options_changed(fb: HWND) {
    let Some(c) = with_state(fb, |s: &mut FindBarState| s.controls) else {
        return;
    };
    let case_sensitive = is_checked(c.case_btn);
    let whole_word = is_checked(c.word_btn);
    let regex = is_checked(c.regex_btn);
    let in_selection = is_checked(c.in_selection);
    SHARED.with(|s| {
        let mut st = s.borrow_mut();
        st.options.case_sensitive = case_sensitive;
        st.options.whole_word = whole_word;
        st.options.regex = regex;
        st.in_selection = in_selection;
    });
    with_state(fb, |s: &mut FindBarState| {
        if let Some(c) = s.step_cancel.take() {
            c.cancel();
        }
        s.step_rx = None;
        s.step_running = false;
    });
    recompute(fb, false);
}

pub fn use_selection(fb: HWND) {
    let Some((view_hwnd, visible)) =
        with_state(fb, |s: &mut FindBarState| (s.view, s.visible))
    else {
        return;
    };
    let text = view::with_view(view_hwnd, |v| {
        let sel = v.model.selections().last().copied().unwrap_or(Selection::caret(0));
        if sel.is_empty() {
            String::new()
        } else {
            v.model.table().string_in(sel.range())
        }
    })
    .unwrap_or_default();

    let regex_mode = SHARED.with(|s| s.borrow().options.regex);
    let Some(q) = query_from_use_selection(&text, regex_mode) else {
        return;
    };
    SHARED.with(|s| s.borrow_mut().query = q);
    sync_ui(fb);
    if visible {
        recompute(fb, false);
    }
}

/// Syncs UI controls from `SharedFindState` and triggers a background `find_all` recompute.
pub fn sync_from_shared_and_recompute(fb: HWND, select: bool) {
    sync_ui(fb);
    recompute(fb, select);
}

enum RecomputePlan {
    Clear {
        view: HWND,
        count_label: HWND,
        status: String,
    },
    Spawn {
        view: HWND,
        count_label: HWND,
        alive: Arc<AtomicBool>,
        req_id: u64,
        key: FindKey,
        regex: Arc<Regex>,
        cancel: CancelToken,
        cached_snap: Option<(TextSnapshot, u64)>,
        tx: mpsc::Sender<FindAllMsg>,
    },
}

/// Runs `find_all` on a worker thread and updates match highlights and the counter.
pub fn recompute(fb: HWND, select: bool) {
    unsafe {
        let _ = KillTimer(Some(fb), TIMER_DEBOUNCE_QUERY);
        let _ = KillTimer(Some(fb), TIMER_DEBOUNCE_TEXT);
    }
    let shared = shared_state();
    let key = FindKey::new(shared.query.clone(), shared.options);
    let plan = with_state(fb, |s: &mut FindBarState| {
        if let Some(c) = s.find_cancel.take() {
            c.cancel();
        }
        s.find_rx = None;
        s.find_running = false;
        s.find_running_key = None;
        s.matches_key = None;

        let compiled = s.compile_for(&shared.query, shared.options);
        let Some(regex) = compiled else {
            s.total = 0;
            s.truncated = false;
            if let Some(err) = s.regex_error.as_deref() {
                s.count_is_error = true;
                s.status_text = format_find_error(err);
            } else {
                s.count_is_error = false;
                s.status_text.clear();
            }
            return RecomputePlan::Clear {
                view: s.view,
                count_label: s.controls.count_label,
                status: s.status_text.clone(),
            };
        };

        s.find_req_id = s.find_req_id.wrapping_add(1);
        let req_id = s.find_req_id;
        let cancel = CancelToken::new();
        let (tx, rx) = mpsc::channel();
        s.find_cancel = Some(cancel.clone());
        s.find_rx = Some(rx);
        s.find_running = true;
        s.count_is_error = false;
        s.status_text = "検索中…".to_string();

        RecomputePlan::Spawn {
            view: s.view,
            count_label: s.controls.count_label,
            alive: Arc::clone(&s.alive),
            req_id,
            key: key.clone(),
            regex,
            cancel,
            cached_snap: s.snapshot.clone(),
            tx,
        }
    });

    match plan {
        Some(RecomputePlan::Clear { view, count_label, status }) => {
            view::with_view(view, |v| v.clear_find_matches());
            set_status_control(count_label, &status);
        }
        Some(RecomputePlan::Spawn {
            view,
            count_label,
            alive,
            req_id,
            key,
            regex,
            cancel,
            cached_snap,
            tx,
        }) => {
            let Some((doc_id, table, gen)) = view::with_view(view, |v| {
                v.clear_find_matches();
                (v.doc_id, v.model.table().clone(), v.model.generation())
            }) else {
                with_state(fb, |s: &mut FindBarState| {
                    if s.find_req_id == req_id {
                        s.find_running = false;
                        s.find_cancel = None;
                        s.find_rx = None;
                        s.find_running_key = None;
                    }
                });
                return;
            };
            with_state(fb, |s: &mut FindBarState| {
                if s.find_req_id == req_id {
                    s.find_running_key = Some((gen, key.clone()));
                }
            });
            set_status_control(count_label, "検索中…");
            let cached = cached_snap.and_then(|(snap, g)| (g == gen).then_some(snap));
            let fb_raw = fb.0 as usize;
            std::thread::spawn(move || {
                let result = match cached.map_or_else(|| TextSnapshot::new(&table), Ok) {
                    Ok(snap) => {
                        let res = core_search::find_all(
                            &regex,
                            &snap,
                            None,
                            FIND_ALL_LIMIT,
                            Some(&cancel),
                        );
                        Ok((snap, res))
                    }
                    Err(e) => Err(e.to_string()),
                };
                let _ = tx.send(FindAllMsg {
                    doc_id,
                    req_id,
                    generation: gen,
                    key,
                    select,
                    result,
                });
                if alive.load(Ordering::Acquire) {
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(fb_raw as *mut c_void)),
                            WM_APP_FINDBAR_FIND_DONE,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            });
        }
        None => {}
    }
}

fn drain_find_result(fb: HWND) {
    let popped = with_state(fb, |s: &mut FindBarState| {
        let rx = s.find_rx.as_ref()?;
        let mut latest = None;
        while let Ok(msg) = rx.try_recv() {
            latest = Some(msg);
        }
        let msg = latest?;
        let cancelled = s.find_cancel.as_ref().is_some_and(CancelToken::is_cancelled);
        if msg.req_id != s.find_req_id {
            return None;
        }
        s.find_running = false;
        s.find_cancel = None;
        s.find_rx = None;
        s.find_running_key = None;
        if cancelled {
            return None;
        }
        Some((s.view, s.controls.count_label, s.origin_offset, msg))
    })
    .flatten();

    let Some((view_hwnd, count_label, origin_offset, msg)) = popped else {
        return;
    };

    // Discard results whose search query/options no longer match the current search criteria.
    if msg.key != current_find_key() {
        return;
    }

    let current = view::with_view(view_hwnd, |v| {
        let sel = v.model.selections().last().copied().unwrap_or(Selection::caret(0));
        (v.doc_id, v.model.generation(), sel, v.current_find_match.clone())
    });
    let Some((doc_id, cur_gen, cur_sel, cur_match)) = current else {
        return;
    };
    if doc_id != msg.doc_id || cur_gen != msg.generation {
        return;
    }

    match msg.result {
        Err(err) => {
            let status = format_find_error(&err);
            with_state(fb, |s: &mut FindBarState| {
                s.matches_key = None;
                s.total = 0;
                s.truncated = false;
                s.count_is_error = true;
                s.status_text = status.clone();
            });
            set_status_control(count_label, &status);
        }
        Ok((snap, res)) => {
            let total = res.total;
            let truncated = total > res.ranges.len();
            let in_selection = SHARED.with(|s| s.borrow().in_selection);
            let auto_pick = if msg.select && !in_selection && !res.ranges.is_empty() {
                res.ranges
                    .iter()
                    .find(|r| r.start >= origin_offset)
                    .or_else(|| res.ranges.first())
                    .cloned()
            } else {
                None
            };
            let current_idx = if auto_pick.is_none()
                && (!cur_sel.is_empty() || cur_match.as_ref() == Some(&cur_sel.range()))
            {
                match_index_in_ranges(&res.ranges, &cur_sel.range())
            } else {
                None
            };
            let (status, is_err) = if let Some(err) = res.error {
                (format_find_error(&err), true)
            } else {
                (format_find_count(current_idx, total), false)
            };

            with_state(fb, |s: &mut FindBarState| {
                s.snapshot = Some((snap, msg.generation));
                s.matches_key = if is_err {
                    None
                } else {
                    Some((msg.generation, msg.key.clone()))
                };
                s.total = total;
                s.truncated = truncated;
                s.count_is_error = is_err;
                s.status_text = status.clone();
            });
            view::with_view(view_hwnd, |v| {
                if v.model.generation() == msg.generation {
                    v.set_find_matches(res.ranges, msg.generation);
                }
            });
            if let Some(first) = auto_pick {
                select_match(fb, first, msg.generation, &msg.key);
            } else {
                set_status_control(count_label, &status);
            }
        }
    }
}

fn select_match(fb: HWND, range: Range<usize>, expected_gen: u64, expected_key: &FindKey) {
    let Some((view_hwnd, count_label, total, matches_valid)) =
        with_state(fb, |s: &mut FindBarState| {
            let valid = s
                .matches_key
                .as_ref()
                .is_some_and(|(g, k)| *g == expected_gen && k == expected_key);
            (s.view, s.controls.count_label, s.total, valid)
        })
    else {
        return;
    };
    let idx = view::with_view(view_hwnd, |v| {
        if v.model.generation() != expected_gen {
            return None;
        }
        v.select_find_match(range, matches_valid)
    })
    .flatten();
    if let Some(i) = idx {
        if matches_valid && total > 0 {
            let status = format_find_count(Some(i), total);
            with_state(fb, |s: &mut FindBarState| {
                s.count_is_error = false;
                s.status_text = status.clone();
            });
            set_status_control(count_label, &status);
        }
    }
}

fn ensure_snapshot(fb: HWND, table: &PieceTable, gen: u64) -> std::io::Result<TextSnapshot> {
    if let Some(snap) = with_state(fb, |s: &mut FindBarState| {
        s.snapshot.as_ref().and_then(|(sn, g)| (*g == gen).then(|| sn.clone()))
    })
    .flatten()
    {
        return Ok(snap);
    }
    let snap = TextSnapshot::new(table)?;
    with_state(fb, |s: &mut FindBarState| {
        s.snapshot = Some((snap.clone(), gen));
    });
    Ok(snap)
}

/// Runs a single next/previous search step against `snap` (supporting cancellation and
/// advancing from a zero-width match to a non-empty match at the same offset).
fn search_step_on_snapshot(
    regex: &Arc<Regex>,
    snap: &TextSnapshot,
    sel: Selection,
    current: Option<&Range<usize>>,
    backwards: bool,
    cancel: Option<&CancelToken>,
) -> std::result::Result<Option<Range<usize>>, String> {
    let mut m = regex.matcher();
    let hit = if backwards {
        core_search::find_previous_cancelable(&mut m, snap, sel.range().start, true, cancel)
    } else {
        let sr = sel.range();
        // When currently parked on a zero-width match (e.g. `(?=a)|a` at 0..0), check for a
        // non-empty match at the same offset before advancing to the next character.
        let same_offset_non_empty = if sel.is_empty() && current == Some(&sr) {
            m.find_at(snap.as_bytes(), sr.start, Some(sr.start), true).map(|x| x.range())
        } else {
            None
        };
        if same_offset_non_empty.is_some() {
            same_offset_non_empty
        } else if m.last_error().is_some() {
            None
        } else {
            let from = forward_search_start(snap.as_bytes(), sel, current);
            core_search::find_next_cancelable(&mut m, snap, from, true, cancel)
        }
    };
    if let Some(err) = m.last_error() {
        return Err(err.to_string());
    }
    Ok(hit)
}

pub fn find_next(fb: HWND, backwards: bool) -> bool {
    remember();
    let shared = shared_state();
    let key = FindKey::new(shared.query.clone(), shared.options);
    let visible = is_visible(fb);
    if visible {
        sync_ui(fb);
    }

    let prep = with_state(fb, |s: &mut FindBarState| {
        let regex = s.current_regex(&shared.query, shared.options);
        let err = s.regex_error.clone();
        if regex.is_none() {
            if let Some(ref e) = err {
                s.count_is_error = true;
                s.status_text = format_find_error(e);
            }
        }
        (
            s.view,
            s.controls.count_label,
            s.truncated,
            s.matches_key.clone(),
            s.find_running_key.clone(),
            regex,
            err,
        )
    });
    let Some((view_hwnd, count_label, truncated, matches_key, find_running_key, regex_opt, err_opt)) =
        prep
    else {
        return false;
    };
    let Some(regex) = regex_opt else {
        if let Some(e) = err_opt {
            set_status_control(count_label, &format_find_error(&e));
        }
        beep();
        return false;
    };

    if ime::has_comp(view_hwnd) {
        ime::complete_composition(view_hwnd);
    }

    // Try fast O(log n) lookup in the already-collected match ranges if both document generation
    // AND search criteria (query + options) match.
    enum Lookup {
        Hit { range: Range<usize>, gen: u64 },
        KnownEmpty,
        Scan {
            doc_id: u64,
            table: PieceTable,
            gen: u64,
            sel: Selection,
            current: Option<Range<usize>>,
        },
    }
    let Some(lookup) = view::with_view(view_hwnd, |v| {
        let sel = v.model.selections().last().copied().unwrap_or(Selection::caret(0));
        let gen = v.model.generation();
        let cache_valid = matches_key.as_ref().is_some_and(|(g, k)| *g == gen && *k == key)
            && v.find_generation == Some(gen)
            && !truncated;
        if cache_valid {
            if v.find_matches.is_empty() {
                return Lookup::KnownEmpty;
            }
            if let Some(found) =
                find_next_in_ranges(&v.find_matches, sel, v.current_find_match.as_ref(), backwards)
            {
                return Lookup::Hit { range: found, gen };
            }
        }
        Lookup::Scan {
            doc_id: v.doc_id,
            table: v.model.table().clone(),
            gen,
            sel,
            current: v.current_find_match.clone(),
        }
    }) else {
        return false;
    };

    match lookup {
        Lookup::Hit { range, gen } => {
            select_match(fb, range, gen, &key);
            true
        }
        Lookup::KnownEmpty => {
            let msg = format_find_count(None, 0);
            with_state(fb, |s: &mut FindBarState| {
                s.count_is_error = false;
                s.status_text = msg.clone();
            });
            set_status_control(count_label, &msg);
            beep();
            false
        }
        Lookup::Scan { doc_id, table, gen, sel, current } => {
            let needs_recompute = visible
                && matches_key.as_ref().is_none_or(|(g, k)| *g != gen || *k != key)
                && find_running_key.as_ref().is_none_or(|(g, k)| *g != gen || *k != key);

            // Large documents: never materialize a snapshot or scan on the UI thread; run on a
            // background worker and jump when the result arrives.
            if table.len() > SYNC_FIND_THRESHOLD {
                if needs_recompute {
                    recompute(fb, false);
                }
                let spawn = with_state(fb, |s: &mut FindBarState| {
                    if let Some(c) = s.step_cancel.take() {
                        c.cancel();
                    }
                    s.step_req_id = s.step_req_id.wrapping_add(1);
                    let req_id = s.step_req_id;
                    let cancel = CancelToken::new();
                    let (tx, rx) = mpsc::channel();
                    s.step_cancel = Some(cancel.clone());
                    s.step_rx = Some(rx);
                    s.step_running = true;
                    let show_searching = visible && !s.find_running;
                    if show_searching {
                        s.count_is_error = false;
                        s.status_text = "検索中…".to_string();
                    }
                    (
                        Arc::clone(&s.alive),
                        req_id,
                        cancel,
                        s.snapshot.clone(),
                        tx,
                        show_searching,
                    )
                });
                let Some((alive, req_id, cancel, cached_snap, tx, show_searching)) = spawn else {
                    return false;
                };
                if show_searching {
                    set_status_control(count_label, "検索中…");
                }
                let cached = cached_snap.and_then(|(snap, g)| (g == gen).then_some(snap));
                let fb_raw = fb.0 as usize;
                std::thread::spawn(move || {
                    let result = (|| -> std::result::Result<(TextSnapshot, Option<Range<usize>>), String> {
                        if cancel.is_cancelled() {
                            return Err(String::new());
                        }
                        let snap = match cached {
                            Some(s) => s,
                            None => TextSnapshot::new(&table).map_err(|e| e.to_string())?,
                        };
                        let hit = search_step_on_snapshot(
                            &regex,
                            &snap,
                            sel,
                            current.as_ref(),
                            backwards,
                            Some(&cancel),
                        )?;
                        Ok((snap, hit))
                    })();
                    let _ = tx.send(FindStepMsg {
                        doc_id,
                        req_id,
                        generation: gen,
                        key,
                        result,
                    });
                    if alive.load(Ordering::Acquire) {
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(fb_raw as *mut c_void)),
                                WM_APP_FINDBAR_STEP_DONE,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                });
                return true;
            }

            // Small documents: run synchronously for instant navigation.
            let snap = match ensure_snapshot(fb, &table, gen) {
                Ok(s) => s,
                Err(e) => {
                    let msg = format_find_error(&e.to_string());
                    with_state(fb, |s: &mut FindBarState| {
                        s.count_is_error = true;
                        s.status_text = msg.clone();
                    });
                    set_status_control(count_label, &msg);
                    beep();
                    return false;
                }
            };
            let hit = match search_step_on_snapshot(
                &regex,
                &snap,
                sel,
                current.as_ref(),
                backwards,
                None,
            ) {
                Ok(h) => h,
                Err(err) => {
                    let msg = format_find_error(&err);
                    with_state(fb, |s: &mut FindBarState| {
                        s.count_is_error = true;
                        s.status_text = msg.clone();
                    });
                    set_status_control(count_label, &msg);
                    beep();
                    return false;
                }
            };
            if let Some(range) = hit {
                if needs_recompute {
                    // Start background find_all for the new criteria before selecting so
                    // `select_match` keeps `current_find_match` and cancels any stale debounce.
                    recompute(fb, false);
                }
                select_match(fb, range, gen, &key);
                true
            } else {
                if needs_recompute {
                    unsafe {
                        let _ = KillTimer(Some(fb), TIMER_DEBOUNCE_QUERY);
                    }
                    view::with_view(view_hwnd, |v| v.clear_find_matches());
                    with_state(fb, |s: &mut FindBarState| {
                        if let Some(c) = s.find_cancel.take() {
                            c.cancel();
                        }
                        s.find_rx = None;
                        s.find_running = false;
                        s.find_running_key = None;
                        s.matches_key = Some((gen, key.clone()));
                        s.total = 0;
                        s.truncated = false;
                    });
                }
                let msg = format_find_count(None, 0);
                with_state(fb, |s: &mut FindBarState| {
                    s.count_is_error = false;
                    s.status_text = msg.clone();
                });
                set_status_control(count_label, &msg);
                beep();
                false
            }
        }
    }
}

fn drain_step_result(fb: HWND) {
    let popped = with_state(fb, |s: &mut FindBarState| {
        let rx = s.step_rx.as_ref()?;
        let mut latest = None;
        while let Ok(msg) = rx.try_recv() {
            latest = Some(msg);
        }
        let msg = latest?;
        let cancelled = s.step_cancel.as_ref().is_some_and(CancelToken::is_cancelled);
        if msg.req_id != s.step_req_id {
            return None;
        }
        s.step_running = false;
        s.step_cancel = None;
        s.step_rx = None;
        if cancelled {
            return None;
        }
        Some((s.view, s.controls.count_label, msg))
    })
    .flatten();

    let Some((view_hwnd, count_label, msg)) = popped else {
        return;
    };

    if msg.key != current_find_key() {
        return;
    }

    let current = view::with_view(view_hwnd, |v| (v.doc_id, v.model.generation()));
    let Some((doc_id, cur_gen)) = current else {
        return;
    };
    if doc_id != msg.doc_id || cur_gen != msg.generation {
        return;
    }

    match msg.result {
        Err(err) => {
            if err.is_empty() {
                return;
            }
            let status = format_find_error(&err);
            with_state(fb, |s: &mut FindBarState| {
                s.count_is_error = true;
                s.status_text = status.clone();
            });
            set_status_control(count_label, &status);
            beep();
        }
        Ok((snap, Some(range))) => {
            with_state(fb, |s: &mut FindBarState| {
                s.snapshot = Some((snap, msg.generation));
            });
            select_match(fb, range, msg.generation, &msg.key);
        }
        Ok((snap, None)) => {
            let status = format_find_count(None, 0);
            with_state(fb, |s: &mut FindBarState| {
                s.snapshot = Some((snap, msg.generation));
                s.count_is_error = false;
                s.status_text = status.clone();
            });
            set_status_control(count_label, &status);
            beep();
        }
    }
}

pub fn replace_one(fb: HWND) -> bool {
    if with_state(fb, |s: &mut FindBarState| s.view).is_some_and(view::is_read_only) {
        beep();
        return false;
    }
    remember();
    let shared = shared_state();
    if is_visible(fb) {
        sync_ui(fb);
    }

    let prep = with_state(fb, |s: &mut FindBarState| {
        let regex = s.current_regex(&shared.query, shared.options);
        let err = s.regex_error.clone();
        if regex.is_none() {
            if let Some(ref e) = err {
                s.count_is_error = true;
                s.status_text = format_find_error(e);
            }
        }
        (s.view, s.controls.count_label, regex, err)
    });
    let Some((view_hwnd, count_label, regex_opt, err_opt)) = prep else {
        return false;
    };
    let Some(regex) = regex_opt else {
        if let Some(e) = err_opt {
            set_status_control(count_label, &format_find_error(&e));
        }
        beep();
        return false;
    };

    if ime::has_comp(view_hwnd) {
        ime::complete_composition(view_hwnd);
    }

    let Some((table, gen, sel)) = view::with_view(view_hwnd, |v| {
        let sel = v.model.selections().last().copied().unwrap_or(Selection::caret(0));
        (v.model.table().clone(), v.model.generation(), sel)
    }) else {
        return false;
    };

    let snap = match ensure_snapshot(fb, &table, gen) {
        Ok(s) => s,
        Err(e) => {
            let msg = format_find_error(&e.to_string());
            with_state(fb, |s: &mut FindBarState| {
                s.count_is_error = true;
                s.status_text = msg.clone();
            });
            set_status_control(count_label, &msg);
            beep();
            return false;
        }
    };

    let mut replaced = false;
    let sr = sel.range();
    let mut m = regex.matcher();
    if let Some(found) = m.find_exact(snap.as_bytes(), sr.clone()) {
        let template = ReplacementTemplate::new(&shared.replacement, shared.options.regex);
        let bytes = template.expand(&found, snap.as_bytes(), regex.group_names());
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let empty_to_empty = sr.is_empty() && text.is_empty();
        let applied = view::with_view(view_hwnd, |v| {
            if v.extra.read_only || v.model.generation() != gen {
                return false;
            }
            v.rect = None;
            // Keep `current_find_match` only for empty->empty so `find_next` advances past it.
            v.current_find_match = if empty_to_empty { Some(sr.clone()) } else { None };
            let r = v.model.apply(&[TextEdit::new(sr, text)], EditKind::Other);
            v.after_change(r.change);
            true
        }) == Some(true);
        if applied {
            with_state(fb, |s: &mut FindBarState| {
                s.snapshot = None;
                s.matches_key = None;
            });
            replaced = true;
        }
    }

    let _ = find_next(fb, false);
    replaced
}

pub fn replace_all(fb: HWND) -> bool {
    if with_state(fb, |s: &mut FindBarState| s.view).is_some_and(view::is_read_only) {
        beep();
        return false;
    }
    remember();
    unsafe {
        let _ = KillTimer(Some(fb), TIMER_DEBOUNCE_QUERY);
        let _ = KillTimer(Some(fb), TIMER_DEBOUNCE_TEXT);
    }
    let shared = shared_state();
    let key = FindKey::new(shared.query.clone(), shared.options);
    if is_visible(fb) {
        sync_ui(fb);
    }

    let prep = with_state(fb, |s: &mut FindBarState| {
        if let Some(c) = s.find_cancel.take() {
            c.cancel();
        }
        s.find_rx = None;
        s.find_running = false;
        s.find_running_key = None;
        if let Some(c) = s.step_cancel.take() {
            c.cancel();
        }
        s.step_rx = None;
        s.step_running = false;
        let regex = s.current_regex(&shared.query, shared.options);
        let err = s.regex_error.clone();
        if regex.is_none() {
            if let Some(ref e) = err {
                s.count_is_error = true;
                s.status_text = format_find_error(e);
            }
            return Err((s.controls.count_label, err));
        }
        let regex = regex.unwrap();
        if let Some(c) = s.replace_cancel.take() {
            c.cancel();
        }
        s.replace_req_id = s.replace_req_id.wrapping_add(1);
        let req_id = s.replace_req_id;
        let cancel = CancelToken::new();
        let (tx, rx) = mpsc::channel();
        s.replace_cancel = Some(cancel.clone());
        s.replace_rx = Some(rx);
        s.replace_running = true;
        s.count_is_error = false;
        s.status_text = "置換中…".to_string();
        Ok((
            s.view,
            s.controls.count_label,
            s.controls.replace_all_btn,
            Arc::clone(&s.alive),
            req_id,
            regex,
            cancel,
            s.snapshot.clone(),
            tx,
        ))
    });

    let (view_hwnd, count_label, rep_all_btn, alive, req_id, regex, cancel, cached_snap, tx) =
        match prep {
            Some(Ok(v)) => v,
            Some(Err((count_label, err))) => {
                if let Some(e) = err {
                    set_status_control(count_label, &format_find_error(&e));
                }
                beep();
                return false;
            }
            None => return false,
        };

    if ime::has_comp(view_hwnd) {
        ime::complete_composition(view_hwnd);
    }

    let Some((doc_id, table, gen, scope, caret)) = view::with_view(view_hwnd, |v| {
        let sel = v.model.selections().last().copied().unwrap_or(Selection::caret(0));
        let scope = shared.in_selection.then(|| sel.range());
        (v.doc_id, v.model.table().clone(), v.model.generation(), scope, sel.head)
    }) else {
        with_state(fb, |s: &mut FindBarState| {
            s.replace_running = false;
            s.replace_cancel = None;
            s.replace_rx = None;
        });
        return false;
    };

    unsafe {
        let _ = EnableWindow(rep_all_btn, false);
    }
    set_status_control(count_label, "置換中…");

    let template = ReplacementTemplate::new(&shared.replacement, shared.options.regex);
    let cached = cached_snap.and_then(|(snap, g)| (g == gen).then_some(snap));
    let fb_raw = fb.0 as usize;

    std::thread::spawn(move || {
        let outcome = (|| -> std::result::Result<ReplaceAllOutcome, String> {
            let snap = match cached {
                Some(s) => s,
                None => TextSnapshot::new(&table).map_err(|e| e.to_string())?,
            };
            let res = core_search::replace_all(
                &regex,
                &template,
                &snap,
                scope,
                Some(&cancel),
                |_| {},
            )
            .map_err(|e| e.to_string())?;
            match res {
                None => Ok(ReplaceAllOutcome::NotFound),
                Some(r) if !r.changed => Ok(ReplaceAllOutcome::NoChange { count: r.count }),
                Some(r) => {
                    let new_table = PieceTable::from_buffer(Arc::new(r.buffer));
                    Ok(ReplaceAllOutcome::Replaced { table: new_table, count: r.count })
                }
            }
        })();
        let _ = tx.send(ReplaceAllMsg {
            doc_id,
            req_id,
            generation: gen,
            key,
            caret,
            outcome,
        });
        if alive.load(Ordering::Acquire) {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(fb_raw as *mut c_void)),
                    WM_APP_FINDBAR_REPLACE_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    });
    true
}

fn drain_replace_result(fb: HWND) {
    let popped = with_state(fb, |s: &mut FindBarState| {
        let rx = s.replace_rx.as_ref()?;
        let mut latest = None;
        while let Ok(msg) = rx.try_recv() {
            latest = Some(msg);
        }
        let msg = latest?;
        let cancelled = s.replace_cancel.as_ref().is_some_and(CancelToken::is_cancelled);
        if msg.req_id != s.replace_req_id {
            return None;
        }
        s.replace_running = false;
        s.replace_cancel = None;
        s.replace_rx = None;
        Some((s.view, s.controls.count_label, s.controls.replace_all_btn, s.visible, cancelled, msg))
    })
    .flatten();

    let Some((view_hwnd, count_label, rep_all_btn, visible, cancelled, msg)) = popped else {
        return;
    };

    unsafe {
        let _ = EnableWindow(rep_all_btn, true);
    }
    if cancelled {
        return;
    }

    let cur_key = current_find_key();
    let query_changed = cur_key != msg.key;

    match msg.outcome {
        Err(e) => {
            if !query_changed {
                let status = format_find_error(&e);
                with_state(fb, |s: &mut FindBarState| {
                    s.count_is_error = true;
                    s.status_text = status.clone();
                });
                set_status_control(count_label, &status);
            }
        }
        Ok(ReplaceAllOutcome::NotFound) => {
            if !query_changed {
                let status = format_find_count(None, 0);
                with_state(fb, |s: &mut FindBarState| {
                    s.count_is_error = false;
                    s.status_text = status.clone();
                });
                set_status_control(count_label, &status);
                beep();
            }
        }
        Ok(ReplaceAllOutcome::NoChange { count }) => {
            // Replacement produced byte-identical content: do not dirty the document or push an
            // undo entry.
            let still_valid = view::with_view(view_hwnd, |v| {
                v.doc_id == msg.doc_id && v.model.generation() == msg.generation && v.comp.is_none()
            }) == Some(true);
            if !query_changed {
                let status = if still_valid {
                    format_replace_count(count)
                } else {
                    "編集されたため中止しました".to_string()
                };
                with_state(fb, |s: &mut FindBarState| {
                    s.count_is_error = false;
                    s.status_text = status.clone();
                });
                set_status_control(count_label, &status);
            }
        }
        Ok(ReplaceAllOutcome::Replaced { table: new_table, count }) => {
            // Suppress the debounced text-change recompute triggered by this replace_all; if the
            // user changed the query while replace_all was running, we recompute explicitly below.
            with_state(fb, |s: &mut FindBarState| {
                s.suppress_next_text_change = true;
            });
            let applied = view::with_view(view_hwnd, |v| {
                if v.extra.read_only || v.doc_id != msg.doc_id
                    || v.model.generation() != msg.generation
                    || v.comp.is_some()
                {
                    return false;
                }
                v.rect = None;
                v.clear_find_matches();
                let new_caret = clamp_to_char_boundary(&new_table, msg.caret);
                let change = v.model.replace_all(new_table, vec![Selection::caret(new_caret)]);
                v.after_change(Some(change));
                true
            }) == Some(true);

            if applied {
                with_state(fb, |s: &mut FindBarState| {
                    if let Some(c) = s.step_cancel.take() {
                        c.cancel();
                    }
                    s.step_rx = None;
                    s.step_running = false;
                    s.matches_key = None;
                    s.snapshot = None;
                    s.total = 0;
                    s.truncated = false;
                });
                if query_changed && visible && !cur_key.query.is_empty() {
                    // User entered a new query while Replace All was running: re-search the
                    // post-replace document with the new query instead of wiping its results.
                    recompute(fb, false);
                } else {
                    unsafe {
                        let _ = KillTimer(Some(fb), TIMER_DEBOUNCE_QUERY);
                        let _ = KillTimer(Some(fb), TIMER_DEBOUNCE_TEXT);
                    }
                    let status = format_replace_count(count);
                    with_state(fb, |s: &mut FindBarState| {
                        // Cancel any in-flight search started for the pre-replace query.
                        if let Some(c) = s.find_cancel.take() {
                            c.cancel();
                        }
                        s.find_rx = None;
                        s.find_running = false;
                        s.find_running_key = None;
                        s.count_is_error = false;
                        s.status_text = status.clone();
                    });
                    set_status_control(count_label, &status);
                }
            } else {
                with_state(fb, |s: &mut FindBarState| {
                    s.suppress_next_text_change = false;
                });
                if !query_changed {
                    let status = "編集されたため中止しました".to_string();
                    with_state(fb, |s: &mut FindBarState| {
                        s.count_is_error = false;
                        s.status_text = status.clone();
                    });
                    set_status_control(count_label, &status);
                }
            }
        }
    }
}

/// Drains completed background find/step/replace results (also used by selftest).
pub fn drain_events(fb: HWND) {
    drain_find_result(fb);
    drain_step_result(fb);
    drain_replace_result(fb);
}

pub fn is_busy(fb: HWND) -> bool {
    with_state(fb, |s: &mut FindBarState| s.find_running || s.step_running || s.replace_running)
        == Some(true)
}

pub fn is_step_busy(fb: HWND) -> bool {
    with_state(fb, |s: &mut FindBarState| s.step_running) == Some(true)
}

pub fn status_text(fb: HWND) -> String {
    with_state(fb, |s: &mut FindBarState| s.status_text.clone()).unwrap_or_default()
}

pub fn status_is_error(fb: HWND) -> bool {
    with_state(fb, |s: &mut FindBarState| s.count_is_error) == Some(true)
}

pub fn edit_texts(fb: HWND) -> (String, String) {
    let Some(c) = with_state(fb, |s: &mut FindBarState| s.controls) else {
        return (String::new(), String::new());
    };
    (get_window_text(c.find_edit), get_window_text(c.replace_edit))
}

/// Programmatically updates the find edit box (fires `EN_CHANGE`, used by selftest).
pub fn set_find_edit_text(fb: HWND, text: &str) {
    if let Some(edit) = with_state(fb, |s: &mut FindBarState| s.controls.find_edit) {
        set_window_text(edit, text);
    }
}

/// Helper for selftest: exercises the Return / Shift+Return dispatch on the replace edit box.
pub fn press_return_in_replace_edit(fb: HWND, shift: bool) -> bool {
    let Some(replace_edit) = with_state(fb, |s: &mut FindBarState| s.controls.replace_edit) else {
        return false;
    };
    handle_findbar_return(fb, replace_edit, shift)
}

/// Helper for selftest: resizes the find bar to `width_dip` (scaled by its current DPI) and
/// returns its client width plus the client-coordinate rects of all visible row-1 and row-2
/// controls.
pub fn inspect_layout_at_dip(fb: HWND, width_dip: i32) -> Option<(i32, Vec<RECT>, Vec<RECT>)> {
    let c = with_state(fb, |s: &mut FindBarState| s.controls)?;
    let dpi = unsafe { GetDpiForWindow(fb).max(96) };
    let width_px = scale_px(width_dip, dpi);
    let h = height_px(fb).max(scale_px(FIND_ROW_H_DIP + 1, dpi));
    unsafe {
        let _ = MoveWindow(fb, 0, 0, width_px, h, true);
    }
    layout_bar_children(fb);
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(fb, &mut client);
    }
    let collect = |handles: &[HWND]| -> Vec<RECT> {
        let mut out = Vec::new();
        for &ctrl in handles {
            unsafe {
                if !IsWindowVisible(ctrl).as_bool() {
                    continue;
                }
                let mut r = RECT::default();
                let _ = GetWindowRect(ctrl, &mut r);
                let mut pts = [POINT { x: r.left, y: r.top }, POINT { x: r.right, y: r.bottom }];
                let _ = MapWindowPoints(None, Some(fb), &mut pts);
                out.push(RECT { left: pts[0].x, top: pts[0].y, right: pts[1].x, bottom: pts[1].y });
            }
        }
        out
    };
    let row1 = collect(&[
        c.mode,
        c.find_edit,
        c.case_btn,
        c.word_btn,
        c.regex_btn,
        c.count_label,
        c.prev_btn,
        c.next_btn,
        c.close_btn,
    ]);
    let row2 = collect(&[c.replace_edit, c.replace_btn, c.replace_all_btn, c.in_selection]);
    Some((client.right - client.left, row1, row2))
}

// MARK: Go To Line dialog

struct GoToDialog {
    csv_column: bool,
    owner_frame: HWND,
    owner_view: HWND,
    prompt: HWND,
    edit: HWND,
    ok_btn: HWND,
    cancel_btn: HWND,
    dpi: u32,
    font: OwnedFont,
    brushes: BarBrushes,
}

/// Computes the Go To Line outer window size from its desired client area using
/// `AdjustWindowRectExForDpi` so the buttons never clip regardless of titlebar/border metrics.
fn goto_window_size(dpi: u32) -> (i32, i32) {
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let ex_style = WS_EX_DLGMODALFRAME;
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: scale_px(GOTO_CLIENT_W_DIP, dpi),
        bottom: scale_px(GOTO_CLIENT_H_DIP, dpi),
    };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut rc, style, false, ex_style, dpi);
    }
    ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1))
}

/// Opens the Go To Line popup dialog owned by `frame_hwnd`.
pub fn open_goto(frame_hwnd: HWND) {
    open_number_dialog(frame_hwnd, false)
}

pub fn open_csv_column(frame_hwnd: HWND) {
    open_number_dialog(frame_hwnd, true)
}

fn open_number_dialog(frame_hwnd: HWND, csv_column: bool) {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else {
        return;
    };
    if view::is_loading(view_hwnd) {
        return;
    }

    // Close any existing Go To dialog first.
    let existing = GOTO_HWND.with(|h| h.get());
    if !existing.0.is_null() && unsafe { IsWindow(Some(existing)).as_bool() } {
        unsafe {
            let _ = DestroyWindow(existing);
        }
    }

    let Some((line_count, cur_line)) = view::with_view(view_hwnd, |v| {
        let t = v.model.table();
        let line = t.line_at(v.head().min(t.len())) + 1;
        (t.line_count(), line)
    }) else {
        return;
    };

    if let Err(e) = create_goto_dialog(frame_hwnd, view_hwnd, line_count, cur_line, csv_column) {
        log(&format!("failed to open go-to-line dialog: {e}"));
    }
}

pub fn goto_hwnd() -> Option<HWND> {
    let h = GOTO_HWND.with(|g| g.get());
    if !h.0.is_null() && unsafe { IsWindow(Some(h)).as_bool() } {
        Some(h)
    } else {
        None
    }
}

pub fn close_goto_for_frame(frame_hwnd: HWND) {
    let Some(dlg) = goto_hwnd() else {
        return;
    };
    let owned = with_state(dlg, |s: &mut GoToDialog| s.owner_frame == frame_hwnd) == Some(true);
    if owned {
        unsafe {
            let _ = DestroyWindow(dlg);
        }
    }
}

/// Parses `input` via `editor::goto::parse_line_column` and jumps `view_hwnd` to that location.
/// Returns `true` if `input` parsed to a valid target and the jump was performed.
pub fn go_to_line_input(view_hwnd: HWND, input: &str) -> bool {
    let Some(target) = parse_line_column(input) else {
        return false;
    };
    if ime::has_comp(view_hwnd) {
        ime::complete_composition(view_hwnd);
    }
    let moved = view::with_view(view_hwnd, |v| {
        v.go_to_target(target);
    })
    .is_some();
    if moved {
        unsafe {
            let _ = SetFocus(Some(view_hwnd));
        }
    }
    moved
}

/// Helper for selftest: writes `input` into the open Go To dialog and submits it.
pub fn submit_goto_text(input: &str) -> bool {
    let Some(dlg) = goto_hwnd() else {
        return false;
    };
    let Some(edit) = with_state(dlg, |s: &mut GoToDialog| s.edit) else {
        return false;
    };
    set_window_text(edit, input);
    submit_goto(dlg)
}

/// Helper for selftest: verifies that the Go To dialog's OK and Cancel buttons fit completely
/// inside its client area.
pub fn goto_buttons_fit_client() -> Option<bool> {
    let dlg = goto_hwnd()?;
    let (ok_btn, cancel_btn) = with_state(dlg, |s: &mut GoToDialog| (s.ok_btn, s.cancel_btn))?;
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(dlg, &mut client);
        for ctrl in [ok_btn, cancel_btn] {
            let mut r = RECT::default();
            let _ = GetWindowRect(ctrl, &mut r);
            let mut pts = [POINT { x: r.left, y: r.top }, POINT { x: r.right, y: r.bottom }];
            let _ = MapWindowPoints(None, Some(dlg), &mut pts);
            if pts[0].x < client.left
                || pts[0].y < client.top
                || pts[1].x > client.right
                || pts[1].y > client.bottom
            {
                return Some(false);
            }
        }
    }
    Some(true)
}

fn create_goto_dialog(
    owner_frame: HWND,
    owner_view: HWND,
    line_count: usize,
    cur_line: usize,
    csv_column: bool,
) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let dpi = GetDpiForWindow(owner_frame).max(96);
        let (w, h) = goto_window_size(dpi);
        let mut owner_rc = RECT::default();
        let _ = GetWindowRect(owner_frame, &mut owner_rc);
        let x = owner_rc.left + ((owner_rc.right - owner_rc.left) - w) / 2;
        let y = owner_rc.top + ((owner_rc.bottom - owner_rc.top) - h) / 3;

        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            GOTO_CLASS,
            if csv_column { w!("CSV の列を抽出") } else { w!("指定行へ移動") },
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            Some(owner_frame),
            None,
            Some(instance.into()),
            None,
        )?;
        let mut guard = WindowCreateGuard::new(hwnd);

        let colors = settings::active_colors();
        settings::apply_titlebar_dark_mode(hwnd, colors.is_dark);
        let brushes = BarBrushes::create(colors);
        let font = OwnedFont(make_font(
            -scale_px(13, dpi),
            FW_NORMAL.0 as i32,
            DEFAULT_PITCH.0 | FF_DONTCARE.0,
            "Yu Gothic UI",
        ));
        let font_handle = font.handle();

        // Two sentences on two lines, so the narrow dialog does not break a word.
        let prompt_text = if csv_column { "列番号を入力してください（先頭列は 1）。".into() } else { go_to_line_prompt(line_count).replacen("。「", "。\n「", 1) };
        let prompt = guard.push_child(create_ctrl(
            hwnd,
            instance.into(),
            "STATIC",
            &prompt_text,
            WINDOW_STYLE(SS_LEFT_STYLE | SS_NOPREFIX_STYLE),
            WINDOW_EX_STYLE::default(),
            0,
        )?);
        let edit = guard.push_child(create_ctrl(
            hwnd,
            instance.into(),
            "EDIT",
            "",
            WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_TABSTOP,
            WS_EX_CLIENTEDGE,
            ID_GOTO_EDIT,
        )?);
        let ok_btn = guard.push_child(create_ctrl(
            hwnd,
            instance.into(),
            "BUTTON",
            if csv_column { "抽出" } else { "移動" },
            WINDOW_STYLE(BS_DEFPUSHBUTTON as u32) | WS_TABSTOP,
            WINDOW_EX_STYLE::default(),
            ID_GOTO_OK,
        )?);
        let cancel_btn = guard.push_child(create_ctrl(
            hwnd,
            instance.into(),
            "BUTTON",
            "キャンセル",
            WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP,
            WINDOW_EX_STYLE::default(),
            ID_GOTO_CANCEL,
        )?);

        set_state(
            hwnd,
            GoToDialog {
                csv_column,
                owner_frame,
                owner_view,
                prompt,
                edit,
                ok_btn,
                cancel_btn,
                dpi,
                font,
                brushes,
            },
        );
        let hwnd = guard.disarm();
        GOTO_HWND.with(|g| g.set(hwnd));

        for ctrl in [prompt, edit, ok_btn, cancel_btn] {
            SendMessageW(ctrl, WM_SETFONT, Some(WPARAM(font_handle.0 as usize)), Some(LPARAM(1)));
        }
        set_cue_banner(edit, &if csv_column { 1 } else { cur_line }.to_string());
        layout_goto_children(hwnd);
        darkmode::apply_control(edit, darkmode::Part::Edit);
        darkmode::apply_control(ok_btn, darkmode::Part::Button);
        darkmode::apply_control(cancel_btn, darkmode::Part::Button);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(Some(edit));
        Ok(hwnd)
    }
}

fn layout_goto_children(dlg: HWND) {
    let Some((prompt, edit, ok_btn, cancel_btn, dpi)) = with_state(dlg, |s: &mut GoToDialog| {
        (s.prompt, s.edit, s.ok_btn, s.cancel_btn, s.dpi)
    }) else {
        return;
    };
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(dlg, &mut rc);
    }
    let w = (rc.right - rc.left).max(0);
    let h = (rc.bottom - rc.top).max(0);
    let s = |dip: i32| scale_px(dip, dpi);
    let pad = s(12);
    let gap = s(8);
    let prompt_h = s(40);
    let edit_h = s(24);
    let btn_w = s(78);
    let btn_h = s(26);

    unsafe {
        let _ = MoveWindow(prompt, pad, pad, (w - pad * 2).max(0), prompt_h, true);
        let edit_y = pad + prompt_h + s(4);
        let _ = MoveWindow(edit, pad, edit_y, (w - pad * 2).max(0), edit_h, true);
        let btn_y = (h - pad - btn_h).max(edit_y + edit_h + gap);
        let cancel_x = (w - pad - btn_w).max(pad);
        let ok_x = (cancel_x - gap - btn_w).max(pad);
        let _ = MoveWindow(ok_btn, ok_x, btn_y, btn_w, btn_h, true);
        let _ = MoveWindow(cancel_btn, cancel_x, btn_y, btn_w, btn_h, true);
    }
}

fn submit_goto(dlg: HWND) -> bool {
    let Some((edit, owner_view, frame_hwnd, csv_column)) =
        with_state(dlg, |s: &mut GoToDialog| (s.edit, s.owner_view, s.owner_frame, s.csv_column))
    else {
        return false;
    };
    let input = get_window_text(edit);
    if input.trim().is_empty() {
        close_goto(dlg);
        return false;
    }
    let done = if csv_column {
        if input.trim().parse::<usize>().is_ok_and(|n| n > 0) {
            crate::workspace::process(frame_hwnd, crate::commands::Command::CsvColumn, Some(input.trim().into()));
            true
        } else { false }
    } else { go_to_line_input(owner_view, &input) };
    if done {
        unsafe {
            let _ = DestroyWindow(dlg);
            if IsWindow(Some(owner_view)).as_bool() {
                let _ = SetFocus(Some(owner_view));
            }
        }
        true
    } else {
        beep();
        unsafe {
            let _ = SetFocus(Some(edit));
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        false
    }
}

fn close_goto(dlg: HWND) {
    let owner_view = with_state(dlg, |s: &mut GoToDialog| s.owner_view);
    unsafe {
        let _ = DestroyWindow(dlg);
        if let Some(v) = owner_view {
            if IsWindow(Some(v)).as_bool() {
                let _ = SetFocus(Some(v));
            }
        }
    }
}

fn apply_theme_goto(colors: ThemeColors) {
    let Some(dlg) = goto_hwnd() else {
        return;
    };
    let updated = with_state(dlg, |s: &mut GoToDialog| {
        s.brushes.destroy();
        s.brushes = BarBrushes::create(colors);
        (s.prompt, s.edit, s.ok_btn, s.cancel_btn, s.brushes.palette.is_dark)
    });
    if let Some((p, e, ok, cancel, is_dark)) = updated {
        settings::apply_titlebar_dark_mode(dlg, is_dark);
        darkmode::apply_control(e, darkmode::Part::Edit);
        darkmode::apply_control(ok, darkmode::Part::Button);
        darkmode::apply_control(cancel, darkmode::Part::Button);
        unsafe {
            let _ = InvalidateRect(Some(dlg), None, true);
            for h in [p, e, ok, cancel] {
                let _ = InvalidateRect(Some(h), None, true);
            }
        }
    }
}

// MARK: Message-loop dialog key routing (`app.rs`)

/// Handles Tab (`IsDialogMessageW`), Enter / Shift+Enter, Esc, and Ctrl+A for any find bar or
/// Go To Line dialog. Runs in `app.rs` after `translate_accelerator` so global accelerators
/// (Ctrl+F, Ctrl+H, F3, Shift+F3, Ctrl+G, Ctrl+S, ...) continue to work from the find bar.
pub fn handle_dialog_message(msg: &MSG) -> bool {
    if msg.hwnd.is_invalid() {
        return false;
    }
    // Never intercept IME composition keys or Alt menu mnemonics.
    if matches!(msg.message, WM_SYSKEYDOWN | WM_SYSKEYUP | WM_SYSCHAR) {
        return false;
    }
    if msg.message == WM_KEYDOWN && msg.wParam.0 as u16 == VK_PROCESSKEY.0 {
        return false;
    }

    // 1. Go To Line popup dialog.
    if let Some(dlg) = goto_hwnd() {
        unsafe {
            if msg.hwnd == dlg || IsChild(dlg, msg.hwnd).as_bool() {
                if msg.message == WM_KEYDOWN {
                    let vk = msg.wParam.0 as u16;
                    let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                    let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    let alt = GetKeyState(VK_MENU.0 as i32) < 0;
                    if let Some((edit, cancel_btn)) =
                        with_state(dlg, |s: &mut GoToDialog| (s.edit, s.cancel_btn))
                    {
                        if vk == VK_ESCAPE.0 {
                            close_goto(dlg);
                            return true;
                        }
                        if vk == VK_RETURN.0 {
                            if msg.hwnd == cancel_btn {
                                close_goto(dlg);
                            } else {
                                let _ = submit_goto(dlg);
                            }
                            return true;
                        }
                        if ctrl && !shift && !alt && vk == b'A' as u16 && msg.hwnd == edit {
                            SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                            return true;
                        }
                    }
                }
                return IsDialogMessageW(dlg, msg).as_bool();
            }
        }
    }

    // 2. Inline find bar inside a document frame.
    let Some(fb) = findbar_ancestor(msg.hwnd) else {
        return false;
    };
    unsafe {
        if msg.message == WM_KEYDOWN {
            let vk = msg.wParam.0 as u16;
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let alt = GetKeyState(VK_MENU.0 as i32) < 0;
            if let Some(c) = with_state(fb, |s: &mut FindBarState| s.controls) {
                if vk == VK_ESCAPE.0 {
                    hide(fb);
                    return true;
                }
                if vk == VK_RETURN.0 && handle_findbar_return(fb, msg.hwnd, shift) {
                    return true;
                }
                if ctrl
                    && !shift
                    && !alt
                    && vk == b'A' as u16
                    && (msg.hwnd == c.find_edit || msg.hwnd == c.replace_edit)
                {
                    SendMessageW(msg.hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                    return true;
                }
            }
        }
        IsDialogMessageW(fb, msg).as_bool()
    }
}

/// Dispatches Enter / Shift+Enter inside the find bar, matching Mac `FindBar.swift`:
/// in the replace field both Enter and Shift+Enter replace the current match; in the find field
/// Enter finds next and Shift+Enter finds previous.
fn handle_findbar_return(fb: HWND, target: HWND, shift: bool) -> bool {
    let Some(c) = with_state(fb, |s: &mut FindBarState| s.controls) else {
        return false;
    };
    let is_push_btn = target == c.mode
        || target == c.prev_btn
        || target == c.next_btn
        || target == c.close_btn
        || target == c.replace_btn
        || target == c.replace_all_btn;
    if is_push_btn {
        return false;
    }
    if target == c.replace_edit {
        let _ = replace_one(fb);
    } else {
        let _ = find_next(fb, shift);
    }
    true
}

fn findbar_ancestor(hwnd: HWND) -> Option<HWND> {
    if is_findbar_class(hwnd) {
        return Some(hwnd);
    }
    let parent = unsafe { GetParent(hwnd) }.ok()?;
    if is_findbar_class(parent) {
        Some(parent)
    } else {
        None
    }
}

fn is_findbar_class(hwnd: HWND) -> bool {
    let mut name = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut name) } as usize;
    String::from_utf16_lossy(&name[..n]) == "LightWriteFindBar"
}

// MARK: Window procedures

extern "system" fn bar_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NOTIFY if (*(lparam.0 as *const NMHDR)).code == NM_CUSTOMDRAW => {
                let nmcd = lparam.0 as *const NMCUSTOMDRAW;
                if let Some((look, palette, dpi)) = button_look(hwnd, (*nmcd).hdr.hwndFrom) {
                    return chrome::draw_button(nmcd, look, &palette, dpi);
                }
                // The check box text in dark mode (themes ignore `WM_CTLCOLORBTN`'s text color).
                match darkmode::custom_draw_button(nmcd) {
                    Some(r) => r,
                    None => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            WM_SIZE => {
                layout_bar_children(hwnd);
                LRESULT(0)
            }
            WM_DPICHANGED_AFTERPARENT => {
                let new_dpi = GetDpiForWindow(hwnd).max(96);
                let update = with_state(hwnd, |s: &mut FindBarState| {
                    s.dpi = new_dpi;
                    s.fonts.destroy();
                    s.fonts = BarFonts::create(new_dpi);
                    (s.controls, s.fonts.handles())
                });
                if let Some((c, font_handles)) = update {
                    apply_bar_fonts(c, font_handles);
                    layout_bar_children(hwnd);
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => {
                let info = with_state(hwnd, |s: &mut FindBarState| {
                    (s.brushes.bar_bg, s.brushes.border)
                });
                if let Some((bg, border)) = info {
                    let hdc = HDC(wparam.0 as *mut c_void);
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let _ = FillRect(hdc, &rc, bg);
                    if rc.bottom > rc.top {
                        let line = RECT {
                            left: rc.left,
                            top: rc.bottom - 1,
                            right: rc.right,
                            bottom: rc.bottom,
                        };
                        let _ = FillRect(hdc, &line, border);
                    }
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint_bar(hwnd, hdc);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_CTLCOLORSTATIC => {
                let ctrl = HWND(lparam.0 as *mut c_void);
                let info = with_state(hwnd, |s: &mut FindBarState| {
                    let fg = if ctrl == s.controls.count_label && s.count_is_error {
                        s.brushes.palette.error_fg
                    } else if ctrl == s.controls.count_label {
                        s.brushes.palette.muted
                    } else {
                        s.brushes.palette.fg
                    };
                    (fg, s.brushes.palette.bar_bg, s.brushes.bar_bg)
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
            WM_CTLCOLORBTN => {
                let info = with_state(hwnd, |s: &mut FindBarState| {
                    (s.brushes.palette.fg, s.brushes.palette.bar_bg, s.brushes.bar_bg)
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
            WM_CTLCOLOREDIT => {
                let info = with_state(hwnd, |s: &mut FindBarState| {
                    (s.brushes.palette.edit_fg, s.brushes.palette.edit_bg, s.brushes.edit_bg)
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
                if (code == EN_SETFOCUS || code == EN_KILLFOCUS) && matches!(id, ID_FIND_EDIT | ID_REPLACE_EDIT) {
                    // The field frame shows the focus.
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    return LRESULT(0);
                }
                if code == EN_CHANGE {
                    match id {
                        ID_FIND_EDIT => on_find_edit_changed(hwnd),
                        ID_REPLACE_EDIT => on_replace_edit_changed(hwnd),
                        _ => {}
                    }
                    return LRESULT(0);
                }
                if code == BN_CLICKED || code == 0 {
                    match id {
                        ID_MODE => toggle_replace_mode(hwnd),
                        ID_CASE | ID_WORD | ID_REGEX | ID_IN_SELECTION => on_options_changed(hwnd),
                        ID_PREV => {
                            let _ = find_next(hwnd, true);
                        }
                        ID_NEXT => {
                            let _ = find_next(hwnd, false);
                        }
                        ID_CLOSE => hide(hwnd),
                        ID_REPLACE_ONE => {
                            let _ = replace_one(hwnd);
                        }
                        ID_REPLACE_ALL => {
                            let _ = replace_all(hwnd);
                        }
                        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
                    }
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_TIMER if wparam.0 == TIMER_DEBOUNCE_QUERY => {
                let _ = KillTimer(Some(hwnd), TIMER_DEBOUNCE_QUERY);
                recompute(hwnd, true);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_DEBOUNCE_TEXT => {
                let _ = KillTimer(Some(hwnd), TIMER_DEBOUNCE_TEXT);
                if is_visible(hwnd) && !shared_query().is_empty() {
                    recompute(hwnd, false);
                }
                LRESULT(0)
            }
            WM_APP_FINDBAR_FIND_DONE => {
                drain_find_result(hwnd);
                LRESULT(0)
            }
            WM_APP_FINDBAR_STEP_DONE => {
                drain_step_result(hwnd);
                LRESULT(0)
            }
            WM_APP_FINDBAR_REPLACE_DONE => {
                drain_replace_result(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = KillTimer(Some(hwnd), TIMER_DEBOUNCE_QUERY);
                let _ = KillTimer(Some(hwnd), TIMER_DEBOUNCE_TEXT);
                with_state(hwnd, |s: &mut FindBarState| {
                    s.alive.store(false, Ordering::Release);
                    if let Some(c) = s.find_cancel.take() {
                        c.cancel();
                    }
                    if let Some(c) = s.step_cancel.take() {
                        c.cancel();
                    }
                    if let Some(c) = s.replace_cancel.take() {
                        c.cancel();
                    }
                    s.find_rx = None;
                    s.step_rx = None;
                    s.replace_rx = None;
                });
                LRESULT(0)
            }
            WM_NCDESTROY => {
                let _ = take_state::<FindBarState>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

extern "system" fn goto_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE => {
                layout_goto_children(hwnd);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let new_dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
                let r = &*(lparam.0 as *const RECT);
                let (w, h) = goto_window_size(new_dpi);
                let updated = with_state(hwnd, |s: &mut GoToDialog| {
                    s.dpi = new_dpi;
                    s.font.destroy();
                    s.font = OwnedFont(make_font(
                        -scale_px(13, new_dpi),
                        FW_NORMAL.0 as i32,
                        DEFAULT_PITCH.0 | FF_DONTCARE.0,
                        "Yu Gothic UI",
                    ));
                    ([s.prompt, s.edit, s.ok_btn, s.cancel_btn], s.font.handle())
                });
                if let Some((ctrls, font)) = updated {
                    for h in ctrls {
                        SendMessageW(h, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
                    }
                }
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                layout_goto_children(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => {
                if let Some(bg) = with_state(hwnd, |s: &mut GoToDialog| s.brushes.bar_bg) {
                    let hdc = HDC(wparam.0 as *mut c_void);
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let _ = FillRect(hdc, &rc, bg);
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let info = with_state(hwnd, |s: &mut GoToDialog| {
                    (s.brushes.palette.fg, s.brushes.palette.bar_bg, s.brushes.bar_bg)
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
            WM_CTLCOLOREDIT => {
                let info = with_state(hwnd, |s: &mut GoToDialog| {
                    (s.brushes.palette.edit_fg, s.brushes.palette.edit_bg, s.brushes.edit_bg)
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
                if code == BN_CLICKED || code == 0 {
                    match id {
                        ID_GOTO_OK => {
                            let _ = submit_goto(hwnd);
                            return LRESULT(0);
                        }
                        ID_GOTO_CANCEL => {
                            close_goto(hwnd);
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CLOSE => {
                close_goto(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                GOTO_HWND.with(|g| {
                    if g.get() == hwnd {
                        g.set(HWND::default());
                    }
                });
                LRESULT(0)
            }
            WM_NCDESTROY => {
                let _ = take_state::<GoToDialog>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// MARK: Small Win32 helpers

fn set_status_control(hwnd: HWND, text: &str) {
    set_window_text(hwnd, text);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

fn set_window_text(hwnd: HWND, text: &str) {
    let w = wide(text);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}

fn get_window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(hwnd, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

fn is_checked(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None).0 as u32 == BST_CHECKED.0 }
}

fn set_checked(hwnd: HWND, on: bool) {
    let state = if on { BST_CHECKED.0 } else { BST_UNCHECKED.0 };
    unsafe {
        SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(state as usize)), None);
    }
}

fn scale_px(dip: i32, dpi: u32) -> i32 {
    ((dip as f32) * (dpi as f32) / 96.0).round() as i32
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

fn d2d_to_colorref(c: D2D1_COLOR_F) -> COLORREF {
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    rgb(ch(c.r), ch(c.g), ch(c.b))
}

unsafe fn make_font(height: i32, weight: i32, pitch_and_family: u8, face: &str) -> HFONT {
    let mut lf = LOGFONTW {
        lfHeight: height,
        lfWeight: weight,
        lfCharSet: DEFAULT_CHARSET,
        lfOutPrecision: OUT_DEFAULT_PRECIS,
        lfClipPrecision: CLIP_DEFAULT_PRECIS,
        lfQuality: CLEARTYPE_QUALITY,
        lfPitchAndFamily: pitch_and_family,
        ..Default::default()
    };
    let units: Vec<u16> = face.encode_utf16().collect();
    let n = units.len().min(lf.lfFaceName.len() - 1);
    lf.lfFaceName[..n].copy_from_slice(&units[..n]);
    CreateFontIndirectW(&lf)
}
