//! A document's top-level window: menu, title, status bar, and the editor child window.
//! Later stages add the find bar, ruler and minimap as siblings of the editor.

use std::ffi::c_void;
use std::path::PathBuf;

use lightwrite_core::PieceTable;
use lightwrite_editor::document::DocumentState;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::{DragAcceptFiles, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::commands::{self, Command, MenuHandles};
use crate::util::{set_state, take_state, wide, with_state};
use crate::{app, file, findbar, grep, prefs, settings, statusbar, view};

const CLASS: PCWSTR = w!("LightWriteFrame");

pub struct Frame {
    pub view: HWND,
    pub findbar: HWND,
    pub statusbar: HWND,
    pub menus: MenuHandles,
}

pub fn register() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: crate::util::app_icon(),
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

/// Opens a window for `path` (loading asynchronously on a worker thread so the window appears
/// immediately) or an empty document. Returns the frame window.
pub fn open(path: Option<PathBuf>) -> Result<HWND> {
    let doc_id = app::next_doc_id();
    let hwnd = create_frame_window(doc_id, None)?;
    if let Some(p) = path {
        file::start_async_load(hwnd, p, None);
    }
    Ok(hwnd)
}

/// Opens a new untitled window pre-populated with a duplicated document's text and metadata.
pub fn open_duplicated(table: PieceTable, doc: DocumentState) -> Result<HWND> {
    let doc_id = app::next_doc_id();
    create_frame_window(doc_id, Some((table, doc)))
}

fn create_frame_window(
    doc_id: u64,
    initial: Option<(PieceTable, DocumentState)>,
) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let menus = commands::build_menu()?;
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
            Some(menus.bar),
            Some(instance.into()),
            None,
        )?;
        let view = match initial {
            Some((table, doc)) => view::create_with_doc(hwnd, doc_id, table, doc)?,
            None => view::create(hwnd, doc_id)?,
        };
        let fb = findbar::create(hwnd, view)?;
        let sb = statusbar::create(hwnd)?;
        set_state(hwnd, Frame { view, findbar: fb, statusbar: sb, menus });
        app::window_opened(doc_id, hwnd);
        DragAcceptFiles(hwnd, true);
        let colors = settings::active_colors();
        settings::apply_titlebar_dark_mode(hwnd, colors.is_dark);

        // Size in DIPs scaled to the window's monitor.
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            (1000.0 * scale) as i32,
            (720.0 * scale) as i32,
            SWP_NOMOVE | SWP_NOZORDER,
        );
        layout_children(hwnd);
        update_title(hwnd);
        update_status(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(Some(view));
        Ok(hwnd)
    }
}

pub fn view_of(hwnd: HWND) -> Option<HWND> {
    with_state(hwnd, |f: &mut Frame| f.view)
}

pub fn findbar_of(hwnd: HWND) -> Option<HWND> {
    with_state(hwnd, |f: &mut Frame| f.findbar)
}

pub fn statusbar_of(hwnd: HWND) -> Option<HWND> {
    with_state(hwnd, |f: &mut Frame| f.statusbar)
}

pub fn relayout(hwnd: HWND) {
    layout_children(hwnd);
}

pub fn on_text_changed(hwnd: HWND) {
    if let Some(fb) = findbar_of(hwnd) {
        findbar::on_text_changed(fb);
    }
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

pub fn update_status(hwnd: HWND) {
    let Some((view, sb)) = with_state(hwnd, |f: &mut Frame| (f.view, f.statusbar)) else {
        return;
    };
    if let Some((info, loading)) = view::status_info(view) {
        statusbar::set_info(sb, info, loading);
    }
}

pub fn flash_status(hwnd: HWND, msg: &str) {
    let Some(sb) = statusbar_of(hwnd) else { return };
    statusbar::flash(sb, msg);
}

pub fn apply_theme(hwnd: HWND) {
    let Some((view, fb, sb)) =
        with_state(hwnd, |f: &mut Frame| (f.view, f.findbar, f.statusbar))
    else {
        return;
    };
    let colors = settings::active_colors();
    settings::apply_titlebar_dark_mode(hwnd, colors.is_dark);
    crate::darkmode::apply_control(view, crate::darkmode::Part::Scrolling);
    // The menu bar is drawn by `darkmode::menubar_proc`: repaint it with the new colors.
    unsafe {
        let _ = DrawMenuBar(hwnd);
    }
    view::set_colors(view, colors);
    findbar::apply_theme(fb);
    statusbar::set_colors(sb, colors);
}

/// Applies changed settings: children's layout, colors, and the editor's own options.
pub fn apply_settings(hwnd: HWND) {
    layout_children(hwnd);
    apply_theme(hwnd);
    if let Some(view) = view_of(hwnd) {
        view::apply_settings(view);
        prefs::apply_view_settings(view);
    }
}

/// Attempts to close the frame after prompting if there are unsaved changes.
/// Returns `true` if the frame was destroyed, `false` if the user cancelled or saving failed.
pub fn try_close(hwnd: HWND) -> bool {
    if !file::confirm_close(hwnd) {
        return false;
    }
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    true
}

/// Closes the frame without asking about unsaved changes (used by automated self-tests/benchmarks).
pub fn force_close(hwnd: HWND) {
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

fn layout_children(hwnd: HWND) {
    let Some((view, fb, sb)) =
        with_state(hwnd, |f: &mut Frame| (f.view, f.findbar, f.statusbar))
    else {
        return;
    };
    let fb_h = findbar::height_px(fb);
    let show_sb = settings::current().show_status_bar;
    let sb_h = statusbar::height_px(hwnd, show_sb);
    unsafe {
        let mut r = RECT::default();
        let _ = GetClientRect(hwnd, &mut r);
        let w = (r.right - r.left).max(0);
        let h = (r.bottom - r.top).max(0);
        if fb_h > 0 {
            let _ = ShowWindow(fb, SW_SHOW);
            let _ = MoveWindow(fb, 0, 0, w, fb_h, true);
        } else {
            let _ = ShowWindow(fb, SW_HIDE);
        }
        let view_h = (h - fb_h - sb_h).max(0);
        let _ = MoveWindow(view, 0, fb_h, w, view_h, true);
        if show_sb && sb_h > 0 {
            let _ = ShowWindow(sb, SW_SHOW);
            let _ = MoveWindow(sb, 0, fb_h + view_h, w, sb_h, true);
        } else {
            let _ = ShowWindow(sb, SW_HIDE);
        }
    }
}

fn command(hwnd: HWND, cmd: Command) {
    match cmd {
        Command::NewWindow => {
            let _ = open(None);
        }
        Command::Open => file::open_dialog(hwnd),
        Command::Save => {
            file::save(hwnd);
        }
        Command::SaveAs => {
            file::save_as(hwnd);
        }
        Command::Revert => file::revert(hwnd),
        Command::Duplicate => file::duplicate(hwnd),
        Command::RevealInExplorer => file::reveal_in_explorer(hwnd),
        Command::Settings => prefs::open(),
        Command::ToggleLineNumbers => {
            settings::update(|s| s.show_line_numbers = !s.show_line_numbers);
        }
        Command::ToggleInvisibles => {
            settings::update(|s| s.toggle_invisibles());
        }
        Command::ToggleStatusBar => {
            settings::update(|s| s.show_status_bar = !s.show_status_bar);
        }
        Command::ToggleRuler => {
            settings::update(|s| s.show_ruler = !s.show_ruler);
        }
        Command::ToggleMinimap => {
            settings::update(|s| s.show_minimap = !s.show_minimap);
        }
        Command::Find => findbar::show_for_frame(hwnd, false),
        Command::Replace => findbar::show_for_frame(hwnd, true),
        Command::FindNext => {
            let _ = findbar::find_next_for_frame(hwnd, false);
        }
        Command::FindPrevious => {
            let _ = findbar::find_next_for_frame(hwnd, true);
        }
        Command::UseSelectionForFind => findbar::use_selection_for_frame(hwnd),
        Command::ReplaceAll => {
            let _ = findbar::replace_all_for_frame(hwnd);
        }
        Command::Grep => grep::open_for_frame(hwnd),
        Command::GoToLine => findbar::open_goto(hwnd),
        Command::Close => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        Command::Exit => {
            // Confirm each open window one by one; stop immediately if the user cancels.
            for frame_hwnd in app::open_frames() {
                if let Some(v) = view_of(frame_hwnd) {
                    if view::is_dirty(v) {
                        unsafe {
                            if IsIconic(frame_hwnd).as_bool() {
                                let _ = ShowWindow(frame_hwnd, SW_RESTORE);
                            }
                            let _ = SetForegroundWindow(frame_hwnd);
                        }
                    }
                }
                if !try_close(frame_hwnd) {
                    return;
                }
            }
            // Every editor closed: the Grep window goes too (it alone would keep the program).
            grep::shutdown();
            app::quit_if_no_windows();
        }
        _ => {
            if let Some(view) = view_of(hwnd) {
                view::command(view, cmd);
            }
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if let Some(r) = crate::darkmode::menubar_proc(hwnd, msg, wparam, lparam) {
            return r;
        }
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
            WM_INITMENUPOPUP => {
                let popup = HMENU(wparam.0 as *mut c_void);
                if let Some((menus, view)) = with_state(hwnd, |f: &mut Frame| (f.menus, f.view)) {
                    if popup == menus.file_menu || popup == menus.recent_menu || popup == menus.reopen_menu {
                        let has_path = view::path_of(view).is_some();
                        let loading = view::is_loading(view);
                        let recent = file::recent_display_entries();
                        commands::update_file_menu(&menus, has_path, loading, &recent);
                    }
                    if popup == menus.search_menu {
                        commands::update_search_menu(&menus, !findbar::shared_query().is_empty());
                    }
                    if popup == menus.view_menu
                        || popup == menus.lang_menu
                        || popup == menus.theme_menu
                    {
                        if let Some((wrap, lang)) = view::menu_state(view) {
                            commands::update_view_menu(&menus, wrap, lang.as_deref());
                        }
                    }
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as u16;
                if let Some(cmd) = Command::from_id(id) {
                    command(hwnd, cmd);
                    return LRESULT(0);
                }
                if id == commands::ID_RECENT_CLEAR {
                    file::clear_recent();
                    return LRESULT(0);
                }
                if let Some(idx) = commands::recent_index(id) {
                    file::open_recent(hwnd, idx);
                    return LRESULT(0);
                }
                if let Some(enc) = commands::reopen_encoding(id) {
                    file::reopen_with_encoding(hwnd, enc);
                    return LRESULT(0);
                }
                if let Some(lang) = commands::language_at(id) {
                    if let Some(view) = view_of(hwnd) {
                        view::with_view(view, |v| v.set_language(lang));
                    }
                    return LRESULT(0);
                }
                if let Some((name, dark)) = commands::theme_at(id) {
                    settings::update(|s| {
                        if dark {
                            s.dark_theme = name;
                        } else {
                            s.light_theme = name;
                        }
                    });
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_DROPFILES => {
                file::handle_drop_files(hwnd, HDROP(wparam.0 as *mut c_void));
                LRESULT(0)
            }
            WM_SYSCOLORCHANGE => {
                // A contrast theme changed (or was switched on or off): the system colors are new.
                crate::darkmode::refresh_high_contrast();
                app::refresh_theme_all_frames();
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_SETTINGCHANGE => {
                let contrast = crate::darkmode::refresh_high_contrast();
                if settings::refresh_system_dark() | contrast {
                    app::refresh_theme_all_frames();
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_DPICHANGED => {
                let r = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                layout_children(hwnd);
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = try_close(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                findbar::close_goto_for_frame(hwnd);
                if let Some(view) = view_of(hwnd) {
                    view::mark_closing(view);
                }
                app::window_closed(hwnd);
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
