//! The status bar: a child window of the frame drawn with Direct2D using the active theme.
//! Displays caret line/column, selection/line count, transient load warnings, the language,
//! indentation, encoding (+ BOM) and line ending, formatted by
//! `lightwrite_editor::document::format_status_bar_*`. Clicking the language, indentation,
//! encoding or line ending opens a menu to change it (Mac `StatusBar`).

use lightwrite_core::load::{LineEnding, TextEncoding};
use lightwrite_editor::document::{line_ending_menu_label, DocumentState, StatusBarInfo, ALL_ENCODINGS, ALL_LINE_ENDINGS};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

use crate::access::{self, Access};
use crate::app;
use crate::commands::{self, ID_LANG_BASE, ID_REOPEN_BASE};
use crate::settings::{self, ThemeColors};
use crate::util::{lo, log, rect, set_state, take_state, wide, with_state};
use crate::{file, frame, view};

const CLASS: PCWSTR = w!("LightWriteStatusBar");
pub const HEIGHT_DIP: f32 = 24.0;
const FONT_SIZE_DIP: f32 = 11.5;
const PAD_X: f32 = 10.0;
const GAP_X: f32 = 12.0;
const TIMER_FLASH: usize = 1;
const FLASH_MS: u32 = 8000;

struct Target {
    rt: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
    size: (u32, u32),
}

/// The parts of the bar that open a menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Position,
    Language,
    Indent,
    Encoding,
    LineEnding,
}

// Menu IDs of the bar's menus (the language menu uses the Syntax submenu's IDs).
const ID_SOFT_TABS: u16 = 1;
const ID_TAB_WIDTH: u16 = 10;
const TAB_WIDTHS: [usize; 4] = [2, 3, 4, 8];
const ID_BOM: u16 = 99;
const ID_ENCODING: u16 = 100;
const ID_LINE_ENDING: u16 = 200;

struct StatusBar {
    hwnd: HWND,
    /// Where each clickable item was drawn: x from, x to (DIPs).
    hits: Vec<(Item, f32, f32)>,
    /// Where the selection and the passing note were drawn (DIPs), for screen readers.
    selection_at: Option<(f32, f32)>,
    note_at: Option<(f32, f32)>,
    dpi: f32,
    colors: ThemeColors,
    info: StatusBarInfo,
    flash: Option<String>,
    loading: bool,
    format: IDWriteTextFormat,
    target: Option<Target>,
    lost_targets: u32,
    /// What screen readers see (`access.rs`): the texts, and the ones that open a menu as buttons.
    access: Access,
}

pub fn register() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(Error::from_thread());
        }
        Ok(())
    }
}

pub fn create(parent: HWND) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            0,
            0,
            100,
            HEIGHT_DIP as i32,
            Some(parent),
            None,
            Some(instance.into()),
            None,
        )?;
        let sh = app::shared();
        let format = make_format(&sh.dw)?;
        let dpi = GetDpiForWindow(hwnd) as f32;
        let colors = settings::active_colors();
        let state = StatusBar {
            hwnd,
            hits: Vec::new(),
            selection_at: None,
            note_at: None,
            dpi,
            colors,
            info: StatusBarInfo {
                position: "行 1, 桁 1".into(),
                selection: "1 行".into(),
                language: "プレーンテキスト".into(),
                indent: "タブ: 4".into(),
                encoding: "UTF-8".into(),
                line_ending: "CRLF".into(),
            },
            flash: None,
            loading: false,
            format,
            target: None,
            lost_targets: 0,
            access: Access::new(hwnd),
        };
        set_state(hwnd, state);
        Ok(hwnd)
    }
}

pub fn height_px(frame_hwnd: HWND, show: bool) -> i32 {
    if !show {
        return 0;
    }
    let dpi = unsafe { GetDpiForWindow(frame_hwnd) } as f32;
    (HEIGHT_DIP * dpi / 96.0).round() as i32
}

pub fn set_info(hwnd: HWND, info: StatusBarInfo, loading: bool) {
    with_state(hwnd, |sb: &mut StatusBar| {
        if sb.info != info || sb.loading != loading {
            sb.info = info;
            sb.loading = loading;
            sb.invalidate();
        }
    });
}

pub fn flash(hwnd: HWND, message: &str) {
    let text = message.to_string();
    with_state(hwnd, |sb: &mut StatusBar| {
        sb.flash = Some(text);
        sb.invalidate();
    });
    unsafe {
        let _ = SetTimer(Some(hwnd), TIMER_FLASH, FLASH_MS, None);
    }
}

pub fn set_colors(hwnd: HWND, colors: ThemeColors) {
    with_state(hwnd, |sb: &mut StatusBar| {
        sb.colors = colors;
        sb.invalidate();
    });
}

/// Renders immediately (used by selftest to verify the status bar draws without error).
pub fn render_now(hwnd: HWND) -> bool {
    with_state(hwnd, |sb: &mut StatusBar| sb.render().is_ok()) == Some(true)
}

fn make_format(dw: &IDWriteFactory) -> Result<IDWriteTextFormat> {
    unsafe {
        let fmt = dw.CreateTextFormat(
            w!("Yu Gothic UI"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            FONT_SIZE_DIP,
            w!("ja-jp"),
        )?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let trim = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        if let Ok(ellipsis) = dw.CreateEllipsisTrimmingSign(&fmt) {
            let _ = fmt.SetTrimming(&trim, &ellipsis);
        }
        Ok(fmt)
    }
}

impl StatusBar {
    fn scale(&self) -> f32 {
        self.dpi / 96.0
    }

    fn client_size(&self) -> (f32, f32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        let s = self.scale();
        ((r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s)
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn ensure_target(&mut self) -> Result<()> {
        let mut r = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut r)? };
        let size = ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32);
        if let Some(t) = &mut self.target {
            if t.size == size {
                return Ok(());
            }
            if unsafe { t.rt.Resize(&D2D_SIZE_U { width: size.0, height: size.1 }) }.is_ok() {
                t.size = size;
                return Ok(());
            }
            self.target = None;
        }
        let sh = app::shared();
        unsafe {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: self.dpi,
                dpiY: self.dpi,
                ..Default::default()
            };
            let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width: size.0, height: size.1 },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let rt = sh.d2d.CreateHwndRenderTarget(&props, &hprops)?;
            let brush = rt.CreateSolidColorBrush(&self.colors.gutter_current, None)?;
            self.target = Some(Target { rt, brush, size });
        }
        Ok(())
    }

    fn measure_layout(&self, dw: &IDWriteFactory, text: &str, max_w: f32, h: f32) -> Option<(IDWriteTextLayout, f32)> {
        if max_w <= 1.0 || text.is_empty() {
            return None;
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = dw.CreateTextLayout(&units, &self.format, max_w, h).ok()?;
            let mut tm = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut tm).ok()?;
            Some((layout, tm.widthIncludingTrailingWhitespace.ceil()))
        }
    }

    fn render(&mut self) -> Result<()> {
        let (w, h) = self.client_size();
        if w < 1.0 || h < 1.0 {
            return Ok(());
        }
        self.ensure_target()?;
        let sh = app::shared();
        let right_items = [
            (Item::LineEnding, self.info.line_ending.as_str()),
            (Item::Encoding, self.info.encoding.as_str()),
            (Item::Indent, self.info.indent.as_str()),
            (Item::Language, self.info.language.as_str()),
        ];
        let mut measured_right: Vec<(Item, IDWriteTextLayout, f32)> = Vec::with_capacity(right_items.len());
        for (item, text) in right_items {
            if let Some((layout, tw)) = self.measure_layout(&sh.dw, text, w, h) {
                measured_right.push((item, layout, tw));
            }
        }
        let mut hits = Vec::new();

        let t = self.target.as_ref().unwrap();
        let rt: &ID2D1RenderTarget = &t.rt;
        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&self.colors.gutter_bg));

            // Top hairline border.
            t.brush.SetColor(&self.colors.gutter_border);
            rt.FillRectangle(&rect(0.0, 0.0, w, 1.0), &t.brush);

            // Right-side items, from the right: line ending, encoding (+ BOM), indentation, language.
            // Items that no longer fit are left out (not drawn over one another).
            let mut rx = w - PAD_X;
            for (idx, (item, layout, tw)) in measured_right.iter().enumerate() {
                let gap = if idx > 0 { GAP_X + 1.0 } else { 0.0 };
                if rx - gap - *tw < PAD_X {
                    break;
                }
                if idx > 0 {
                    rx -= GAP_X * 0.5;
                    t.brush.SetColor(&self.colors.gutter_border);
                    rt.FillRectangle(&rect(rx - 1.0, 5.0, rx, h - 5.0), &t.brush);
                    rx -= GAP_X * 0.5 + 1.0;
                }
                let x = rx - *tw;
                t.brush.SetColor(&self.colors.gutter_current);
                rt.DrawTextLayout(Vector2 { X: x, Y: 0.5 }, layout, &t.brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                hits.push((*item, x, x + tw));
                rx = x;
            }

            // Left-side items: caret position, selection/line count, and transient warning/loading message.
            let left_limit = (rx - GAP_X).max(PAD_X);
            let mut lx = PAD_X;
            let left_base = [self.info.position.as_str(), self.info.selection.as_str()];
            self.selection_at = None;
            self.note_at = None;
            for (k, text) in left_base.into_iter().enumerate() {
                let avail = left_limit - lx;
                if avail <= 4.0 {
                    break;
                }
                if let Some((layout, tw)) = self.measure_layout(&sh.dw, text, avail, h) {
                    t.brush.SetColor(&self.colors.gutter_current);
                    rt.DrawTextLayout(Vector2 { X: lx, Y: 0.5 }, &layout, &t.brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                    if k == 0 {
                        hits.push((Item::Position, lx, lx + tw));
                    } else {
                        self.selection_at = Some((lx, lx + tw));
                    }
                    lx += tw + GAP_X;
                }
            }
            self.hits = hits;

            let status_note = if self.loading {
                Some(("読み込み中...", false))
            } else {
                self.flash.as_deref().map(|m| (m, true))
            };
            if let Some((note, is_warn)) = status_note {
                let avail = left_limit - lx;
                if avail > 8.0 {
                    if let Some((layout, tw)) = self.measure_layout(&sh.dw, note, avail, h) {
                        self.note_at = Some((lx, lx + tw));
                        t.brush.SetColor(if is_warn { &self.colors.status_warn } else { &self.colors.gutter_fg });
                        rt.DrawTextLayout(Vector2 { X: lx, Y: 0.5 }, &layout, &t.brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                    }
                }
            }

            match rt.EndDraw(None, None) {
                Ok(()) => self.lost_targets = 0,
                Err(e) if e.code() == D2DERR_RECREATE_TARGET => {
                    log("statusbar render target lost; recreating");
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
}

/// Items drawn in the bar (for the self-test).
pub fn drawn_items(hwnd: HWND) -> Vec<Item> {
    with_state(hwnd, |sb: &mut StatusBar| sb.hits.iter().map(|h| h.0).collect()).unwrap_or_default()
}

/// What the menus show: the document's current choices.
struct Facts {
    language: Option<String>,
    soft_tabs: bool,
    tab_width: usize,
    encoding: TextEncoding,
    has_bom: bool,
    line_ending: LineEnding,
    mixed: bool,
    has_path: bool,
}

fn facts(view: HWND) -> Option<Facts> {
    view::with_view(view, |v| Facts {
        language: v.doc.language_name.clone(),
        soft_tabs: v.soft_tabs,
        tab_width: v.tab_width,
        encoding: v.doc.encoding,
        has_bom: v.doc.has_bom,
        line_ending: v.doc.line_ending,
        mixed: v.doc.mixed_line_endings,
        has_path: v.path.is_some(),
    })
}

// MARK: Accessibility

const NODE_ROOT: u64 = 1;
const NODE_SELECTION: u64 = 2;
const NODE_NOTE: u64 = 3;
/// Clickable item `item` is `NODE_ITEM + item as u64` (the same node whatever else fits).
const NODE_ITEM: u64 = 100;

impl StatusBar {
    /// The caret position and the language, indentation, encoding and line ending as buttons
    /// (each opens what a click opens), the selection as text, and a passing note (loading, a
    /// warning) as a polite live region, so a screen reader says it when it appears.
    fn access_tree(&self) -> accesskit::TreeUpdate {
        use accesskit::{Action, Live, Role};
        let s = self.scale() as f64;
        let (w, h) = self.client_size();
        let (w, h) = (w as f64 * s, h as f64 * s);
        let mut root = access::node(Role::Status, "ステータス バー");
        root.set_bounds(access::bounds(0.0, 0.0, w, h));
        let mut nodes = Vec::new();
        let mut children = Vec::new();
        for &(item, a, b) in &self.hits {
            let text = match item {
                Item::Position => &self.info.position,
                Item::Language => &self.info.language,
                Item::Indent => &self.info.indent,
                Item::Encoding => &self.info.encoding,
                Item::LineEnding => &self.info.line_ending,
            };
            let mut node = access::node(Role::Button, text);
            node.set_bounds(access::bounds(a as f64 * s, 0.0, b as f64 * s, h));
            node.add_action(Action::Click);
            let id = NODE_ITEM + item as u64;
            if item == Item::Position {
                // The position first, then the selection, as they are drawn.
                children.insert(0, accesskit::NodeId(id));
                nodes.insert(0, (id, node));
                let mut selection = access::node(Role::Label, &self.info.selection);
                selection.set_value(self.info.selection.as_str());
                if let Some((a, b)) = self.selection_at {
                    selection.set_bounds(access::bounds(a as f64 * s, 0.0, b as f64 * s, h));
                }
                children.insert(1, accesskit::NodeId(NODE_SELECTION));
                nodes.insert(1, (NODE_SELECTION, selection));
            } else {
                children.push(accesskit::NodeId(id));
                nodes.push((id, node));
            }
        }
        // A live text is said when it appears (and when it changes).
        let note = if self.loading { Some("読み込み中...") } else { self.flash.as_deref() };
        if let Some(note) = note {
            let mut live = access::node(Role::Label, note);
            live.set_value(note);
            live.set_live(Live::Polite);
            if let Some((a, b)) = self.note_at {
                live.set_bounds(access::bounds(a as f64 * s, 0.0, b as f64 * s, h));
            }
            children.push(accesskit::NodeId(NODE_NOTE));
            nodes.push((NODE_NOTE, live));
        }
        root.set_children(children);
        let mut all = vec![(NODE_ROOT, root)];
        all.extend(nodes);
        access::tree(all, NODE_ROOT)
    }
}

/// What screen readers would get now (for the self-test).
pub fn access_tree_of(hwnd: HWND) -> Option<accesskit::TreeUpdate> {
    with_state(hwnd, |sb: &mut StatusBar| sb.access_tree())
}

/// Pops up the menu of `item` above it (`x` in client pixels) and applies the choice.
fn open_menu(hwnd: HWND, item: Item, x: i32) {
    let Ok(frame_hwnd) = (unsafe { GetParent(hwnd) }) else { return };
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return };
    // The document is replaced when a load finishes: nothing to change until then.
    if view::is_loading(view_hwnd) {
        return;
    }
    if item == Item::Position {
        crate::findbar::open_goto(frame_hwnd);
        return;
    }
    let Some(f) = facts(view_hwnd) else { return };
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |m: HMENU, id: u16, label: &str, checked: bool, enabled: bool| {
            let w = wide(label);
            let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED } | if enabled { MF_ENABLED } else { MF_GRAYED };
            let _ = AppendMenuW(m, flags, id as usize, PCWSTR(w.as_ptr()));
        };
        let sep = |m: HMENU| {
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        };
        match item {
            // Go to line belongs to the find stage (4e).
            Item::Position => {
                let _ = DestroyMenu(menu);
                return;
            }
            Item::Language => {
                add(menu, ID_LANG_BASE, "プレーンテキスト", f.language.is_none(), true);
                sep(menu);
                for (i, name) in commands::language_names().iter().enumerate() {
                    add(menu, ID_LANG_BASE + 1 + i as u16, &name.replace('&', "&&"), f.language.as_deref() == Some(name.as_str()), true);
                }
            }
            Item::Indent => {
                add(menu, ID_SOFT_TABS, "スペースでインデント", f.soft_tabs, true);
                sep(menu);
                for (i, w) in TAB_WIDTHS.iter().enumerate() {
                    add(menu, ID_TAB_WIDTH + i as u16, &format!("幅: {w}"), f.tab_width == *w, true);
                }
            }
            Item::Encoding => {
                add(menu, 0, "保存時の文字コード", false, false);
                for (i, e) in ALL_ENCODINGS.iter().enumerate() {
                    add(menu, ID_ENCODING + i as u16, e.display_name(), f.encoding == *e, true);
                }
                add(menu, ID_BOM, "BOM を付ける", f.has_bom, f.encoding.supports_bom());
                sep(menu);
                if let Ok(reopen) = CreatePopupMenu() {
                    for (i, e) in ALL_ENCODINGS.iter().enumerate() {
                        add(reopen, ID_REOPEN_BASE + i as u16, e.display_name(), false, true);
                    }
                    let w = wide("文字コードを指定して開き直す");
                    let flags = MF_POPUP | if f.has_path { MF_ENABLED } else { MF_GRAYED };
                    let _ = AppendMenuW(menu, flags, reopen.0 as usize, PCWSTR(w.as_ptr()));
                }
            }
            Item::LineEnding => {
                for (i, le) in ALL_LINE_ENDINGS.iter().enumerate() {
                    add(menu, ID_LINE_ENDING + i as u16, line_ending_menu_label(*le), f.line_ending == *le && !f.mixed, true);
                }
            }
        }
        let mut pt = POINT { x, y: 0 };
        let _ = ClientToScreen(hwnd, &mut pt);
        let id = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        if id.0 > 0 {
            choose(frame_hwnd, item, id.0 as u16);
        }
    }
}

/// Applies the menu choice `id` of `item` to the frame's document (also called by the self-test).
pub fn choose(frame_hwnd: HWND, item: Item, id: u16) {
    let Some(view_hwnd) = frame::view_of(frame_hwnd) else { return };
    // A load may have started while the menu was open.
    if view::is_loading(view_hwnd) {
        return;
    }
    if matches!(item, Item::Encoding | Item::LineEnding) && view::is_read_only(view_hwnd) {
        frame::flash_status(frame_hwnd, "読み取り専用です");
        return;
    }
    match item {
        Item::Position => {
            crate::findbar::open_goto(frame_hwnd);
        }
        Item::Language => {
            if let Some(lang) = commands::language_at(id) {
                view::with_view(view_hwnd, |v| v.set_language(lang));
            }
        }
        Item::Indent if id == ID_SOFT_TABS => {
            // Kept in the settings like the width, as on the Mac.
            let Some((lang, soft)) = view::with_view(view_hwnd, |v| (v.doc.language_name.clone(), !v.soft_tabs)) else { return };
            settings::update(|s| match &lang {
                None => s.soft_tabs = soft,
                Some(l) => s.language_overrides.entry(l.clone()).or_default().soft_tabs = Some(soft),
            });
        }
        Item::Indent => {
            let Some(&width) = id.checked_sub(ID_TAB_WIDTH).and_then(|i| TAB_WIDTHS.get(i as usize)) else { return };
            // The width is the language's own (or the general one for plain text), as on the Mac.
            let lang = view::with_view(view_hwnd, |v| v.doc.language_name.clone()).flatten();
            settings::update(|s| match &lang {
                None => s.tab_width = width,
                Some(l) => s.language_overrides.entry(l.clone()).or_default().tab_width = Some(width),
            });
        }
        Item::Encoding if id == ID_BOM => {
            view::with_view(view_hwnd, |v| {
                let on = !v.doc.has_bom;
                if v.doc.set_bom(on) {
                    v.title_changed = true;
                    v.status_changed = true;
                }
            });
        }
        Item::Encoding => {
            if let Some(enc) = id.checked_sub(ID_REOPEN_BASE).and_then(|i| ALL_ENCODINGS.get(i as usize)) {
                file::reopen_with_encoding(frame_hwnd, *enc);
                return;
            }
            let Some(&enc) = id.checked_sub(ID_ENCODING).and_then(|i| ALL_ENCODINGS.get(i as usize)) else { return };
            let bad = view::with_view(view_hwnd, |v| {
                if v.doc.encoding == enc { 0 } else { DocumentState::unencodable_count(v.model.table(), enc) }
            })
            .unwrap_or(0);
            let question = format!("文字コードを {} に変更しますか？", enc.display_name());
            let details = format!("{} で表せない文字が {bad} 個あるため、このまま保存すると失敗します。", enc.display_name());
            if bad > 0 && !confirm(frame_hwnd, &question, &details) {
                return;
            }
            if view::is_loading(view_hwnd) {
                return;
            }
            view::with_view(view_hwnd, |v| {
                if v.doc.set_encoding(enc) {
                    v.title_changed = true;
                    v.status_changed = true;
                }
            });
        }
        Item::LineEnding => {
            let Some(&le) = id.checked_sub(ID_LINE_ENDING).and_then(|i| ALL_LINE_ENDINGS.get(i as usize)) else { return };
            view::with_view(view_hwnd, |v| {
                if v.doc.set_line_ending(le) {
                    v.title_changed = true;
                    v.status_changed = true;
                }
            });
        }
    }
}

fn confirm(owner: HWND, question: &str, details: &str) -> bool {
    // The self-test answers without a dialog.
    if crate::util::env_flag("LIGHTWRITE_SELFTEST") {
        return true;
    }
    crate::dialog::confirm(owner, question, details, "変更する(&C)")
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                if let Some(Err(e)) = with_state(hwnd, |sb: &mut StatusBar| sb.render()) {
                    log(&format!("statusbar render error: {e}"));
                }
                let _ = EndPaint(hwnd, &ps);
                // What is drawn (and where) is what screen readers see.
                let events = with_state(hwnd, |sb: &mut StatusBar| {
                    if !sb.access.is_active() {
                        return None;
                    }
                    let tree = sb.access_tree();
                    sb.access.update(tree)
                });
                access::raise(events.flatten());
                LRESULT(0)
            }
            WM_GETOBJECT => {
                let answer = with_state(hwnd, |sb: &mut StatusBar| {
                    let tree = sb.access_tree();
                    sb.access.get_object(wparam, lparam, tree)
                });
                match answer.flatten() {
                    Some(a) => a.into(),
                    None => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            access::WM_APP_ACCESS_ACTION => {
                // The item asked for, if it is drawn now.
                let target = with_state(hwnd, |sb: &mut StatusBar| {
                    let request = sb.access.take_action()?;
                    if request.action != accesskit::Action::Click {
                        return None;
                    }
                    let id = request.target_node.0;
                    sb.hits.iter().find(|&&(item, ..)| NODE_ITEM + item as u64 == id).map(|&(item, a, _)| (item, a * sb.scale()))
                });
                // Not while the bar is hidden (a screen reader may still hold its items).
                if let Some(Some((item, x))) = target.filter(|_| IsWindowVisible(hwnd).as_bool()) {
                    open_menu(hwnd, item, x as i32);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                let active = with_state(hwnd, |sb: &mut StatusBar| sb.access.is_active()).unwrap_or(false);
                access::disconnect(hwnd, active);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                with_state(hwnd, |sb: &mut StatusBar| sb.invalidate());
                LRESULT(0)
            }
            WM_DPICHANGED_AFTERPARENT => {
                with_state(hwnd, |sb: &mut StatusBar| {
                    sb.dpi = GetDpiForWindow(hwnd) as f32;
                    sb.target = None;
                    sb.invalidate();
                });
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = lo(lparam.0) as f32;
                // The menu runs its own message loop: the state is not borrowed while it is open.
                if let Some(Some((item, x0))) = with_state(hwnd, |sb: &mut StatusBar| {
                    let x = x / sb.scale();
                    sb.hits.iter().find(|&&(_, a, b)| x >= a && x < b).map(|&(item, a, _)| (item, a * sb.scale()))
                }) {
                    open_menu(hwnd, item, x0 as i32);
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_FLASH => {
                let _ = KillTimer(Some(hwnd), TIMER_FLASH);
                with_state(hwnd, |sb: &mut StatusBar| {
                    sb.flash = None;
                    sb.invalidate();
                });
                LRESULT(0)
            }
            WM_NCDESTROY => {
                let _ = take_state::<StatusBar>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
