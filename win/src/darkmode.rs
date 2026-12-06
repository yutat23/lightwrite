//! Dark mode for the Win32 standard parts: popup menus, the menu bar, scroll bars, buttons, check
//! boxes, edits, combo boxes and list views.
//!
//! Windows has no public API for this. The undocumented uxtheme exports that Explorer, Notepad++
//! and PowerToys use are resolved here, and only here, on builds where their meaning is known
//! (ordinal 135 is `AllowDarkModeForApp(bool)` on 1809 and `SetPreferredAppMode` from 1903). If
//! they cannot be resolved, or high contrast is on, every part keeps the standard look: [`active`]
//! is then `false` and the helpers do nothing.
//!
//! What the themes cannot do is drawn here: the text of check boxes and radio buttons (themed
//! buttons ignore `WM_CTLCOLORBTN`'s text color) and the menu bar (`WM_UAHDRAWMENU*`).

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::size_of;

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::settings::ThemeColors;

/// Windows 10 1809, the first build with dark mode for Win32 parts.
const BUILD_1809: u32 = 17763;
/// Windows 10 1903: ordinal 135 became `SetPreferredAppMode`.
const BUILD_1903: u32 = 18362;

/// `PreferredAppMode` values (1903 and later).
const APP_MODE_FORCE_DARK: i32 = 2;
const APP_MODE_FORCE_LIGHT: i32 = 3;

#[derive(Clone, Copy)]
enum AppMode {
    /// 1809: `bool AllowDarkModeForApp(bool)`.
    AllowForApp(unsafe extern "system" fn(bool) -> bool),
    /// 1903 and later: `PreferredAppMode SetPreferredAppMode(PreferredAppMode)` (an `int` enum).
    SetPreferred(unsafe extern "system" fn(i32) -> i32),
}

#[derive(Clone, Copy)]
struct Api {
    /// Ordinal 133 `bool AllowDarkModeForWindow(HWND, bool)` (C++ `bool`, one byte).
    allow_dark_for_window: unsafe extern "system" fn(HWND, bool) -> bool,
    /// Ordinal 135, whose type depends on the build.
    app_mode: AppMode,
    /// Ordinal 104 `RefreshImmersiveColorPolicyState()`.
    refresh_policy: unsafe extern "system" fn(),
    /// Ordinal 136 `FlushMenuThemes()`.
    flush_menu_themes: unsafe extern "system" fn(),
}

/// Colors of the parts drawn here (menu bar), from the editor theme.
#[derive(Clone, Copy)]
pub struct ChromeColors {
    pub bg: COLORREF,
    pub fg: COLORREF,
    pub muted: COLORREF,
    pub hot: COLORREF,
}

thread_local! {
    static API: Cell<Option<Option<Api>>> = const { Cell::new(None) };
    /// The app's appearance (the editor theme is dark).
    static DARK: Cell<bool> = const { Cell::new(false) };
    static HIGH_CONTRAST: Cell<bool> = const { Cell::new(false) };
    static CHROME: Cell<ChromeColors> = const {
        Cell::new(ChromeColors {
            bg: COLORREF(0x1F1F1F),
            fg: COLORREF(0xE6E6E6),
            muted: COLORREF(0x8A8A8A),
            hot: COLORREF(0x3A3A3A),
        })
    };
}

fn api() -> Option<Api> {
    API.with(|a| {
        if let Some(v) = a.get() {
            return v;
        }
        let v = unsafe { resolve() };
        a.set(Some(v));
        v
    })
}

/// The Windows build number (`RtlGetNtVersionNumbers`, which is not subject to the manifest's
/// version lie).
unsafe fn build_number() -> Option<u32> {
    let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
    let f = GetProcAddress(ntdll, s!("RtlGetNtVersionNumbers"))?;
    let f = std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn(*mut u32, *mut u32, *mut u32)>(f);
    let (mut major, mut minor, mut build) = (0u32, 0u32, 0u32);
    f(&mut major, &mut minor, &mut build);
    Some(build & 0x0FFF_FFFF)
}

unsafe fn resolve() -> Option<Api> {
    let build = build_number()?;
    if build < BUILD_1809 {
        return None;
    }
    let ux = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
    let ordinal = |n: usize| GetProcAddress(ux, PCSTR(n as *const u8));
    let allow = ordinal(133)?;
    let mode = ordinal(135)?;
    let refresh = ordinal(104)?;
    let flush = ordinal(136)?;
    type Proc = unsafe extern "system" fn() -> isize;
    Some(Api {
        allow_dark_for_window: std::mem::transmute::<Proc, unsafe extern "system" fn(HWND, bool) -> bool>(allow),
        app_mode: if build >= BUILD_1903 {
            AppMode::SetPreferred(std::mem::transmute::<Proc, unsafe extern "system" fn(i32) -> i32>(mode))
        } else {
            AppMode::AllowForApp(std::mem::transmute::<Proc, unsafe extern "system" fn(bool) -> bool>(mode))
        },
        refresh_policy: std::mem::transmute::<Proc, unsafe extern "system" fn()>(refresh),
        flush_menu_themes: std::mem::transmute::<Proc, unsafe extern "system" fn()>(flush),
    })
}

fn query_high_contrast() -> bool {
    let mut hc = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some(&mut hc as *mut _ as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
            && hc.dwFlags.contains(HCF_HIGHCONTRASTON)
    }
}

/// Whether dark mode can be used at all on this system (the exports were found).
pub fn supported() -> bool {
    api().is_some()
}

/// Whether the standard parts are drawn dark now.
pub fn active() -> bool {
    DARK.with(|d| d.get()) && !HIGH_CONTRAST.with(|h| h.get()) && supported()
}

/// Whether high contrast is on (as last read).
pub fn high_contrast() -> bool {
    HIGH_CONTRAST.with(|h| h.get())
}

/// Re-reads the high contrast setting. Returns `true` if it changed.
pub fn refresh_high_contrast() -> bool {
    let hc = query_high_contrast();
    HIGH_CONTRAST.with(|h| h.replace(hc) != hc)
}

/// Sets the app's appearance: popup menus and the parts themed afterwards follow it. Call it before
/// re-theming the windows.
pub fn set_app_dark(dark: bool) {
    DARK.with(|d| d.set(dark));
    HIGH_CONTRAST.with(|h| h.set(query_high_contrast()));
    let Some(api) = api() else { return };
    let on = active();
    unsafe {
        match api.app_mode {
            AppMode::SetPreferred(f) => {
                let _ = f(if on { APP_MODE_FORCE_DARK } else { APP_MODE_FORCE_LIGHT });
            }
            AppMode::AllowForApp(f) => {
                let _ = f(on);
            }
        }
        (api.refresh_policy)();
        (api.flush_menu_themes)();
    }
}

/// Takes the colors of the parts drawn here from the editor theme.
pub fn set_chrome_colors(colors: &ThemeColors) {
    let c = |v: D2D1_COLOR_F| colorref(v);
    CHROME.with(|ch| {
        ch.set(ChromeColors {
            bg: c(colors.gutter_bg),
            fg: c(colors.fg),
            muted: c(colors.gutter_fg),
            hot: c(colors.current_line),
        })
    });
}

pub fn chrome_colors() -> ChromeColors {
    CHROME.with(|c| c.get())
}

pub fn colorref(c: D2D1_COLOR_F) -> COLORREF {
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(ch(c.r) | (ch(c.g) << 8) | (ch(c.b) << 16))
}

/// Lets a top-level window (and the scroll bars and menus it owns) be dark. The title bar is
/// separate: `settings::apply_titlebar_dark_mode`.
pub fn apply_window(hwnd: HWND) {
    if let Some(api) = api() {
        unsafe {
            let _ = (api.allow_dark_for_window)(hwnd, active());
        }
    }
}

/// What a control is, which decides the theme it gets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    /// Push buttons, check boxes, radio buttons.
    Button,
    Edit,
    ComboBox,
    ListView,
    /// A list view's header.
    Header,
    /// A window with `WS_VSCROLL` / `WS_HSCROLL` (the editor), a list box, a tree.
    Scrolling,
    /// Up-down (spin) controls.
    Spin,
}

/// Themes one control for the current appearance. In light mode (or without support) it gets the
/// standard theme back.
pub fn apply_control(hwnd: HWND, part: Part) {
    let on = active();
    let name: Option<PCWSTR> = match (on, part) {
        (true, Part::Button | Part::Scrolling | Part::ListView | Part::Spin) => Some(w!("DarkMode_Explorer")),
        (true, Part::Edit | Part::ComboBox) => Some(w!("DarkMode_CFD")),
        (true, Part::Header) => Some(w!("DarkMode_ItemsView")),
        (false, Part::ListView) => Some(w!("Explorer")),
        (false, _) => None,
    };
    unsafe {
        if let Some(api) = api() {
            let _ = (api.allow_dark_for_window)(hwnd, on);
        }
        let _ = SetWindowTheme(hwnd, name.unwrap_or(PCWSTR::null()), PCWSTR::null());
        if part == Part::ComboBox {
            // The drop-down list's scroll bar.
            let mut info = COMBOBOXINFO { cbSize: size_of::<COMBOBOXINFO>() as u32, ..Default::default() };
            if GetComboBoxInfo(hwnd, &mut info).is_ok() && !info.hwndList.is_invalid() {
                if let Some(api) = api() {
                    let _ = (api.allow_dark_for_window)(info.hwndList, on);
                }
                let list = if on { w!("DarkMode_Explorer") } else { PCWSTR::null() };
                let _ = SetWindowTheme(info.hwndList, list, PCWSTR::null());
            }
        }
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

// MARK: Check boxes and radio buttons

const BS_TYPEMASK: u32 = 0x0F;

/// Draws a check box or radio button in dark mode, from its parent's `WM_NOTIFY`
/// (`NM_CUSTOMDRAW`). The theme draws the box; the text gets the color and background that the
/// parent's `WM_CTLCOLORBTN` gives (the parent is asked again here, so call this with no window
/// state borrowed). Returns `None` for anything it does not draw: the caller goes on as before.
///
/// # Safety
/// `nmcd` must be the `NMCUSTOMDRAW` of an `NM_CUSTOMDRAW` notification.
pub unsafe fn custom_draw_button(nmcd: *const NMCUSTOMDRAW) -> Option<LRESULT> {
    if !active() || nmcd.is_null() {
        return None;
    }
    let cd = &*nmcd;
    let hwnd = cd.hdr.hwndFrom;
    let mut class = [0u16; 16];
    let n = GetClassNameW(hwnd, &mut class) as usize;
    if !String::from_utf16_lossy(&class[..n]).eq_ignore_ascii_case("Button") {
        return None;
    }
    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
    let kind = style & BS_TYPEMASK;
    let is_check = matches!(kind as i32, BS_CHECKBOX | BS_AUTOCHECKBOX | BS_3STATE | BS_AUTO3STATE);
    let is_radio = matches!(kind as i32, BS_RADIOBUTTON | BS_AUTORADIOBUTTON);
    if (!is_check && !is_radio) || style & BS_PUSHLIKE as u32 != 0 {
        return None;
    }
    if cd.dwDrawStage != CDDS_PREPAINT {
        return Some(LRESULT(CDRF_DODEFAULT as isize));
    }
    let hdc = cd.hdc;
    let rc = cd.rc;
    let parent = GetParent(hwnd).unwrap_or_default();

    let disabled = cd.uItemState.contains(CDIS_DISABLED) || !IsWindowEnabled(hwnd).as_bool();
    let hot = cd.uItemState.contains(CDIS_HOT);
    let pressed = cd.uItemState.contains(CDIS_SELECTED);
    let checked = SendMessageW(hwnd, BM_GETCHECK, None, None).0 as u32;
    // Normal, hot, pressed, disabled: 1..=4 unchecked, 5..=8 checked, 9..=12 mixed.
    let base = match checked {
        x if x == BST_CHECKED.0 => 4,
        x if x == BST_INDETERMINATE.0 && is_check => 8,
        _ => 0,
    };
    let state = base
        + if disabled {
            4
        } else if pressed {
            3
        } else if hot {
            2
        } else {
            1
        };
    let part = if is_radio { BP_RADIOBUTTON.0 } else { BP_CHECKBOX.0 };

    // Without the theme's box the check state could not be seen: leave the control to the system.
    let theme = OpenThemeData(Some(hwnd), w!("Button"));
    if theme.is_invalid() {
        return None;
    }
    let Ok(size) = GetThemePartSize(theme, Some(hdc), part, state, None, TS_DRAW) else {
        let _ = CloseThemeData(theme);
        return None;
    };

    // Background and text color, as the parent paints the control.
    let brush = SendMessageW(parent, WM_CTLCOLORBTN, Some(WPARAM(hdc.0 as usize)), Some(LPARAM(hwnd.0 as isize)));
    let fg = GetTextColor(hdc);
    let bg = GetBkColor(hdc);
    if brush.0 != 0 {
        FillRect(hdc, &rc, HBRUSH(brush.0 as *mut c_void));
    }

    let top = rc.top + (rc.bottom - rc.top - size.cy) / 2;
    let mut glyph = RECT { left: rc.left, top, right: rc.left + size.cx, bottom: top + size.cy };
    if DrawThemeBackground(theme, hdc, part, state, &glyph, None).is_err() {
        let mut flags = if is_radio { DFCS_BUTTONRADIO } else { DFCS_BUTTONCHECK };
        if checked == BST_CHECKED.0 {
            flags |= DFCS_CHECKED;
        }
        if disabled {
            flags |= DFCS_INACTIVE;
        }
        let _ = DrawFrameControl(hdc, &mut glyph, DFC_BUTTON, flags);
    }
    let _ = CloseThemeData(theme);
    let text_left = glyph.right + (size.cx / 3).max(3);

    // Text.
    let len = GetWindowTextLengthW(hwnd);
    let mut text = vec![0u16; len as usize + 1];
    let n = GetWindowTextW(hwnd, &mut text) as usize;
    text.truncate(n);
    let font = HFONT(SendMessageW(hwnd, WM_GETFONT, None, None).0 as *mut c_void);
    let old = if font.is_invalid() { None } else { Some(SelectObject(hdc, font.into())) };
    let ui_state = SendMessageW(hwnd, WM_QUERYUISTATE, None, None).0 as u32;
    let mut flags = DT_LEFT | DT_NOCLIP;
    if style & BS_MULTILINE as u32 != 0 {
        flags |= DT_WORDBREAK;
    } else {
        flags |= DT_SINGLELINE | DT_VCENTER;
    }
    if ui_state & UISF_HIDEACCEL != 0 {
        flags |= DT_HIDEPREFIX;
    }
    let mut text_rc = RECT { left: text_left, ..rc };
    if style & BS_MULTILINE as u32 != 0 {
        // Center the wrapped block vertically.
        let mut calc = text_rc;
        DrawTextW(hdc, &mut text.clone(), &mut calc, flags | DT_CALCRECT);
        let h = calc.bottom - calc.top;
        text_rc.top += ((rc.bottom - rc.top) - h).max(0) / 2;
    }
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, if disabled { blend(fg, bg) } else { fg });
    DrawTextW(hdc, &mut text.clone(), &mut text_rc, flags);

    if cd.uItemState.contains(CDIS_FOCUS) && ui_state & UISF_HIDEFOCUS == 0 {
        let mut calc = RECT { left: text_left, ..rc };
        DrawTextW(hdc, &mut text, &mut calc, flags | DT_CALCRECT);
        let h = calc.bottom - calc.top;
        let top = if style & BS_MULTILINE as u32 != 0 { text_rc.top } else { rc.top + (rc.bottom - rc.top - h) / 2 };
        let focus = RECT { left: calc.left - 1, top: top - 1, right: calc.right + 1, bottom: top + h + 1 };
        SetTextColor(hdc, fg);
        let _ = DrawFocusRect(hdc, &focus);
    }
    if let Some(old) = old {
        SelectObject(hdc, old);
    }
    Some(LRESULT(CDRF_SKIPDEFAULT as isize))
}

fn has(state: ODS_FLAGS, flag: ODS_FLAGS) -> bool {
    state.0 & flag.0 != 0
}

/// The color halfway between `a` and `b` (disabled text).
pub fn blend(a: COLORREF, b: COLORREF) -> COLORREF {
    let ch = |c: COLORREF, s: u32| (c.0 >> s) & 0xFF;
    let mix = |s: u32| ((ch(a, s) + ch(b, s)) / 2) << s;
    COLORREF(mix(0) | mix(8) | mix(16))
}

// MARK: Menu bar (`WM_UAHDRAWMENU`, `WM_UAHDRAWMENUITEM`)

const WM_UAHDRAWMENU: u32 = 0x0091;
const WM_UAHDRAWMENUITEM: u32 = 0x0092;

#[repr(C)]
struct UahMenu {
    hmenu: HMENU,
    hdc: HDC,
    flags: u32,
}

#[repr(C)]
struct UahMenuItem {
    position: i32,
    /// `UAHMENUITEMMETRICS` (a union of `SIZE[2]` and `SIZE[4]`).
    metrics: [SIZE; 4],
    /// `UAHMENUPOPUPMETRICS`.
    popup: [u32; 5],
}

#[repr(C)]
struct UahDrawMenuItem {
    dis: DRAWITEMSTRUCT,
    um: UahMenu,
    umi: UahMenuItem,
}

/// The menu bar's rectangle, in window coordinates.
unsafe fn menubar_rect(hwnd: HWND) -> Option<RECT> {
    let mut mbi = MENUBARINFO { cbSize: size_of::<MENUBARINFO>() as u32, ..Default::default() };
    GetMenuBarInfo(hwnd, OBJID_MENU, 0, &mut mbi).ok()?;
    let mut wr = RECT::default();
    GetWindowRect(hwnd, &mut wr).ok()?;
    let mut r = mbi.rcBar;
    let _ = OffsetRect(&mut r, -wr.left, -wr.top);
    Some(r)
}

/// Draws the one-pixel line Windows leaves between the menu bar and the client area.
unsafe fn paint_menubar_line(hwnd: HWND) {
    let mut client = RECT::default();
    if GetClientRect(hwnd, &mut client).is_err() {
        return;
    }
    let mut pts = [POINT { x: client.left, y: client.top }, POINT { x: client.right, y: client.bottom }];
    MapWindowPoints(Some(hwnd), None, &mut pts);
    let mut wr = RECT::default();
    if GetWindowRect(hwnd, &mut wr).is_err() {
        return;
    }
    let line = RECT {
        left: pts[0].x - wr.left,
        top: pts[0].y - wr.top - 1,
        right: pts[1].x - wr.left,
        bottom: pts[0].y - wr.top,
    };
    let hdc = GetWindowDC(Some(hwnd));
    if hdc.is_invalid() {
        return;
    }
    let brush = CreateSolidBrush(chrome_colors().bg);
    FillRect(hdc, &line, brush);
    let _ = DeleteObject(brush.into());
    ReleaseDC(Some(hwnd), hdc);
}

/// Draws the menu bar dark. Call it first in the window procedure of a window with a menu bar;
/// `Some` is the message's result.
///
/// # Safety
/// Must be called from the window procedure of `hwnd` with that message's parameters.
pub unsafe fn menubar_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if !active() {
        return None;
    }
    match msg {
        WM_UAHDRAWMENU => {
            let um = &*(lparam.0 as *const UahMenu);
            let rc = menubar_rect(hwnd)?;
            let brush = CreateSolidBrush(chrome_colors().bg);
            FillRect(um.hdc, &rc, brush);
            let _ = DeleteObject(brush.into());
            Some(LRESULT(0))
        }
        WM_UAHDRAWMENUITEM => {
            let item = &mut *(lparam.0 as *mut UahDrawMenuItem);
            let colors = chrome_colors();
            let mut buf = [0u16; 256];
            let mut info = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_STRING,
                dwTypeData: PWSTR(buf.as_mut_ptr()),
                cch: buf.len() as u32 - 1,
                ..Default::default()
            };
            GetMenuItemInfoW(item.um.hmenu, item.umi.position as u32, true, &mut info).ok()?;
            let mut text = buf[..info.cch as usize].to_vec();
            let state = item.dis.itemState;
            let hot = has(state, ODS_HOTLIGHT) || has(state, ODS_SELECTED);
            let dim = has(state, ODS_INACTIVE) || has(state, ODS_GRAYED) || has(state, ODS_DISABLED);
            let hdc = item.um.hdc;
            let rc = item.dis.rcItem;
            let brush = CreateSolidBrush(if hot { colors.hot } else { colors.bg });
            FillRect(hdc, &rc, brush);
            let _ = DeleteObject(brush.into());
            let mut flags = DT_CENTER | DT_SINGLELINE | DT_VCENTER;
            if has(state, ODS_NOACCEL) {
                flags |= DT_HIDEPREFIX;
            }
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, if dim { colors.muted } else { colors.fg });
            let mut r = rc;
            DrawTextW(hdc, &mut text, &mut r, flags);
            Some(LRESULT(0))
        }
        WM_NCPAINT | WM_NCACTIVATE => {
            let result = DefWindowProcW(hwnd, msg, wparam, lparam);
            paint_menubar_line(hwnd);
            Some(result)
        }
        _ => None,
    }
}
