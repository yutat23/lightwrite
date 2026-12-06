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
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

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
    mnemonic: Option<char>,
    popup: HMENU,
}

struct TitleBar {
    frame: HWND,
    dpi: u32,
    palette: Palette,
    menus: Vec<Menu>,
    /// The menu titles' rectangles (client pixels), from the last layout.
    items: Vec<RECT>,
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

    fn menu_at(&self, pt: POINT) -> Option<usize> {
        self.items.iter().position(|r| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom)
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
            menus.push(Menu { label, mnemonic, popup: GetSubMenu(bar, i) });
        }
        let dpi = GetDpiForWindow(hwnd).max(96);
        let mut tb = TitleBar {
            frame,
            dpi,
            palette: Palette::from_theme(&settings::active_colors()),
            menus,
            items: Vec::new(),
            hot: Hot::None,
            pressed: None,
            open: None,
            keyboard: None,
            restore_focus: HWND::default(),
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
    with_state(tb, |t: &mut TitleBar| t.palette = palette);
    invalidate(tb);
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
            [Button::Minimize, Button::Maximize, Button::Close].map(|b| (b, t.button_rect(b))),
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
        if pt.x >= r.left && pt.x < r.right {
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
        if t.pressed.is_some() && button_of(hit) != t.pressed {
            t.pressed = None;
        }
        std::mem::replace(&mut t.hot, hot) != hot
    });
    if changed == Some(true) {
        invalidate(tb);
    }
}

/// The mouse left the frame's non-client area.
pub fn nc_mouse_leave(tb: HWND) {
    let changed = with_state(tb, |t: &mut TitleBar| {
        t.pressed = None;
        if matches!(t.hot, Hot::Button(_)) {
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

/// A caption button was pressed (`WM_NCLBUTTONDOWN`). Returns whether it was one of ours.
pub fn nc_button_down(tb: HWND, hit: u32) -> bool {
    let Some(b) = button_of(hit) else { return false };
    with_state(tb, |t: &mut TitleBar| t.pressed = Some(b));
    invalidate(tb);
    true
}

/// A caption button was released (`WM_NCLBUTTONUP`). Returns whether it was one of ours; the
/// action runs if it was pressed on the same button.
pub fn nc_button_up(tb: HWND, hit: u32) -> bool {
    let Some(b) = button_of(hit) else { return false };
    let Some((pressed, frame)) = with_state(tb, |t: &mut TitleBar| (t.pressed.take(), t.frame)) else {
        return true;
    };
    invalidate(tb);
    if pressed == Some(b) {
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
    true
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
    with_state(tb, |t: &mut TitleBar| {
        t.keyboard = Some(0);
        t.restore_focus = prev;
    });
    unsafe {
        let _ = SetFocus(Some(tb));
    }
    invalidate(tb);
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
        WM_KEYDOWN => {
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
    loop {
        let Some((frame, popup, item, count)) = with_state(tb, |t: &mut TitleBar| {
            let item = t.items.get(index).copied()?;
            t.open = Some(index);
            t.hot = Hot::Menu(index);
            Some((t.frame, t.menus[index].popup, item, t.menus.len()))
        })
        .flatten() else {
            return;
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

// MARK: Painting

fn paint(tb: HWND, hdc: HDC) {
    let Some((frame, dpi, palette, labels, items, hot, pressed, open, keyboard, active, icon)) =
        with_state(tb, |t: &mut TitleBar| {
            (
                t.frame,
                t.dpi,
                t.palette,
                t.menus.iter().map(|m| m.label.clone()).collect::<Vec<_>>(),
                t.items.clone(),
                t.hot,
                t.pressed,
                t.open,
                t.keyboard,
                t.active,
                t.icon,
            )
        })
    else {
        return;
    };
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
    let fg = if active { palette.fg } else { palette.muted };

    let painted = chrome::paint(hdc, &rc, dpi, |c| {
        c.fill(chrome::rect_f(0.0, 0.0, w, h), palette.bg);
        c.fill(chrome::rect_f(0.0, h - 1.0, w, h), palette.separator);

        // Menu titles.
        let radius = c.px(4.0);
        let inset = c.px(4.0);
        for (i, (label, r)) in labels.iter().zip(&items).enumerate() {
            let rf = chrome::rect_f(r.left as f32, r.top as f32 + inset, r.right as f32, r.bottom as f32 - inset);
            let lit = open == Some(i) || keyboard == Some(i) || hot == Hot::Menu(i);
            let mut ink = fg;
            if lit {
                c.fill_round(rf, radius, if open == Some(i) { palette.pressed } else { palette.hover });
                ink = palette.hot_fg;
            }
            if keyboard == Some(i) {
                c.stroke_round(rf, radius, c.px(1.0), palette.accent);
            }
            c.text(chrome::rect_f(r.left as f32, r.top as f32, r.right as f32, r.bottom as f32), label, Font::Ui, TEXT_DIP, ink);
        }

        // Buttons.
        let bw = s(BUTTON_W_DIP);
        let buttons = [
            (Button::Minimize, glyph::MINIMIZE),
            (Button::Maximize, if zoomed { glyph::RESTORE } else { glyph::MAXIMIZE }),
            (Button::Close, glyph::CLOSE),
        ];
        for (k, (b, g)) in buttons.iter().rev().enumerate() {
            let right = w - bw * k as f32;
            let r = chrome::rect_f(right - bw, 0.0, right, h - 1.0);
            let is_hot = hot == Hot::Button(*b);
            let is_pressed = pressed == Some(*b);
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

        // The title, centered in the window if it fits between the menus and the buttons.
        let left = items.last().map_or(s(ICON_AREA_DIP), |r| r.right as f32) + c.px(12.0);
        let right = w - bw * 3.0 - c.px(12.0);
        if right > left {
            let tw = chrome::text_width(&title, Font::Ui, TEXT_DIP, dpi);
            let centered = (w - tw) / 2.0;
            let x = if centered >= left && centered + tw <= right { centered } else { left };
            c.text_leading(chrome::rect_f(x, 0.0, right, h), &title, Font::Ui, TEXT_DIP, fg);
        }
    });
    unsafe {
        if painted != chrome::Painted::Yes {
            let brush = CreateSolidBrush(crate::darkmode::colorref(palette.bg));
            FillRect(hdc, &rc, brush);
            let _ = DeleteObject(brush.into());
            if painted == chrome::Painted::Retry {
                invalidate(tb);
            }
        }
        if !icon.is_invalid() {
            let size = s(ICON_DIP) as i32;
            let x = (s(ICON_AREA_DIP) as i32 - size) / 2;
            let y = (rc.bottom - size) / 2;
            let _ = DrawIconEx(hdc, x, y, icon, size, size, 0, None, DI_NORMAL);
        }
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
                let Some((Some(i), count)) = with_state(hwnd, |t: &mut TitleBar| (t.keyboard, t.menus.len())) else {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                };
                let vk = VIRTUAL_KEY(wparam.0 as u16);
                match vk {
                    VK_LEFT | VK_RIGHT if count > 0 => {
                        let j = if vk == VK_LEFT { (i + count - 1) % count } else { (i + 1) % count };
                        with_state(hwnd, |t: &mut TitleBar| t.keyboard = Some(j));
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
            WM_KILLFOCUS => {
                if with_state(hwnd, |t: &mut TitleBar| t.keyboard.take().is_some()) == Some(true) {
                    invalidate(hwnd);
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
