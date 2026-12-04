//! A document's top-level window: menu, title, and the editor child window. Later stages add the
//! status bar, find bar, ruler and minimap as siblings of the editor.

use std::path::PathBuf;

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::commands::{self, Command};
use crate::util::{set_state, take_state, with_state, wide};
use crate::{app, view};

const CLASS: PCWSTR = w!("LightWriteFrame");

pub struct Frame {
    pub view: HWND,
}

pub fn register() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut _),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(Error::from_thread());
        }
        Ok(())
    }
}

pub fn is_frame(hwnd: HWND) -> bool {
    let mut name = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut name) } as usize;
    String::from_utf16_lossy(&name[..n]) == "LightWriteFrame"
}

/// Opens a window for `path` (or an empty document). Returns the frame window.
pub fn open(path: Option<PathBuf>) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let menu = commands::build_menu()?;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!("LightWrite"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            Some(menu),
            Some(instance.into()),
            None,
        )?;
        let view = view::create(hwnd, path)?;
        set_state(hwnd, Frame { view });
        app::window_opened();
        // Size in DIPs scaled to the window's monitor.
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let _ = SetWindowPos(hwnd, None, 0, 0, (1000.0 * scale) as i32, (720.0 * scale) as i32, SWP_NOMOVE | SWP_NOZORDER);
        update_title(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(Some(view));
        Ok(hwnd)
    }
}

pub fn view_of(hwnd: HWND) -> Option<HWND> {
    with_state(hwnd, |f: &mut Frame| f.view)
}

pub fn update_title(hwnd: HWND) {
    let Some(view) = view_of(hwnd) else { return };
    let Some((name, dirty)) = view::title_info(view) else { return };
    let title = format!("{}{} - LightWrite", if dirty { "*" } else { "" }, name);
    let w = wide(&title);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}

fn layout_children(hwnd: HWND) {
    let Some(view) = view_of(hwnd) else { return };
    unsafe {
        let mut r = RECT::default();
        let _ = GetClientRect(hwnd, &mut r);
        let _ = MoveWindow(view, 0, 0, r.right - r.left, r.bottom - r.top, true);
    }
}

fn command(hwnd: HWND, cmd: Command) {
    match cmd {
        Command::NewWindow => {
            let _ = open(None);
        }
        Command::Close => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        Command::Exit => unsafe {
            let _ = EnumThreadWindows(windows::Win32::System::Threading::GetCurrentThreadId(), Some(close_frame), LPARAM(0));
        },
        _ => {
            if let Some(view) = view_of(hwnd) {
                view::command(view, cmd);
            }
        }
    }
}

extern "system" fn close_frame(hwnd: HWND, _: LPARAM) -> BOOL {
    if is_frame(hwnd) {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    TRUE
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE => {
                layout_children(hwnd);
                LRESULT(0)
            }
            WM_SETFOCUS => {
                if let Some(view) = view_of(hwnd) {
                    let _ = SetFocus(Some(view));
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                if let Some(cmd) = Command::from_id((wparam.0 & 0xFFFF) as u16) {
                    command(hwnd, cmd);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_DPICHANGED => {
                let r = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                LRESULT(0)
            }
            WM_CLOSE => {
                // Stage 4c asks about unsaved changes here.
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                app::window_closed();
                LRESULT(0)
            }
            WM_NCDESTROY => {
                let _ = take_state::<Frame>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
