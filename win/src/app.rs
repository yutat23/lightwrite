//! The process: shared Direct2D/DirectWrite objects, the open windows, and the message loop.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use windows::core::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::commands;
use crate::render::CellRenderer;
use crate::util::log;
use crate::{frame, selftest, view};

pub struct Shared {
    pub d2d: ID2D1Factory,
    pub dw: IDWriteFactory,
    pub dw2: Option<IDWriteFactory2>,
    pub renderer: IDWriteTextRenderer,
}

thread_local! {
    static SHARED: RefCell<Option<Shared>> = const { RefCell::new(None) };
    static WINDOWS: Cell<usize> = const { Cell::new(0) };
    /// An IME composition is in progress in some editor (accelerators must not take its keys).
    static COMPOSING: Cell<bool> = const { Cell::new(false) };
    static EXIT_CODE: Cell<i32> = const { Cell::new(0) };
}

/// The shared objects (cheap COM clones).
pub fn shared() -> Shared {
    SHARED.with(|s| {
        let s = s.borrow();
        let s = s.as_ref().expect("app not started");
        Shared { d2d: s.d2d.clone(), dw: s.dw.clone(), dw2: s.dw2.clone(), renderer: s.renderer.clone() }
    })
}

pub fn set_composing(on: bool) {
    COMPOSING.with(|c| c.set(on));
}

pub fn window_opened() {
    WINDOWS.with(|w| w.set(w.get() + 1));
}

/// Quits after the last window closes.
pub fn window_closed() {
    let left = WINDOWS.with(|w| {
        w.set(w.get().saturating_sub(1));
        w.get()
    });
    if left == 0 {
        unsafe { PostQuitMessage(EXIT_CODE.with(|c| c.get())) };
    }
}

/// Exit code for the process (self-test failures).
pub fn set_exit_code(code: i32) {
    EXIT_CODE.with(|c| c.set(code));
}

pub fn run() -> i32 {
    match start() {
        Ok(code) => code,
        Err(e) => {
            log(&format!("startup failed: {e}"));
            1
        }
    }
}

fn start() -> Result<i32> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let dw2 = dw.cast::<IDWriteFactory2>().ok();
        SHARED.with(|s| *s.borrow_mut() = Some(Shared { d2d, dw, dw2, renderer: CellRenderer.into() }));
        frame::register()?;
        view::register()?;

        let paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
        if crate::util::env_flag("LIGHTWRITE_SELFTEST") {
            selftest::start()?;
        } else if let Ok(path) = std::env::var("LIGHTWRITE_BENCH_FILE") {
            selftest::start_bench(PathBuf::from(path))?;
        } else if paths.is_empty() {
            frame::open(None)?;
        } else {
            for p in paths {
                frame::open(Some(p))?;
            }
        }

        let accel = commands::build_accelerators()?;
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if translate_accelerator(accel, &msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = DestroyAcceleratorTable(accel);
        // Release the COM objects now: thread-local destructors would run during process exit,
        // after Direct2D and DirectWrite may have been unloaded.
        SHARED.with(|s| s.borrow_mut().take());
        log("exit");
        CoUninitialize();
        Ok(msg.wParam.0 as i32)
    }
}

/// Accelerators go to the top-level window of the message, except while an IME composition is in
/// progress (its keys belong to the IME) and, for text commands, when the focus is in another
/// text box than an editor (it handles Ctrl+C and the like itself).
fn translate_accelerator(accel: HACCEL, msg: &MSG) -> bool {
    if !matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN) || msg.hwnd.is_invalid() {
        return false;
    }
    if COMPOSING.with(|c| c.get()) || msg.wParam.0 as u16 == VK_PROCESSKEY.0 {
        return false;
    }
    unsafe {
        let top = GetAncestor(msg.hwnd, GA_ROOT);
        if top.is_invalid() || !frame::is_frame(top) {
            return false;
        }
        let focus = GetFocus();
        if !focus.is_invalid() && !view::is_view(focus) {
            // A text box such as the find field: let it have its own editing keys.
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let vk = msg.wParam.0 as u8;
            if ctrl && matches!(vk, b'A' | b'C' | b'V' | b'X' | b'Y' | b'Z') {
                return false;
            }
        }
        TranslateAcceleratorW(top, accel, msg) != 0
    }
}
