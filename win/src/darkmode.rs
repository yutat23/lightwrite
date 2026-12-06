//! Dark mode for the Win32 standard parts: popup menus, scroll bars, buttons, check boxes, edits,
//! combo boxes and list views. (The title bar and its menus are drawn by `titlebar.rs`.)
//!
//! Windows has no public API for this. The undocumented uxtheme exports that Explorer, Notepad++
//! and PowerToys use are resolved here, and only here, on builds where their meaning is known
//! (ordinal 135 is `AllowDarkModeForApp(bool)` on 1809 and `SetPreferredAppMode` from 1903). If
//! they cannot be resolved, or high contrast is on, every part keeps the standard look: [`active`]
//! is then `false` and the helpers do nothing.
//!
//! What the themes cannot do is drawn here: the text of check boxes and radio buttons (themed
//! buttons ignore `WM_CTLCOLORBTN`'s text color).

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

thread_local! {
    static API: Cell<Option<Option<Api>>> = const { Cell::new(None) };
    /// The app's appearance (the editor theme is dark).
    static DARK: Cell<bool> = const { Cell::new(false) };
    static HIGH_CONTRAST: Cell<bool> = const { Cell::new(false) };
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

/// The Windows build number (0 if it cannot be read).
pub fn build() -> u32 {
    unsafe { build_number() }.unwrap_or(0)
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

/// The color halfway between `a` and `b` (disabled text).
pub fn blend(a: COLORREF, b: COLORREF) -> COLORREF {
    let ch = |c: COLORREF, s: u32| (c.0 >> s) & 0xFF;
    let mix = |s: u32| ((ch(a, s) + ch(b, s)) / 2) << s;
    COLORREF(mix(0) | mix(8) | mix(16))
}
