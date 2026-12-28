//! The process: shared Direct2D/DirectWrite objects, the open windows, and the message loop.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::commands;
use crate::render::CellRenderer;
use crate::util::log;
use crate::{file, findbar, frame, grep, prefs, selftest, settings, shell, statusbar, titlebar, view};

pub struct Shared {
    pub d2d: ID2D1Factory,
    pub dw: IDWriteFactory,
    pub dw2: Option<IDWriteFactory2>,
    pub renderer: IDWriteTextRenderer,
}

static NEXT_DOC_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static SHARED: RefCell<Option<Shared>> = const { RefCell::new(None) };
    static FRAMES: RefCell<Vec<(u64, HWND)>> = const { RefCell::new(Vec::new()) };
    /// An IME composition is in progress in some editor (accelerators must not take its keys).
    static COMPOSING: Cell<bool> = const { Cell::new(false) };
    static EXIT_CODE: Cell<i32> = const { Cell::new(0) };
    static SHUTTING_DOWN: Cell<bool> = const { Cell::new(false) };
}

pub fn next_doc_id() -> u64 {
    NEXT_DOC_ID.fetch_add(1, Ordering::Relaxed)
}

/// The shared objects (cheap COM clones).
pub fn shared() -> Shared {
    SHARED.with(|s| {
        let s = s.borrow();
        let s = s.as_ref().expect("app not started");
        Shared {
            d2d: s.d2d.clone(),
            dw: s.dw.clone(),
            dw2: s.dw2.clone(),
            renderer: s.renderer.clone(),
        }
    })
}

pub fn set_composing(on: bool) {
    COMPOSING.with(|c| c.set(on));
}

pub fn window_opened(doc_id: u64, hwnd: HWND) {
    FRAMES.with(|f| f.borrow_mut().push((doc_id, hwnd)));
}

/// True once the last window has closed with no pending open requests and shutdown has begun.
pub fn is_shutting_down() -> bool {
    SHUTTING_DOWN.with(|s| s.get())
}

/// Quits after the last window closes, unless a `WM_COPYDATA` open request is still pending.
pub fn window_closed(hwnd: HWND) {
    let removed_id = FRAMES.with(|f| {
        let mut list = f.borrow_mut();
        let id = list.iter().find(|&&(_, h)| h == hwnd).map(|&(id, _)| id);
        list.retain(|&(_, h)| h != hwnd);
        id
    });
    if let Some(doc_id) = removed_id {
        grep::clear_pending_jump(doc_id);
    }
    quit_if_no_windows();
}

pub fn quit_if_no_windows() {
    let left = FRAMES.with(|f| f.borrow().len());
    // The Grep window keeps the program running by itself (it may have been opened from Explorer).
    if left == 0 && !grep::is_open() && !file::has_pending_open_requests() && !is_shutting_down() {
        SHUTTING_DOWN.with(|s| s.set(true));
        prefs::shutdown();
        grep::shutdown();
        unsafe { PostQuitMessage(EXIT_CODE.with(|c| c.get())) };
    }
}

pub fn open_frames() -> Vec<HWND> {
    FRAMES.with(|f| f.borrow().iter().map(|&(_, h)| h).collect())
}

pub fn frame_by_doc_id(doc_id: u64) -> Option<HWND> {
    FRAMES.with(|f| f.borrow().iter().find(|&&(id, _)| id == doc_id).map(|&(_, h)| h))
}

/// Settings changed: every window takes them (layout, colors, fonts).
pub fn settings_changed() {
    apply_app_appearance();
    for hwnd in open_frames() {
        frame::apply_settings(hwnd);
    }
    grep::apply_theme();
    prefs::on_settings_changed();
}

/// Makes the standard parts (menus, scroll bars, controls) follow the editor theme's appearance.
pub fn apply_app_appearance() {
    crate::darkmode::set_app_dark(settings::active_colors().is_dark);
}

pub fn refresh_theme_all_frames() {
    apply_app_appearance();
    for hwnd in open_frames() {
        frame::apply_theme(hwnd);
    }
    grep::apply_theme();
    prefs::apply_theme();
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
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        let request = match shell::parse_cli(&args) {
            Some(shell::Cli::Register { quiet }) => return Ok(shell::run_registration(true, quiet)),
            Some(shell::Cli::Unregister { quiet }) => return Ok(shell::run_registration(false, quiet)),
            Some(shell::Cli::Grep(folder)) => file::Request::Grep(file::resolve_absolute_path(&folder)),
            None => file::Request::Open(file::resolve_cli_paths(args)),
        };
        let Some(mut instance_guard) = file::acquire_single_instance_or_forward(&request) else {
            return Ok(0);
        };

        // OLE (not just COM): drag and drop needs it.
        OleInitialize(None)?;
        if crate::util::env_flag("LIGHTWRITE_SELFTEST") {
            // The checks change settings and recent files: keep them away from the user's own.
            let dir =
                std::env::temp_dir().join(format!("lw-selftest-appdata-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::create_dir_all(&dir);
            std::env::set_var("APPDATA", &dir);
        }
        settings::init();
        apply_app_appearance();
        file::init_recent();

        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let dw2 = dw.cast::<IDWriteFactory2>().ok();
        SHARED.with(|s| *s.borrow_mut() = Some(Shared { d2d, dw, dw2, renderer: CellRenderer.into() }));
        frame::register()?;
        view::register()?;
        findbar::register()?;
        statusbar::register()?;
        titlebar::register()?;
        grep::register()?;
        prefs::register()?;
        file::register_message_window()?;
        file::create_message_window(instance_guard.is_owned())?;
        prefs::start_watcher();

        if crate::util::env_flag("LIGHTWRITE_SELFTEST") {
            selftest::start()?;
        } else if let Ok(path) = std::env::var("LIGHTWRITE_BENCH_FILE") {
            selftest::start_bench(file::resolve_absolute_path(&PathBuf::from(path)))?;
        } else {
            match request {
                // 「LightWriteでGrep」 from Explorer: only the Grep window.
                file::Request::Grep(folder) => {
                    grep::open_window(Some(folder), None)?;
                }
                file::Request::Open(paths) if paths.is_empty() => {
                    frame::open(None)?;
                }
                file::Request::Open(paths) => {
                    for p in paths {
                        file::open_path_in_app(None, p)?;
                    }
                }
            }
            crate::update::start();
        }

        let accel = commands::build_accelerators()?;
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if grep::handle_dialog_message(&msg) || prefs::handle_dialog_message(&msg) {
                continue;
            }
            if translate_accelerator(accel, &msg) {
                continue;
            }
            if findbar::handle_dialog_message(&msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        SHUTTING_DOWN.with(|s| s.set(true));
        prefs::shutdown();
        grep::shutdown();
        file::destroy_message_window();
        let _ = DestroyAcceleratorTable(accel);
        // Release the COM objects now: thread-local destructors would run during process exit,
        // after Direct2D and DirectWrite may have been unloaded.
        SHARED.with(|s| s.borrow_mut().take());
        log("exit");
        OleUninitialize();
        instance_guard.release();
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
        if crate::markdown::key(top, msg) { return true; }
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
