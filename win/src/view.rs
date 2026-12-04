//! The editor: a child window that draws the document on the cell grid and edits it.
//!
//! Positions on screen are visual rows (wrapped rows when wrapping). The scroll position is the
//! first visible row plus a pixel offset inside it, so a 1 GB document (millions of rows) keeps
//! exact positions; cells and rows come only from the core's layout, as on the Mac.

use std::ffi::c_void;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lightwrite_core::layout::{CellWalker, LayoutParams, Mark};
use lightwrite_core::load::{LineEnding, TextEncoding};
use lightwrite_core::model::{EditKind, Selection, TextChange, TextEdit, TextModel};
use lightwrite_core::nav::TextNavigation;
use lightwrite_core::PieceTable;
use lightwrite_editor::layout::{EditorLayout, LineEntry, Overlay, Widths};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::MK_SHIFT;
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::Ime::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

use crate::app;
use crate::clipboard;
use crate::commands::Command;
use crate::frame;
use crate::render::{DrawCtx, RowText};
use crate::text::{self, Fonts, Metrics, CELLS_PER_HALF};
use crate::util::{color, hi, lo, log, rect, set_state, take_state, with_state};

const CLASS: PCWSTR = w!("LightWriteView");
const TOP_INSET: f32 = 4.0;
const TEXT_INSET: f32 = 8.0;
const TAB_WIDTH: usize = 4;
const TIMER_MEASURE: usize = 2;
const DEFAULT_FONT_SIZE: f32 = 15.0;

// "Paper" theme until themes arrive (stage 4c/4g).
const BG: u32 = 0xFCFCFB;
const FG: u32 = 0x24292F;
const CURRENT_LINE: u32 = 0xF2F4F7;
const SELECTION: u32 = 0xCFE3FF;
const CARET: u32 = 0x1F6FEB;
const GUTTER_BG: u32 = 0xF7F7F5;
const GUTTER_FG: u32 = 0xA0A6AD;
const GUTTER_CURRENT: u32 = 0x3B4148;
const GUTTER_BORDER: u32 = 0xECECEA;
const TARGET_CLAUSE: u32 = 0xB4D7FF;

/// IME composition shown inside the caret line.
struct Comp {
    text: Vec<u16>,
    attrs: Vec<u8>,
    /// Cursor in UTF-16 units of `text`.
    cursor: usize,
    /// Line and byte in the line where the composition sits.
    line: usize,
    at: usize,
}

struct Target {
    rt: ID2D1HwndRenderTarget,
    fg: ID2D1SolidColorBrush,
    color: ID2D1SolidColorBrush,
    misc: ID2D1SolidColorBrush,
    size: (u32, u32),
}

/// What a loaded document came with (kept for saving, stage 4c).
pub struct FileInfo {
    pub encoding: TextEncoding,
    pub has_bom: bool,
    pub line_ending: LineEnding,
}

pub struct View {
    hwnd: HWND,
    pub model: TextModel,
    pub path: Option<PathBuf>,
    pub file: FileInfo,
    saved_state: u64,
    layout: EditorLayout,
    widths: Widths,
    fonts: Fonts,
    font_size: f32,
    wrap: bool,
    target: Option<Target>,
    lost_targets: u32,
    dpi: f32,
    /// First visible row and the pixels (DIPs) of it scrolled above the top.
    scroll_row: usize,
    scroll_sub: f32,
    scroll_x: f32,
    /// Column (cells from the row start) kept by vertical moves.
    goal_x: Option<f64>,
    comp: Option<Comp>,
    high_surrogate: Option<u16>,
    dragging: bool,
    pub(crate) measuring: bool,
    // Work left for after the state is released (it sends messages).
    title_changed: bool,
    scrollbars_changed: bool,
    /// Time of each `render` up to `EndDraw` (the benchmark reads it).
    pub build_ms: Vec<f64>,
}

pub fn register() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_IBEAM)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(Error::from_thread());
        }
        Ok(())
    }
}

pub fn is_view(hwnd: HWND) -> bool {
    let mut name = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut name) } as usize;
    String::from_utf16_lossy(&name[..n]) == "LightWriteView"
}

pub fn create(parent: HWND, path: Option<PathBuf>) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_HSCROLL | WS_CLIPSIBLINGS,
            0,
            0,
            100,
            100,
            Some(parent),
            None,
            Some(instance.into()),
            None,
        )?;
        let view = View::new(hwnd, path)?;
        set_state(hwnd, view);
        finish(hwnd);
        Ok(hwnd)
    }
}

/// File name and whether there are unsaved changes, for the window title.
pub fn title_info(view: HWND) -> Option<(String, bool)> {
    with_state(view, |v: &mut View| {
        let name = v.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        (name.unwrap_or_else(|| "名称未設定".into()), v.is_dirty())
    })
}

pub fn command(view: HWND, cmd: Command) {
    with_state(view, |v: &mut View| v.command(cmd));
    finish(view);
}

/// Runs `f` on the view's state, then the work that must wait until it is released.
pub fn with_view<R>(view: HWND, f: impl FnOnce(&mut View) -> R) -> Option<R> {
    let r = with_state(view, f);
    finish(view);
    r
}

/// Work that sends messages (title, scroll bars), done with the state released.
fn finish(hwnd: HWND) {
    let Some((title, bars)) = with_state(hwnd, |v: &mut View| {
        let r = (v.title_changed, v.scrollbars_changed.then(|| v.scroll_infos()));
        v.title_changed = false;
        v.scrollbars_changed = false;
        r
    }) else {
        return;
    };
    unsafe {
        if let Some((vert, horz)) = bars {
            SetScrollInfo(hwnd, SB_VERT, &vert, true);
            SetScrollInfo(hwnd, SB_HORZ, &horz, true);
        }
        if title {
            if let Ok(parent) = GetParent(hwnd) {
                frame::update_title(parent);
            }
        }
    }
}

fn utf8_len(units: &[u16]) -> usize {
    char::decode_utf16(units.iter().copied()).map(|c| c.map_or(3, char::len_utf8)).sum()
}

impl View {
    fn new(hwnd: HWND, path: Option<PathBuf>) -> Result<View> {
        let (table, file) = match &path {
            Some(p) => match lightwrite_core::load::load_file(p) {
                Ok(t) => {
                    let file = FileInfo { encoding: t.encoding, has_bom: t.has_bom, line_ending: t.line_ending };
                    let table =
                        if t.buffer.is_empty() { PieceTable::new() } else { PieceTable::from_buffer(Arc::new(t.buffer)) };
                    (table, file)
                }
                Err(e) => {
                    // Stage 4c reports this in a dialog.
                    log(&format!("cannot open {}: {e}", p.display()));
                    (PieceTable::new(), FileInfo::default())
                }
            },
            None => (PieceTable::new(), FileInfo::default()),
        };
        let model = TextModel::new(table);
        let sh = app::shared();
        let fonts = Fonts::new(&sh.dw, "Consolas", DEFAULT_FONT_SIZE, "BIZ UDGothic,MS Gothic", 1.3)?;
        let widths = make_widths(&sh.dw, &fonts, false);
        let params = LayoutParams::new(TAB_WIDTH, None, CELLS_PER_HALF);
        let layout = EditorLayout::new(params, model.table(), &widths);
        let saved_state = model.state_id();
        Ok(View {
            hwnd,
            model,
            path,
            file,
            saved_state,
            layout,
            widths,
            fonts,
            font_size: DEFAULT_FONT_SIZE,
            wrap: false,
            target: None,
            lost_targets: 0,
            dpi: unsafe { GetDpiForWindow(hwnd) } as f32,
            scroll_row: 0,
            scroll_sub: 0.0,
            scroll_x: 0.0,
            goal_x: None,
            comp: None,
            high_surrogate: None,
            dragging: false,
            measuring: false,
            title_changed: true,
            scrollbars_changed: true,
            build_ms: Vec::new(),
        })
    }

    pub fn is_dirty(&self) -> bool {
        self.model.state_id() != self.saved_state
    }

    fn m(&self) -> Metrics {
        self.fonts.m
    }

    fn scale(&self) -> f32 {
        self.dpi / 96.0
    }

    /// Client size in DIPs.
    fn client_size(&self) -> (f32, f32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        let s = self.scale();
        ((r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s)
    }

    fn gutter_width(&self) -> f32 {
        let digits = self.model.table().line_count().to_string().len().max(3) as f32;
        let m = self.m();
        (digits * m.half + m.half * 2.2).ceil()
    }

    fn origin_x(&self) -> f32 {
        self.gutter_width() + TEXT_INSET - self.scroll_x
    }

    fn text_width(&self) -> f32 {
        (self.client_size().0 - self.gutter_width() - TEXT_INSET - self.m().half).max(self.m().half * 8.0)
    }

    fn visible_rows(&self) -> usize {
        ((self.client_size().1 - TOP_INSET) / self.m().line_height).floor().max(1.0) as usize
    }

    fn params(&self) -> LayoutParams {
        let wrap = self.wrap.then(|| ((self.text_width() / self.m().cell).floor() as usize).max(CELLS_PER_HALF * 8));
        LayoutParams::new(TAB_WIDTH, wrap, CELLS_PER_HALF)
    }

    pub(crate) fn total_rows(&self) -> usize {
        self.layout.total_rows(self.model.table())
    }

    /// Lays out again after a change of parameters (window width while wrapping, fonts).
    fn reconfigure(&mut self, widths_changed: bool) {
        let params = self.params();
        self.layout.configure(params, widths_changed, self.model.table(), &self.widths);
        self.schedule_measure();
        self.scrollbars_changed = true;
        self.invalidate();
    }

    fn schedule_measure(&mut self) {
        if !self.measuring && self.layout.is_measuring_wrap(self.model.table()) {
            self.measuring = true;
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_MEASURE, 1, None);
            }
        }
    }

    pub(crate) fn measure_tick(&mut self) {
        let more = self.layout.measure_step(self.model.table(), &self.widths, Duration::from_millis(12));
        self.scrollbars_changed = true;
        self.invalidate();
        if !more {
            self.measuring = false;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_MEASURE);
            }
        }
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn entry(&mut self, line: usize) -> Rc<LineEntry> {
        self.layout.entry(line, self.model.table(), &self.widths)
    }

    // MARK: Positions

    /// Visual row and cells from the row start of a document offset (with the composition at the caret).
    pub(crate) fn visual_of(&mut self, offset: usize) -> (usize, f64) {
        let table = self.model.table();
        let line = table.line_at(offset.min(table.len()));
        let mut rel = offset - table.line_start(line);
        if let Some(c) = &self.comp {
            if c.line == line && rel >= c.at {
                rel += utf8_len(&c.text[..c.cursor]);
            }
        }
        let e = self.entry(line);
        let (cell, sub) = self.layout.cell_and_row(&e, rel, &self.widths);
        let start = EditorLayout::row_start(&e, sub);
        (self.layout.first_row(line) + sub, cell as f64 - start.cell as f64)
    }

    /// Document offset nearest to a visual row and cells from its start.
    pub(crate) fn offset_at(&mut self, row: usize, x: f64) -> usize {
        let row = row.min(self.total_rows().saturating_sub(1));
        let pos = self.layout.position(row, self.model.table());
        let e = self.entry(pos.line);
        let start = EditorLayout::row_start(&e, pos.sub);
        let rel = self.layout.byte_at(&e, pos.sub, start.cell as f64 + x.max(0.0), &self.widths);
        let table = self.model.table();
        table.line_start(pos.line) + rel.min(table.line_range(pos.line).len())
    }

    pub(crate) fn head(&self) -> usize {
        self.model.selections().last().map_or(0, |s| s.head)
    }

    // MARK: Scrolling

    fn max_top_row(&self) -> usize {
        self.total_rows().saturating_sub(1)
    }

    pub(crate) fn scroll_by_rows(&mut self, delta: f64) {
        let lh = self.m().line_height as f64;
        let pos = (self.scroll_row as f64 + self.scroll_sub as f64 / lh + delta).clamp(0.0, self.max_top_row() as f64);
        self.scroll_row = pos.floor() as usize;
        self.scroll_sub = ((pos - pos.floor()) * lh) as f32;
        self.scrollbars_changed = true;
        self.invalidate();
    }

    fn scroll_x_by(&mut self, dx: f32) {
        self.scroll_x = (self.scroll_x + dx).max(0.0);
        self.scrollbars_changed = true;
        self.invalidate();
    }

    fn scroll_to_caret(&mut self) {
        let (row, x) = self.visual_of(self.head());
        let visible = self.visible_rows();
        if row < self.scroll_row || (row == self.scroll_row && self.scroll_sub > 0.0) {
            self.scroll_row = row;
            self.scroll_sub = 0.0;
        } else if row >= self.scroll_row + visible {
            self.scroll_row = row + 1 - visible;
            self.scroll_sub = 0.0;
        }
        if !self.wrap {
            let m = self.m();
            let px = x as f32 * m.cell;
            let w = self.text_width();
            if px < self.scroll_x {
                self.scroll_x = (px - m.half * 8.0).max(0.0);
            } else if px > self.scroll_x + w {
                self.scroll_x = px - w + m.half * 8.0;
            }
        } else {
            self.scroll_x = 0.0;
        }
        self.scrollbars_changed = true;
        self.invalidate();
    }

    fn scroll_infos(&self) -> (SCROLLINFO, SCROLLINFO) {
        let visible = self.visible_rows() as i32;
        let total = self.total_rows().min(i32::MAX as usize / 2) as i32;
        let vert = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: (total + visible - 2).max(0),
            nPage: visible as u32,
            nPos: self.scroll_row.min(i32::MAX as usize) as i32,
            nTrackPos: 0,
        };
        let m = self.m();
        let w = self.text_width();
        let content = if self.wrap { 0.0 } else { self.layout.max_cells() as f32 * m.cell };
        let horz = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: (content + w) as i32,
            nPage: w as u32,
            nPos: self.scroll_x as i32,
            nTrackPos: 0,
        };
        (vert, horz)
    }

    fn on_scroll(&mut self, bar: SCROLLBAR_CONSTANTS, code: u32) {
        let mut si = SCROLLINFO { cbSize: size_of::<SCROLLINFO>() as u32, fMask: SIF_ALL, ..Default::default() };
        unsafe {
            let _ = GetScrollInfo(self.hwnd, bar, &mut si);
        }
        let vertical = bar == SB_VERT;
        let (line, page) = if vertical { (1.0, self.visible_rows() as f64) } else { (self.m().half as f64 * 4.0, self.text_width() as f64) };
        let delta = match SCROLLBAR_COMMAND(code as i32) {
            SB_LINEUP => -line,
            SB_LINEDOWN => line,
            SB_PAGEUP => -page,
            SB_PAGEDOWN => page,
            SB_THUMBTRACK | SB_THUMBPOSITION => {
                if vertical {
                    self.scroll_row = (si.nTrackPos.max(0) as usize).min(self.max_top_row());
                    self.scroll_sub = 0.0;
                } else {
                    self.scroll_x = si.nTrackPos.max(0) as f32;
                }
                self.scrollbars_changed = true;
                self.invalidate();
                return;
            }
            SB_TOP => f64::MIN / 4.0,
            SB_BOTTOM => f64::MAX / 4.0,
            _ => return,
        };
        if vertical {
            self.scroll_by_rows(delta);
        } else {
            self.scroll_x_by(delta as f32);
        }
    }

    // MARK: Editing

    fn after_change(&mut self, change: Option<TextChange>) {
        if let Some(change) = change {
            self.layout.apply(change, self.model.table(), &self.widths);
            self.schedule_measure();
        }
        self.goal_x = None;
        self.title_changed = true;
        self.scroll_to_caret();
    }

    /// Replaces every selection with `text`.
    pub fn insert_text(&mut self, text: &str, kind: EditKind) {
        let mut edits: Vec<TextEdit> = self.model.selections().iter().map(|s| TextEdit::new(s.range(), text)).collect();
        edits.sort_by_key(|e| e.range.start);
        let r = self.model.apply(&edits, kind);
        self.after_change(r.change);
    }

    pub(crate) fn delete(&mut self, forward: bool) {
        let table = self.model.table();
        let mut edits: Vec<TextEdit> = self
            .model
            .selections()
            .iter()
            .map(|s| {
                let r = if !s.is_empty() {
                    s.range()
                } else if forward {
                    s.head..TextNavigation::next_character(table, s.head)
                } else {
                    TextNavigation::previous_character(table, s.head)..s.head
                };
                TextEdit::new(r, "")
            })
            .filter(|e| !e.range.is_empty())
            .collect();
        if edits.is_empty() {
            return;
        }
        edits.sort_by_key(|e| e.range.start);
        edits.dedup_by(|b, a| b.range.start < a.range.end);
        let kind = if forward { EditKind::DeleteForward } else { EditKind::DeleteBackward };
        let r = self.model.apply(&edits, kind);
        self.after_change(r.change);
    }

    pub fn selected_text(&self) -> String {
        let table = self.model.table();
        let mut sels: Vec<&Selection> = self.model.selections().iter().filter(|s| !s.is_empty()).collect();
        sels.sort_by_key(|s| s.range().start);
        sels.iter().map(|s| table.string_in(s.range())).collect::<Vec<_>>().join("\n")
    }

    pub fn command(&mut self, cmd: Command) {
        match cmd {
            Command::Undo => {
                let c = self.model.undo();
                self.after_change(c);
            }
            Command::Redo => {
                let c = self.model.redo();
                self.after_change(c);
            }
            Command::Copy => {
                let t = self.selected_text();
                if !t.is_empty() {
                    clipboard::set_text(self.hwnd, &t);
                }
            }
            Command::Cut => {
                let t = self.selected_text();
                if !t.is_empty() && clipboard::set_text(self.hwnd, &t) {
                    self.insert_text("", EditKind::Other);
                }
            }
            Command::Paste => {
                if let Some(t) = clipboard::get_text(self.hwnd) {
                    self.insert_text(&t, EditKind::Other);
                }
            }
            Command::SelectAll => {
                let len = self.model.table().len();
                self.model.set_selections(vec![Selection::new(0, len)]);
                self.invalidate();
            }
            Command::ToggleWrap => self.set_wrap(!self.wrap),
            Command::FontBigger => self.set_font_size(self.font_size + 1.0),
            Command::FontSmaller => self.set_font_size(self.font_size - 1.0),
            Command::FontReset => self.set_font_size(DEFAULT_FONT_SIZE),
            Command::NewWindow | Command::Close | Command::Exit => {}
        }
    }

    pub fn set_wrap(&mut self, on: bool) {
        if self.wrap == on {
            return;
        }
        self.wrap = on;
        self.scroll_x = 0.0;
        self.reconfigure(false);
        self.scroll_to_caret();
    }

    pub fn is_wrapping(&self) -> bool {
        self.wrap
    }

    fn set_font_size(&mut self, size: f32) {
        let size = size.clamp(6.0, 72.0);
        let sh = app::shared();
        let Ok(fonts) = Fonts::new(&sh.dw, "Consolas", size, "BIZ UDGothic,MS Gothic", 1.3) else { return };
        self.font_size = size;
        self.widths = make_widths(&sh.dw, &fonts, self.widths.full_width_grid());
        self.fonts = fonts;
        self.reconfigure(true);
        self.scroll_to_caret();
    }

    // MARK: Caret movement

    pub(crate) fn set_caret(&mut self, offset: usize, extend: bool) {
        let anchor = if extend { self.model.selections().last().map_or(offset, |s| s.anchor) } else { offset };
        self.model.set_selections(vec![Selection::new(anchor, offset)]);
        self.scroll_to_caret();
    }

    fn move_vertical(&mut self, rows: isize, extend: bool) {
        let (row, x) = self.visual_of(self.head());
        let goal = self.goal_x.unwrap_or(x);
        let target = (row as isize + rows).clamp(0, self.total_rows() as isize - 1) as usize;
        let offset = if rows < 0 && row == 0 {
            0
        } else if rows > 0 && row + 1 >= self.total_rows() {
            self.model.table().len()
        } else {
            self.offset_at(target, goal)
        };
        self.set_caret(offset, extend);
        self.goal_x = Some(goal);
    }

    /// Handles a navigation or editing key; false if it is not one.
    pub fn key(&mut self, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> bool {
        let table = self.model.table();
        let head = self.head();
        let sel = self.model.selections().last().copied().unwrap_or(Selection::caret(0));
        match vk {
            VK_LEFT => {
                let to = if !sel.is_empty() && !shift {
                    sel.range().start
                } else if ctrl {
                    TextNavigation::previous_word(table, head)
                } else {
                    TextNavigation::previous_character(table, head)
                };
                self.set_caret(to, shift);
                self.goal_x = None;
            }
            VK_RIGHT => {
                let to = if !sel.is_empty() && !shift {
                    sel.range().end
                } else if ctrl {
                    TextNavigation::next_word(table, head)
                } else {
                    TextNavigation::next_character(table, head)
                };
                self.set_caret(to, shift);
                self.goal_x = None;
            }
            VK_UP => self.move_vertical(-1, shift),
            VK_DOWN => self.move_vertical(1, shift),
            VK_PRIOR => self.move_vertical(-(self.visible_rows() as isize - 1).max(1), shift),
            VK_NEXT => self.move_vertical((self.visible_rows() as isize - 1).max(1), shift),
            VK_HOME | VK_END if ctrl => {
                let to = if vk == VK_HOME { 0 } else { table.len() };
                self.set_caret(to, shift);
                self.goal_x = None;
            }
            VK_HOME => {
                let (row, _) = self.visual_of(head);
                let to = self.offset_at(row, 0.0);
                self.set_caret(to, shift);
                self.goal_x = None;
            }
            VK_END => {
                let (row, _) = self.visual_of(head);
                let to = self.offset_at(row, f64::MAX / 4.0);
                self.set_caret(to, shift);
                self.goal_x = None;
            }
            VK_BACK => self.delete(false),
            VK_DELETE => self.delete(true),
            VK_RETURN => self.insert_text("\n", EditKind::Typing),
            VK_TAB if !ctrl => self.insert_text("\t", EditKind::Typing),
            _ => return false,
        }
        self.invalidate();
        true
    }

    pub(crate) fn char_input(&mut self, u: u16) {
        // A character outside the BMP comes as two WM_CHAR messages.
        if (0xD800..0xDC00).contains(&u) {
            self.high_surrogate = Some(u);
            return;
        }
        let units: Vec<u16> = match self.high_surrogate.take() {
            Some(h) if (0xDC00..0xE000).contains(&u) => vec![h, u],
            _ => vec![u],
        };
        if units.len() == 1 && (units[0] < 0x20 || units[0] == 0x7F) {
            return; // controls come as keys
        }
        let s = String::from_utf16_lossy(&units);
        self.insert_text(&s, EditKind::Typing);
    }

    // MARK: Mouse

    fn hit(&mut self, px: i32, py: i32) -> usize {
        let s = self.scale();
        let (x, y) = (px as f32 / s, py as f32 / s);
        let m = self.m();
        let rows_down = ((y - TOP_INSET + self.scroll_sub) / m.line_height).floor().max(0.0) as usize;
        let row = self.scroll_row + rows_down;
        if row >= self.total_rows() {
            return self.model.table().len();
        }
        let cells = ((x - self.origin_x()) / m.cell) as f64;
        self.offset_at(row, cells)
    }

    fn mouse_down(&mut self, px: i32, py: i32, shift: bool) {
        let offset = self.hit(px, py);
        self.set_caret(offset, shift);
        self.goal_x = None;
        self.dragging = true;
        self.invalidate();
    }

    fn mouse_drag(&mut self, px: i32, py: i32) {
        if self.dragging {
            let offset = self.hit(px, py);
            self.set_caret(offset, true);
            self.invalidate();
        }
    }

    // MARK: IME

    fn composition(&mut self, result: Option<Vec<u16>>, comp: Option<(Vec<u16>, Vec<u8>, usize)>, has_comp: bool) {
        if let Some(r) = result {
            self.set_comp(None);
            if !r.is_empty() {
                self.insert_text(&String::from_utf16_lossy(&r), EditKind::Typing);
            }
        }
        if has_comp {
            let comp = comp.filter(|(t, _, _)| !t.is_empty());
            match comp {
                Some((text, attrs, cursor)) => {
                    let table = self.model.table();
                    let head = self.head();
                    let line = table.line_at(head);
                    let at = head - table.line_start(line);
                    self.set_comp(Some(Comp { cursor: cursor.min(text.len()), text, attrs, line, at }));
                }
                None => self.set_comp(None),
            }
        } else if self.comp.is_some() && !has_comp {
            self.set_comp(None);
        }
        self.scroll_to_caret();
        self.invalidate();
    }

    fn set_comp(&mut self, comp: Option<Comp>) {
        let overlay = comp.as_ref().map(|c| Overlay { line: c.line, at: c.at, bytes: String::from_utf16_lossy(&c.text).into_bytes() });
        self.layout.set_overlay(overlay);
        self.comp = comp;
    }

    /// Caret (or `unit` of the composition) in client pixels: top-left and line height.
    fn ime_point(&mut self, unit: Option<usize>) -> (POINT, i32) {
        let (row, x) = match (&self.comp, unit) {
            (Some(c), Some(u)) => {
                let line = c.line;
                let rel = c.at + utf8_len(&c.text[..u.min(c.text.len())]);
                let e = self.entry(line);
                let (cell, sub) = self.layout.cell_and_row(&e, rel, &self.widths);
                let start = EditorLayout::row_start(&e, sub);
                (self.layout.first_row(line) + sub, cell as f64 - start.cell as f64)
            }
            _ => self.visual_of(self.head()),
        };
        let m = self.m();
        let s = self.scale();
        let y = TOP_INSET + (row as f64 - self.scroll_row as f64) as f32 * m.line_height - self.scroll_sub;
        let x = self.origin_x() + x as f32 * m.cell;
        (POINT { x: (x * s) as i32, y: (y * s) as i32 }, (m.line_height * s) as i32)
    }

    fn ime_rects(&mut self) -> (POINT, RECT) {
        // The candidate window goes under the target clause if there is one, else the cursor.
        let unit = self.comp.as_ref().map(|c| {
            c.attrs.iter().position(|&a| a == ATTR_TARGET_CONVERTED as u8 || a == ATTR_TARGET_NOTCONVERTED as u8).unwrap_or(c.cursor)
        });
        let (pt, lh) = self.ime_point(unit);
        (pt, RECT { left: pt.x, top: pt.y, right: pt.x + 1, bottom: pt.y + lh })
    }

    // MARK: Drawing

    fn ensure_target(&mut self) -> Result<()> {
        let mut r = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut r)? };
        let size = ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32);
        if let Some(t) = &mut self.target {
            if t.size != size {
                unsafe { t.rt.Resize(&D2D_SIZE_U { width: size.0, height: size.1 })? };
                t.size = size;
            }
            return Ok(());
        }
        let sh = app::shared();
        unsafe {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: self.dpi,
                dpiY: self.dpi,
                ..Default::default()
            };
            let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width: size.0, height: size.1 },
                // The benchmark measures drawing, not waiting for the display's refresh.
                presentOptions: if std::env::var_os("LIGHTWRITE_BENCH_FILE").is_some() {
                    D2D1_PRESENT_OPTIONS_IMMEDIATELY
                } else {
                    D2D1_PRESENT_OPTIONS_NONE
                },
            };
            let rt = sh.d2d.CreateHwndRenderTarget(&props, &hprops)?;
            let fg = rt.CreateSolidColorBrush(&color(FG), None)?;
            let colorb = rt.CreateSolidColorBrush(&color(FG), None)?;
            let misc = rt.CreateSolidColorBrush(&color(FG), None)?;
            self.target = Some(Target { rt, fg, color: colorb, misc, size });
        }
        Ok(())
    }

    pub fn render(&mut self) -> Result<()> {
        let (w, h) = self.client_size();
        if w < 1.0 || h < 1.0 {
            return Ok(()); // minimized
        }
        let t0 = Instant::now();
        // Wrap width follows the window.
        if self.wrap && self.params() != self.layout.params() {
            self.reconfigure(false);
        }
        self.ensure_target()?;
        let sh = app::shared();
        let m = self.m();
        let lh = m.line_height;
        let gutter = self.gutter_width();
        let origin_x = self.origin_x();
        let params = self.layout.params();
        let table_len = self.model.table().len();
        let line_count = self.model.table().line_count();
        let head = self.head();
        let caret_line = self.model.table().line_at(head.min(table_len));
        let selections: Vec<std::ops::Range<usize>> =
            self.model.selections().iter().filter(|s| !s.is_empty()).map(|s| s.range()).collect();
        // Cells visible horizontally (with a margin for wide characters).
        let first_cell = ((self.scroll_x / m.cell).floor() as usize).saturating_sub(CELLS_PER_HALF * 2);
        let last_cell = ((self.scroll_x + w) / m.cell).ceil() as usize + CELLS_PER_HALF * 2;

        struct RowDraw {
            y: f32,
            line: usize,
            sub: usize,
            entry: Rc<LineEntry>,
        }
        let mut rows = Vec::new();
        let mut pos = self.layout.position(self.scroll_row, self.model.table());
        let mut y = TOP_INSET - self.scroll_sub;
        while y < h && pos.line < line_count {
            let e = self.entry(pos.line);
            for sub in pos.sub..e.layout.row_count() {
                if y >= h {
                    break;
                }
                rows.push(RowDraw { y, line: pos.line, sub, entry: Rc::clone(&e) });
                y += lh;
            }
            pos.line += 1;
            pos.sub = 0;
        }
        let caret = self.visual_of(head);

        let t = self.target.as_ref().unwrap();
        let rt: &ID2D1RenderTarget = &t.rt;
        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&color(BG)));
            rt.PushAxisAlignedClip(&rect(gutter, 0.0, w, h), D2D1_ANTIALIAS_MODE_ALIASED);
            for r in &rows {
                let start = EditorLayout::row_start(&r.entry, r.sub);
                let row_range = r.entry.layout.row_range(r.sub);
                let x0 = origin_x - start.cell as f32 * m.cell;
                if r.line == caret_line && self.comp.is_none() && selections.is_empty() {
                    t.misc.SetColor(&color(CURRENT_LINE));
                    rt.FillRectangle(&rect(gutter, r.y, w, r.y + lh), &t.misc);
                }
                // Selections crossing this row.
                let line_start = self.model.table().line_start(r.line);
                let line_len = self.model.table().line_range(r.line).len();
                for s in &selections {
                    let a = s.start.max(line_start).saturating_sub(line_start);
                    let b = s.end.min(line_start + line_len + 1).saturating_sub(line_start);
                    if s.end < line_start || s.start > line_start + line_len || a >= b && s.end <= line_start + line_len {
                        continue;
                    }
                    let lo_b = a.max(row_range.start);
                    let hi_b = b.min(row_range.end);
                    let past_end = s.end > line_start + line_len && r.sub + 1 == r.entry.layout.row_count();
                    if lo_b > hi_b || (lo_b == hi_b && !past_end) {
                        continue;
                    }
                    let walker = CellWalker::with_params(&r.entry.bytes, params, |v| self.widths.cells(v));
                    let c0 = walker.cell_at_byte(lo_b, start);
                    let c1 = walker.cell_at_byte(hi_b, start);
                    let extra = if past_end { m.half } else { 0.0 };
                    t.misc.SetColor(&color(SELECTION));
                    rt.FillRectangle(&rect(x0 + c0 as f32 * m.cell, r.y, x0 + c1 as f32 * m.cell + extra, r.y + lh), &t.misc);
                }
                // Text: only the visible cells of the row.
                let (from, end) = if self.wrap {
                    (start, row_range.end)
                } else {
                    let walker = CellWalker::with_params(&r.entry.bytes, params, |v| self.widths.cells(v));
                    let from = walker.byte_at_or_after_cell(first_cell, r.entry.layout.mark_before_cell(first_cell).max_by_byte(start), row_range.end);
                    let to = walker.byte_at_or_after_cell(last_cell, r.entry.layout.mark_before_cell(last_cell).max_by_byte(from), row_range.end);
                    (from, to.byte)
                };
                if end > from.byte {
                    let run = RowText::new(&r.entry.bytes, params, &self.widths, from, end);
                    let layout = sh.dw.CreateTextLayout(&run.units, &self.fonts.format, 1.0e7, lh)?;
                    let ctx = DrawCtx {
                        rt,
                        brush: &t.fg,
                        color_brush: &t.color,
                        dw2: sh.dw2.as_ref(),
                        unit_cell: &run.unit_cell,
                        origin_x: x0 + run.start_cell as f32 * m.cell,
                        cell: m.cell,
                        pixels_per_dip: self.dpi / 96.0,
                    };
                    layout.Draw(Some(&ctx as *const DrawCtx as *const c_void), &sh.renderer, ctx.origin_x, r.y)?;
                }
                if let Some(c) = &self.comp {
                    if c.line == r.line {
                        self.draw_comp_marks(rt, &t.misc, r.entry.as_ref(), r.sub, c, x0, r.y, params);
                    }
                }
            }
            // Caret.
            let cy = TOP_INSET + (caret.0 as f64 - self.scroll_row as f64) as f32 * lh - self.scroll_sub;
            if cy > -lh && cy < h {
                let cx = (origin_x + caret.1 as f32 * m.cell).round();
                t.misc.SetColor(&color(CARET));
                rt.FillRectangle(&rect(cx - 1.0, cy, cx + 1.0, cy + lh), &t.misc);
            }
            rt.PopAxisAlignedClip();

            // Gutter: line numbers on each line's first row.
            t.misc.SetColor(&color(GUTTER_BG));
            rt.FillRectangle(&rect(0.0, 0.0, gutter, h), &t.misc);
            t.misc.SetColor(&color(GUTTER_BORDER));
            rt.FillRectangle(&rect(gutter - 1.0, 0.0, gutter, h), &t.misc);
            for r in rows.iter().filter(|r| r.sub == 0) {
                let num: Vec<u16> = (r.line + 1).to_string().encode_utf16().collect();
                let layout = sh.dw.CreateTextLayout(&num, &self.fonts.gutter_format, gutter - m.half * 1.1, lh)?;
                t.misc.SetColor(&color(if r.line == caret_line { GUTTER_CURRENT } else { GUTTER_FG }));
                rt.DrawTextLayout(Vector2 { X: 0.0, Y: r.y }, &layout, &t.misc, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            self.build_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            match rt.EndDraw(None, None) {
                Ok(()) => self.lost_targets = 0,
                Err(e) if e.code() == D2DERR_RECREATE_TARGET => {
                    // Device lost: drop the target and its brushes; draw again (a few times at most).
                    log("render target lost; recreating");
                    self.target = None;
                    self.lost_targets += 1;
                    if self.lost_targets < 4 {
                        self.invalidate();
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Target-clause background and clause underlines of the composition (parts on row `sub`).
    #[allow(clippy::too_many_arguments)]
    fn draw_comp_marks(&self, rt: &ID2D1RenderTarget, brush: &ID2D1SolidColorBrush, e: &LineEntry, sub: usize, c: &Comp, x0: f32, y: f32, params: LayoutParams) {
        let m = self.m();
        let lh = m.line_height;
        let walker = CellWalker::with_params(&e.bytes, params, |v| self.widths.cells(v));
        let mut k = 0;
        while k < c.text.len() {
            let a = c.attrs.get(k).copied().unwrap_or(0);
            let mut end = k + 1;
            while end < c.text.len() && c.attrs.get(end).copied().unwrap_or(0) == a {
                end += 1;
            }
            let b0 = c.at + utf8_len(&c.text[..k]);
            let b1 = c.at + utf8_len(&c.text[..end]);
            let (r0, r1) = (e.layout.row_for_byte(b0), e.layout.row_for_byte(b1.saturating_sub(1).max(b0)));
            if r0 <= sub && sub <= r1 {
                let rr = e.layout.row_range(sub);
                let start = e.layout.rows()[sub];
                let c0 = walker.cell_at_byte(b0.max(rr.start), start);
                let c1 = walker.cell_at_byte(b1.min(rr.end), start);
                let (x_a, x_b) = (x0 + c0 as f32 * m.cell, x0 + c1 as f32 * m.cell);
                let target = a == ATTR_TARGET_CONVERTED as u8 || a == ATTR_TARGET_NOTCONVERTED as u8;
                unsafe {
                    if a == ATTR_TARGET_CONVERTED as u8 {
                        brush.SetColor(&color(TARGET_CLAUSE));
                        rt.FillRectangle(&rect(x_a, y + 1.0, x_b, y + lh - 1.0), brush);
                    }
                    brush.SetColor(&color(FG));
                    let th = if target { 2.0 } else { 1.0 };
                    rt.FillRectangle(&rect(x_a + 1.0, y + lh - th - 1.0, x_b - 1.0, y + lh - 1.0), brush);
                }
            }
            k = end;
        }
    }
}

impl Default for FileInfo {
    fn default() -> Self {
        FileInfo { encoding: TextEncoding::Utf8, has_bom: false, line_ending: LineEnding::Crlf }
    }
}

trait MarkExt {
    fn max_by_byte(self, other: Mark) -> Mark;
}

impl MarkExt for Mark {
    fn max_by_byte(self, other: Mark) -> Mark {
        if self.byte >= other.byte { self } else { other }
    }
}

fn make_widths(dw: &IDWriteFactory, fonts: &Fonts, grid: bool) -> Widths {
    let (dw, format, m) = (dw.clone(), fonts.format.clone(), fonts.m);
    Widths::new(grid, Some(Box::new(move |v| text::measure(&dw, &format, &m, grid, v))))
}

// MARK: IME helpers (called with the state not borrowed)

fn read_comp_string(himc: HIMC, kind: IME_COMPOSITION_STRING) -> Vec<u16> {
    unsafe {
        let bytes = ImmGetCompositionStringW(himc, kind, None, 0);
        if bytes <= 0 {
            return Vec::new();
        }
        let mut buf = vec![0u16; bytes as usize / 2];
        ImmGetCompositionStringW(himc, kind, Some(buf.as_mut_ptr() as *mut c_void), bytes as u32);
        buf
    }
}

fn read_comp_attrs(himc: HIMC) -> Vec<u8> {
    unsafe {
        let bytes = ImmGetCompositionStringW(himc, GCS_COMPATTR, None, 0);
        if bytes <= 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; bytes as usize];
        ImmGetCompositionStringW(himc, GCS_COMPATTR, Some(buf.as_mut_ptr() as *mut c_void), bytes as u32);
        buf
    }
}

fn update_ime_windows(hwnd: HWND) {
    let Some((pt, area)) = with_state(hwnd, |v: &mut View| v.ime_rects()) else { return };
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_invalid() {
            return;
        }
        let cf = COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: pt, rcArea: RECT::default() };
        let _ = ImmSetCompositionWindow(himc, &cf);
        let cand = CANDIDATEFORM { dwIndex: 0, dwStyle: CFS_EXCLUDE, ptCurrentPos: POINT { x: pt.x, y: area.bottom }, rcArea: area };
        let _ = ImmSetCandidateWindow(himc, &cand);
        let _ = ImmReleaseContext(hwnd, himc);
    }
}

/// Commits the composition (it arrives as a result through WM_IME_COMPOSITION, synchronously).
pub fn complete_composition(hwnd: HWND) {
    unsafe {
        let himc = ImmGetContext(hwnd);
        if !himc.is_invalid() {
            let _ = ImmNotifyIME(himc, NI_COMPOSITIONSTR, CPS_COMPLETE, 0);
            let _ = ImmReleaseContext(hwnd, himc);
        }
    }
}

fn has_comp(hwnd: HWND) -> bool {
    with_state(hwnd, |v: &mut View| v.comp.is_some()) == Some(true)
}

// MARK: Window procedure

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let r = handle(hwnd, msg, wparam, lparam);
    if msg != WM_NCDESTROY {
        finish(hwnd);
    }
    r
}

fn handle(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                if let Some(Err(e)) = with_state(hwnd, |v: &mut View| v.render()) {
                    log(&format!("render error: {e}"));
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                with_state(hwnd, |v: &mut View| {
                    v.scrollbars_changed = true;
                    v.invalidate();
                });
                LRESULT(0)
            }
            WM_DPICHANGED_AFTERPARENT => {
                with_state(hwnd, |v: &mut View| {
                    v.dpi = GetDpiForWindow(hwnd) as f32;
                    v.target = None;
                    v.scrollbars_changed = true;
                    v.invalidate();
                });
                update_ime_windows(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_MEASURE => {
                with_state(hwnd, |v: &mut View| v.measure_tick());
                LRESULT(0)
            }
            WM_VSCROLL | WM_HSCROLL => {
                let bar = if msg == WM_VSCROLL { SB_VERT } else { SB_HORZ };
                with_state(hwnd, |v: &mut View| v.on_scroll(bar, (wparam.0 & 0xFFFF) as u32));
                update_ime_windows(hwnd);
                LRESULT(0)
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                with_state(hwnd, |v: &mut View| {
                    if ctrl && msg == WM_MOUSEWHEEL {
                        v.set_font_size(v.font_size + delta.signum());
                    } else if msg == WM_MOUSEHWHEEL || shift {
                        let sign = if msg == WM_MOUSEHWHEEL { 1.0 } else { -1.0 };
                        v.scroll_x_by(delta * v.m().half * 8.0 * sign);
                    } else {
                        v.scroll_by_rows(-(delta as f64) * 3.0);
                    }
                });
                update_ime_windows(hwnd);
                LRESULT(0)
            }
            WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
                let in_gutter = with_state(hwnd, |v: &mut View| (pt.x as f32 / v.scale()) < v.gutter_width()) == Some(true);
                let _ = SetCursor(LoadCursorW(None, if in_gutter { IDC_ARROW } else { IDC_IBEAM }).ok());
                LRESULT(1)
            }
            WM_LBUTTONDOWN => {
                let _ = SetFocus(Some(hwnd));
                // Commit first: the result may rewrap the line, so hit-test afterwards.
                if has_comp(hwnd) {
                    complete_composition(hwnd);
                }
                let shift = wparam.0 & MK_SHIFT.0 as usize != 0;
                with_state(hwnd, |v: &mut View| v.mouse_down(lo(lparam.0), hi(lparam.0), shift));
                SetCapture(hwnd);
                update_ime_windows(hwnd);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                with_state(hwnd, |v: &mut View| v.mouse_drag(lo(lparam.0), hi(lparam.0)));
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                with_state(hwnd, |v: &mut View| v.dragging = false);
                let _ = ReleaseCapture();
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = VIRTUAL_KEY(wparam.0 as u16);
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                if with_state(hwnd, |v: &mut View| v.key(vk, ctrl, shift)) == Some(true) {
                    update_ime_windows(hwnd);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CHAR => {
                with_state(hwnd, |v: &mut View| v.char_input(wparam.0 as u16));
                LRESULT(0)
            }
            WM_SETFOCUS => {
                with_state(hwnd, |v: &mut View| v.invalidate());
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                // Not every IME commits on its own when the focus leaves.
                if has_comp(hwnd) {
                    complete_composition(hwnd);
                }
                app::set_composing(false);
                LRESULT(0)
            }
            WM_IME_SETCONTEXT => {
                // We draw the composition: hide the IME's own composition window.
                let l = LPARAM(lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
                DefWindowProcW(hwnd, msg, wparam, l)
            }
            WM_IME_STARTCOMPOSITION => {
                app::set_composing(true);
                update_ime_windows(hwnd);
                LRESULT(0)
            }
            WM_IME_COMPOSITION => {
                let flags = lparam.0 as u32;
                let himc = ImmGetContext(hwnd);
                let result = (flags & GCS_RESULTSTR.0 != 0).then(|| read_comp_string(himc, GCS_RESULTSTR));
                let has = flags & GCS_COMPSTR.0 != 0;
                let comp = has.then(|| {
                    let text = read_comp_string(himc, GCS_COMPSTR);
                    let attrs = if flags & GCS_COMPATTR.0 != 0 { read_comp_attrs(himc) } else { Vec::new() };
                    let cursor = if flags & GCS_CURSORPOS.0 != 0 {
                        ImmGetCompositionStringW(himc, GCS_CURSORPOS, None, 0).max(0) as usize
                    } else {
                        text.len()
                    };
                    (text, attrs, cursor)
                });
                let _ = ImmReleaseContext(hwnd, himc);
                // A notification can carry the result and the next composition: the result comes first.
                with_state(hwnd, |v: &mut View| v.composition(result, comp, has));
                update_ime_windows(hwnd);
                LRESULT(0)
            }
            WM_IME_ENDCOMPOSITION => {
                app::set_composing(false);
                with_state(hwnd, |v: &mut View| {
                    v.set_comp(None);
                    v.invalidate();
                });
                LRESULT(0)
            }
            WM_IME_REQUEST if wparam.0 as u32 == IMR_QUERYCHARPOSITION => {
                let p = &mut *(lparam.0 as *mut IMECHARPOSITION);
                let pos = p.dwCharPos as usize;
                let Some(((mut pt, lh), doc)) = with_state(hwnd, |v: &mut View| {
                    let pl = v.ime_point(Some(pos));
                    let s = v.scale();
                    let (w, h) = v.client_size();
                    (pl, RECT { left: (v.gutter_width() * s) as i32, top: 0, right: (w * s) as i32, bottom: (h * s) as i32 })
                }) else {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                };
                let _ = ClientToScreen(hwnd, &mut pt);
                let mut tl = POINT { x: doc.left, y: doc.top };
                let mut br = POINT { x: doc.right, y: doc.bottom };
                let _ = ClientToScreen(hwnd, &mut tl);
                let _ = ClientToScreen(hwnd, &mut br);
                p.pt = pt;
                p.cLineHeight = lh as u32;
                p.rcDocument = RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y };
                LRESULT(1)
            }
            WM_NCDESTROY => {
                let _ = take_state::<View>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
