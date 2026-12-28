//! A document's top-level window: the title bar (with the menus), the find bar, the editor child
//! window and the status bar.
//!
//! The caption is LightWrite's own (`titlebar.rs`): `WM_NCCALCSIZE` gives the whole window but the
//! borders to the client area, and `WM_NCHITTEST` tells the system where the caption, its buttons
//! and the resize edge are, so dragging, snapping and snap layouts stay the system's.

use std::ffi::c_void;
use std::path::PathBuf;

use lightwrite_core::PieceTable;
use lightwrite_editor::document::DocumentState;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus, TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT};
use windows::Win32::UI::Shell::{DragAcceptFiles, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::commands::{self, Command, MenuHandles};
use crate::markdown;
use crate::util::{set_state, take_state, wide, with_state};
use crate::{app, file, findbar, grep, prefs, settings, statusbar, titlebar, view};

const CLASS: PCWSTR = w!("LightWriteFrame");

pub struct Frame {
    pub titlebar: HWND,
    pub view: HWND,
    pub reference: Option<HWND>,
    pub markdown: Option<Box<markdown::Markdown>>,
    pub findbar: HWND,
    pub statusbar: HWND,
    pub menus: MenuHandles,
    /// The title bar's height the backdrop (Mica) was extended by, if it is on.
    pub mica_top: Option<i32>,
    /// Mica may be used (the self-test turns it off to test the title bar's own buttons).
    pub mica_allowed: bool,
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
        // The menu bar is not the window's (its menus are shown by the title bar), so it is freed
        // here if the window cannot be made, and on `WM_NCDESTROY` after.
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!("LightWrite"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(instance.into()),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                let _ = DestroyMenu(menus.bar);
                return Err(e);
            }
        };
        let children = (|| -> Result<_> {
            let tb = titlebar::create(hwnd, menus.bar)?;
            let view = match initial {
                Some((table, doc)) => view::create_with_doc(hwnd, doc_id, table, doc)?,
                None => view::create(hwnd, doc_id)?,
            };
            let fb = findbar::create(hwnd, view)?;
            let sb = statusbar::create(hwnd)?;
            Ok((tb, view, fb, sb))
        })();
        let (tb, view, fb, sb) = match children {
            Ok(c) => c,
            Err(e) => {
                // Without its state the window frees nothing of the frame's: the children go with it.
                let _ = DestroyWindow(hwnd);
                let _ = DestroyMenu(menus.bar);
                return Err(e);
            }
        };
        set_state(hwnd, Frame { titlebar: tb, view, reference: None, markdown: None, findbar: fb, statusbar: sb, menus, mica_top: None, mica_allowed: true });
        app::window_opened(doc_id, hwnd);
        if !crate::util::env_flag("LIGHTWRITE_SELFTEST") && std::env::var_os("LIGHTWRITE_BENCH_FILE").is_none() {
            SetTimer(Some(hwnd), crate::workspace::TIMER, 1000, None);
        }
        DragAcceptFiles(hwnd, true);
        let colors = settings::active_colors();
        settings::apply_titlebar_dark_mode(hwnd, colors.is_dark);
        update_backdrop(hwnd, true);

        // Size in DIPs scaled to the window's monitor.
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            (1000.0 * scale) as i32,
            (720.0 * scale) as i32,
            SWP_NOMOVE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
        layout_children(hwnd);
        update_title(hwnd);
        update_status(hwnd);
        if view::menu_state(view).is_some_and(|(_, lang)| lang.as_deref() == Some("Markdown")) {
            markdown::sync(hwnd, true, false, false, false);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(markdown::focus(hwnd));
        Ok(hwnd)
    }
}

pub fn titlebar_of(hwnd: HWND) -> Option<HWND> {
    with_state(hwnd, |f: &mut Frame| f.titlebar)
}

pub fn view_of(hwnd: HWND) -> Option<HWND> {
    with_state(hwnd, |f: &mut Frame| f.view)
}

pub fn reference_of(hwnd: HWND) -> Option<HWND> {
    with_state(hwnd, |f: &mut Frame| f.reference).flatten()
}

fn toggle_reference(hwnd: HWND) {
    let Some(primary) = view_of(hwnd) else { return };
    if let Some(other) = with_state(hwnd, |f: &mut Frame| f.reference.take()).flatten() {
        unsafe {
            let _ = SetFocus(Some(primary));
            let _ = DestroyWindow(other);
        }
    } else {
        match view::create(hwnd, app::next_doc_id()) {
            Ok(other) => {
                with_state(hwnd, |f: &mut Frame| f.reference = Some(other));
                view::with_view(other, |v| v.extra.read_only = true);
                sync_reference(hwnd);
            }
            Err(e) => return crate::dialog::error(hwnd, "分割できませんでした", &e.to_string()),
        }
    }
    layout_children(hwnd);
}

/// The secondary pane shares the piece buffers but owns its selection, scroll and
/// layout. It never has a file path, a second writable model or a second undo stack.
pub fn sync_reference(hwnd: HWND) {
    let (Some(primary), Some(other)) = (view_of(hwnd), reference_of(hwnd)) else { return };
    let Some((table, doc, markers, bookmarks)) = view::with_view(primary, |v| {
        (v.model.table().clone(), v.doc.clone(), v.extra.markers.clone(), v.extra.bookmarks.clone())
    }) else { return };
    view::with_view(other, |v| {
        let old = v.model.selections().to_vec();
        v.model.reset(table);
        let clamp = |n| lightwrite_editor::find::clamp_to_char_boundary(v.model.table(), n);
        let selection = old.into_iter().map(|s| lightwrite_core::Selection::new(clamp(s.anchor), clamp(s.head))).collect();
        v.model.set_selections(selection);
        v.mouse.cancel();
        v.rect = None;
        v.doc = doc;
        v.doc.mark_saved(v.model.state_id());
        v.extra.markers = markers;
        v.extra.bookmarks = bookmarks;
        v.layout = lightwrite_editor::layout::EditorLayout::new(v.params(), v.model.table(), &v.widths);
        v.set_language(v.doc.language_name.clone());
        v.scroll_row = v.scroll_row.min(v.max_top_row());
        v.schedule_measure();
        v.scrollbars_changed = true;
        v.invalidate();
    });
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
    sync_reference(hwnd);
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
    if let Some(tb) = titlebar_of(hwnd) {
        titlebar::invalidate(tb);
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
    let Some((tb, view, fb, sb)) =
        with_state(hwnd, |f: &mut Frame| (f.titlebar, f.view, f.findbar, f.statusbar))
    else {
        return;
    };
    let colors = settings::active_colors();
    settings::apply_titlebar_dark_mode(hwnd, colors.is_dark);
    titlebar::set_colors(tb, &colors);
    update_backdrop(hwnd, true);
    view::set_colors(view, colors);
    if let Some(other) = reference_of(hwnd) { view::set_colors(other, colors); }
    findbar::apply_theme(fb);
    statusbar::set_colors(sb, colors);
    markdown::theme(hwnd);
}

/// Applies changed settings: children's layout, colors, and the editor's own options.
pub fn apply_settings(hwnd: HWND) {
    layout_children(hwnd);
    apply_theme(hwnd);
    if let Some(other) = reference_of(hwnd) { view::apply_settings(other); prefs::apply_view_settings(other); }
    if let Some(view) = view_of(hwnd) {
        view::apply_settings(view);
        prefs::apply_view_settings(view);
        view::follow_composition(view);
    }
}

/// Attempts to close the frame after prompting if there are unsaved changes.
/// Returns `true` if the frame was destroyed, `false` if the user cancelled or saving failed.
pub fn try_close(hwnd: HWND) -> bool {
    if !file::confirm_close(hwnd) {
        return false;
    }
    crate::workspace::remember_closed(hwnd);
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

/// Turns Mica on behind the title bar where it can be used (`backdrop.rs`), or off. `force`: ask
/// again (the theme or high contrast changed); otherwise only a new title bar height is applied.
fn update_backdrop(hwnd: HWND, force: bool) {
    let Some((tb, top, allowed)) = with_state(hwnd, |f: &mut Frame| (f.titlebar, f.mica_top, f.mica_allowed)) else { return };
    let h = titlebar::height_px(hwnd);
    if !force && top.is_none_or(|t| t == h) {
        return;
    }
    let on = crate::backdrop::apply(hwnd, h, allowed);
    with_state(hwnd, |f: &mut Frame| f.mica_top = on.then_some(h));
    titlebar::set_mica(tb, on);
}

/// Whether the title bar is over the backdrop now; with `allow`, first allows it or not.
pub fn backdrop(hwnd: HWND, allow: Option<bool>) -> bool {
    if let Some(allow) = allow {
        with_state(hwnd, |f: &mut Frame| f.mica_allowed = allow);
        update_backdrop(hwnd, true);
        unsafe {
            let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_FRAME);
        }
    }
    mica(hwnd)
}

fn layout_children(hwnd: HWND) {
    let Some((tb, view, fb, sb)) =
        with_state(hwnd, |f: &mut Frame| (f.titlebar, f.view, f.findbar, f.statusbar))
    else {
        return;
    };
    let tb_h = titlebar::height_px(hwnd);
    update_backdrop(hwnd, false);
    let fb_h = findbar::height_px(fb);
    let show_sb = settings::current().show_status_bar;
    let sb_h = statusbar::height_px(hwnd, show_sb);
    unsafe {
        let mut r = RECT::default();
        let _ = GetClientRect(hwnd, &mut r);
        let w = (r.right - r.left).max(0);
        let h = (r.bottom - r.top).max(0);
        let _ = MoveWindow(tb, 0, 0, w, tb_h.min(h), true);
        if fb_h > 0 {
            let _ = ShowWindow(fb, SW_SHOW);
            let _ = MoveWindow(fb, 0, tb_h, w, fb_h, true);
        } else {
            let _ = ShowWindow(fb, SW_HIDE);
        }
        let view_h = (h - tb_h - fb_h - sb_h).max(0);
        let area = RECT { left: 0, top: tb_h + fb_h, right: w, bottom: tb_h + fb_h + view_h };
        let area = markdown::layout(hwnd, area).unwrap_or(area);
        let mode = markdown::mode(hwnd);
        let show_source = mode != Some(Command::MdPreview);
        let show_other = mode.is_none() || mode == Some(Command::MdEdit);
        let mut right = area.right;
        let height = (area.bottom - area.top).max(0);
        if let Some(other) = reference_of(hwnd) {
            if show_other {
                right /= 2;
                let _ = MoveWindow(other, right + 1, area.top, (area.right - right - 1).max(0), height, true);
            }
            let _ = ShowWindow(other, if show_other { SW_SHOWNA } else { SW_HIDE });
        }
        if show_source {
            let _ = MoveWindow(view, 0, area.top, right, height, true);
        }
        let _ = ShowWindow(view, if show_source { SW_SHOWNA } else { SW_HIDE });
        if show_sb && sb_h > 0 {
            let _ = ShowWindow(sb, SW_SHOW);
            let _ = MoveWindow(sb, 0, tb_h + fb_h + view_h, w, sb_h, true);
        } else {
            let _ = ShowWindow(sb, SW_HIDE);
        }
    }
}

pub(crate) fn command(hwnd: HWND, cmd: Command) {
    if markdown::command(hwnd, cmd) { return; }
    if let Some(other) = reference_of(hwnd).filter(|&o| o == unsafe { GetFocus() }) {
        match cmd {
            Command::Copy | Command::SelectAll | Command::SelectLine | Command::SelectWord => return view::command(other, cmd),
            Command::Undo | Command::Redo | Command::Paste | Command::Cut | Command::ReplaceAll
            | Command::Delete | Command::Indent | Command::Outdent | Command::ToggleComment
            | Command::DuplicateLine | Command::DeleteLine | Command::MoveLineUp | Command::MoveLineDown
            | Command::SortLines | Command::RemoveDuplicateLines | Command::TrimTrailingWhitespace
            | Command::Uppercase | Command::Lowercase | Command::Capitalize | Command::ToHalfWidth
            | Command::ToFullWidth | Command::JoinLines | Command::SortLinesDescending | Command::ReverseLines
            | Command::TabsToSpaces | Command::SpacesToTabs => {
                return flash_status(hwnd, "右側は参照用です。左側で編集してください");
            }
            _ => {}
        }
    }
    match cmd {
        Command::CheckUpdate => crate::update::check(hwnd),
        Command::AutoUpdate => crate::update::toggle(),
        Command::Split => toggle_reference(hwnd),
        Command::ReopenClosed | Command::CopyPath | Command::SaveSession | Command::RestoreSession
        | Command::Follow | Command::PauseFollow | Command::ReadOnly | Command::ToggleBookmark | Command::ClearBookmarks
        | Command::NextBookmark | Command::PreviousBookmark | Command::MarkRed | Command::MarkGreen
        | Command::MarkBlue | Command::MarkYellow | Command::MarkPurple | Command::ClearMarkers
        | Command::Filter | Command::FilterNumbered | Command::Exclude | Command::Extract | Command::Count | Command::CsvToTsv
        | Command::TsvToCsv | Command::CsvColumn | Command::PrettyJson | Command::MinifyJson
        | Command::DiffSaved | Command::DiffFile => crate::workspace::command(hwnd, cmd),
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
        // With no search text these are off, as their menu items are (the shortcuts no longer go
        // through the menus, which are not attached to the window).
        Command::FindNext | Command::FindPrevious | Command::ReplaceAll if findbar::shared_query().is_empty() => {}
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

/// The mouse is over `hit` of the non-client area: the title bar's buttons light up, and the frame
/// hears when the mouse leaves.
unsafe fn nc_hover(hwnd: HWND, hit: u32) {
    let Some(tb) = titlebar_of(hwnd) else { return };
    titlebar::nc_mouse_move(tb, hit);
    if is_caption_button(hit) {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE | TME_NONCLIENT,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        let _ = TrackMouseEvent(&mut tme);
    }
}

/// A maximized window that covers the whole monitor hides an auto-hide taskbar for good: leave
/// one pixel on its edge, where the mouse brings it up.
unsafe fn leave_room_for_autohide_taskbar(hwnd: HWND, rc: &mut RECT) {
    use windows::Win32::UI::Shell::{
        SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, ABM_GETSTATE, ABS_AUTOHIDE,
        APPBARDATA,
    };
    let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, ..Default::default() };
    if SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32 & ABS_AUTOHIDE == 0 {
        return;
    }
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(monitor, &mut mi).as_bool() {
        return;
    }
    for edge in [ABE_TOP, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT] {
        let mut abd = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            uEdge: edge,
            rc: mi.rcMonitor,
            ..Default::default()
        };
        if SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut abd) == 0 {
            continue;
        }
        match edge {
            ABE_TOP => rc.top += 1,
            ABE_BOTTOM => rc.bottom -= 1,
            ABE_LEFT => rc.left += 1,
            _ => rc.right -= 1,
        }
    }
}

fn is_caption_button(hit: u32) -> bool {
    matches!(hit, HTMINBUTTON | HTMAXBUTTON | HTCLOSE)
}

/// Where `lparam`'s screen point is in the window: the system's answer for the borders, the top
/// resize edge (which the caption covers), then the title bar's.
unsafe fn nc_hit_test(hwnd: HWND, lparam: LPARAM) -> u32 {
    let def = DefWindowProcW(hwnd, WM_NCHITTEST, WPARAM(0), lparam).0 as u32;
    if def != HTCLIENT {
        return def;
    }
    let Some(tb) = titlebar_of(hwnd) else { return def };
    let mut pt = POINT { x: crate::util::lo(lparam.0), y: crate::util::hi(lparam.0) };
    let _ = ScreenToClient(hwnd, &mut pt);
    if !IsZoomed(hwnd).as_bool() && pt.y >= 0 && pt.y < titlebar::resize_band(hwnd) {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let corner = titlebar::resize_band(hwnd) * 2;
        return if pt.x < corner {
            HTTOPLEFT
        } else if pt.x >= rc.right - corner {
            HTTOPRIGHT
        } else {
            HTTOP
        };
    }
    titlebar::hit_test(tb, pt)
}

/// Whether the title bar is over the backdrop, with the system's caption buttons (`backdrop.rs`).
fn mica(hwnd: HWND) -> bool {
    with_state(hwnd, |f: &mut Frame| f.mica_top.is_some()) == Some(true)
}

fn owns_buttons(hwnd: HWND) -> bool {
    titlebar_of(hwnd).is_some_and(titlebar::owns_buttons)
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        // Over the backdrop the caption buttons are the system's: DWM hit-tests them and shows
        // their hover (and the snap layouts) first.
        if mica(hwnd) {
            let mut r = LRESULT(0);
            if windows::Win32::Graphics::Dwm::DwmDefWindowProc(hwnd, msg, wparam, lparam, &mut r).as_bool() {
                return r;
            }
        }
        match msg {
            WM_ERASEBKGND | WM_CTLCOLORBTN | WM_CTLCOLOREDIT if markdown::mode(hwnd).is_some() => {
                let colors = settings::active_colors();
                let bg = crate::darkmode::colorref(if msg == WM_CTLCOLOREDIT { colors.bg } else { colors.gutter_bg });
                let dc = HDC(wparam.0 as *mut c_void);
                let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
                SetDCBrushColor(dc, bg);
                if msg == WM_ERASEBKGND {
                    let mut r = RECT::default();
                    let _ = GetClientRect(hwnd, &mut r);
                    FillRect(dc, &r, brush);
                    LRESULT(1)
                } else {
                    SetBkColor(dc, bg);
                    SetTextColor(dc, crate::darkmode::colorref(colors.fg));
                    LRESULT(brush.0 as isize)
                }
            }
            WM_NOTIFY if markdown::notify(hwnd, lparam) => LRESULT(0),
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE | WM_CAPTURECHANGED if markdown::drag(hwnd, msg, lparam) => LRESULT(0),
            WM_NCCALCSIZE if wparam.0 != 0 => {
                // No caption: the client area starts at the window's top (below the frame's
                // invisible border when maximized, which would otherwise be off the screen).
                let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                let top = params.rgrc[0].top;
                let r = DefWindowProcW(hwnd, msg, wparam, lparam);
                params.rgrc[0].top = top;
                if IsZoomed(hwnd).as_bool() {
                    let dpi = GetDpiForWindow(hwnd).max(96);
                    params.rgrc[0].top +=
                        GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                    leave_room_for_autohide_taskbar(hwnd, &mut params.rgrc[0]);
                }
                r
            }
            WM_NCHITTEST => {
                let hit = nc_hit_test(hwnd, lparam);
                // The caption buttons' hover follows the hit test: over the maximize button
                // Windows 11 keeps `WM_NCMOUSEMOVE` for its snap layouts. Only the mouse's own
                // hit test counts (not `WindowFromPoint` and the like for another point).
                let mut cursor = POINT::default();
                if GetCursorPos(&mut cursor).is_ok()
                    && (cursor.x, cursor.y) == (crate::util::lo(lparam.0), crate::util::hi(lparam.0))
                {
                    nc_hover(hwnd, hit);
                }
                LRESULT(hit as isize)
            }
            WM_NCMOUSEMOVE => {
                let hit = wparam.0 as u32;
                nc_hover(hwnd, hit);
                if is_caption_button(hit) && owns_buttons(hwnd) {
                    // The system would draw its own caption buttons there.
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_NCMOUSELEAVE => {
                if let Some(tb) = titlebar_of(hwnd) {
                    titlebar::nc_mouse_leave(tb);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            // The title bar's own buttons (the system's over the backdrop take the default, unless
            // maximized: see `titlebar::owns_buttons`).
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if is_caption_button(wparam.0 as u32) && owns_buttons(hwnd) => {
                if let Some(tb) = titlebar_of(hwnd) {
                    titlebar::nc_button_down(tb, wparam.0 as u32);
                }
                LRESULT(0)
            }
            WM_NCLBUTTONUP if is_caption_button(wparam.0 as u32) && owns_buttons(hwnd) => {
                if let Some(tb) = titlebar_of(hwnd) {
                    titlebar::nc_button_up(tb, wparam.0 as u32);
                }
                LRESULT(0)
            }
            WM_NCRBUTTONDOWN | WM_NCRBUTTONUP | WM_NCRBUTTONDBLCLK if is_caption_button(wparam.0 as u32) && owns_buttons(hwnd) => {
                LRESULT(0)
            }
            // A caption button is held: the frame has the mouse (see `titlebar::nc_button_down`).
            WM_MOUSEMOVE | WM_LBUTTONUP => {
                if let Some(tb) = titlebar_of(hwnd).filter(|&tb| titlebar::is_pressing(tb)) {
                    let pt = POINT { x: crate::util::lo(lparam.0), y: crate::util::hi(lparam.0) };
                    if msg == WM_MOUSEMOVE {
                        titlebar::capture_move(tb, pt);
                    } else {
                        titlebar::capture_release(tb, pt);
                    }
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CAPTURECHANGED => {
                if let Some(tb) = titlebar_of(hwnd) {
                    titlebar::capture_lost(tb);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_NCACTIVATE => {
                if let Some(tb) = titlebar_of(hwnd) {
                    titlebar::set_active(tb, wparam.0 != 0);
                }
                // -1: the system does not repaint a caption that is not there.
                DefWindowProcW(hwnd, msg, wparam, LPARAM(-1))
            }
            WM_SYSCOMMAND if (wparam.0 & 0xFFF0) as u32 == SC_KEYMENU => {
                // Alt or F10 (lparam 0), Alt+letter (the letter), Alt+Space (the system menu).
                match titlebar_of(hwnd) {
                    Some(tb) if titlebar::key_menu(tb, lparam.0 as u16) => LRESULT(0),
                    _ => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            WM_MENUSELECT => {
                titlebar::on_menu_select(wparam, lparam);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_SIZE => {
                layout_children(hwnd);
                // Maximizing or restoring can hand the buttons to or from the system: no hover is left.
                if let Some(tb) = titlebar_of(hwnd) {
                    titlebar::nc_mouse_leave(tb);
                }
                LRESULT(0)
            }
            WM_SETFOCUS => {
                if let Some(view) = markdown::focus(hwnd) {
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
                        if view::is_read_only(view) {
                            for cmd in [Command::Save, Command::SaveAs] {
                                let _ = EnableMenuItem(menus.file_menu, cmd as u32, MF_BYCOMMAND | MF_GRAYED);
                            }
                        }
                    }
                    if popup == menus.help_menu {
                        let flag = if crate::update::enabled() { MF_CHECKED } else { MF_UNCHECKED };
                        let _ = CheckMenuItem(popup, Command::AutoUpdate as u32, (MF_BYCOMMAND | flag).0);
                    }
                    if popup == menus.history_menu {
                        findbar::update_history_menu(popup);
                    }
                    if popup == menus.search_menu {
                        commands::update_search_menu(&menus, markdown::reading(hwnd) || !findbar::shared_query().is_empty());
                    }
                    if popup == menus.view_menu
                        || popup == menus.lang_menu
                        || popup == menus.theme_menu
                    {
                        if let Some((wrap, lang)) = view::menu_state(view) {
                            commands::update_view_menu(&menus, wrap, lang.as_deref());
                            markdown::update_menu(hwnd, menus.view_menu);
                            let (follow, paused) = view::with_view(view, |v| (v.extra.following, v.extra.paused)).unwrap_or_default();
                            let _ = EnableMenuItem(menus.view_menu, Command::PauseFollow as u32, MF_BYCOMMAND | if follow { MF_ENABLED } else { MF_GRAYED });
                            let _ = EnableMenuItem(menus.view_menu, Command::ReadOnly as u32, MF_BYCOMMAND | if follow { MF_GRAYED } else { MF_ENABLED });
                            for (cmd, on) in [
                                (Command::ReadOnly, view::is_read_only(view)),
                                (Command::Follow, follow),
                                (Command::PauseFollow, paused),
                                (Command::Split, reference_of(hwnd).is_some()),
                            ] {
                                let flag = if on { MF_CHECKED } else { MF_UNCHECKED };
                                let _ = CheckMenuItem(menus.view_menu, cmd as u32, (MF_BYCOMMAND | flag).0);
                            }
                        }
                    }
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == crate::workspace::TIMER => {
                crate::workspace::poll(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == markdown::TIMER => {
                markdown::timer(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == crate::workspace::PROCESS_TIMER => {
                if let Some(view) = view_of(hwnd) { crate::workspace::finish_processing(hwnd, view); }
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as u16;
                if lparam.0 != 0 && markdown::button(hwnd, id) { return LRESULT(0); }
                if findbar::choose_history(hwnd, id) { return LRESULT(0); }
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
                markdown::theme(hwnd);
                layout_children(hwnd);
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = try_close(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                markdown::detach(hwnd);
                findbar::close_goto_for_frame(hwnd);
                if let Some(view) = view_of(hwnd) {
                    view::mark_closing(view);
                }
                app::window_closed(hwnd);
                LRESULT(0)
            }
            WM_NCDESTROY => {
                if let Some(f) = take_state::<Frame>(hwnd) {
                    // The menu bar was never attached to the window, so it is not freed with it.
                    let _ = DestroyMenu(f.menus.bar);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
