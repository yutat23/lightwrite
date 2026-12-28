//! The title bar (docs/WINDOWS-PORT.md, stage 5c): LightWrite draws the window's caption itself,
//! with the menus in it, in one row: the icon, the menus, the title, and minimize / maximize /
//! close.
//!
//! How it fits the system:
//! - The frame drops the standard caption in `WM_NCCALCSIZE` (the borders, the shadow, snapping and
//!   the system menu stay the system's) and answers `WM_NCHITTEST` with [`hit_test`]: the empty
//!   caption is `HTCAPTION` (drag, double-click, Aero Snap), the buttons are `HTMINBUTTON` /
//!   `HTMAXBUTTON` / `HTCLOSE` (Windows 11 shows its snap layouts over the maximize button) and the
//!   icon is `HTSYSMENU`. This child window lets those points through (`HTTRANSPARENT`) and takes
//!   only the menu titles.
//! - The menus are the frame's own (`commands::build_menu`), opened with `TrackPopupMenuEx` for the
//!   frame, so `WM_INITMENUPOPUP` and `WM_COMMAND` reach it as before. While one is open, a message
//!   filter hook moves to another menu when the mouse goes over its title or Left / Right is pressed,
//!   as a menu bar does.
//! - Keys: Alt or F10 alone selects the first title (`WM_SYSCOMMAND` / `SC_KEYMENU` without a
//!   character), Alt+letter opens a menu by its mnemonic, Alt+Space opens the system menu.

use std::cell::RefCell;

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::UI::Controls::{
    BeginBufferedPaint, BufferedPaintInit, EndBufferedPaint, BPBF_TOPDOWNDIB, BPPF_ERASE, BP_PAINTPARAMS, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::access::{self, Access};
use crate::chrome::{self, glyph, Font, Palette};
use crate::settings;
use crate::util::{set_state, take_state, with_state};

const CLASS: PCWSTR = w!("LightWriteTitleBar");

/// The height of the title bar (Windows 11's caption height).
pub const HEIGHT_DIP: i32 = 32;
const BUTTON_W_DIP: i32 = 46;
const ICON_AREA_DIP: i32 = 40;
const ICON_DIP: i32 = 16;
const MENU_PAD_DIP: f32 = 9.0;
const TEXT_DIP: f32 = 12.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    Minimize,
    Maximize,
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hot {
    None,
    Menu(usize),
    Button(Button),
}

struct Menu {
    label: String,
    /// The title as the menu bar had it (`"ファイル(&F)"`, null-terminated), for the overflow menu.
    title: Vec<u16>,
    mnemonic: Option<char>,
    popup: HMENU,
}

struct TitleBar {
    /// The title bar's own window.
    hwnd: HWND,
    frame: HWND,
    dpi: u32,
    palette: Palette,
    menus: Vec<Menu>,
    /// The menu titles' rectangles (client pixels), from the last layout.
    items: Vec<RECT>,
    /// The titles do not fit before the buttons: one "more" button in their place (index
    /// `menus.len()`), which opens all the menus as submenus. Menus opened by their mnemonic are
    /// shown under it.
    more: Option<RECT>,
    hot: Hot,
    pressed: Option<Button>,
    /// The menu shown now.
    open: Option<usize>,
    /// Keyboard menu mode: the selected title.
    keyboard: Option<usize>,
    /// Where the focus goes back after keyboard menu mode.
    restore_focus: HWND,
    active: bool,
    tracking_leave: bool,
    icon: HICON,
    /// The theme is dark (the backdrop's tint follows it).
    dark: bool,
    /// Drawn over the window's backdrop (Mica, `backdrop.rs`): the background is left clear.
    mica: bool,
    /// What screen readers see (`access.rs`): the menu titles and the buttons.
    access: Access,
}

impl TitleBar {
    fn s(&self, dip: i32) -> i32 {
        ((dip as f32) * (self.dpi as f32) / 96.0).round() as i32
    }

    fn width(&self) -> i32 {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.frame, &mut rc);
        }
        rc.right - rc.left
    }

    fn layout(&mut self) {
        let mut x = self.s(ICON_AREA_DIP);
        let h = self.s(HEIGHT_DIP);
        let pad = (MENU_PAD_DIP * self.dpi as f32 / 96.0).round() as i32;
        self.items = self
            .menus
            .iter()
            .map(|m| {
                let w = chrome::text_width(&m.label, Font::Ui, TEXT_DIP, self.dpi) as i32 + pad * 2;
                let r = RECT { left: x, top: 0, right: x + w, bottom: h };
                x += w;
                r
            })
            .collect();
        // The titles must end before the buttons, or a click meant for a button would open a menu.
        let limit = self.width() - self.s(BUTTON_W_DIP) * 3 - self.s(8);
        self.more = None;
        if self.items.last().is_some_and(|r| r.right > limit) {
            let left = self.s(ICON_AREA_DIP);
            let right = (left + self.s(BUTTON_W_DIP)).min(limit).max(left);
            self.more = Some(RECT { left, top: 0, right, bottom: h });
        }
        // Keyboard menu mode across folding: the selection moves to what is shown now (the
        // "more" button, or the first title).
        if self.keyboard.is_some_and(|i| !self.targets().contains(&i)) {
            self.keyboard = self.targets().first().copied();
        }
    }

    /// The index of the "more" button.
    fn more_index(&self) -> usize {
        self.menus.len()
    }

    /// What the keyboard and the mouse can select: the titles, or only the "more" button.
    fn targets(&self) -> Vec<usize> {
        if self.more.is_some() {
            vec![self.more_index()]
        } else {
            (0..self.menus.len()).collect()
        }
    }

    /// Where menu `i` opens.
    fn anchor(&self, i: usize) -> Option<RECT> {
        match self.more {
            Some(r) => Some(r),
            None => self.items.get(i).copied(),
        }
    }

    /// The name of target `i` for screen readers.
    fn target_name(&self, i: usize) -> String {
        match self.menus.get(i) {
            Some(m) => m.label.clone(),
            None => "メニュー".to_string(),
        }
    }

    fn button_rect(&self, b: Button) -> RECT {
        let w = self.width();
        let bw = self.s(BUTTON_W_DIP);
        let k = match b {
            Button::Close => 1,
            Button::Maximize => 2,
            Button::Minimize => 3,
        };
        RECT { left: w - bw * k, top: 0, right: w - bw * (k - 1), bottom: self.s(HEIGHT_DIP) }
    }

    /// Where button `b` is for screen readers (client pixels): over the backdrop the system's
    /// (`DWMWA_CAPTION_BUTTON_BOUNDS`, the three side by side), else the title bar's own.
    fn button_bounds(&self, b: Button) -> RECT {
        use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CAPTION_BUTTON_BOUNDS};
        if !self.mica {
            return self.button_rect(b);
        }
        let mut r = RECT::default();
        let mut window = RECT::default();
        let got = unsafe {
            DwmGetWindowAttribute(
                self.frame,
                DWMWA_CAPTION_BUTTON_BOUNDS,
                &mut r as *mut RECT as *mut std::ffi::c_void,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok()
                && GetWindowRect(self.frame, &mut window).is_ok()
        };
        if !got || r.right <= r.left {
            return self.button_rect(b);
        }
        // Window coordinates → screen → the title bar's client area.
        let mut pts = [POINT { x: window.left + r.left, y: window.top + r.top }, POINT { x: window.left + r.right, y: window.top + r.bottom }];
        unsafe {
            MapWindowPoints(None, Some(self.hwnd), &mut pts);
        }
        let w = (pts[1].x - pts[0].x) / 3;
        let k = match b {
            Button::Minimize => 0,
            Button::Maximize => 1,
            Button::Close => 2,
        };
        let right = if k == 2 { pts[1].x } else { pts[0].x + w * (k + 1) };
        RECT { left: pts[0].x + w * k, top: pts[0].y, right, bottom: pts[1].y }
    }

    /// Whether the title bar answers for the caption buttons itself: always without the backdrop,
    /// and over it while maximized, where the system draws them but `DwmDefWindowProc` does not
    /// hit-test them.
    fn owns_buttons(&self) -> bool {
        !self.mica || unsafe { IsZoomed(self.frame) }.as_bool()
    }

    fn menu_at(&self, pt: POINT) -> Option<usize> {
        let inside = |r: &RECT| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
        match self.more {
            Some(r) => inside(&r).then(|| self.more_index()),
            None => self.items.iter().position(inside),
        }
    }
}

pub fn register() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(Error::from_thread());
        }
        // For drawing over the backdrop (`paint`); the UI thread's, kept for the process.
        let _ = BufferedPaintInit();
        Ok(())
    }
}

/// `"ファイル(&F)"` → `("ファイル", Some('F'))`; `"&File"` → `("File", Some('F'))`.
pub fn split_mnemonic(title: &str) -> (String, Option<char>) {
    if let Some(start) = title.find("(&") {
        let rest = &title[start + 2..];
        if let Some(c) = rest.chars().next() {
            if rest[c.len_utf8()..].starts_with(')') {
                let label = format!("{}{}", &title[..start], &rest[c.len_utf8() + 1..]);
                return (label.trim_end().to_string(), Some(c.to_ascii_uppercase()));
            }
        }
    }
    match title.find('&') {
        Some(i) => {
            let c = title[i + 1..].chars().next();
            (title.replacen('&', "", 1), c.map(|c| c.to_ascii_uppercase()))
        }
        None => (title.to_string(), None),
    }
}

/// Creates the title bar of `frame`, with the top-level menus of `bar` (which stays detached from
/// the window).
pub fn create(frame: HWND, bar: HMENU) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!("メニュー バー"),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            0,
            0,
            100,
            HEIGHT_DIP,
            Some(frame),
            None,
            Some(instance.into()),
            None,
        )?;
        let mut menus = Vec::new();
        for i in 0..GetMenuItemCount(Some(bar)).max(0) {
            let mut buf = [0u16; 128];
            let n = GetMenuStringW(bar, i as u32, Some(&mut buf), MF_BYPOSITION) as usize;
            let (label, mnemonic) = split_mnemonic(&String::from_utf16_lossy(&buf[..n]));
            let title = buf[..n].iter().copied().chain(std::iter::once(0)).collect();
            menus.push(Menu { label, title, mnemonic, popup: GetSubMenu(bar, i) });
        }
        let dpi = GetDpiForWindow(hwnd).max(96);
        let mut tb = TitleBar {
            hwnd,
            frame,
            dpi,
            palette: Palette::from_theme(&settings::active_colors()),
            menus,
            items: Vec::new(),
            more: None,
            hot: Hot::None,
            pressed: None,
            open: None,
            keyboard: None,
            restore_focus: HWND::default(),
            dark: false,
            mica: false,
            access: Access::new(hwnd),
            active: true,
            tracking_leave: false,
            icon: load_icon(dpi),
        };
        tb.layout();
        set_state(hwnd, tb);
        Ok(hwnd)
    }
}

fn load_icon(dpi: u32) -> HICON {
    let size = ((ICON_DIP as f32) * dpi as f32 / 96.0).round() as i32;
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return HICON::default() };
        LoadImageW(Some(module.into()), PCWSTR(std::ptr::without_provenance(1)), IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
            .map(|h| HICON(h.0))
            .unwrap_or_default()
    }
}

/// The menu titles did not fit: they are folded into the "more" button.
pub fn is_folded(tb: HWND) -> bool {
    with_state(tb, |t: &mut TitleBar| t.more.is_some()) == Some(true)
}

/// The title bar's height for `hwnd`'s DPI.
pub fn height_px(hwnd: HWND) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    ((HEIGHT_DIP as f32) * dpi as f32 / 96.0).round() as i32
}

/// The resize band at the top edge of a window that is not maximized (the caption covers it).
pub fn resize_band(hwnd: HWND) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    unsafe { GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) }
}

pub fn set_colors(tb: HWND, colors: &crate::settings::ThemeColors) {
    let palette = Palette::from_theme(colors);
    with_state(tb, |t: &mut TitleBar| {
        t.palette = palette;
        t.dark = colors.is_dark;
    });
    invalidate(tb);
}

/// Whether the title bar is drawn over the window's backdrop (Mica) or in the theme's colours.
/// Over the backdrop the minimize, maximize and close buttons are the system's: it draws them in
/// the frame's extended area, under what the title bar draws, so the title bar leaves them clear.
pub fn set_mica(tb: HWND, on: bool) {
    if with_state(tb, |t: &mut TitleBar| std::mem::replace(&mut t.mica, on) != on) == Some(true) {
        invalidate(tb);
    }
}

/// The colours over Mica: the background clear, text and hover as Windows 11 draws them on its
/// backdrop (black or white, the hover a faint wash of it), the rest the theme's.
fn over_backdrop(p: Palette, dark: bool) -> Palette {
    let ink = |a: f32| if dark { D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a } } else { D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a } };
    Palette {
        bg: D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 },
        fg: ink(if dark { 1.0 } else { 0.9 }),
        hot_fg: ink(if dark { 1.0 } else { 0.9 }),
        muted: ink(if dark { 0.6 } else { 0.5 }),
        hover: ink(if dark { 0.07 } else { 0.06 }),
        pressed: ink(0.04),
        ..p
    }
}

pub fn invalidate(tb: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(tb), None, false);
    }
}

pub fn set_active(tb: HWND, active: bool) {
    if with_state(tb, |t: &mut TitleBar| std::mem::replace(&mut t.active, active) != active) == Some(true) {
        invalidate(tb);
    }
}

/// What the frame's `WM_NCHITTEST` answers for `pt` (title bar client coordinates; the title bar
/// is at the top of the frame's client area).
pub fn hit_test(tb: HWND, pt: POINT) -> u32 {
    let Some((items_hit, buttons, icon_w, h)) = with_state(tb, |t: &mut TitleBar| {
        (
            t.menu_at(pt).is_some(),
            // Otherwise the buttons are the system's (the frame asks `DwmDefWindowProc`).
            if t.owns_buttons() { [Button::Minimize, Button::Maximize, Button::Close].map(|b| (b, t.button_bounds(b))).to_vec() } else { vec![] },
            t.s(ICON_AREA_DIP),
            t.s(HEIGHT_DIP),
        )
    }) else {
        return HTCLIENT;
    };
    if pt.y < 0 || pt.y >= h {
        return HTCLIENT;
    }
    for (b, r) in buttons {
        // The close button reaches the window's edge.
        if pt.x >= r.left && (pt.x < r.right || b == Button::Close) {
            return match b {
                Button::Minimize => HTMINBUTTON,
                Button::Maximize => HTMAXBUTTON,
                Button::Close => HTCLOSE,
            };
        }
    }
    if items_hit {
        return HTCLIENT;
    }
    if pt.x < icon_w {
        return HTSYSMENU;
    }
    HTCAPTION
}

/// Whether the title bar handles the caption buttons' mouse messages (see `owns_buttons`).
pub fn owns_buttons(tb: HWND) -> bool {
    with_state(tb, |t: &mut TitleBar| t.owns_buttons()) == Some(true)
}

fn button_of(hit: u32) -> Option<Button> {
    match hit {
        HTMINBUTTON => Some(Button::Minimize),
        HTMAXBUTTON => Some(Button::Maximize),
        HTCLOSE => Some(Button::Close),
        _ => None,
    }
}

/// The mouse moved over the frame's non-client area (`WM_NCMOUSEMOVE`, with its hit-test code).
pub fn nc_mouse_move(tb: HWND, hit: u32) {
    let hot = button_of(hit).map_or(Hot::None, Hot::Button);
    let changed = with_state(tb, |t: &mut TitleBar| {
        // While a button is held, the frame has the mouse and `capture_move` follows it.
        t.pressed.is_none() && std::mem::replace(&mut t.hot, hot) != hot
    });
    if changed == Some(true) {
        invalidate(tb);
    }
}

/// The mouse left the frame's non-client area.
pub fn nc_mouse_leave(tb: HWND) {
    let changed = with_state(tb, |t: &mut TitleBar| {
        if t.pressed.is_none() && matches!(t.hot, Hot::Button(_)) {
            t.hot = Hot::None;
            true
        } else {
            false
        }
    });
    if changed == Some(true) {
        invalidate(tb);
    }
}

/// A caption button was pressed (`WM_NCLBUTTONDOWN`). The frame takes the mouse until it is
/// released, as a button does: leaving the button and coming back keeps the press. Returns
/// whether it was one of ours.
pub fn nc_button_down(tb: HWND, hit: u32) -> bool {
    let Some(b) = button_of(hit) else { return false };
    let Some(frame) = with_state(tb, |t: &mut TitleBar| {
        t.pressed = Some(b);
        t.hot = Hot::Button(b);
        t.frame
    }) else {
        return true;
    };
    unsafe {
        SetCapture(frame);
    }
    invalidate(tb);
    true
}

/// A button is held (the frame has the mouse).
pub fn is_pressing(tb: HWND) -> bool {
    with_state(tb, |t: &mut TitleBar| t.pressed.is_some()) == Some(true)
}

/// The mouse moved while a button is held (`pt` in the frame's client coordinates).
pub fn capture_move(tb: HWND, pt: POINT) {
    let hot = button_of(hit_test(tb, pt)).map_or(Hot::None, Hot::Button);
    if with_state(tb, |t: &mut TitleBar| std::mem::replace(&mut t.hot, hot) != hot) == Some(true) {
        invalidate(tb);
    }
}

/// The held button was released at `pt` (the frame's client coordinates).
pub fn capture_release(tb: HWND, pt: POINT) {
    release(tb, hit_test(tb, pt));
}

/// A caption button was released (`WM_NCLBUTTONUP`). Returns whether it was one of ours.
pub fn nc_button_up(tb: HWND, hit: u32) -> bool {
    if button_of(hit).is_none() {
        return false;
    }
    release(tb, hit);
    true
}

/// Ends a press; the button's action runs if the mouse is released over the button pressed.
fn release(tb: HWND, hit: u32) {
    let Some((pressed, frame)) = with_state(tb, |t: &mut TitleBar| {
        let pressed = t.pressed.take();
        t.hot = button_of(hit).map_or(Hot::None, Hot::Button);
        (pressed, t.frame)
    }) else {
        return;
    };
    unsafe {
        if GetCapture() == frame {
            let _ = ReleaseCapture();
        }
    }
    invalidate(tb);
    let Some(b) = pressed.filter(|&b| button_of(hit) == Some(b)) else { return };
    let cmd = match b {
        Button::Minimize => SC_MINIMIZE,
        Button::Maximize if unsafe { IsZoomed(frame) }.as_bool() => SC_RESTORE,
        Button::Maximize => SC_MAXIMIZE,
        Button::Close => SC_CLOSE,
    };
    unsafe {
        let _ = PostMessageW(Some(frame), WM_SYSCOMMAND, WPARAM(cmd as usize), LPARAM(0));
    }
}

/// The frame lost the mouse while a button was held (`WM_CAPTURECHANGED`): no action.
pub fn capture_lost(tb: HWND) {
    if with_state(tb, |t: &mut TitleBar| t.pressed.take().is_some()) == Some(true) {
        invalidate(tb);
    }
}

// MARK: Menus

/// The menu whose mnemonic is `c` (Alt+letter), if any.
pub fn menu_for_mnemonic(tb: HWND, c: char) -> Option<usize> {
    let c = c.to_ascii_uppercase();
    with_state(tb, |t: &mut TitleBar| t.menus.iter().position(|m| m.mnemonic == Some(c))).flatten()
}

/// The frame's `WM_SYSCOMMAND` / `SC_KEYMENU`: `key` is the character typed with Alt (0 for Alt
/// or F10 alone). Returns `false` for what the system should handle (Alt+Space).
pub fn key_menu(tb: HWND, key: u16) -> bool {
    if key == u16::from(b' ') {
        return false;
    }
    if is_tracking() {
        // A menu is open (its own loop has the keys): nothing opens over it.
        return true;
    }
    if key == 0 {
        let in_keyboard = with_state(tb, |t: &mut TitleBar| t.keyboard.is_some()).unwrap_or(false);
        if in_keyboard {
            leave_keyboard(tb);
        } else {
            enter_keyboard(tb);
        }
        return true;
    }
    match char::from_u32(key as u32).and_then(|c| menu_for_mnemonic(tb, c)) {
        Some(i) => {
            leave_keyboard(tb);
            open_menu(tb, i, true);
        }
        None => unsafe {
            let _ = MessageBeep(MB_OK);
        },
    }
    true
}

fn enter_keyboard(tb: HWND) {
    let prev = unsafe { GetFocus() };
    if select_in_keyboard(tb, None, prev) {
        unsafe {
            let _ = SetFocus(Some(tb));
        }
    }
}

/// Keyboard menu mode with `index` selected (the first title if `None`, or if it is not shown);
/// `prev` gets the focus back when it ends. Already in it, only the selection moves. Returns
/// whether the mode is on.
fn select_in_keyboard(tb: HWND, index: Option<usize>, prev: HWND) -> bool {
    let on = with_state(tb, |t: &mut TitleBar| {
        let targets = t.targets();
        let Some(i) = index.filter(|i| targets.contains(i)).or(targets.first().copied()) else { return false };
        if t.keyboard.is_none() {
            // Where the focus goes back to: the window that had it, or the frame (which hands it
            // to the editor).
            let valid = prev != tb && !prev.is_invalid() && unsafe { IsWindow(Some(prev)) }.as_bool();
            t.restore_focus = if valid { prev } else { t.frame };
        }
        t.keyboard = Some(i);
        true
    }) == Some(true);
    if on {
        invalidate(tb);
        refresh_access(tb);
    }
    on
}

fn leave_keyboard(tb: HWND) {
    let Some(Some(prev)) = with_state(tb, |t: &mut TitleBar| {
        t.keyboard.take().map(|_| std::mem::take(&mut t.restore_focus))
    }) else {
        return;
    };
    invalidate(tb);
    unsafe {
        if GetFocus() == tb && IsWindow(Some(prev)).as_bool() {
            let _ = SetFocus(Some(prev));
        }
    }
}

/// State while a menu is open, for the message filter hook.
struct Track {
    tb: HWND,
    index: usize,
    count: usize,
    root: HMENU,
    /// The menu where the selection is (the root or a submenu), from `WM_MENUSELECT`.
    current: HMENU,
    /// The selected item opens a submenu.
    selected_popup: bool,
    /// Where to go when the menu has closed: another menu (and whether to select its first item).
    next: Option<(usize, bool)>,
    hook: HHOOK,
}

thread_local! {
    static TRACK: RefCell<Option<Track>> = const { RefCell::new(None) };
}

/// One of the title bar's menus is open.
fn is_tracking() -> bool {
    TRACK.with(|t| t.borrow().is_some())
}

/// The frame's `WM_MENUSELECT`, while one of the title bar's menus is open.
pub fn on_menu_select(wparam: WPARAM, lparam: LPARAM) {
    let flags = ((wparam.0 >> 16) & 0xFFFF) as u32;
    TRACK.with(|t| {
        if let Some(t) = t.borrow_mut().as_mut() {
            if lparam.0 != 0 {
                t.current = HMENU(lparam.0 as *mut _);
                t.selected_popup = flags != 0xFFFF && flags & MF_POPUP.0 != 0;
            }
        }
    });
}

unsafe extern "system" fn menu_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let hook = TRACK.with(|t| t.borrow().as_ref().map(|t| t.hook));
    if code == MSGF_MENU as i32 && lparam.0 != 0 {
        let msg = &*(lparam.0 as *const MSG);
        if let Some(handled) = filter_menu_message(msg) {
            if handled {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(hook, code, wparam, lparam)
}

/// Moves to another menu if `msg` asks for it. `Some(true)`: the message is used up.
unsafe fn filter_menu_message(msg: &MSG) -> Option<bool> {
    let (tb, index, count, root, current, selected_popup) = TRACK.with(|t| {
        t.borrow().as_ref().map(|t| (t.tb, t.index, t.count, t.root, t.current, t.selected_popup))
    })?;
    let set_next = |next: Option<(usize, bool)>| {
        TRACK.with(|t| {
            if let Some(t) = t.borrow_mut().as_mut() {
                t.next = next;
            }
        });
        let _ = EndMenu();
    };
    match msg.message {
        WM_MOUSEMOVE | WM_LBUTTONDOWN => {
            let mut pt = msg.pt;
            let _ = ScreenToClient(tb, &mut pt);
            let over = with_state(tb, |t: &mut TitleBar| t.menu_at(pt)).flatten();
            match over {
                Some(j) if j != index => {
                    set_next(Some((j, false)));
                    Some(msg.message == WM_LBUTTONDOWN)
                }
                // A click on the open menu's own title closes it (and must not reopen it).
                Some(_) if msg.message == WM_LBUTTONDOWN => {
                    set_next(None);
                    Some(true)
                }
                _ => Some(false),
            }
        }
        WM_KEYDOWN if index < count => {
            let vk = VIRTUAL_KEY(msg.wParam.0 as u16);
            if vk == VK_LEFT && current == root {
                set_next(Some(((index + count - 1) % count, true)));
                Some(true)
            } else if vk == VK_RIGHT && !selected_popup {
                set_next(Some(((index + 1) % count, true)));
                Some(true)
            } else {
                Some(false)
            }
        }
        _ => Some(false),
    }
}

/// Opens menu `index` under its title and runs it (a modal loop) until it closes, going on to
/// another menu when the user moves to one. `select_first`: opened from the keyboard.
pub fn open_menu(tb: HWND, mut index: usize, mut select_first: bool) {
    if is_tracking() {
        return;
    }
    let focus = unsafe { GetFocus() };
    loop {
        let Some((frame, popup, item, count, overflow)) = with_state(tb, |t: &mut TitleBar| {
            let item = t.anchor(index)?;
            let overflow = index == t.more_index();
            let popup = if overflow { overflow_menu(&t.menus)? } else { t.menus.get(index)?.popup };
            t.open = Some(index);
            t.hot = Hot::Menu(index);
            Some((t.frame, popup, item, t.menus.len(), overflow))
        })
        .flatten() else {
            break;
        };
        unsafe {
            let _ = InvalidateRect(Some(tb), None, false);
            let _ = UpdateWindow(tb);
            let mut pts = [POINT { x: item.left, y: item.top }, POINT { x: item.right, y: item.bottom }];
            MapWindowPoints(Some(tb), None, &mut pts);
            let exclude = RECT { left: pts[0].x, top: pts[0].y, right: pts[1].x, bottom: pts[1].y };
            let hook = SetWindowsHookExW(WH_MSGFILTER, Some(menu_hook), None, GetCurrentThreadId()).unwrap_or_default();
            TRACK.with(|t| {
                *t.borrow_mut() = Some(Track {
                    tb,
                    index,
                    count,
                    root: popup,
                    current: popup,
                    selected_popup: false,
                    next: None,
                    hook,
                })
            });
            if select_first {
                // As a menu bar does from the keyboard: the first item is selected.
                let _ = PostMessageW(Some(frame), WM_KEYDOWN, WPARAM(VK_DOWN.0 as usize), LPARAM(0));
            }
            let params = TPMPARAMS { cbSize: std::mem::size_of::<TPMPARAMS>() as u32, rcExclude: exclude };
            let _ = TrackPopupMenuEx(
                popup,
                (TPM_LEFTALIGN | TPM_TOPALIGN | TPM_VERTICAL | TPM_LEFTBUTTON).0,
                exclude.left,
                exclude.bottom,
                frame,
                Some(&params),
            );
            if overflow {
                // The submenus are the menu bar's: detach them so they outlive this menu.
                for i in (0..GetMenuItemCount(Some(popup)).max(0)).rev() {
                    let _ = RemoveMenu(popup, i as u32, MF_BYPOSITION);
                }
                let _ = DestroyMenu(popup);
            }
            let next = TRACK.with(|t| t.borrow_mut().take()).and_then(|t| {
                if !t.hook.is_invalid() {
                    let _ = UnhookWindowsHookEx(t.hook);
                }
                t.next
            });
            match next {
                Some((j, keyboard)) => {
                    index = j;
                    select_first = keyboard;
                }
                None => break,
            }
        }
    }
    // Closed: the title under the mouse (if any) is hot.
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let _ = ScreenToClient(tb, &mut pt);
    }
    let over = with_state(tb, |t: &mut TitleBar| {
        t.open = None;
        t.hot = t.menu_at(pt).map_or(Hot::None, Hot::Menu);
        // The menu took the mouse: the leave tracking started before it is gone.
        t.tracking_leave = false;
        t.hot != Hot::None
    });
    if over == Some(true) {
        track_leave(tb);
    }
    // The title bar has the focus only in keyboard menu mode: a menu opened otherwise (by a
    // screen reader, say) gives it back to where it was.
    let keyboard = with_state(tb, |t: &mut TitleBar| t.keyboard.is_some()).unwrap_or(false);
    unsafe {
        if !keyboard && GetFocus() == tb && focus != tb && IsWindow(Some(focus)).as_bool() {
            let _ = SetFocus(Some(focus));
        }
    }
    invalidate(tb);
}

fn track_leave(tb: HWND) {
    with_state(tb, |t: &mut TitleBar| t.tracking_leave = true);
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: tb,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

/// A popup with every menu as a submenu, for the "more" button (destroyed after use, without
/// its submenus).
fn overflow_menu(menus: &[Menu]) -> Option<HMENU> {
    unsafe {
        let popup = CreatePopupMenu().ok()?;
        for m in menus {
            let _ = AppendMenuW(popup, MF_POPUP | MF_STRING, m.popup.0 as usize, PCWSTR(m.title.as_ptr()));
        }
        Some(popup)
    }
}

// MARK: Painting

fn paint(tb: HWND, hdc: HDC) {
    let Some((frame, dpi, palette, labels, items, hot, pressed, open, keyboard, active, icon, mica, system_lit)) =
        with_state(tb, |t: &mut TitleBar| {
            // The titles, or only the "more" button (with the index the rest of the code uses).
            let (labels, items): (Vec<(usize, String)>, Vec<RECT>) = match t.more {
                Some(r) => (vec![(t.more_index(), glyph::MORE.to_string())], vec![r]),
                None => (t.menus.iter().map(|m| m.label.clone()).enumerate().collect(), t.items.clone()),
            };
            (
                t.frame,
                t.dpi,
                t.palette,
                labels,
                items,
                t.hot,
                t.pressed,
                t.open,
                t.keyboard,
                t.active,
                t.icon,
                t.mica,
                // The system's button under the mouse, when the title bar lights it up.
                match t.hot {
                    Hot::Button(b) if t.mica && t.owns_buttons() => Some((b, t.button_bounds(b))),
                    _ => None,
                },
            )
        })
    else {
        return;
    };
    let dark = with_state(tb, |t: &mut TitleBar| t.dark).unwrap_or(false);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(tb, &mut rc);
    }
    let w = rc.right as f32;
    let h = rc.bottom as f32;
    let s = |dip: i32| ((dip as f32) * dpi as f32 / 96.0).round();
    let zoomed = unsafe { IsZoomed(frame) }.as_bool();
    let mut title = vec![0u16; 512];
    let n = unsafe { GetWindowTextW(frame, &mut title) } as usize;
    let title = String::from_utf16_lossy(&title[..n]);

    // `backdrop`: drawn over Mica (the background left clear, the buttons the system's).
    let draw = |c: &chrome::Canvas, palette: &Palette, backdrop: bool| {
        let fg = if active { palette.fg } else { palette.muted };
        if backdrop {
            c.clear(palette.bg);
        } else {
            c.fill(chrome::rect_f(0.0, 0.0, w, h), palette.bg);
        }
        c.fill(chrome::rect_f(0.0, h - 1.0, w, h), palette.separator);

        // Menu titles.
        let radius = c.px(4.0);
        let inset = c.px(4.0);
        for ((i, label), r) in labels.iter().zip(&items) {
            let i = *i;
            let rf = chrome::rect_f(r.left as f32, r.top as f32 + inset, r.right as f32, r.bottom as f32 - inset);
            let lit = open == Some(i) || keyboard == Some(i) || hot == Hot::Menu(i);
            let mut ink = fg;
            if lit {
                c.fill_round(rf, radius, if open == Some(i) { palette.pressed } else { palette.hover });
                ink = palette.hot_fg;
            }
            if keyboard == Some(i) {
                // In high contrast the fill is the highlight color: outline it in the highlight's text color.
                let focus = if palette.high_contrast { palette.hot_fg } else { palette.accent };
                let w = c.px(if palette.high_contrast { 2.0 } else { 1.0 });
                c.stroke_round(rf, radius, w, focus);
            }
            let full = chrome::rect_f(r.left as f32, r.top as f32, r.right as f32, r.bottom as f32);
            if label.chars().count() == 1 && label.starts_with(glyph::MORE) {
                c.icon(full, glyph::MORE, 12.0, ink);
            } else {
                c.text(full, label, Font::Ui, TEXT_DIP, ink);
            }
        }

        // Buttons (over the backdrop the system draws them).
        let bw = s(BUTTON_W_DIP);
        let buttons = [
            (Button::Minimize, glyph::MINIMIZE),
            (Button::Maximize, if zoomed { glyph::RESTORE } else { glyph::MAXIMIZE }),
            (Button::Close, glyph::CLOSE),
        ];
        for (k, (b, g)) in buttons.iter().rev().enumerate().filter(|_| !backdrop) {
            let right = w - bw * k as f32;
            let r = chrome::rect_f(right - bw, 0.0, right, h - 1.0);
            let is_hot = hot == Hot::Button(*b);
            // Held but the mouse is elsewhere: drawn as not pressed (releasing there does nothing).
            let is_pressed = pressed == Some(*b) && is_hot;
            let mut ink = fg;
            if *b == Button::Close && (is_hot || is_pressed) && !palette.high_contrast {
                let red = if is_pressed { 0xA32616 } else { 0xC42B1C };
                c.fill(r, crate::util::color(red));
                ink = crate::util::color(0xFFFFFF);
            } else if is_hot || is_pressed {
                c.fill(r, if is_pressed { palette.pressed } else { palette.hover });
                ink = palette.hot_fg;
            }
            c.icon(r, *g, 10.0, ink);
        }

        // Maximized over the backdrop: the system's buttons get their hover from here, a wash over
        // its glyph (the close button is drawn whole: red with a white cross).
        if let Some((b, r)) = system_lit.filter(|_| backdrop) {
            let r = chrome::rect_f(r.left as f32, 0.0, if b == Button::Close { w } else { r.right as f32 }, h - 1.0);
            let is_pressed = pressed == Some(b);
            if b == Button::Close {
                c.fill(r, crate::util::color(if is_pressed { 0xA32616 } else { 0xC42B1C }));
                c.icon(r, glyph::CLOSE, 10.0, crate::util::color(0xFFFFFF));
            } else {
                c.fill(r, if is_pressed { palette.pressed } else { palette.hover });
            }
        }

        // The title, centered in the window if it fits between the menus and the buttons.
        let left = items.last().map_or(s(ICON_AREA_DIP), |r| r.right as f32) + c.px(12.0);
        let right = w - bw * 3.0 - c.px(12.0);
        if right > left {
            let tw = chrome::text_width(&title, Font::Ui, TEXT_DIP, dpi);
            let centered = (w - tw) / 2.0;
            let x = if centered >= left && centered + tw <= right { centered } else { left };
            c.text_leading(chrome::rect_f(x, 0.0, right, h), &title, Font::Ui, TEXT_DIP, fg);
        }
    };
    let draw_icon = |hdc: HDC| unsafe {
        if !icon.is_invalid() {
            let size = s(ICON_DIP) as i32;
            let x = (s(ICON_AREA_DIP) as i32 - size) / 2;
            let y = (rc.bottom - size) / 2;
            let _ = DrawIconEx(hdc, x, y, icon, size, size, 0, None, DI_NORMAL);
        }
    };
    if mica {
        // A 32-bit buffer whose alpha reaches the window: what is left clear shows the backdrop.
        let over = over_backdrop(palette, dark);
        let params = BP_PAINTPARAMS { cbSize: size_of::<BP_PAINTPARAMS>() as u32, dwFlags: BPPF_ERASE, ..Default::default() };
        let mut mem = HDC::default();
        let buffer = unsafe { BeginBufferedPaint(hdc, &rc, BPBF_TOPDOWNDIB, Some(&params), &mut mem) };
        if buffer != 0 {
            let painted = chrome::paint_alpha(mem, &rc, dpi, |c| draw(c, &over, true));
            if painted == chrome::Painted::Yes {
                draw_icon(mem);
            }
            let shown = unsafe { EndBufferedPaint(buffer, painted == chrome::Painted::Yes) }.is_ok();
            if painted == chrome::Painted::Yes && shown {
                return;
            }
        }
        // Not drawn over the backdrop: drawn whole in the theme's colours instead (below), the
        // buttons included, so the titles never go missing.
    }
    let painted = chrome::paint(hdc, &rc, dpi, |c| draw(c, &palette, false));
    unsafe {
        if painted != chrome::Painted::Yes {
            let brush = CreateSolidBrush(crate::darkmode::colorref(palette.bg));
            FillRect(hdc, &rc, brush);
            let _ = DeleteObject(brush.into());
            if painted == chrome::Painted::Retry {
                invalidate(tb);
            }
        }
    }
    draw_icon(hdc);
}

// MARK: Accessibility

const NODE_ROOT: u64 = 1;
const NODE_MENU_BAR: u64 = 2;
const NODE_MINIMIZE: u64 = 3;
const NODE_MAXIMIZE: u64 = 4;
const NODE_CLOSE: u64 = 5;
/// Menu title `i` (or the "more" button, `menus.len()`) is `NODE_MENU + i`.
pub const NODE_MENU: u64 = 100;

impl TitleBar {
    /// What screen readers see: the window's title, the menu bar with its titles (each opens its
    /// menu: UI Automation's expand), and the minimize, maximize and close buttons. In keyboard
    /// menu mode the selected title has the focus.
    fn access_tree(&self) -> accesskit::TreeUpdate {
        use accesskit::{Action, HasPopup, Role};
        let rect = |r: &RECT| access::bounds(r.left as f64, r.top as f64, r.right as f64, r.bottom as f64);
        let mut title = vec![0u16; 512];
        let n = unsafe { GetWindowTextW(self.frame, &mut title) } as usize;
        let mut root = access::node(Role::TitleBar, &String::from_utf16_lossy(&title[..n]));
        root.set_bounds(access::bounds(0.0, 0.0, self.width() as f64, self.s(HEIGHT_DIP) as f64));
        let mut nodes = Vec::new();
        let mut bar = access::node(Role::MenuBar, "メニュー バー");
        let mut items = Vec::new();
        let mut span: Option<RECT> = None;
        for i in self.targets() {
            let Some(r) = self.anchor(i) else { continue };
            span = Some(span.map_or(r, |s| RECT { right: r.right, ..s }));
            let mut item = access::node(Role::MenuItem, &self.target_name(i));
            item.set_bounds(rect(&r));
            item.set_has_popup(HasPopup::Menu);
            item.set_expanded(self.open == Some(i));
            item.add_action(Action::Expand);
            item.add_action(Action::Collapse);
            item.add_action(Action::Click);
            items.push(accesskit::NodeId(NODE_MENU + i as u64));
            nodes.push((NODE_MENU + i as u64, item));
        }
        if let Some(r) = span {
            bar.set_bounds(rect(&r));
        }
        bar.set_children(items);
        let zoomed = unsafe { IsZoomed(self.frame) }.as_bool();
        let buttons = [
            (NODE_MINIMIZE, Button::Minimize, "最小化"),
            (NODE_MAXIMIZE, Button::Maximize, if zoomed { "元に戻す" } else { "最大化" }),
            (NODE_CLOSE, Button::Close, "閉じる"),
        ];
        let mut children = vec![accesskit::NodeId(NODE_MENU_BAR)];
        for (id, b, label) in buttons {
            let mut n = access::node(Role::Button, label);
            n.set_bounds(rect(&self.button_bounds(b)));
            n.add_action(Action::Click);
            children.push(accesskit::NodeId(id));
            nodes.push((id, n));
        }
        root.set_children(children);
        let focus = self.keyboard.map_or(NODE_ROOT, |i| NODE_MENU + i as u64);
        let mut all = vec![(NODE_ROOT, root), (NODE_MENU_BAR, bar)];
        all.extend(nodes);
        access::tree(all, focus)
    }
}

/// The title selected in keyboard menu mode (for the self-test).
pub fn keyboard_selection(tb: HWND) -> Option<usize> {
    with_state(tb, |t: &mut TitleBar| t.keyboard).flatten()
}

/// What screen readers would get now (for the self-test).
pub fn access_tree_of(tb: HWND) -> Option<accesskit::TreeUpdate> {
    with_state(tb, |t: &mut TitleBar| t.access_tree())
}

/// Builds the tree again (if a screen reader asked for it) and tells it what changed.
fn refresh_access(tb: HWND) {
    let events = with_state(tb, |t: &mut TitleBar| {
        if !t.access.is_active() {
            return None;
        }
        let tree = t.access_tree();
        t.access.update(tree)
    });
    access::raise(events.flatten());
}

/// What a screen reader asked for: open or close a menu, or press a button.
/// Does what a screen reader asked of the title bar (also for the self-test).
pub fn act(tb: HWND, request: accesskit::ActionRequest) {
    use accesskit::Action;
    let Some((frame, count)) = with_state(tb, |t: &mut TitleBar| (t.frame, t.menus.len())) else { return };
    let id = request.target_node.0;
    let command = match id {
        NODE_MINIMIZE => Some(SC_MINIMIZE),
        NODE_MAXIMIZE => Some(if unsafe { IsZoomed(frame) }.as_bool() { SC_RESTORE } else { SC_MAXIMIZE }),
        NODE_CLOSE => Some(SC_CLOSE),
        _ => None,
    };
    if let Some(c) = command {
        if request.action == Action::Click {
            unsafe {
                let _ = PostMessageW(Some(frame), WM_SYSCOMMAND, WPARAM(c as usize), LPARAM(0));
            }
        }
        return;
    }
    let Some(i) = id.checked_sub(NODE_MENU).map(|i| i as usize).filter(|&i| i <= count) else { return };
    // Only a title shown now (the titles, or the "more" button when they are folded).
    if with_state(tb, |t: &mut TitleBar| t.targets().contains(&i)) != Some(true) {
        return;
    }
    match request.action {
        // A screen reader moves to a title: keyboard menu mode, with that title selected.
        Action::Focus if !is_tracking() => {
            let prev = unsafe { GetFocus() };
            if select_in_keyboard(tb, Some(i), prev) && prev != tb {
                unsafe {
                    let _ = SetFocus(Some(tb));
                }
            }
        }
        // While a menu is open another does not open over it (`open_menu` declines).
        Action::Expand | Action::Click => {
            leave_keyboard(tb);
            open_menu(tb, i, true);
        }
        // Only the menu asked about: one asked to close late must not close the next one.
        Action::Collapse => {
            if with_state(tb, |t: &mut TitleBar| t.open == Some(i)) == Some(true) && is_tracking() {
                unsafe {
                    let _ = EndMenu();
                }
            }
        }
        _ => {}
    }
}

// MARK: Window procedure

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => {
                // Only the menu titles are this window's; the caption and buttons are the frame's.
                let mut pt = POINT { x: crate::util::lo(lparam.0), y: crate::util::hi(lparam.0) };
                let _ = ScreenToClient(hwnd, &mut pt);
                let band = resize_band(hwnd);
                let frame = GetParent(hwnd).unwrap_or_default();
                let zoomed = IsZoomed(frame).as_bool();
                let over = with_state(hwnd, |t: &mut TitleBar| t.menu_at(pt)).flatten();
                if over.is_some() && (zoomed || pt.y >= band) {
                    LRESULT(HTCLIENT as isize)
                } else {
                    LRESULT(HTTRANSPARENT as isize)
                }
            }
            WM_MOUSEMOVE => {
                let pt = POINT { x: crate::util::lo(lparam.0), y: crate::util::hi(lparam.0) };
                let changed = with_state(hwnd, |t: &mut TitleBar| {
                    let hot = t.menu_at(pt).map_or(Hot::None, Hot::Menu);
                    (std::mem::replace(&mut t.hot, hot) != hot, !t.tracking_leave)
                });
                if let Some((changed, track)) = changed {
                    if track {
                        track_leave(hwnd);
                    }
                    if changed {
                        invalidate(hwnd);
                    }
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with_state(hwnd, |t: &mut TitleBar| {
                    t.tracking_leave = false;
                    if t.open.is_none() && matches!(t.hot, Hot::Menu(_)) {
                        t.hot = Hot::None;
                    }
                });
                invalidate(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let pt = POINT { x: crate::util::lo(lparam.0), y: crate::util::hi(lparam.0) };
                if let Some(Some(i)) = with_state(hwnd, |t: &mut TitleBar| t.menu_at(pt)) {
                    leave_keyboard(hwnd);
                    open_menu(hwnd, i, false);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let Some((Some(i), targets)) = with_state(hwnd, |t: &mut TitleBar| (t.keyboard, t.targets())) else {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                };
                let vk = VIRTUAL_KEY(wparam.0 as u16);
                match vk {
                    VK_LEFT | VK_RIGHT if targets.len() > 1 => {
                        let n = targets.len();
                        let k = targets.iter().position(|&t| t == i).unwrap_or(0);
                        let j = targets[if vk == VK_LEFT { (k + n - 1) % n } else { (k + 1) % n }];
                        with_state(hwnd, |t: &mut TitleBar| t.keyboard = Some(j));
                        // A screen reader follows the selection (the tree's focus) at once.
                        refresh_access(hwnd);
                        invalidate(hwnd);
                    }
                    VK_DOWN | VK_UP | VK_RETURN | VK_SPACE => {
                        leave_keyboard(hwnd);
                        open_menu(hwnd, i, true);
                    }
                    VK_ESCAPE => leave_keyboard(hwnd),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_CHAR => {
                // A mnemonic typed in keyboard menu mode (without Alt).
                if with_state(hwnd, |t: &mut TitleBar| t.keyboard.is_some()) == Some(true) {
                    if let Some(i) = char::from_u32(wparam.0 as u32).and_then(|c| menu_for_mnemonic(hwnd, c)) {
                        leave_keyboard(hwnd);
                        open_menu(hwnd, i, true);
                    }
                }
                LRESULT(0)
            }
            WM_SETFOCUS => {
                // The title bar has the focus only in keyboard menu mode: given it otherwise (UI
                // Automation does, when a screen reader focuses a title), the mode starts, and
                // ends by giving the focus back. Not while a menu is open: it gives the focus back
                // when it closes.
                let keyboard = with_state(hwnd, |t: &mut TitleBar| t.keyboard.is_some()).unwrap_or(false);
                if !keyboard && !is_tracking() {
                    select_in_keyboard(hwnd, None, HWND(wparam.0 as *mut _));
                }
                // Keyboard menu mode: the tree's focus (the selected title) first, then the window's.
                refresh_access(hwnd);
                access::raise(with_state(hwnd, |t: &mut TitleBar| t.access.focus(true)).flatten());
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                if with_state(hwnd, |t: &mut TitleBar| t.keyboard.take().is_some()) == Some(true) {
                    invalidate(hwnd);
                }
                access::raise(with_state(hwnd, |t: &mut TitleBar| t.access.focus(false)).flatten());
                LRESULT(0)
            }
            WM_GETOBJECT => {
                let answer = with_state(hwnd, |t: &mut TitleBar| {
                    let tree = t.access_tree();
                    t.access.get_object(wparam, lparam, tree)
                });
                match answer.flatten() {
                    Some(a) => a.into(),
                    None => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            access::WM_APP_ACCESS_ACTION => {
                if let Some(Some(request)) = with_state(hwnd, |t: &mut TitleBar| t.access.take_action()) {
                    act(hwnd, request);
                }
                LRESULT(0)
            }
            WM_SIZE => {
                with_state(hwnd, |t: &mut TitleBar| t.layout());
                invalidate(hwnd);
                LRESULT(0)
            }
            WM_DPICHANGED_AFTERPARENT => {
                let dpi = GetDpiForWindow(hwnd).max(96);
                let old = with_state(hwnd, |t: &mut TitleBar| {
                    t.dpi = dpi;
                    t.layout();
                    std::mem::replace(&mut t.icon, load_icon(dpi))
                });
                if let Some(old) = old {
                    if !old.is_invalid() {
                        let _ = DestroyIcon(old);
                    }
                }
                invalidate(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint(hwnd, hdc);
                let _ = EndPaint(hwnd, &ps);
                // What changed on screen (an open menu, the title, maximized) changes the tree.
                refresh_access(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                let active = with_state(hwnd, |t: &mut TitleBar| t.access.is_active()).unwrap_or(false);
                access::disconnect(hwnd, active);
                LRESULT(0)
            }
            WM_NCDESTROY => {
                if let Some(t) = take_state::<TitleBar>(hwnd) {
                    if !t.icon.is_invalid() {
                        let _ = DestroyIcon(t.icon);
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
