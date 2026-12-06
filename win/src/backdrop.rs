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
/// bar's height) into it when on. Returns whether it is on.
pub fn apply(frame: HWND, top: i32, on: bool) -> bool {
    let on = on && available();
    let kind = if on { DWMSBT_MAINWINDOW } else { DWMSBT_AUTO };
    unsafe {
        let set = DwmSetWindowAttribute(
            frame,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &kind as *const DWM_SYSTEMBACKDROP_TYPE as *const c_void,
            size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        );
        let on = on && set.is_ok();
        let margins = MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: if on { top } else { 0 }, cyBottomHeight: 0 };
        let extended = DwmExtendFrameIntoClientArea(frame, &margins).is_ok();
        on && extended
    }
}
