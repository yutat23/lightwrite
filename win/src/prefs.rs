//! Settings dialog (`LightWritePrefs`, left navigation list with standard Win32 controls),
//! `%APPDATA%\LightWrite` directory watcher for live `settings.json` reloads, and `View`
//! settings helpers (docs/WINDOWS-PORT.md stage 4h, matching Mac `SettingsView.swift` / `Settings.swift`).
//!
//! Borrowing rule: window state (`RefCell<PrefsWindow>`) is never held across any Win32 call that
//! may send messages synchronously (`SendMessageW`, `SetWindowTextW`, `GetWindowTextW`, `SetFocus`,
//! `SetWindowPos`, `ShowWindow`, `EnableWindow`, `ShellExecuteW`, `darkmode::apply_control`,
//! `darkmode::custom_draw_button`, or `settings::update`).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use lightwrite_editor::document::{ALL_ENCODINGS, ALL_LINE_ENDINGS};
use lightwrite_editor::settings::{AppSettings, AppearanceMode, Platform};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::settings::{self, ReloadResult, ThemeColors};
use crate::util::{log, set_state, take_state, wide, with_state};
use crate::view::View;
use crate::{app, darkmode, file, view};

const CLASS: PCWSTR = w!("LightWritePrefs");
const PAGE_CLASS: PCWSTR = w!("LightWritePrefsPage");
const WATCH_CLASS: PCWSTR = w!("LightWriteSettingsWatch");

const WM_APP_SETTINGS_CHANGED: u32 = WM_APP + 30;
const TIMER_RELOAD_RETRY: usize = 1;

const CLIENT_W_DIP: i32 = 612;
const CLIENT_H_DIP: i32 = 496;
const NAV_W_DIP: i32 = 136;
const NAV_ITEM_H_DIP: i32 = 34;

// Static control styles (WinUser.h).
const SS_LEFT_STYLE: u32 = 0x0000;
const SS_NOPREFIX_STYLE: u32 = 0x0080;
const SS_CENTERIMAGE_STYLE: u32 = 0x0200;

// Control IDs (public for automated selftest verification).
pub const ID_TAB: u16 = 100;
// Tab 0: 外観
pub const ID_APPEARANCE: u16 = 110;
pub const ID_LIGHT_THEME: u16 = 111;
pub const ID_DARK_THEME: u16 = 112;
pub const ID_FONT_NAME: u16 = 113;
pub const ID_JAPANESE_FONT: u16 = 114;
pub const ID_FONT_SIZE_EDIT: u16 = 115;
pub const ID_FONT_SIZE_UD: u16 = 116;
pub const ID_LINE_SPACING: u16 = 117;
pub const ID_LIGATURES: u16 = 118;
pub const ID_FULL_WIDTH_GRID: u16 = 119;
pub const ID_MONOSPACED_ONLY: u16 = 120;
// Tab 1: エディタ
pub const ID_TAB_WIDTH_EDIT: u16 = 130;
pub const ID_TAB_WIDTH_UD: u16 = 131;
pub const ID_SOFT_TABS: u16 = 132;
pub const ID_AUTO_INDENT: u16 = 133;
pub const ID_WRAP_LINES: u16 = 134;
pub const ID_LINE_NUMBERS: u16 = 135;
pub const ID_RULER: u16 = 136;
pub const ID_CURRENT_LINE: u16 = 137;
pub const ID_PAGE_GUIDE: u16 = 138;
pub const ID_PAGE_GUIDE_EDIT: u16 = 139;
pub const ID_PAGE_GUIDE_UD: u16 = 140;
pub const ID_SCROLL_PAST_END: u16 = 141;
pub const ID_MINIMAP: u16 = 142;
pub const ID_CARET_BLINK: u16 = 143;
pub const ID_CARET_WIDTH: u16 = 144;
pub const ID_INV_TABS: u16 = 145;
pub const ID_INV_SPACES: u16 = 146;
pub const ID_INV_FULLWIDTH: u16 = 147;
pub const ID_INV_NEWLINES: u16 = 148;
pub const ID_INV_EOF: u16 = 149;
pub const ID_ALWAYS_SCROLL_BARS: u16 = 150;
pub const ID_AUTO_PAIRS: u16 = 151;
pub const ID_BRACKETS: u16 = 152;
pub const ID_SAME_WORD: u16 = 153;
// Tab 2: ファイル
pub const ID_DEFAULT_ENCODING: u16 = 160;
pub const ID_DEFAULT_EOL: u16 = 161;
pub const ID_SHOW_STATUS_BAR: u16 = 162;
pub const ID_LARGE_FILE_EDIT: u16 = 163;
pub const ID_LARGE_FILE_UD: u16 = 164;
pub const ID_TRIM_ON_SAVE: u16 = 165;
pub const ID_FINAL_NEWLINE: u16 = 166;
// Tab 3: 詳細
pub const ID_OPEN_SETTINGS_JSON: u16 = 180;
pub const ID_OPEN_THEMES_DIR: u16 = 181;
pub const ID_CREATE_SAMPLE_THEME: u16 = 182;
pub const ID_RELOAD_THEMES: u16 = 183;
pub const ID_OPEN_SYNTAXES_DIR: u16 = 184;
pub const ID_RELOAD_SYNTAXES: u16 = 185;
pub const ID_RESET_DEFAULTS: u16 = 186;

const TAB_TITLES: [&str; 4] = ["外観", "エディタ", "ファイル", "詳細"];

const APPEARANCE_MODES: [(AppearanceMode, &str); 3] = [
    (AppearanceMode::System, "システムに合わせる"),
    (AppearanceMode::Light, "ライト"),
    (AppearanceMode::Dark, "ダーク"),
];

const CARET_WIDTHS: [(f64, &str); 3] = [(1.0, "細い"), (2.0, "標準"), (3.0, "太い")];

/// Line-spacing choices matching Mac's `1.0...2.0` slider with step `0.05`.
const LINE_SPACING_COUNT: usize = 21; // 1.00, 1.05, ..., 2.00

fn line_spacing_value(idx: usize) -> f64 {
    (100 + idx * 5) as f64 / 100.0
}

fn line_spacing_index(v: f64) -> usize {
    let steps = ((v - 1.0) * 20.0).round() as isize;
    steps.clamp(0, (LINE_SPACING_COUNT - 1) as isize) as usize
}

// MARK: View helpers (kept here to avoid conflicts with view.rs / decor.rs)

impl View {
    /// Applies settings changes not covered by `decor::View::apply_settings`:
    /// - Rebuilds fonts when the Japanese fallback font changes.
    /// - Updates wrapping when the effective `wrap_lines` (global or per-language override)
    ///   changed in settings (unless the document is a large file).
    pub(crate) fn apply_prefs_settings(&mut self) {
        let prev = settings::previous();
        let cur = settings::current();
        let want_cjk = settings::cjk_font_families("BIZ UDGothic,MS Gothic");
        if self.fonts.cjk_families != want_cjk {
            self.rebuild_fonts(self.font_size, cur.full_width_grid);
        }
        let lang = self.doc.language_name.as_deref();
        let prev_wrap = prev.wrap_lines_for(lang);
        let cur_wrap = cur.wrap_lines_for(lang);
        if prev_wrap != cur_wrap && !self.doc.is_large(cur.large_file_threshold_mb) {
            self.set_wrap(cur_wrap);
        }
    }
}

/// Applies prefs-stage settings updates to `view`.
pub fn apply_view_settings(view: HWND) {
    view::with_view(view, |v| v.apply_prefs_settings());
}

// MARK: Thread-local singleton state and directory watcher

struct Watcher {
    msg_hwnd: HWND,
    stop_event: HANDLE,
    notify_pending: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

thread_local! {
    static PREFS_HWND: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static SYNCING: Cell<bool> = const { Cell::new(false) };
    static WATCHER: RefCell<Option<Watcher>> = const { RefCell::new(None) };
}

struct SyncGuard(bool);
impl SyncGuard {
    fn enter() -> Self {
        let prev = SYNCING.with(|s| {
            let p = s.get();
            s.set(true);
            p
        });
        Self(prev)
    }
}
impl Drop for SyncGuard {
    fn drop(&mut self) {
        SYNCING.with(|s| s.set(self.0));
    }
}

fn is_syncing() -> bool {
    SYNCING.with(|s| s.get())
}

// MARK: Window state structs

#[derive(Clone, Copy)]
struct Controls {
    nav: HWND,
    pages: [HWND; 4],
    // Tab 0: 外観
    grp_theme: HWND,
    lbl_appearance: HWND,
    appearance: HWND,
    lbl_light_theme: HWND,
    light_theme: HWND,
    lbl_dark_theme: HWND,
    dark_theme: HWND,
    grp_font: HWND,
    monospaced_only: HWND,
    lbl_font: HWND,
    font_name: HWND,
    lbl_jp_font: HWND,
    japanese_font: HWND,
    lbl_font_size: HWND,
    font_size_edit: HWND,
    font_size_ud: HWND,
    lbl_font_size_unit: HWND,
    lbl_line_spacing: HWND,
    line_spacing: HWND,
    ligatures: HWND,
    full_width_grid: HWND,
    lbl_grid_help: HWND,
    // Tab 1: エディタ
    grp_indent: HWND,
    lbl_tab_width: HWND,
    tab_width_edit: HWND,
    tab_width_ud: HWND,
    soft_tabs: HWND,
    auto_indent: HWND,
    auto_pairs: HWND,
    grp_display: HWND,
    wrap_lines: HWND,
    line_numbers: HWND,
    ruler: HWND,
    current_line: HWND,
    minimap: HWND,
    caret_blink: HWND,
    scroll_past_end: HWND,
    always_scroll_bars: HWND,
    brackets: HWND,
    same_word: HWND,
    page_guide: HWND,
    page_guide_edit: HWND,
    page_guide_ud: HWND,
    lbl_page_guide_unit: HWND,
    lbl_caret_width: HWND,
    caret_width: HWND,
    grp_invisibles: HWND,
    inv_tabs: HWND,
    inv_spaces: HWND,
    inv_fullwidth: HWND,
    inv_newlines: HWND,
    inv_eof: HWND,
    // Tab 2: ファイル
    grp_new_doc: HWND,
    lbl_encoding: HWND,
    default_encoding: HWND,
    lbl_eol: HWND,
    default_eol: HWND,
    grp_window: HWND,
    grp_saving: HWND,
    show_status_bar: HWND,
    trim_on_save: HWND,
    final_newline: HWND,
    grp_large_file: HWND,
    lbl_large_file: HWND,
    large_file_edit: HWND,
    large_file_ud: HWND,
    lbl_large_file_unit: HWND,
    lbl_large_file_note: HWND,
    // Tab 3: 詳細
    grp_json: HWND,
    btn_open_json: HWND,
    lbl_json_note: HWND,
    grp_themes_adv: HWND,
    btn_open_themes: HWND,
    btn_sample_theme: HWND,
    btn_reload_themes: HWND,
    grp_syntaxes_adv: HWND,
    btn_open_syntaxes: HWND,
    btn_reload_syntaxes: HWND,
    lbl_syntaxes_note: HWND,
    grp_reset: HWND,
    btn_reset: HWND,
}

impl Controls {
    fn headings(&self) -> [HWND; 13] {
        [
            self.grp_theme,
            self.grp_font,
            self.grp_indent,
            self.grp_display,
            self.grp_invisibles,
            self.grp_new_doc,
            self.grp_window,
            self.grp_saving,
            self.grp_large_file,
            self.grp_json,
            self.grp_themes_adv,
            self.grp_syntaxes_adv,
            self.grp_reset,
        ]
    }

    fn notes(&self) -> [HWND; 4] {
        [
            self.lbl_grid_help,
            self.lbl_large_file_note,
            self.lbl_json_note,
            self.lbl_syntaxes_note,
        ]
    }

    fn edits(&self) -> [HWND; 4] {
        [
            self.font_size_edit,
            self.tab_width_edit,
            self.page_guide_edit,
            self.large_file_edit,
        ]
    }

    fn ui_font_targets(&self) -> Vec<HWND> {
        vec![
            self.nav,
            self.lbl_appearance,
            self.appearance,
            self.lbl_light_theme,
            self.light_theme,
            self.lbl_dark_theme,
            self.dark_theme,
            self.monospaced_only,
            self.lbl_font,
            self.font_name,
            self.lbl_jp_font,
            self.japanese_font,
            self.lbl_font_size,
            self.font_size_edit,
            self.lbl_font_size_unit,
            self.lbl_line_spacing,
            self.line_spacing,
            self.ligatures,
            self.full_width_grid,
            self.lbl_grid_help,
            self.lbl_tab_width,
            self.tab_width_edit,
            self.soft_tabs,
            self.auto_indent,
            self.auto_pairs,
            self.wrap_lines,
            self.line_numbers,
            self.ruler,
            self.current_line,
            self.minimap,
            self.caret_blink,
            self.scroll_past_end,
            self.always_scroll_bars,
            self.brackets,
            self.same_word,
            self.page_guide,
            self.page_guide_edit,
            self.lbl_page_guide_unit,
            self.lbl_caret_width,
            self.caret_width,
            self.inv_tabs,
            self.inv_spaces,
            self.inv_fullwidth,
            self.inv_newlines,
            self.inv_eof,
            self.lbl_encoding,
            self.default_encoding,
            self.lbl_eol,
            self.default_eol,
            self.show_status_bar,
            self.trim_on_save,
            self.final_newline,
            self.lbl_large_file,
            self.large_file_edit,
            self.lbl_large_file_unit,
            self.lbl_large_file_note,
            self.btn_open_json,
            self.lbl_json_note,
            self.btn_open_themes,
            self.btn_sample_theme,
            self.btn_reload_themes,
            self.btn_open_syntaxes,
            self.btn_reload_syntaxes,
            self.lbl_syntaxes_note,
            self.btn_reset,
        ]
    }

    /// Every control with the theme it takes in dark mode (`darkmode::apply_control`).
    fn themed_parts(&self) -> [(HWND, darkmode::Part); 50] {
        use darkmode::Part::{Button, ComboBox, Edit, Scrolling, Spin};
        [
            (self.nav, Scrolling),
            (self.appearance, ComboBox),
            (self.light_theme, ComboBox),
            (self.dark_theme, ComboBox),
            (self.monospaced_only, Button),
            (self.font_name, ComboBox),
            (self.japanese_font, ComboBox),
            (self.font_size_edit, Edit),
            (self.font_size_ud, Spin),
            (self.line_spacing, ComboBox),
            (self.ligatures, Button),
            (self.full_width_grid, Button),
            (self.tab_width_edit, Edit),
            (self.tab_width_ud, Spin),
            (self.soft_tabs, Button),
            (self.auto_indent, Button),
            (self.auto_pairs, Button),
            (self.wrap_lines, Button),
            (self.line_numbers, Button),
            (self.ruler, Button),
            (self.current_line, Button),
            (self.minimap, Button),
            (self.caret_blink, Button),
            (self.scroll_past_end, Button),
            (self.always_scroll_bars, Button),
            (self.brackets, Button),
            (self.same_word, Button),
            (self.page_guide, Button),
            (self.page_guide_edit, Edit),
            (self.page_guide_ud, Spin),
            (self.caret_width, ComboBox),
            (self.inv_tabs, Button),
            (self.inv_spaces, Button),
            (self.inv_fullwidth, Button),
            (self.inv_newlines, Button),
            (self.inv_eof, Button),
            (self.default_encoding, ComboBox),
            (self.default_eol, ComboBox),
            (self.show_status_bar, Button),
            (self.trim_on_save, Button),
            (self.final_newline, Button),
            (self.large_file_edit, Edit),
            (self.large_file_ud, Spin),
            (self.btn_open_json, Button),
            (self.btn_open_themes, Button),
            (self.btn_sample_theme, Button),
            (self.btn_reload_themes, Button),
            (self.btn_open_syntaxes, Button),
            (self.btn_reload_syntaxes, Button),
            (self.btn_reset, Button),
        ]
    }

    fn all_combos(&self) -> [HWND; 9] {
        [
            self.appearance,
            self.light_theme,
            self.dark_theme,
            self.font_name,
            self.japanese_font,
            self.line_spacing,
            self.caret_width,
            self.default_encoding,
            self.default_eol,
        ]
    }

    fn by_id(&self, id: u16) -> Option<HWND> {
        Some(match id {
            ID_TAB => self.nav,
            ID_APPEARANCE => self.appearance,
            ID_LIGHT_THEME => self.light_theme,
            ID_DARK_THEME => self.dark_theme,
            ID_MONOSPACED_ONLY => self.monospaced_only,
            ID_FONT_NAME => self.font_name,
            ID_JAPANESE_FONT => self.japanese_font,
            ID_FONT_SIZE_EDIT => self.font_size_edit,
            ID_FONT_SIZE_UD => self.font_size_ud,
            ID_LINE_SPACING => self.line_spacing,
            ID_LIGATURES => self.ligatures,
            ID_FULL_WIDTH_GRID => self.full_width_grid,
            ID_TAB_WIDTH_EDIT => self.tab_width_edit,
            ID_TAB_WIDTH_UD => self.tab_width_ud,
            ID_SOFT_TABS => self.soft_tabs,
            ID_AUTO_INDENT => self.auto_indent,
            ID_AUTO_PAIRS => self.auto_pairs,
            ID_WRAP_LINES => self.wrap_lines,
            ID_LINE_NUMBERS => self.line_numbers,
            ID_RULER => self.ruler,
            ID_CURRENT_LINE => self.current_line,
            ID_PAGE_GUIDE => self.page_guide,
            ID_PAGE_GUIDE_EDIT => self.page_guide_edit,
            ID_PAGE_GUIDE_UD => self.page_guide_ud,
            ID_SCROLL_PAST_END => self.scroll_past_end,
            ID_ALWAYS_SCROLL_BARS => self.always_scroll_bars,
            ID_BRACKETS => self.brackets,
            ID_SAME_WORD => self.same_word,
            ID_MINIMAP => self.minimap,
            ID_CARET_BLINK => self.caret_blink,
            ID_CARET_WIDTH => self.caret_width,
            ID_INV_TABS => self.inv_tabs,
            ID_INV_SPACES => self.inv_spaces,
            ID_INV_FULLWIDTH => self.inv_fullwidth,
            ID_INV_NEWLINES => self.inv_newlines,
            ID_INV_EOF => self.inv_eof,
            ID_DEFAULT_ENCODING => self.default_encoding,
            ID_DEFAULT_EOL => self.default_eol,
            ID_SHOW_STATUS_BAR => self.show_status_bar,
            ID_TRIM_ON_SAVE => self.trim_on_save,
            ID_FINAL_NEWLINE => self.final_newline,
            ID_LARGE_FILE_EDIT => self.large_file_edit,
            ID_LARGE_FILE_UD => self.large_file_ud,
            ID_OPEN_SETTINGS_JSON => self.btn_open_json,
            ID_OPEN_THEMES_DIR => self.btn_open_themes,
            ID_CREATE_SAMPLE_THEME => self.btn_sample_theme,
            ID_RELOAD_THEMES => self.btn_reload_themes,
            ID_OPEN_SYNTAXES_DIR => self.btn_open_syntaxes,
            ID_RELOAD_SYNTAXES => self.btn_reload_syntaxes,
            ID_RESET_DEFAULTS => self.btn_reset,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy)]
struct PrefsFonts {
    ui: HFONT,
    ui_bold: HFONT,
    heading: HFONT,
}

impl PrefsFonts {
    fn create(dpi: u32) -> Self {
        unsafe {
            Self {
                ui: create_font(dpi, 13, FW_NORMAL.0 as i32),
                ui_bold: create_font(dpi, 13, FW_SEMIBOLD.0 as i32),
                heading: create_font(dpi, 15, FW_SEMIBOLD.0 as i32),
            }
        }
    }

    fn destroy(&mut self) {
        unsafe {
            for f in [&mut self.ui, &mut self.ui_bold, &mut self.heading] {
                if !f.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                    *f = HFONT::default();
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PrefsPalette {
    is_dark: bool,
    nav_bg: COLORREF,
    nav_sel_bg: COLORREF,
    nav_sel_inactive_bg: COLORREF,
    nav_accent: COLORREF,
    page_bg: COLORREF,
    edit_bg: COLORREF,
    fg: COLORREF,
    muted: COLORREF,
    border: COLORREF,
}

impl PrefsPalette {
    fn from_theme(colors: ThemeColors) -> Self {
        if darkmode::high_contrast() {
            let sys = |idx: SYS_COLOR_INDEX| COLORREF(unsafe { GetSysColor(idx) });
            let nav_bg = sys(COLOR_3DFACE);
            let page_bg = sys(COLOR_WINDOW);
            return Self {
                is_dark: false,
                nav_bg,
                nav_sel_bg: sys(COLOR_HIGHLIGHT),
                nav_sel_inactive_bg: sys(COLOR_HIGHLIGHT),
                nav_accent: sys(COLOR_HIGHLIGHTTEXT),
                page_bg,
                edit_bg: page_bg,
                fg: sys(COLOR_WINDOWTEXT),
                muted: sys(COLOR_GRAYTEXT),
                border: sys(COLOR_BTNSHADOW),
            };
        }
        let c = darkmode::colorref;
        let nav_bg = c(colors.gutter_bg);
        let page_bg = c(colors.bg);
        let fg = c(colors.fg);
        // Halfway toward the page background so notes stay legible on every dark and light theme.
        let muted = darkmode::blend(fg, page_bg);
        Self {
            is_dark: colors.is_dark,
            nav_bg,
            nav_sel_bg: c(colors.selection),
            nav_sel_inactive_bg: c(colors.inactive_selection),
            nav_accent: c(colors.caret),
            page_bg,
            edit_bg: page_bg,
            fg,
            muted,
            border: c(colors.gutter_border),
        }
    }
}

struct PrefsBrushes {
    palette: PrefsPalette,
    nav_bg: HBRUSH,
    page_bg: HBRUSH,
    edit_bg: HBRUSH,
    border: HBRUSH,
}

impl PrefsBrushes {
    fn create(palette: PrefsPalette) -> Self {
        unsafe {
            Self {
                nav_bg: CreateSolidBrush(palette.nav_bg),
                page_bg: CreateSolidBrush(palette.page_bg),
                edit_bg: CreateSolidBrush(palette.edit_bg),
                border: CreateSolidBrush(palette.border),
                palette,
            }
        }
    }

    fn destroy(&mut self) {
        unsafe {
            for b in [&mut self.nav_bg, &mut self.page_bg, &mut self.edit_bg, &mut self.border] {
                if !b.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(b.0));
                    *b = HBRUSH::default();
                }
            }
        }
    }
}

struct PrefsWindow {
    controls: Controls,
    dpi: u32,
    fonts: PrefsFonts,
    brushes: PrefsBrushes,
    applied_theme: Option<(bool, bool, PrefsPalette)>,
    active_tab: usize,
    light_themes: Vec<String>,
    dark_themes: Vec<String>,
    families: Rc<FontFamilies>,
    displayed_filter: Option<bool>,
}

impl Drop for PrefsWindow {
    fn drop(&mut self) {
        self.fonts.destroy();
        self.brushes.destroy();
    }
}

// MARK: Public API (called from app, frame, selftest)

pub fn register() -> Result<()> {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_UPDOWN_CLASS | ICC_STANDARD_CLASSES,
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

        let page_wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(page_wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut _),
            lpszClassName: PAGE_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&page_wc) == 0 {
            return Err(Error::from_thread());
        }

        let watch_wc = WNDCLASSW {
            lpfnWndProc: Some(watch_wndproc),
            hInstance: instance.into(),
            lpszClassName: WATCH_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&watch_wc) == 0 {
            return Err(Error::from_thread());
        }
        Ok(())
    }
}

/// Opens (or brings to front) the singleton Settings window.
pub fn open() {
    if let Err(e) = open_window() {
        log(&format!("failed to open settings window: {e}"));
    }
}

/// Opens (or brings to front) the singleton Settings window and returns its handle.
pub fn open_window() -> Result<HWND> {
    let existing = PREFS_HWND.with(|h| h.get());
    let (hwnd, created) = if !existing.0.is_null() && unsafe { IsWindow(Some(existing)).as_bool() } {
        (existing, false)
    } else {
        (create_prefs_window()?, true)
    };

    sync_from_settings(hwnd);
    let nav_hwnd = if created {
        with_state(hwnd, |s: &mut PrefsWindow| s.controls.nav)
    } else {
        None
    };
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = SetForegroundWindow(hwnd);
        if let Some(nav) = nav_hwnd {
            let _ = SetFocus(Some(nav));
        }
    }
    Ok(hwnd)
}

/// Returns the Settings window handle if currently open.
pub fn window_hwnd() -> Option<HWND> {
    let h = PREFS_HWND.with(|p| p.get());
    if !h.0.is_null() && unsafe { IsWindow(Some(h)).as_bool() } {
        Some(h)
    } else {
        None
    }
}

/// Closes the Settings window if open (without stopping the directory watcher).
pub fn close_window() {
    let hwnd = PREFS_HWND.with(|p| p.get());
    if !hwnd.0.is_null() && unsafe { IsWindow(Some(hwnd)).as_bool() } {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    PREFS_HWND.with(|p| p.set(HWND::default()));
}

/// Closes the Settings window and stops the `settings.json` directory watcher (called on exit).
pub fn shutdown() {
    close_window();
    stop_watcher();
}

/// Updates the Settings window colors and control themes (e.g. on `WM_SETTINGCHANGE`).
pub fn apply_theme() {
    if let Some(hwnd) = window_hwnd() {
        apply_theme_to(hwnd, true);
    }
}

/// Refreshes the open Settings window controls and theme when settings or themes change anywhere.
pub fn on_settings_changed() {
    if let Some(hwnd) = window_hwnd() {
        apply_theme_to(hwnd, false);
        sync_from_settings(hwnd);
    }
}

fn apply_control_themes(c: &Controls) {
    for (h, part) in c.themed_parts() {
        darkmode::apply_control(h, part);
    }
}

fn apply_theme_to(hwnd: HWND, force: bool) {
    let colors = settings::active_colors();
    let palette = PrefsPalette::from_theme(colors);
    let key = (darkmode::active(), darkmode::high_contrast(), palette);
    let controls = with_state(hwnd, |s: &mut PrefsWindow| {
        if !force && s.applied_theme == Some(key) {
            return None;
        }
        s.brushes.destroy();
        s.brushes = PrefsBrushes::create(palette);
        s.applied_theme = Some(key);
        Some(s.controls)
    })
    .flatten();
    let Some(c) = controls else { return };
    settings::apply_titlebar_dark_mode(hwnd, palette.is_dark);
    apply_control_themes(&c);
    unsafe {
        let _ = RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME,
        );
    }
}

/// Processes dialog navigation keys (Tab, Shift+Tab, Ctrl+Tab, Esc) for the Settings window.
pub fn handle_dialog_message(msg: &MSG) -> bool {
    let hwnd = PREFS_HWND.with(|h| h.get());
    if hwnd.0.is_null() || msg.hwnd.is_invalid() {
        return false;
    }
    unsafe {
        if msg.hwnd != hwnd && !IsChild(hwnd, msg.hwnd).as_bool() {
            return false;
        }
        if msg.message == WM_KEYDOWN && msg.wParam.0 as u16 == VK_PROCESSKEY.0 {
            return false;
        }
        if msg.message == WM_KEYDOWN {
            let vk = msg.wParam.0 as u16;
            if vk == VK_ESCAPE.0 {
                let combos = with_state(hwnd, |s: &mut PrefsWindow| s.controls.all_combos());
                let any_dropped = combos.is_some_and(|list| {
                    list.iter()
                        .any(|&cb| SendMessageW(cb, CB_GETDROPPEDSTATE, None, None).0 != 0)
                });
                if !any_dropped {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    return true;
                }
            } else if vk == VK_TAB.0 && GetKeyState(VK_CONTROL.0 as i32) < 0 {
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                let cur = active_tab(hwnd);
                let next = if shift {
                    (cur + TAB_TITLES.len() - 1) % TAB_TITLES.len()
                } else {
                    (cur + 1) % TAB_TITLES.len()
                };
                select_tab(hwnd, next);
                return true;
            }
        }
        IsDialogMessageW(hwnd, msg).as_bool()
    }
}

// MARK: Directory watcher for `%APPDATA%\LightWrite\settings.json`

/// Starts watching `%APPDATA%\LightWrite` on a background thread and posts `WM_APP_SETTINGS_CHANGED`
/// to a message-only window on the UI thread whenever files in that folder change.
pub fn start_watcher() {
    stop_watcher();
    let Some(dir) = settings::app_data_dir() else {
        return;
    };
    if let Err(e) = fs::create_dir_all(&dir) {
        log(&format!("settings watcher: cannot create dir {}: {e}", dir.display()));
        return;
    }
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            return;
        };
        let Ok(msg_hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            WATCH_CLASS,
            w!("LightWriteSettingsWatch"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        ) else {
            log("settings watcher: cannot create message window");
            return;
        };
        let Ok(stop_event) = CreateEventW(None, true, false, None) else {
            let _ = DestroyWindow(msg_hwnd);
            return;
        };
        let notify_pending = Arc::new(AtomicBool::new(false));
        let pending_bg = Arc::clone(&notify_pending);
        let hwnd_raw = msg_hwnd.0 as usize;
        let stop_raw = stop_event.0 as usize;

        let thread = thread::Builder::new()
            .name("lw-settings-watch".into())
            .spawn(move || watch_dir_loop(dir, hwnd_raw, stop_raw, pending_bg))
            .ok();

        if thread.is_none() {
            let _ = CloseHandle(stop_event);
            let _ = DestroyWindow(msg_hwnd);
            return;
        }
        WATCHER.with(|w| {
            *w.borrow_mut() = Some(Watcher {
                msg_hwnd,
                stop_event,
                notify_pending,
                thread,
            });
        });
    }
}

pub fn stop_watcher() {
    let watcher = WATCHER.with(|w| w.borrow_mut().take());
    if let Some(mut w) = watcher {
        unsafe {
            let _ = SetEvent(w.stop_event);
        }
        if let Some(handle) = w.thread.take() {
            let _ = handle.join();
        }
        unsafe {
            let _ = CloseHandle(w.stop_event);
            if !w.msg_hwnd.0.is_null() && IsWindow(Some(w.msg_hwnd)).as_bool() {
                let _ = DestroyWindow(w.msg_hwnd);
            }
        }
    }
}

fn watch_dir_loop(
    dir: PathBuf,
    target_hwnd_raw: usize,
    stop_event_raw: usize,
    notify_pending: Arc<AtomicBool>,
) {
    let dir_w = wide(&dir.to_string_lossy());
    let stop_event = HANDLE(stop_event_raw as *mut c_void);
    let target_hwnd = HWND(target_hwnd_raw as *mut c_void);
    let flags =
        FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;

    unsafe {
        // The whole tree: settings.json, and the themes and syntaxes folders.
        let Ok(change) = FindFirstChangeNotificationW(PCWSTR(dir_w.as_ptr()), true, flags) else {
            log(&format!("settings watcher: FindFirstChangeNotificationW failed for {}", dir.display()));
            return;
        };
        let handles = [stop_event, HANDLE(change.0)];
        let post = || {
            if !notify_pending.swap(true, Ordering::AcqRel)
                && PostMessageW(Some(target_hwnd), WM_APP_SETTINGS_CHANGED, WPARAM(0), LPARAM(0)).is_err()
            {
                // Not delivered: the next change must try again.
                notify_pending.store(false, Ordering::Release);
            }
        };
        // A change saved between the first read and the start of watching.
        post();
        loop {
            let wait = WaitForMultipleObjects(&handles, false, INFINITE);
            if wait == WAIT_OBJECT_0 {
                break;
            }
            if wait.0 == WAIT_OBJECT_0.0 + 1 {
                if FindNextChangeNotification(change).is_err() {
                    break;
                }
                // Coalesce burst writes (temp file + rename) before waking the UI thread.
                if WaitForSingleObject(stop_event, 40) == WAIT_OBJECT_0 {
                    break;
                }
                // A steady stream of writes is cut off after a while (and the stop is checked).
                for _ in 0..50 {
                    if WaitForSingleObject(HANDLE(change.0), 0) != WAIT_OBJECT_0 {
                        break;
                    }
                    if FindNextChangeNotification(change).is_err() || WaitForSingleObject(stop_event, 0) == WAIT_OBJECT_0 {
                        let _ = FindCloseChangeNotification(change);
                        return;
                    }
                }
                post();
            } else {
                break;
            }
        }
        let _ = FindCloseChangeNotification(change);
    }
}

extern "system" fn watch_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_APP_SETTINGS_CHANGED => {
                WATCHER.with(|w| {
                    if let Some(watcher) = w.borrow().as_ref() {
                        watcher.notify_pending.store(false, Ordering::Release);
                    }
                });
                let _ = KillTimer(Some(hwnd), TIMER_RELOAD_RETRY);
                if !app::is_shutting_down() {
                    settings::reload_user_dirs_if_changed();
                }
                if !app::is_shutting_down()
                    && settings::reload_from_disk() == ReloadResult::InvalidOrUnreadable
                {
                    // An external editor may still be writing the file: retry once shortly.
                    let _ = SetTimer(Some(hwnd), TIMER_RELOAD_RETRY, 100, None);
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_RELOAD_RETRY => {
                let _ = KillTimer(Some(hwnd), TIMER_RELOAD_RETRY);
                if !app::is_shutting_down() {
                    let _ = settings::reload_from_disk();
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// MARK: DirectWrite font enumeration

fn localized_family_name(names: &IDWriteLocalizedStrings) -> Option<String> {
    unsafe {
        let mut idx = 0u32;
        let mut exists = BOOL(0);
        if names.FindLocaleName(w!("en-us"), &mut idx, &mut exists).is_err() || !exists.as_bool() {
            idx = 0;
        }
        let len = names.GetStringLength(idx).ok()? as usize;
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len + 1];
        names.GetString(idx, &mut buf).ok()?;
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

fn is_monospace_name_hint(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("mono")
        || lower.contains("code")
        || lower.contains("console")
        || lower.contains("consolas")
        || lower.contains("courier")
        || name.contains("等幅")
}

#[derive(Default)]
struct FontFamilies {
    all: Vec<String>,
    mono: Vec<String>,
    japanese_mono: Vec<String>,
}

impl FontFamilies {
    fn choices(&self, filtered: bool, japanese: bool) -> &[String] {
        if !filtered {
            &self.all
        } else if japanese {
            &self.japanese_mono
        } else {
            &self.mono
        }
    }
}

/// Enumerate on opening preferences and on WM_FONTCHANGE, never on editor startup.
fn enumerate_fonts() -> FontFamilies {
    let sh = app::shared();
    let mut families = FontFamilies::default();
    unsafe {
        let mut col: Option<IDWriteFontCollection> = None;
        if sh.dw.GetSystemFontCollection(&mut col, true).is_err() {
            return families;
        }
        let Some(col) = col else { return families };
        let count = col.GetFontFamilyCount();
        for i in 0..count {
            let Ok(family) = col.GetFontFamily(i) else {
                continue;
            };
            let Ok(names) = family.GetFamilyNames() else {
                continue;
            };
            let Some(name) = localized_family_name(&names) else {
                continue;
            };
            // A family may have no regular face. Keep it in the unfiltered list.
            families.all.push(name.clone());
            let Ok(font) = family.GetFirstMatchingFont(
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
            ) else {
                continue;
            };
            let is_fixed = font
                .cast::<IDWriteFont1>()
                .is_ok_and(|f1| f1.IsMonospacedFont().as_bool());
            if is_fixed || is_monospace_name_hint(&name) {
                if font.HasCharacter('あ' as u32).is_ok_and(|b| b.as_bool()) {
                    families.japanese_mono.push(name.clone());
                }
                families.mono.push(name);
            }
        }
    }
    for list in [&mut families.all, &mut families.mono, &mut families.japanese_mono] {
        list.sort_by_cached_key(|s| s.to_ascii_lowercase());
        list.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    }
    families
}

// MARK: Window creation and layout

fn create_prefs_window() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!("設定"),
            style,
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
        let fonts = PrefsFonts::create(dpi);
        let colors = settings::active_colors();
        let palette = PrefsPalette::from_theme(colors);
        let brushes = PrefsBrushes::create(palette);
        settings::apply_titlebar_dark_mode(hwnd, palette.is_dark);

        let controls = match create_children(hwnd, instance.into(), dpi) {
            Ok(c) => c,
            Err(e) => {
                // The children made so far go with their parent.
                let (mut fonts, mut brushes) = (fonts, brushes);
                fonts.destroy();
                brushes.destroy();
                let _ = DestroyWindow(hwnd);
                return Err(e);
            }
        };
        set_state(
            hwnd,
            PrefsWindow {
                controls,
                dpi,
                fonts,
                brushes,
                applied_theme: None,
                active_tab: 0,
                light_themes: Vec::new(),
                dark_themes: Vec::new(),
                families: Rc::new(enumerate_fonts()),
                displayed_filter: None,
            },
        );
        PREFS_HWND.with(|h| h.set(hwnd));

        apply_fonts_to_children(controls, fonts);
        populate_static_controls(controls);
        resize_to_client_dips(hwnd, dpi);
        layout_children(hwnd);
        select_tab(hwnd, 0);
        apply_theme_to(hwnd, true);
        sync_from_settings(hwnd);
        Ok(hwnd)
    }
}

unsafe fn create_children(parent: HWND, instance: HINSTANCE, dpi: u32) -> Result<Controls> {
    unsafe {
        let nav_style = WS_CHILD
            | WS_VISIBLE
            | WS_TABSTOP
            | WS_CLIPSIBLINGS
            | WINDOW_STYLE(
                (LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
            );
        let nav = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("LISTBOX"),
            w!(""),
            nav_style,
            0,
            0,
            100,
            100,
            Some(parent),
            Some(HMENU(ID_TAB as usize as *mut c_void)),
            Some(instance),
            None,
        )?;
        let item_h = scale_px(NAV_ITEM_H_DIP, dpi);
        SendMessageW(nav, LB_SETITEMHEIGHT, Some(WPARAM(0)), Some(LPARAM(item_h as isize)));
        for title in TAB_TITLES {
            let text = wide(title);
            SendMessageW(nav, LB_ADDSTRING, None, Some(LPARAM(text.as_ptr() as isize)));
        }

        let mut pages = [HWND::default(); 4];
        for (i, slot) in pages.iter_mut().enumerate() {
            let vis = if i == 0 { WS_VISIBLE } else { WINDOW_STYLE(0) };
            *slot = CreateWindowExW(
                WS_EX_CONTROLPARENT,
                PAGE_CLASS,
                w!(""),
                WS_CHILD | vis | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                0,
                0,
                100,
                100,
                Some(parent),
                None,
                Some(instance),
                None,
            )?;
        }

        let mk = |page: HWND, class: PCWSTR, text: &str, style: WINDOW_STYLE, ex: WINDOW_EX_STYLE, id: u16| -> Result<HWND> {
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
                10,
                10,
                Some(page),
                menu,
                Some(instance),
                None,
            )
        };
        let group = |p: HWND, title: &str| {
            mk(
                p,
                w!("STATIC"),
                title,
                WINDOW_STYLE(SS_LEFT_STYLE | SS_CENTERIMAGE_STYLE | SS_NOPREFIX_STYLE),
                WINDOW_EX_STYLE::default(),
                0,
            )
        };
        let label = |p: HWND, text: &str| {
            mk(
                p,
                w!("STATIC"),
                text,
                WINDOW_STYLE(SS_LEFT_STYLE | SS_CENTERIMAGE_STYLE | SS_NOPREFIX_STYLE),
                WINDOW_EX_STYLE::default(),
                0,
            )
        };
        let note = |p: HWND, text: &str| {
            mk(
                p,
                w!("STATIC"),
                text,
                WINDOW_STYLE(SS_LEFT_STYLE | SS_NOPREFIX_STYLE),
                WINDOW_EX_STYLE::default(),
                0,
            )
        };
        let combo = |p: HWND, id: u16| {
            mk(
                p,
                w!("COMBOBOX"),
                "",
                WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
                WINDOW_EX_STYLE::default(),
                id,
            )
        };
        let check = |p: HWND, text: &str, id: u16| {
            mk(
                p,
                w!("BUTTON"),
                text,
                WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                WINDOW_EX_STYLE::default(),
                id,
            )
        };
        let button = |p: HWND, text: &str, id: u16| {
            mk(
                p,
                w!("BUTTON"),
                text,
                WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
                WINDOW_EX_STYLE::default(),
                id,
            )
        };
        let num_edit = |p: HWND, id: u16| {
            mk(
                p,
                w!("EDIT"),
                "",
                WS_TABSTOP | WINDOW_STYLE(ES_NUMBER as u32 | ES_RIGHT as u32 | ES_AUTOHSCROLL as u32),
                WS_EX_CLIENTEDGE,
                id,
            )
        };
        let updown = |p: HWND, id: u16| {
            mk(
                p,
                UPDOWN_CLASSW,
                "",
                WINDOW_STYLE(UDS_SETBUDDYINT | UDS_ARROWKEYS | UDS_NOTHOUSANDS),
                WINDOW_EX_STYLE::default(),
                id,
            )
        };

        // Tab 0: 外観
        let p0 = pages[0];
        let grp_theme = group(p0, "テーマ")?;
        let lbl_appearance = label(p0, "外観モード:")?;
        let appearance = combo(p0, ID_APPEARANCE)?;
        let lbl_light_theme = label(p0, "ライト用テーマ:")?;
        let light_theme = combo(p0, ID_LIGHT_THEME)?;
        let lbl_dark_theme = label(p0, "ダーク用テーマ:")?;
        let dark_theme = combo(p0, ID_DARK_THEME)?;

        let grp_font = group(p0, "フォント")?;
        let monospaced_only = check(p0, "等幅フォントのみ表示", ID_MONOSPACED_ONLY)?;
        let lbl_font = label(p0, "フォント:")?;
        let font_name = combo(p0, ID_FONT_NAME)?;
        let lbl_jp_font = label(p0, "日本語フォント:")?;
        let japanese_font = combo(p0, ID_JAPANESE_FONT)?;
        let lbl_font_size = label(p0, "サイズ (8〜48):")?;
        let font_size_edit = num_edit(p0, ID_FONT_SIZE_EDIT)?;
        let font_size_ud = updown(p0, ID_FONT_SIZE_UD)?;
        let lbl_font_size_unit = label(p0, "pt")?;
        let lbl_line_spacing = label(p0, "行間:")?;
        let line_spacing = combo(p0, ID_LINE_SPACING)?;
        let ligatures = check(p0, "リガチャを使う", ID_LIGATURES)?;
        let full_width_grid = check(p0, "全角文字を半角 2 文字分の幅にそろえる", ID_FULL_WIDTH_GRID)?;
        let lbl_grid_help = note(
            p0,
            "オンにすると桁がそろいますが、等幅でない日本語フォントでは文字の間隔が広がります。",
        )?;

        // Tab 1: エディタ
        let p1 = pages[1];
        let grp_indent = group(p1, "インデント")?;
        let lbl_tab_width = label(p1, "タブ幅 (1〜16):")?;
        let tab_width_edit = num_edit(p1, ID_TAB_WIDTH_EDIT)?;
        let tab_width_ud = updown(p1, ID_TAB_WIDTH_UD)?;
        let soft_tabs = check(p1, "タブの代わりにスペースを入力", ID_SOFT_TABS)?;
        let auto_indent = check(p1, "自動インデント", ID_AUTO_INDENT)?;
        let auto_pairs = check(p1, "括弧と引用符を対で入力", ID_AUTO_PAIRS)?;

        let grp_display = group(p1, "表示")?;
        let wrap_lines = check(p1, "右端で折り返す", ID_WRAP_LINES)?;
        let line_numbers = check(p1, "行番号を表示", ID_LINE_NUMBERS)?;
        let ruler = check(p1, "ルーラーを表示", ID_RULER)?;
        let current_line = check(p1, "カーソル行を強調", ID_CURRENT_LINE)?;
        let minimap = check(p1, "ミニマップを表示", ID_MINIMAP)?;
        let caret_blink = check(p1, "カーソルを点滅", ID_CARET_BLINK)?;
        let scroll_past_end = check(p1, "最終行より下までスクロール", ID_SCROLL_PAST_END)?;
        let always_scroll_bars = check(p1, "スクロールバーを常に表示", ID_ALWAYS_SCROLL_BARS)?;
        let brackets = check(p1, "対応する括弧を強調", ID_BRACKETS)?;
        let same_word = check(p1, "選択した単語と同じ語を強調", ID_SAME_WORD)?;
        let page_guide = check(p1, "ページガイドを表示", ID_PAGE_GUIDE)?;
        let page_guide_edit = num_edit(p1, ID_PAGE_GUIDE_EDIT)?;
        let page_guide_ud = updown(p1, ID_PAGE_GUIDE_UD)?;
        let lbl_page_guide_unit = label(p1, "桁 (20〜400)")?;
        let lbl_caret_width = label(p1, "カーソルの太さ:")?;
        let caret_width = combo(p1, ID_CARET_WIDTH)?;

        let grp_invisibles = group(p1, "不可視文字")?;
        let inv_tabs = check(p1, "タブ", ID_INV_TABS)?;
        let inv_spaces = check(p1, "半角スペース", ID_INV_SPACES)?;
        let inv_fullwidth = check(p1, "全角スペース", ID_INV_FULLWIDTH)?;
        let inv_newlines = check(p1, "改行", ID_INV_NEWLINES)?;
        let inv_eof = check(p1, "[EOF]", ID_INV_EOF)?;

        // Tab 2: ファイル
        let p2 = pages[2];
        let grp_new_doc = group(p2, "新規書類")?;
        let lbl_encoding = label(p2, "文字コード:")?;
        let default_encoding = combo(p2, ID_DEFAULT_ENCODING)?;
        let lbl_eol = label(p2, "改行コード:")?;
        let default_eol = combo(p2, ID_DEFAULT_EOL)?;

        let grp_window = group(p2, "ウィンドウ")?;
        let show_status_bar = check(p2, "ステータスバーを表示", ID_SHOW_STATUS_BAR)?;
        let grp_saving = group(p2, "保存時")?;
        let trim_on_save = check(p2, "行末の空白を削除（Markdown 以外）", ID_TRIM_ON_SAVE)?;
        let final_newline = check(p2, "最終行の終わりに改行を付ける", ID_FINAL_NEWLINE)?;

        let grp_large_file = group(p2, "大きなファイル")?;
        let lbl_large_file = label(p2, "大きなファイルの基準:")?;
        let large_file_edit = num_edit(p2, ID_LARGE_FILE_EDIT)?;
        let large_file_ud = updown(p2, ID_LARGE_FILE_UD)?;
        let lbl_large_file_unit = label(p2, "MB (1〜2048)")?;
        let lbl_large_file_note = note(
            p2,
            "これより大きなファイルは、軽快さを保つためシンタックスハイライトと折り返しをオフにして開きます。",
        )?;

        // Tab 3: 詳細
        let p3 = pages[3];
        let grp_json = group(p3, "設定ファイル")?;
        let btn_open_json = button(p3, "settings.json を開く", ID_OPEN_SETTINGS_JSON)?;
        let lbl_json_note = note(
            p3,
            "すべての設定は JSON で編集でき、保存すると即座に反映されます。言語ごとの設定（languageOverrides）もここで変更できます。",
        )?;

        let grp_themes_adv = group(p3, "テーマ")?;
        let btn_open_themes = button(p3, "フォルダーを開く", ID_OPEN_THEMES_DIR)?;
        let btn_sample_theme = button(p3, "サンプルテーマを作成", ID_CREATE_SAMPLE_THEME)?;
        let btn_reload_themes = button(p3, "再読み込み", ID_RELOAD_THEMES)?;

        let grp_syntaxes_adv = group(p3, "シンタックス定義")?;
        let btn_open_syntaxes = button(p3, "フォルダーを開く", ID_OPEN_SYNTAXES_DIR)?;
        let btn_reload_syntaxes = button(p3, "再読み込み", ID_RELOAD_SYNTAXES)?;
        let lbl_syntaxes_note = note(
            p3,
            "JSON で言語定義（spans / keywords / patterns）を追加できます。同名の定義は組み込みを上書きします。",
        )?;

        let grp_reset = group(p3, "初期化")?;
        let btn_reset = button(p3, "すべての設定を初期値に戻す", ID_RESET_DEFAULTS)?;

        Ok(Controls {
            nav,
            pages,
            grp_theme,
            lbl_appearance,
            appearance,
            lbl_light_theme,
            light_theme,
            lbl_dark_theme,
            dark_theme,
            grp_font,
            monospaced_only,
            lbl_font,
            font_name,
            lbl_jp_font,
            japanese_font,
            lbl_font_size,
            font_size_edit,
            font_size_ud,
            lbl_font_size_unit,
            lbl_line_spacing,
            line_spacing,
            ligatures,
            full_width_grid,
            lbl_grid_help,
            grp_indent,
            lbl_tab_width,
            tab_width_edit,
            tab_width_ud,
            soft_tabs,
            auto_indent,
            auto_pairs,
            grp_display,
            wrap_lines,
            line_numbers,
            ruler,
            current_line,
            minimap,
            caret_blink,
            scroll_past_end,
            always_scroll_bars,
            brackets,
            same_word,
            page_guide,
            page_guide_edit,
            page_guide_ud,
            lbl_page_guide_unit,
            lbl_caret_width,
            caret_width,
            grp_invisibles,
            inv_tabs,
            inv_spaces,
            inv_fullwidth,
            inv_newlines,
            inv_eof,
            grp_new_doc,
            lbl_encoding,
            default_encoding,
            lbl_eol,
            default_eol,
            grp_window,
            grp_saving,
            show_status_bar,
            trim_on_save,
            final_newline,
            grp_large_file,
            lbl_large_file,
            large_file_edit,
            large_file_ud,
            lbl_large_file_unit,
            lbl_large_file_note,
            grp_json,
            btn_open_json,
            lbl_json_note,
            grp_themes_adv,
            btn_open_themes,
            btn_sample_theme,
            btn_reload_themes,
            grp_syntaxes_adv,
            btn_open_syntaxes,
            btn_reload_syntaxes,
            lbl_syntaxes_note,
            grp_reset,
            btn_reset,
        })
    }
}

fn populate_static_controls(c: Controls) {
    let _guard = SyncGuard::enter();
    for (_, label) in APPEARANCE_MODES {
        combo_add(c.appearance, label);
    }
    for i in 0..LINE_SPACING_COUNT {
        combo_add(c.line_spacing, &format!("{:.2}", line_spacing_value(i)));
    }
    for (_, label) in CARET_WIDTHS {
        combo_add(c.caret_width, label);
    }
    for enc in ALL_ENCODINGS {
        combo_add(c.default_encoding, enc.display_name());
    }
    for le in ALL_LINE_ENDINGS {
        combo_add(c.default_eol, le.display_name());
    }

    configure_updown(c.font_size_ud, c.font_size_edit, 8, 48, 1);
    configure_updown(c.tab_width_ud, c.tab_width_edit, 1, 16, 1);
    configure_updown(c.page_guide_ud, c.page_guide_edit, 20, 400, 10);
    configure_updown(c.large_file_ud, c.large_file_edit, 1, 2048, 16);
}

fn configure_updown(ud: HWND, buddy: HWND, min: i32, max: i32, step: u32) {
    unsafe {
        SendMessageW(ud, UDM_SETBUDDY, Some(WPARAM(buddy.0 as usize)), None);
        SendMessageW(ud, UDM_SETRANGE32, Some(WPARAM(min as usize)), Some(LPARAM(max as isize)));
        if step > 1 {
            let accels = [UDACCEL { nSec: 0, nInc: step }];
            SendMessageW(
                ud,
                UDM_SETACCEL,
                Some(WPARAM(accels.len())),
                Some(LPARAM(accels.as_ptr() as isize)),
            );
        }
    }
}

/// Item 0 is the system default. Keep a filtered-out or custom selection visible
/// only while it is in use, without adding it to the installed font lists.
fn sync_font_combo(cb: HWND, default_label: &str, choices: &[String], name: &str, rebuild: bool) {
    let name = name.trim();
    let selected = if name.is_empty() {
        Some(0)
    } else {
        choices.iter().position(|f| f.eq_ignore_ascii_case(name)).map(|i| i + 1)
    };
    let base_count = choices.len() + 1;
    if rebuild {
        combo_clear(cb);
        combo_add(cb, default_label);
        for family in choices {
            combo_add(cb, family);
        }
    } else if unsafe { SendMessageW(cb, CB_GETCOUNT, None, None).0 } > base_count as isize {
        unsafe { SendMessageW(cb, CB_DELETESTRING, Some(WPARAM(base_count)), None) };
    }
    if selected.is_none() {
        combo_add(cb, &format!("{name}（使用中）"));
    }
    combo_select(cb, selected.unwrap_or(base_count));
}

fn selected_font(hwnd: HWND, cb: HWND, japanese: bool) -> Option<String> {
    let i = combo_cursel(cb)?;
    if i == 0 {
        return Some(String::new());
    }
    with_state(hwnd, |st: &mut PrefsWindow| {
        st.families.choices(st.displayed_filter?, japanese).get(i - 1).cloned()
    }).flatten()
}

fn populate_theme_combos(hwnd: HWND, c: Controls) {
    let all = settings::themes();
    let light: Vec<String> = all.iter().filter(|t| !t.is_dark).map(|t| t.name.clone()).collect();
    let dark: Vec<String> = all.iter().filter(|t| t.is_dark).map(|t| t.name.clone()).collect();
    let changed = with_state(hwnd, |st: &mut PrefsWindow| {
        if st.light_themes == light && st.dark_themes == dark {
            false
        } else {
            st.light_themes = light.clone();
            st.dark_themes = dark.clone();
            true
        }
    }) == Some(true);
    if !changed {
        return;
    }
    combo_clear(c.light_theme);
    for name in &light {
        combo_add(c.light_theme, name);
    }
    combo_clear(c.dark_theme);
    for name in &dark {
        combo_add(c.dark_theme, name);
    }
}

fn resize_to_client_dips(hwnd: HWND, dpi: u32) {
    unsafe {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: scale_px(CLIENT_W_DIP, dpi),
            bottom: scale_px(CLIENT_H_DIP, dpi),
        };
        let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32);
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, ex, dpi);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn layout_children(hwnd: HWND) {
    let Some((c, dpi)) = with_state(hwnd, |s: &mut PrefsWindow| (s.controls, s.dpi)) else {
        return;
    };
    let sc = |d: i32| scale_px(d, dpi);
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let cw = (rc.right - rc.left).max(1);
        let ch = (rc.bottom - rc.top).max(1);
        let nav_w = sc(NAV_W_DIP);
        let nav_top = sc(8);
        let _ = MoveWindow(c.nav, 0, nav_top, nav_w, (ch - nav_top * 2).max(1), true);

        let page_x = nav_w + 1;
        let pw = (cw - page_x).max(1);
        let ph = ch;
        for page in c.pages {
            let _ = MoveWindow(page, page_x, 0, pw, ph, true);
        }

        let lx = sc(20);
        let cw_in = (pw - sc(40)).max(sc(200));
        let lw = sc(136);
        let fx = lx + lw + sc(8);
        let fw = (lx + cw_in - fx).max(sc(100));
        let hh = sc(22);
        let rh = sc(24);
        let cb_h = sc(220);
        let ch_h = sc(20);
        let ud_w = sc(18);
        let mv = |h: HWND, x: i32, y: i32, w: i32, ht: i32| {
            let _ = MoveWindow(h, x, y, w.max(1), ht.max(1), true);
        };

        // --- Page 0: 外観 ---
        mv(c.grp_theme, lx, sc(16), cw_in, hh);
        mv(c.lbl_appearance, lx, sc(46), lw, rh);
        mv(c.appearance, fx, sc(46), fw, cb_h);
        mv(c.lbl_light_theme, lx, sc(78), lw, rh);
        mv(c.light_theme, fx, sc(78), fw, cb_h);
        mv(c.lbl_dark_theme, lx, sc(110), lw, rh);
        mv(c.dark_theme, fx, sc(110), fw, cb_h);

        mv(c.grp_font, lx, sc(152), lw, hh);
        mv(c.monospaced_only, fx, sc(152), fw, hh);
        mv(c.lbl_font, lx, sc(182), lw, rh);
        mv(c.font_name, fx, sc(182), fw, cb_h);
        mv(c.lbl_jp_font, lx, sc(214), lw, rh);
        mv(c.japanese_font, fx, sc(214), fw, cb_h);
        mv(c.lbl_font_size, lx, sc(246), lw, rh);
        mv(c.font_size_edit, fx, sc(246), sc(64), rh);
        mv(c.font_size_ud, fx + sc(64), sc(246), ud_w, rh);
        mv(c.lbl_font_size_unit, fx + sc(88), sc(246), sc(40), rh);
        mv(c.lbl_line_spacing, lx, sc(278), lw, rh);
        mv(c.line_spacing, fx, sc(278), sc(96), cb_h);
        mv(c.ligatures, lx, sc(314), cw_in, ch_h);
        mv(c.full_width_grid, lx, sc(342), cw_in, ch_h);
        mv(c.lbl_grid_help, lx + sc(18), sc(368), cw_in - sc(18), sc(44));

        // --- Page 1: エディタ ---
        let half_w = (cw_in - sc(12)) / 2;
        let col2_x = lx + half_w + sc(12);

        mv(c.grp_indent, lx, sc(16), cw_in, hh);
        mv(c.lbl_tab_width, lx, sc(46), lw, rh);
        mv(c.tab_width_edit, fx, sc(46), sc(56), rh);
        mv(c.tab_width_ud, fx + sc(56), sc(46), ud_w, rh);
        mv(c.soft_tabs, lx, sc(80), half_w + sc(24), ch_h);
        mv(c.auto_indent, col2_x + sc(24), sc(80), half_w - sc(24), ch_h);
        mv(c.auto_pairs, lx, sc(106), cw_in, ch_h);

        mv(c.grp_display, lx, sc(144), cw_in, hh);
        mv(c.wrap_lines, lx, sc(174), half_w, ch_h);
        mv(c.line_numbers, col2_x, sc(174), half_w, ch_h);
        mv(c.ruler, lx, sc(200), half_w, ch_h);
        mv(c.current_line, col2_x, sc(200), half_w, ch_h);
        mv(c.minimap, lx, sc(226), half_w, ch_h);
        mv(c.caret_blink, col2_x, sc(226), half_w, ch_h);
        mv(c.scroll_past_end, lx, sc(252), half_w, ch_h);
        mv(c.always_scroll_bars, col2_x, sc(252), half_w, ch_h);
        mv(c.brackets, lx, sc(278), half_w, ch_h);
        mv(c.same_word, col2_x, sc(278), half_w, ch_h);
        mv(c.page_guide, lx, sc(308), sc(166), ch_h);
        mv(c.page_guide_edit, lx + sc(172), sc(306), sc(60), rh);
        mv(c.page_guide_ud, lx + sc(232), sc(306), ud_w, rh);
        mv(c.lbl_page_guide_unit, lx + sc(256), sc(306), sc(110), rh);
        mv(c.lbl_caret_width, lx, sc(340), lw, rh);
        mv(c.caret_width, fx, sc(340), sc(140), cb_h);

        let third_w = cw_in / 3;
        mv(c.grp_invisibles, lx, sc(382), cw_in, hh);
        mv(c.inv_tabs, lx, sc(412), third_w, ch_h);
        mv(c.inv_spaces, lx + third_w, sc(412), third_w, ch_h);
        mv(c.inv_fullwidth, lx + third_w * 2, sc(412), third_w, ch_h);
        mv(c.inv_newlines, lx, sc(438), third_w, ch_h);
        mv(c.inv_eof, lx + third_w, sc(438), third_w, ch_h);

        // --- Page 2: ファイル ---
        mv(c.grp_new_doc, lx, sc(16), cw_in, hh);
        mv(c.lbl_encoding, lx, sc(46), lw, rh);
        mv(c.default_encoding, fx, sc(46), fw, cb_h);
        mv(c.lbl_eol, lx, sc(78), lw, rh);
        mv(c.default_eol, fx, sc(78), fw, cb_h);

        mv(c.grp_window, lx, sc(120), cw_in, hh);
        mv(c.show_status_bar, lx, sc(150), cw_in, ch_h);

        mv(c.grp_large_file, lx, sc(190), cw_in, hh);
        mv(c.lbl_large_file, lx, sc(220), sc(150), rh);
        mv(c.large_file_edit, lx + sc(156), sc(220), sc(72), rh);
        mv(c.large_file_ud, lx + sc(228), sc(220), ud_w, rh);
        mv(c.lbl_large_file_unit, lx + sc(252), sc(220), sc(110), rh);
        mv(c.lbl_large_file_note, lx, sc(252), cw_in, sc(44));

        mv(c.grp_saving, lx, sc(308), cw_in, hh);
        mv(c.trim_on_save, lx, sc(338), cw_in, ch_h);
        mv(c.final_newline, lx, sc(364), cw_in, ch_h);

        // --- Page 3: 詳細 ---
        let bh = sc(28);
        mv(c.grp_json, lx, sc(16), cw_in, hh);
        mv(c.btn_open_json, lx, sc(46), sc(170), bh);
        mv(c.lbl_json_note, lx, sc(82), cw_in, sc(40));

        mv(c.grp_themes_adv, lx, sc(138), cw_in, hh);
        mv(c.btn_open_themes, lx, sc(168), sc(130), bh);
        mv(c.btn_sample_theme, lx + sc(138), sc(168), sc(158), bh);
        mv(c.btn_reload_themes, lx + sc(304), sc(168), sc(106), bh);

        mv(c.grp_syntaxes_adv, lx, sc(214), cw_in, hh);
        mv(c.btn_open_syntaxes, lx, sc(244), sc(130), bh);
        mv(c.btn_reload_syntaxes, lx + sc(138), sc(244), sc(106), bh);
        mv(c.lbl_syntaxes_note, lx, sc(280), cw_in, sc(40));

        mv(c.grp_reset, lx, sc(336), cw_in, hh);
        mv(c.btn_reset, lx, sc(366), sc(220), bh);
    }
}

/// Switches the active page (0..4) and shows only the matching page.
pub fn select_tab(hwnd: HWND, index: usize) {
    let index = index.min(TAB_TITLES.len() - 1);
    let Some(c) = with_state(hwnd, |s: &mut PrefsWindow| {
        s.active_tab = index;
        s.controls
    }) else {
        return;
    };
    unsafe {
        let cur = SendMessageW(c.nav, LB_GETCURSEL, None, None).0;
        if cur != index as isize {
            SendMessageW(c.nav, LB_SETCURSEL, Some(WPARAM(index)), None);
        }
        let focus = GetFocus();
        let focus_in_hidden_page = !focus.is_invalid()
            && c.pages.iter().enumerate().any(|(i, &p)| {
                i != index && (focus == p || IsChild(p, focus).as_bool())
            });
        for (i, page) in c.pages.iter().enumerate() {
            let _ = ShowWindow(*page, if i == index { SW_SHOW } else { SW_HIDE });
        }
        if focus_in_hidden_page {
            let _ = SetFocus(Some(c.nav));
        }
    }
}

pub fn active_tab(hwnd: HWND) -> usize {
    with_state(hwnd, |s: &mut PrefsWindow| s.active_tab).unwrap_or(0)
}

// MARK: Sync UI <- Settings

fn sync_from_settings(hwnd: HWND) {
    let Some(c) = with_state(hwnd, |s: &mut PrefsWindow| s.controls) else {
        return;
    };
    let s = settings::current();
    let _guard = SyncGuard::enter();

    populate_theme_combos(hwnd, c);
    let filtered = s.show_monospaced_fonts_only;
    let Some((light_themes, dark_themes, families, rebuild)) = with_state(hwnd, |st: &mut PrefsWindow| {
        let rebuild = st.displayed_filter.replace(filtered) != Some(filtered);
        (st.light_themes.clone(), st.dark_themes.clone(), st.families.clone(), rebuild)
    }) else {
        return;
    };

    // Tab 0: 外観
    let app_idx = APPEARANCE_MODES
        .iter()
        .position(|(m, _)| *m == s.appearance)
        .unwrap_or(0);
    combo_select(c.appearance, app_idx);

    let lt_idx = light_themes
        .iter()
        .position(|n| n == &s.light_theme)
        .unwrap_or(0);
    combo_select(c.light_theme, lt_idx);

    let dt_idx = dark_themes
        .iter()
        .position(|n| n == &s.dark_theme)
        .unwrap_or(0);
    combo_select(c.dark_theme, dt_idx);

    set_checked(c.monospaced_only, filtered);
    sync_font_combo(
        c.font_name, "Consolas（システム等幅）", families.choices(filtered, false), &s.font_name, rebuild,
    );
    sync_font_combo(
        c.japanese_font, "既定（BIZ UDGothic / MS Gothic）", families.choices(filtered, true),
        &s.japanese_font_name, rebuild,
    );

    set_updown_pos(c.font_size_ud, (s.font_size.round() as i32).clamp(8, 48));
    combo_select(c.line_spacing, line_spacing_index(s.line_spacing));
    set_checked(c.ligatures, s.use_ligatures);
    set_checked(c.full_width_grid, s.full_width_grid);

    // Tab 1: エディタ
    set_updown_pos(c.tab_width_ud, (s.tab_width as i32).clamp(1, 16));
    set_checked(c.soft_tabs, s.soft_tabs);
    set_checked(c.auto_indent, s.auto_indent);
    set_checked(c.auto_pairs, s.auto_pairs);

    set_checked(c.wrap_lines, s.wrap_lines);
    set_checked(c.line_numbers, s.show_line_numbers);
    set_checked(c.ruler, s.show_ruler);
    set_checked(c.current_line, s.highlight_current_line);
    set_checked(c.minimap, s.show_minimap);
    set_checked(c.caret_blink, s.caret_blink);
    set_checked(c.scroll_past_end, s.scroll_past_end);
    set_checked(c.always_scroll_bars, s.always_show_scroll_bars);
    set_checked(c.brackets, s.highlight_brackets);
    set_checked(c.same_word, s.highlight_same_word);
    set_checked(c.page_guide, s.show_page_guide);
    set_updown_pos(c.page_guide_ud, (s.page_guide_column as i32).clamp(20, 400));
    unsafe {
        let _ = EnableWindow(c.page_guide_edit, s.show_page_guide);
        let _ = EnableWindow(c.page_guide_ud, s.show_page_guide);
    }
    let cw_idx = CARET_WIDTHS
        .iter()
        .enumerate()
        .min_by(|(_, (a, _)), (_, (b, _))| {
            (a - s.caret_width)
                .abs()
                .total_cmp(&(b - s.caret_width).abs())
        })
        .map_or(1, |(i, _)| i);
    combo_select(c.caret_width, cw_idx);

    set_checked(c.inv_tabs, s.invisibles.tabs);
    set_checked(c.inv_spaces, s.invisibles.spaces);
    set_checked(c.inv_fullwidth, s.invisibles.fullwidth_spaces);
    set_checked(c.inv_newlines, s.invisibles.newlines);
    set_checked(c.inv_eof, s.invisibles.end_of_file);

    // Tab 2: ファイル
    let enc_idx = ALL_ENCODINGS
        .iter()
        .position(|e| *e == s.default_encoding)
        .unwrap_or(0);
    combo_select(c.default_encoding, enc_idx);

    let eol_idx = ALL_LINE_ENDINGS
        .iter()
        .position(|e| *e == s.default_line_ending)
        .unwrap_or(0);
    combo_select(c.default_eol, eol_idx);

    set_checked(c.show_status_bar, s.show_status_bar);
    set_checked(c.trim_on_save, s.trim_on_save);
    set_checked(c.final_newline, s.final_newline_on_save);
    set_updown_pos(
        c.large_file_ud,
        (s.large_file_threshold_mb as i32).clamp(1, 2048),
    );
}

// MARK: Event handling (UI -> Settings)

fn handle_command(hwnd: HWND, id: u16, code: u16) {
    if id == ID_TAB {
        let Some(nav) = with_state(hwnd, |s: &mut PrefsWindow| s.controls.nav) else {
            return;
        };
        if code == LBN_SELCHANGE as u16 {
            let cur = unsafe { SendMessageW(nav, LB_GETCURSEL, None, None).0 };
            if cur >= 0 {
                select_tab(hwnd, cur as usize);
            }
        } else if code == LBN_SETFOCUS as u16 || code == LBN_KILLFOCUS as u16 {
            unsafe {
                let _ = InvalidateRect(Some(nav), None, false);
            }
        }
        return;
    }
    if is_syncing() {
        return;
    }
    let Some(c) = with_state(hwnd, |s: &mut PrefsWindow| s.controls) else {
        return;
    };

    if code == CBN_SELCHANGE as u16 {
        match id {
            ID_APPEARANCE => {
                if let Some(i) = combo_cursel(c.appearance) {
                    if let Some(&(mode, _)) = APPEARANCE_MODES.get(i) {
                        settings::update(|s| s.appearance = mode);
                    }
                }
            }
            ID_LIGHT_THEME => {
                if let Some(i) = combo_cursel(c.light_theme) {
                    let name = with_state(hwnd, |st: &mut PrefsWindow| st.light_themes.get(i).cloned()).flatten();
                    if let Some(name) = name {
                        settings::update(|s| s.light_theme = name);
                    }
                }
            }
            ID_DARK_THEME => {
                if let Some(i) = combo_cursel(c.dark_theme) {
                    let name = with_state(hwnd, |st: &mut PrefsWindow| st.dark_themes.get(i).cloned()).flatten();
                    if let Some(name) = name {
                        settings::update(|s| s.dark_theme = name);
                    }
                }
            }
            ID_FONT_NAME => {
                if let Some(fam) = selected_font(hwnd, c.font_name, false) {
                    settings::update(|s| s.font_name = fam);
                }
            }
            ID_JAPANESE_FONT => {
                if let Some(fam) = selected_font(hwnd, c.japanese_font, true) {
                    settings::update(|s| s.japanese_font_name = fam);
                }
            }
            ID_LINE_SPACING => {
                if let Some(i) = combo_cursel(c.line_spacing) {
                    if i < LINE_SPACING_COUNT {
                        let v = line_spacing_value(i);
                        settings::update(|s| s.line_spacing = v);
                    }
                }
            }
            ID_CARET_WIDTH => {
                if let Some(i) = combo_cursel(c.caret_width) {
                    if let Some(&(w, _)) = CARET_WIDTHS.get(i) {
                        settings::update(|s| s.caret_width = w);
                    }
                }
            }
            ID_DEFAULT_ENCODING => {
                if let Some(i) = combo_cursel(c.default_encoding) {
                    if let Some(&enc) = ALL_ENCODINGS.get(i) {
                        settings::update(|s| s.default_encoding = enc);
                    }
                }
            }
            ID_DEFAULT_EOL => {
                if let Some(i) = combo_cursel(c.default_eol) {
                    if let Some(&le) = ALL_LINE_ENDINGS.get(i) {
                        settings::update(|s| s.default_line_ending = le);
                    }
                }
            }
            _ => {}
        }
        return;
    }

    if code == BN_CLICKED as u16 {
        match id {
            ID_MONOSPACED_ONLY => {
                let on = is_checked(c.monospaced_only);
                settings::update(|s| s.show_monospaced_fonts_only = on);
            }
            ID_LIGATURES => {
                let on = is_checked(c.ligatures);
                settings::update(|s| s.use_ligatures = on);
            }
            ID_FULL_WIDTH_GRID => {
                let on = is_checked(c.full_width_grid);
                settings::update(|s| s.full_width_grid = on);
            }
            ID_SOFT_TABS => {
                let on = is_checked(c.soft_tabs);
                settings::update(|s| s.soft_tabs = on);
            }
            ID_AUTO_INDENT => {
                let on = is_checked(c.auto_indent);
                settings::update(|s| s.auto_indent = on);
            }
            ID_AUTO_PAIRS => {
                let on = is_checked(c.auto_pairs);
                settings::update(|s| s.auto_pairs = on);
            }
            ID_WRAP_LINES => {
                let on = is_checked(c.wrap_lines);
                settings::update(|s| s.wrap_lines = on);
            }
            ID_LINE_NUMBERS => {
                let on = is_checked(c.line_numbers);
                settings::update(|s| s.show_line_numbers = on);
            }
            ID_RULER => {
                let on = is_checked(c.ruler);
                settings::update(|s| s.show_ruler = on);
            }
            ID_CURRENT_LINE => {
                let on = is_checked(c.current_line);
                settings::update(|s| s.highlight_current_line = on);
            }
            ID_PAGE_GUIDE => {
                let on = is_checked(c.page_guide);
                unsafe {
                    let _ = EnableWindow(c.page_guide_edit, on);
                    let _ = EnableWindow(c.page_guide_ud, on);
                }
                settings::update(|s| s.show_page_guide = on);
            }
            ID_SCROLL_PAST_END => {
                let on = is_checked(c.scroll_past_end);
                settings::update(|s| s.scroll_past_end = on);
            }
            ID_ALWAYS_SCROLL_BARS => {
                let on = is_checked(c.always_scroll_bars);
                settings::update(|s| s.always_show_scroll_bars = on);
            }
            ID_BRACKETS => {
                let on = is_checked(c.brackets);
                settings::update(|s| s.highlight_brackets = on);
            }
            ID_SAME_WORD => {
                let on = is_checked(c.same_word);
                settings::update(|s| s.highlight_same_word = on);
            }
            ID_MINIMAP => {
                let on = is_checked(c.minimap);
                settings::update(|s| s.show_minimap = on);
            }
            ID_CARET_BLINK => {
                let on = is_checked(c.caret_blink);
                settings::update(|s| s.caret_blink = on);
            }
            ID_INV_TABS => {
                let on = is_checked(c.inv_tabs);
                settings::update(|s| s.invisibles.tabs = on);
            }
            ID_INV_SPACES => {
                let on = is_checked(c.inv_spaces);
                settings::update(|s| s.invisibles.spaces = on);
            }
            ID_INV_FULLWIDTH => {
                let on = is_checked(c.inv_fullwidth);
                settings::update(|s| s.invisibles.fullwidth_spaces = on);
            }
            ID_INV_NEWLINES => {
                let on = is_checked(c.inv_newlines);
                settings::update(|s| s.invisibles.newlines = on);
            }
            ID_INV_EOF => {
                let on = is_checked(c.inv_eof);
                settings::update(|s| s.invisibles.end_of_file = on);
            }
            ID_SHOW_STATUS_BAR => {
                let on = is_checked(c.show_status_bar);
                settings::update(|s| s.show_status_bar = on);
            }
            ID_TRIM_ON_SAVE => {
                let on = is_checked(c.trim_on_save);
                settings::update(|s| s.trim_on_save = on);
            }
            ID_FINAL_NEWLINE => {
                let on = is_checked(c.final_newline);
                settings::update(|s| s.final_newline_on_save = on);
            }
            ID_OPEN_SETTINGS_JSON => {
                if let Ok(path) = settings::ensure_settings_file() {
                    let _ = file::open_path_in_app(None, path);
                }
            }
            ID_OPEN_THEMES_DIR => {
                if let Some(dir) = settings::themes_dir() {
                    let _ = fs::create_dir_all(&dir);
                    open_folder_in_explorer(&dir);
                }
            }
            ID_CREATE_SAMPLE_THEME => {
                let _ = create_sample_theme(true);
            }
            ID_RELOAD_THEMES => {
                settings::reload_user_themes();
            }
            ID_OPEN_SYNTAXES_DIR => {
                if let Some(dir) = settings::syntaxes_dir() {
                    let _ = fs::create_dir_all(&dir);
                    open_folder_in_explorer(&dir);
                }
            }
            ID_RELOAD_SYNTAXES => {
                settings::reload_user_syntaxes();
            }
            ID_RESET_DEFAULTS => {
                settings::update(|s| *s = AppSettings::default_for(Platform::Windows));
            }
            _ => {}
        }
        return;
    }

    if code == EN_CHANGE as u16 || code == EN_KILLFOCUS as u16 {
        let commit_clamp = code == EN_KILLFOCUS as u16;
        match id {
            // The box shows whole sizes: a fractional size (from the Mac or the file) is kept
            // until a different size is entered.
            ID_FONT_SIZE_EDIT => apply_numeric_edit(c.font_size_edit, c.font_size_ud, 8, 48, commit_clamp, |v| {
                settings::update(|s| {
                    if s.font_size.round() as i32 != v {
                        s.font_size = v as f64;
                    }
                });
            }),
            ID_TAB_WIDTH_EDIT => apply_numeric_edit(c.tab_width_edit, c.tab_width_ud, 1, 16, commit_clamp, |v| {
                settings::update(|s| s.tab_width = v as usize);
            }),
            ID_PAGE_GUIDE_EDIT => apply_numeric_edit(c.page_guide_edit, c.page_guide_ud, 20, 400, commit_clamp, |v| {
                settings::update(|s| s.page_guide_column = v as usize);
            }),
            ID_LARGE_FILE_EDIT => apply_numeric_edit(c.large_file_edit, c.large_file_ud, 1, 2048, commit_clamp, |v| {
                settings::update(|s| s.large_file_threshold_mb = v as usize);
            }),
            _ => {}
        }
    }
}

fn apply_numeric_edit(
    edit: HWND,
    ud: HWND,
    min: i32,
    max: i32,
    clamp_and_rewrite: bool,
    apply: impl FnOnce(i32),
) {
    let text = get_window_text(edit);
    let parsed = text.trim().parse::<i32>().ok();
    match parsed {
        Some(v) if (min..=max).contains(&v) => {
            apply(v);
        }
        Some(v) if clamp_and_rewrite => {
            let clamped = v.clamp(min, max);
            {
                let _guard = SyncGuard::enter();
                set_updown_pos(ud, clamped);
            }
            apply(clamped);
        }
        None if clamp_and_rewrite => {
            let cur = unsafe { SendMessageW(ud, UDM_GETPOS32, None, None).0 as i32 }.clamp(min, max);
            let _guard = SyncGuard::enter();
            set_updown_pos(ud, cur);
        }
        _ => {}
    }
}

/// Writes `MyTheme.json` if missing, reloads user themes across all windows, and optionally opens
/// the file in LightWrite.
pub fn create_sample_theme(open_in_editor: bool) -> std::io::Result<PathBuf> {
    let path = settings::write_sample_theme()?;
    settings::reload_user_themes();
    if open_in_editor {
        let _ = file::open_path_in_app(None, path.clone());
    }
    Ok(path)
}

fn open_folder_in_explorer(dir: &std::path::Path) {
    let path_w = wide(&dir.to_string_lossy());
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

// MARK: Window procedures

/// Draws one page of the navigation list as Windows 11's Settings does: the selected page on a
/// rounded background with a short accent bar, the keyboard focus as a rounded outline (only when
/// keyboard cues are shown). Without Direct2D it is drawn with GDI.
unsafe fn draw_nav_item(hwnd: HWND, dis: &DRAWITEMSTRUCT) {
    if dis.itemID == u32::MAX {
        return;
    }
    let Some(dpi) = with_state(hwnd, |s: &mut PrefsWindow| s.dpi) else { return };
    let Some(title) = TAB_TITLES.get(dis.itemID as usize) else { return };
    let selected = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let focus = (dis.itemState.0 & ODS_FOCUS.0) != 0
        && (dis.itemState.0 & ODS_NOFOCUSRECT.0) == 0
        && GetFocus() == dis.hwndItem;
    let p = crate::chrome::Palette::from_theme(&settings::active_colors());
    let rc = dis.rcItem;
    let painted = crate::chrome::paint(dis.hDC, &rc, dpi, |c| {
        use crate::chrome::{rect_f, Font};
        let w = (rc.right - rc.left) as f32;
        let h = (rc.bottom - rc.top) as f32;
        c.fill(rect_f(0.0, 0.0, w, h), p.bg);
        let pill = rect_f(c.px(6.0), c.px(2.0), w - c.px(6.0), h - c.px(2.0));
        let radius = c.px(4.0);
        let mut ink = p.fg;
        if selected {
            c.fill_round(pill, radius, if p.high_contrast { p.accent } else { p.hover });
            let bar_h = c.px(16.0).min(pill.bottom - pill.top);
            let top = (h - bar_h) / 2.0;
            let bar = rect_f(pill.left, top, pill.left + c.px(3.0), top + bar_h);
            c.fill_round(bar, c.px(1.5), if p.high_contrast { p.hot_fg } else { p.accent });
            ink = p.hot_fg;
        }
        if focus {
            c.stroke_round(pill, radius, c.px(2.0), if p.high_contrast { p.fg } else { p.accent });
        }
        c.text_leading(rect_f(c.px(18.0), 0.0, w - c.px(8.0), h), title, Font::Ui, 13.0, ink);
    });
    match painted {
        crate::chrome::Painted::Yes => {}
        crate::chrome::Painted::No => draw_nav_item_gdi(hwnd, dis),
        crate::chrome::Painted::Retry => {
            draw_nav_item_gdi(hwnd, dis);
            let _ = InvalidateRect(Some(dis.hwndItem), None, false);
        }
    }
}

unsafe fn draw_nav_item_gdi(hwnd: HWND, dis: &DRAWITEMSTRUCT) {
    if dis.itemID == u32::MAX {
        return;
    }
    let Some((pal, fonts, dpi)) =
        with_state(hwnd, |s: &mut PrefsWindow| (s.brushes.palette, s.fonts, s.dpi))
    else {
        return;
    };
    let Some(title) = TAB_TITLES.get(dis.itemID as usize) else {
        return;
    };
    let hdc = dis.hDC;
    let rc = dis.rcItem;
    let selected = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let focus_rect =
        (dis.itemState.0 & ODS_FOCUS.0) != 0 && (dis.itemState.0 & ODS_NOFOCUSRECT.0) == 0;
    let list_focused = unsafe { GetFocus() } == dis.hwndItem;
    let hc = darkmode::high_contrast();

    unsafe {
        let nav_brush = CreateSolidBrush(pal.nav_bg);
        let _ = FillRect(hdc, &rc, nav_brush);
        let _ = DeleteObject(HGDIOBJ(nav_brush.0));

        let pad_x = scale_px(6, dpi);
        let pad_y = scale_px(2, dpi);
        let pill = RECT {
            left: rc.left + pad_x,
            top: rc.top + pad_y,
            right: (rc.right - pad_x).max(rc.left + pad_x),
            bottom: (rc.bottom - pad_y).max(rc.top + pad_y),
        };
        let item_bg = if selected {
            let bg = if list_focused || hc { pal.nav_sel_bg } else { pal.nav_sel_inactive_bg };
            let sel_brush = CreateSolidBrush(bg);
            let _ = FillRect(hdc, &pill, sel_brush);
            let _ = DeleteObject(HGDIOBJ(sel_brush.0));

            let bar_w = scale_px(3, dpi).max(2);
            let bar_pad_y = scale_px(7, dpi);
            let bar = RECT {
                left: pill.left,
                top: (rc.top + bar_pad_y).min(rc.bottom),
                right: (pill.left + bar_w).min(pill.right),
                bottom: (rc.bottom - bar_pad_y).max(rc.top),
            };
            if bar.bottom > bar.top && bar.right > bar.left {
                let acc_brush = CreateSolidBrush(pal.nav_accent);
                let _ = FillRect(hdc, &bar, acc_brush);
                let _ = DeleteObject(HGDIOBJ(acc_brush.0));
            }
            bg
        } else {
            pal.nav_bg
        };

        let font = if selected { fonts.ui_bold } else { fonts.ui };
        let old_font = SelectObject(hdc, HGDIOBJ(font.0));
        let old_bk = SetBkMode(hdc, TRANSPARENT);
        let fg = if hc && selected {
            COLORREF(GetSysColor(COLOR_HIGHLIGHTTEXT))
        } else {
            pal.fg
        };
        SetTextColor(hdc, fg);
        let mut text: Vec<u16> = title.encode_utf16().collect();
        let mut text_rc = RECT {
            left: rc.left + scale_px(18, dpi),
            top: rc.top,
            right: (rc.right - scale_px(8, dpi)).max(rc.left),
            bottom: rc.bottom,
        };
        DrawTextW(hdc, &mut text, &mut text_rc, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);

        if focus_rect {
            SetTextColor(hdc, fg);
            SetBkColor(hdc, item_bg);
            let focus_rc = RECT {
                left: pill.left + 1,
                top: pill.top + 1,
                right: (pill.right - 1).max(pill.left + 1),
                bottom: (pill.bottom - 1).max(pill.top + 1),
            };
            let _ = DrawFocusRect(hdc, &focus_rc);
        }

        if old_bk != 0 {
            SetBkMode(hdc, BACKGROUND_MODE(old_bk as u32));
        }
        SelectObject(hdc, old_font);
    }
}

unsafe fn paint_prefs_chrome(hwnd: HWND, hdc: HDC, fill_rc: &RECT) {
    let Some((nav_bg, border, dpi)) =
        with_state(hwnd, |s: &mut PrefsWindow| (s.brushes.nav_bg, s.brushes.border, s.dpi))
    else {
        return;
    };
    unsafe {
        let _ = FillRect(hdc, fill_rc, nav_bg);
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let div_x = scale_px(NAV_W_DIP, dpi);
        let divider = RECT { left: div_x, top: client.top, right: div_x + 1, bottom: client.bottom };
        let _ = FillRect(hdc, &divider, border);
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as u16;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u16;
                handle_command(hwnd, id, code);
                LRESULT(0)
            }
            WM_MEASUREITEM => {
                let mis = &mut *(lparam.0 as *mut MEASUREITEMSTRUCT);
                if mis.CtlID == ID_TAB as u32 {
                    let dpi = GetDpiForWindow(hwnd).max(96);
                    mis.itemHeight = scale_px(NAV_ITEM_H_DIP, dpi) as u32;
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_DRAWITEM => {
                let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                if dis.CtlID == ID_TAB as u32 {
                    draw_nav_item(hwnd, dis);
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_ERASEBKGND => {
                if darkmode::high_contrast() {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let hdc = HDC(wparam.0 as *mut c_void);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                paint_prefs_chrome(hwnd, hdc, &rc);
                LRESULT(1)
            }
            WM_PAINT => {
                if darkmode::high_contrast() {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint_prefs_chrome(hwnd, hdc, &ps.rcPaint);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_CTLCOLORLISTBOX => {
                if darkmode::high_contrast() {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let info = with_state(hwnd, |s: &mut PrefsWindow| {
                    (s.brushes.palette.fg, s.brushes.palette.nav_bg, s.brushes.nav_bg)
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
            WM_DPICHANGED => {
                let new_dpi = (((wparam.0 >> 16) & 0xFFFF) as u32).max(96);
                let suggested = &*(lparam.0 as *const RECT);
                let new_fonts = PrefsFonts::create(new_dpi);
                let controls = with_state(hwnd, |s: &mut PrefsWindow| {
                    s.fonts.destroy();
                    s.fonts = new_fonts;
                    s.dpi = new_dpi;
                    s.controls
                });
                if let Some(c) = controls {
                    apply_fonts_to_children(c, new_fonts);
                    let item_h = scale_px(NAV_ITEM_H_DIP, new_dpi);
                    SendMessageW(
                        c.nav,
                        LB_SETITEMHEIGHT,
                        Some(WPARAM(0)),
                        Some(LPARAM(item_h as isize)),
                    );
                }
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                layout_children(hwnd);
                LRESULT(0)
            }
            WM_SYSCOLORCHANGE => {
                // A contrast theme changed (or was switched on or off): the system colors are new.
                darkmode::refresh_high_contrast();
                app::refresh_theme_all_frames();
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_FONTCHANGE => {
                let families = Rc::new(enumerate_fonts());
                with_state(hwnd, |st: &mut PrefsWindow| {
                    st.families = families;
                    st.displayed_filter = None;
                });
                sync_from_settings(hwnd);
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                let contrast = darkmode::refresh_high_contrast();
                if settings::refresh_system_dark() | contrast {
                    app::refresh_theme_all_frames();
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_NCDESTROY => {
                PREFS_HWND.with(|h| {
                    if h.get() == hwnd {
                        h.set(HWND::default());
                    }
                });
                let _ = take_state::<PrefsWindow>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

extern "system" fn page_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                if let Ok(parent) = GetParent(hwnd) {
                    return SendMessageW(parent, msg, Some(wparam), Some(lparam));
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_NOTIFY => {
                let ptr = lparam.0 as *const NMHDR;
                if !ptr.is_null() && (*ptr).code == NM_CUSTOMDRAW {
                    // Check box text in dark mode (themes ignore `WM_CTLCOLORBTN`'s text color).
                    if let Some(r) = darkmode::custom_draw_button(lparam.0 as *const NMCUSTOMDRAW) {
                        return r;
                    }
                }
                if let Ok(parent) = GetParent(hwnd) {
                    return SendMessageW(parent, msg, Some(wparam), Some(lparam));
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_ERASEBKGND => {
                if darkmode::high_contrast() {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let brush = GetParent(hwnd)
                    .ok()
                    .and_then(|p| with_state(p, |s: &mut PrefsWindow| s.brushes.page_bg));
                if let Some(b) = brush {
                    let hdc = HDC(wparam.0 as *mut c_void);
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let _ = FillRect(hdc, &rc, b);
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CTLCOLORSTATIC => {
                if darkmode::high_contrast() {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let ctrl = HWND(lparam.0 as *mut c_void);
                let info = GetParent(hwnd).ok().and_then(|p| {
                    with_state(p, |s: &mut PrefsWindow| {
                        let pal = s.brushes.palette;
                        if s.controls.edits().contains(&ctrl) {
                            // Disabled numeric edit boxes send `WM_CTLCOLORSTATIC`.
                            (darkmode::blend(pal.fg, pal.edit_bg), pal.edit_bg, s.brushes.edit_bg)
                        } else if s.controls.notes().contains(&ctrl) {
                            (pal.muted, pal.page_bg, s.brushes.page_bg)
                        } else {
                            (pal.fg, pal.page_bg, s.brushes.page_bg)
                        }
                    })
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
                if darkmode::high_contrast() {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let info = GetParent(hwnd).ok().and_then(|p| {
                    with_state(p, |s: &mut PrefsWindow| {
                        (s.brushes.palette.fg, s.brushes.palette.page_bg, s.brushes.page_bg)
                    })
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
                let info = GetParent(hwnd).ok().and_then(|p| {
                    with_state(p, |s: &mut PrefsWindow| {
                        (s.brushes.palette.fg, s.brushes.palette.edit_bg, s.brushes.edit_bg)
                    })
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
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// MARK: Win32 control helpers

fn scale_px(dip: i32, dpi: u32) -> i32 {
    ((dip as f32) * (dpi as f32) / 96.0).round() as i32
}

unsafe fn create_font(dpi: u32, size_dip: i32, weight: i32) -> HFONT {
    let mut lf = LOGFONTW {
        lfHeight: -scale_px(size_dip, dpi),
        lfWeight: weight,
        lfCharSet: DEFAULT_CHARSET,
        lfQuality: CLEARTYPE_QUALITY,
        lfPitchAndFamily: DEFAULT_PITCH.0 | FF_DONTCARE.0,
        ..Default::default()
    };
    for (dst, src) in lf.lfFaceName.iter_mut().zip("Yu Gothic UI".encode_utf16()) {
        *dst = src;
    }
    unsafe { CreateFontIndirectW(&lf) }
}

fn apply_fonts_to_children(c: Controls, fonts: PrefsFonts) {
    unsafe {
        for h in c.ui_font_targets() {
            SendMessageW(h, WM_SETFONT, Some(WPARAM(fonts.ui.0 as usize)), Some(LPARAM(1)));
        }
        for h in c.headings() {
            SendMessageW(h, WM_SETFONT, Some(WPARAM(fonts.heading.0 as usize)), Some(LPARAM(1)));
        }
    }
}

fn combo_clear(cb: HWND) {
    unsafe {
        SendMessageW(cb, CB_RESETCONTENT, None, None);
    }
}

fn combo_add(cb: HWND, text: &str) {
    let w = wide(text);
    unsafe {
        SendMessageW(cb, CB_ADDSTRING, None, Some(LPARAM(w.as_ptr() as isize)));
    }
}

fn combo_select(cb: HWND, idx: usize) {
    unsafe {
        SendMessageW(cb, CB_SETCURSEL, Some(WPARAM(idx)), None);
    }
}

fn combo_cursel(cb: HWND) -> Option<usize> {
    let r = unsafe { SendMessageW(cb, CB_GETCURSEL, None, None).0 };
    if r >= 0 { Some(r as usize) } else { None }
}

fn set_checked(btn: HWND, on: bool) {
    let state = if on { BST_CHECKED.0 } else { BST_UNCHECKED.0 };
    unsafe {
        SendMessageW(btn, BM_SETCHECK, Some(WPARAM(state as usize)), None);
    }
}

fn is_checked(btn: HWND) -> bool {
    unsafe { SendMessageW(btn, BM_GETCHECK, None, None).0 == BST_CHECKED.0 as isize }
}

fn set_updown_pos(ud: HWND, val: i32) {
    unsafe {
        SendMessageW(ud, UDM_SETPOS32, None, Some(LPARAM(val as isize)));
    }
}

fn get_window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let n = GetWindowTextW(hwnd, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

// MARK: Programmatic control helpers for selftest (no message boxes)

fn control_hwnd(hwnd: HWND, id: u16) -> Option<HWND> {
    with_state(hwnd, |s: &mut PrefsWindow| s.controls.by_id(id)).flatten()
}

/// Selects item `index` in the navigation list box and fires `LBN_SELCHANGE`.
pub fn select_nav_item(hwnd: HWND, index: usize) -> bool {
    let Some(nav) = with_state(hwnd, |s: &mut PrefsWindow| s.controls.nav) else {
        return false;
    };
    unsafe {
        let count = SendMessageW(nav, LB_GETCOUNT, None, None).0;
        if count <= 0 || index >= count as usize {
            return false;
        }
        SendMessageW(nav, LB_SETCURSEL, Some(WPARAM(index)), None);
        let wp = ((LBN_SELCHANGE as usize) << 16) | (ID_TAB as usize);
        SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(wp)), Some(LPARAM(nav.0 as isize)));
    }
    true
}

pub fn nav_item_count(hwnd: HWND) -> usize {
    let Some(nav) = with_state(hwnd, |s: &mut PrefsWindow| s.controls.nav) else {
        return 0;
    };
    unsafe { SendMessageW(nav, LB_GETCOUNT, None, None).0.max(0) as usize }
}

pub fn is_page_visible(hwnd: HWND, index: usize) -> bool {
    let Some(page) = with_state(hwnd, |s: &mut PrefsWindow| s.controls.pages.get(index).copied()).flatten() else {
        return false;
    };
    unsafe { IsWindowVisible(page).as_bool() }
}

/// Simulates clicking a push button or checkbox in the Settings dialog.
pub fn click_control(hwnd: HWND, id: u16) -> bool {
    let Some(ctrl) = control_hwnd(hwnd, id) else {
        return false;
    };
    unsafe {
        let style = GetWindowLongPtrW(ctrl, GWL_STYLE) as u32 & 0x0F;
        if style == BS_AUTOCHECKBOX as u32 {
            let next = !is_checked(ctrl);
            set_checked(ctrl, next);
            let wp = ((BN_CLICKED as usize) << 16) | (id as usize);
            SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(wp)), Some(LPARAM(ctrl.0 as isize)));
        } else {
            let wp = ((BN_CLICKED as usize) << 16) | (id as usize);
            SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(wp)), Some(LPARAM(ctrl.0 as isize)));
        }
    }
    true
}

/// Selects an item by index in a combobox and fires `CBN_SELCHANGE`.
pub fn select_combo_by_index(hwnd: HWND, id: u16, idx: usize) -> bool {
    let Some(ctrl) = control_hwnd(hwnd, id) else {
        return false;
    };
    unsafe {
        let count = SendMessageW(ctrl, CB_GETCOUNT, None, None).0;
        if count <= 0 || idx >= count as usize {
            return false;
        }
        SendMessageW(ctrl, CB_SETCURSEL, Some(WPARAM(idx)), None);
        let wp = ((CBN_SELCHANGE as usize) << 16) | (id as usize);
        SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(wp)), Some(LPARAM(ctrl.0 as isize)));
    }
    true
}

/// Selects an item matching `text` in a combobox and fires `CBN_SELCHANGE`.
pub fn select_combo_by_text(hwnd: HWND, id: u16, text: &str) -> bool {
    let items = combo_items(hwnd, id);
    let Some(idx) = items.iter().position(|s| s == text) else {
        return false;
    };
    select_combo_by_index(hwnd, id, idx)
}

/// Sets the text of a numeric edit control and triggers commit (`EN_CHANGE` + `EN_KILLFOCUS`).
pub fn set_edit_value(hwnd: HWND, id: u16, text: &str) -> bool {
    let Some(ctrl) = control_hwnd(hwnd, id) else {
        return false;
    };
    let w = wide(text);
    unsafe {
        let _ = SetWindowTextW(ctrl, PCWSTR(w.as_ptr()));
        let wp_kf = ((EN_KILLFOCUS as usize) << 16) | (id as usize);
        SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(wp_kf)), Some(LPARAM(ctrl.0 as isize)));
    }
    true
}

pub fn control_checked(hwnd: HWND, id: u16) -> Option<bool> {
    control_hwnd(hwnd, id).map(is_checked)
}

pub fn control_text(hwnd: HWND, id: u16) -> Option<String> {
    control_hwnd(hwnd, id).map(get_window_text)
}

pub fn control_enabled(hwnd: HWND, id: u16) -> Option<bool> {
    control_hwnd(hwnd, id).map(|h| unsafe { IsWindowEnabled(h).as_bool() })
}

pub fn combo_selected_index(hwnd: HWND, id: u16) -> Option<usize> {
    control_hwnd(hwnd, id).and_then(combo_cursel)
}

pub fn combo_items(hwnd: HWND, id: u16) -> Vec<String> {
    let Some(ctrl) = control_hwnd(hwnd, id) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    unsafe {
        let count = SendMessageW(ctrl, CB_GETCOUNT, None, None).0;
        if count <= 0 {
            return out;
        }
        for i in 0..(count as usize) {
            let len = SendMessageW(ctrl, CB_GETLBTEXTLEN, Some(WPARAM(i)), None).0;
            if len < 0 {
                continue;
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let n = SendMessageW(
                ctrl,
                CB_GETLBTEXT,
                Some(WPARAM(i)),
                Some(LPARAM(buf.as_mut_ptr() as isize)),
            )
            .0;
            if n >= 0 {
                out.push(String::from_utf16_lossy(&buf[..(n as usize)]));
            }
        }
    }
    out
}
