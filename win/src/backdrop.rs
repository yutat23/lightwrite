//! Mica behind the title bar (docs/WINDOWS-PORT.md, stage 5f), as in Windows 11's own apps: the
//! title bar's empty parts show the system backdrop (the desktop's colour, faintly), while the
//! text below keeps the theme's colours.
//!
//! The frame's client area is extended into the frame by the title bar's height, the backdrop is
//! asked for (`DWMWA_SYSTEMBACKDROP_TYPE`, Windows 11 22621 and later), and the title bar draws
//! with alpha (`chrome::paint_alpha` in a buffered paint), leaving its background clear. Without
//! it (Windows 10, early Windows 11, high contrast, or if DWM refuses) the title bar is drawn in
//! the theme's colours as before.

use std::ffi::c_void;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::Controls::MARGINS;

/// Windows 11 22H2, the first build with `DWMWA_SYSTEMBACKDROP_TYPE`.
const BUILD_22H2: u32 = 22621;

/// Whether Mica may be used now (the build, and not in high contrast).
pub fn available() -> bool {
    crate::darkmode::build() >= BUILD_22H2 && !crate::darkmode::high_contrast()
}

/// Turns the backdrop on or off for `frame`, extending the client area `top` pixels (the title
/// bar's height) into it when on. Returns whether it is on: both steps worked. If one fails, both
/// are undone, so the title bar never draws as if over the backdrop when it is not (or the other
/// way round). Off, the title bar is drawn opaque, which also covers what an extension left
/// behind would show.
pub fn apply(frame: HWND, top: i32, on: bool) -> bool {
    if crate::darkmode::build() < BUILD_22H2 {
        return false;
    }
    let on = on && available();
    let set_kind = |kind: DWM_SYSTEMBACKDROP_TYPE| unsafe {
        DwmSetWindowAttribute(
            frame,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &kind as *const DWM_SYSTEMBACKDROP_TYPE as *const c_void,
            size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        )
        .is_ok()
    };
    let extend = |top: i32| unsafe {
        let margins = MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: top, cyBottomHeight: 0 };
        DwmExtendFrameIntoClientArea(frame, &margins).is_ok()
    };
    if on && set_kind(DWMSBT_MAINWINDOW) {
        if extend(top) {
            return true;
        }
        set_kind(DWMSBT_NONE);
        return false;
    }
    set_kind(DWMSBT_NONE);
    extend(0);
    false
}
