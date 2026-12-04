//! Small helpers: colors, rectangles, logging, message parameters, window state.

use std::cell::RefCell;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub fn color(hex: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 255) as f32 / 255.0,
        g: ((hex >> 8) & 255) as f32 / 255.0,
        b: (hex & 255) as f32 / 255.0,
        a: 1.0,
    }
}

pub fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

/// Appends a line to the file named by `LIGHTWRITE_LOG`.
pub fn log(s: &str) {
    if let Ok(path) = std::env::var("LIGHTWRITE_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{s}");
        }
    }
}

/// The program's icon (resource 1, linked in by build.rs), or none.
pub fn app_icon() -> HICON {
    unsafe {
        let Ok(module) = windows::Win32::System::LibraryLoader::GetModuleHandleW(None) else { return HICON::default() };
        LoadIconW(Some(module.into()), windows::core::PCWSTR(std::ptr::without_provenance(1))).unwrap_or_default()
    }
}

pub fn env_flag(name: &str) -> bool {
    std::env::var(name).map(|v| !v.is_empty() && v != "0").unwrap_or(false)
}

pub fn lo(l: isize) -> i32 {
    (l & 0xFFFF) as i16 as i32
}

pub fn hi(l: isize) -> i32 {
    ((l >> 16) & 0xFFFF) as i16 as i32
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Stores `state` in the window (freed by [`take_state`] on `WM_NCDESTROY`).
pub fn set_state<T>(hwnd: HWND, state: T) {
    let p = Box::into_raw(Box::new(RefCell::new(state)));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, p as isize);
    }
}

/// Runs `f` with the window's state; `None` if it has none or it is already borrowed (a message
/// sent while an outer handler holds it).
pub fn with_state<T, R>(hwnd: HWND, f: impl FnOnce(&mut T) -> R) -> Option<R> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<T>;
    if p.is_null() {
        return None;
    }
    // SAFETY: set by `set_state::<T>` for this window class and freed only on WM_NCDESTROY.
    let cell = unsafe { &*p };
    let mut guard = cell.try_borrow_mut().ok()?;
    Some(f(&mut guard))
}

/// Frees the window's state.
pub fn take_state<T>(hwnd: HWND) -> Option<T> {
    let p = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut RefCell<T>;
    if p.is_null() {
        return None;
    }
    // SAFETY: made by `Box::into_raw` in `set_state::<T>`; the pointer is cleared above, so no new
    // borrow can start. A borrow still running (the window was destroyed by a message sent while a
    // handler held the state) keeps the state alive: it is leaked rather than freed under it.
    if unsafe { &*p }.try_borrow_mut().is_err() {
        log("window state destroyed while in use; leaked");
        return None;
    }
    Some(unsafe { Box::from_raw(p) }.into_inner())
}
