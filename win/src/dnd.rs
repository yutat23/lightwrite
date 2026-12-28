//! Drag and drop in the editor (OLE), as on the Mac: drag the selected text to move it (Ctrl:
//! copy) within the document, to another window or to another program; drop text from other
//! programs; drop files to open them. A drop caret shows where the text will go.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::ops::Range;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use lightwrite_core::model::{EditKind, Selection, TextEdit};
use lightwrite_editor::commands::ClipboardKind;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Input::KeyboardAndMouse::{DragDetect, GetKeyState, SetFocus, VK_LBUTTON, VK_MENU};
use windows::Win32::UI::Shell::{DragQueryFileW, SHCreateDataObject, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GA_ROOT};

use crate::util::with_state;
// Called from OLE rather than a window message: `with_view` sends the title, status bar and scroll bar updates.
use crate::view::{with_view, View};

/// The drag this program started, while `DoDragDrop` runs.
struct Drag {
    source: HWND,
    ranges: Vec<Range<usize>>,
    /// The dragged text, whole (CF_UNICODETEXT ends at a NUL).
    text: String,
    generation: u64,
    /// The drop moved the text within the source document itself (nothing left to delete).
    moved_inside: bool,
}

thread_local! {
    static DRAG: RefCell<Option<Drag>> = const { RefCell::new(None) };
}

/// Lets the editor window `hwnd` take drops. Needs `OleInitialize` on this thread.
pub fn register(hwnd: HWND) {
    unsafe {
        let _ = RegisterDragDrop(hwnd, &target(hwnd));
    }
}

/// A drop target of the editor window `hwnd`, for the self-test to drop into.
pub(crate) fn target(hwnd: HWND) -> IDropTarget {
    DropTarget { hwnd, what: Cell::new(What::None) }.into()
}

pub fn revoke(hwnd: HWND) {
    unsafe {
        let _ = RevokeDragDrop(hwnd);
    }
}

fn format(cf: CLIPBOARD_FORMAT) -> FORMATETC {
    FORMATETC { cfFormat: cf.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

// MARK: Source

/// A press on the selection: if the pointer then moves past the drag threshold, drags the selected
/// text and returns `true`. A press released in place puts the caret there (also `true`).
/// `false`: not on the selection, the click goes on as usual.
pub fn press(hwnd: HWND, px: i32, py: i32, flags: usize) -> bool {
    if with_state(hwnd, |v: &mut View| v.on_selection(px, py, flags)) != Some(true) {
        return false;
    }
    let mut pt = POINT { x: px, y: py };
    // `DragDetect` waits for the button to come up: only ask while it is down (the logical
    // state, so swapped buttons work).
    let dragging = unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt);
        GetKeyState(VK_LBUTTON.0 as i32) < 0 && DragDetect(hwnd, pt).as_bool()
    };
    if !dragging {
        with_state(hwnd, |v: &mut View| {
            v.mouse_down(px, py, flags, 1);
            v.mouse_up();
        });
        return true;
    }
    let Some((text, ranges, generation)) = with_state(hwnd, |v: &mut View| {
        let ranges: Vec<Range<usize>> = v.model.selections().iter().filter(|s| !s.is_empty()).map(|s| s.range()).collect();
        (v.copy_payload().text, ranges, v.model.generation())
    }) else {
        return true;
    };
    let Some(data) = data_object(&text) else { return true };
    let source: IDropSource = DropSource.into();
    // Another program reads the text only up to a NUL: moving it there would lose the rest.
    let allowed = if crate::view::is_read_only(hwnd) || text.contains('\0') { DROPEFFECT_COPY } else { DROPEFFECT_COPY | DROPEFFECT_MOVE };
    DRAG.with(|d| *d.borrow_mut() = Some(Drag { source: hwnd, ranges, text, generation, moved_inside: false }));
    let mut effect = DROPEFFECT_NONE;
    let hr = unsafe { DoDragDrop(&data, &source, allowed, &mut effect) };
    let drag = DRAG.with(|d| d.borrow_mut().take());
    if let Some(drag) = drag {
        if hr == DRAGDROP_S_DROP && effect == DROPEFFECT_MOVE && !drag.moved_inside {
            // Moved somewhere else: take the text out, unless the document changed meanwhile.
            with_state(hwnd, |v: &mut View| {
                if v.model.generation() == drag.generation && !v.loading {
                    v.delete_ranges(&drag.ranges);
                }
            });
        }
    }
    true
}

/// A data object holding `text` as CF_UNICODETEXT (CRLF line breaks).
pub(crate) fn data_object(text: &str) -> Option<IDataObject> {
    let units: Vec<u16> = text.replace('\n', "\r\n").encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let data: IDataObject = SHCreateDataObject(None, None, None::<&IDataObject>).ok()?;
        let mem = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2).ok()?;
        let p = GlobalLock(mem) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return None;
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), p, units.len());
        let _ = GlobalUnlock(mem);
        let medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: mem },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        };
        // The data object owns the memory once this succeeds.
        if data.SetData(&format(CF_UNICODETEXT), &medium, true).is_err() {
            let _ = GlobalFree(Some(mem));
            return None;
        }
        Some(data)
    }
}

#[implement(IDropSource)]
struct DropSource;

impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

// MARK: Target

#[derive(Clone, Copy, PartialEq, Eq)]
enum What {
    None,
    Files,
    Text,
}

#[implement(IDropTarget)]
struct DropTarget {
    hwnd: HWND,
    what: Cell<What>,
}

impl DropTarget {
    /// The effect for the keys and what the source allows.
    fn effect(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, allowed: DROPEFFECT) -> DROPEFFECT {
        let (px, py) = self.client_point(pt);
        // Text is not dropped on the scroll bars' lanes (no place in the text is there).
        let (loading, on_lane) =
            with_state(self.hwnd, |v: &mut View| (v.loading || v.extra.read_only, v.on_scroll_lane(px, py))).unwrap_or((true, false));
        let pick = |e: DROPEFFECT| if allowed.0 & e.0 != 0 { e } else { DROPEFFECT_NONE };
        match self.what.get() {
            What::None => DROPEFFECT_NONE,
            What::Files => pick(DROPEFFECT_COPY),
            What::Text if loading || on_lane => DROPEFFECT_NONE,
            What::Text => {
                let copy = keys.0 & MK_CONTROL.0 != 0;
                if !copy && allowed.0 & DROPEFFECT_MOVE.0 != 0 {
                    DROPEFFECT_MOVE
                } else {
                    pick(DROPEFFECT_COPY)
                }
            }
        }
    }

    fn client_point(&self, pt: &POINTL) -> (i32, i32) {
        let mut p = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut p);
        }
        (p.x, p.y)
    }

    fn track(&self, pt: &POINTL) {
        if self.what.get() != What::Text {
            return;
        }
        let (px, py) = self.client_point(pt);
        with_view(self.hwnd, |v: &mut View| {
            if v.extra.read_only || v.on_scroll_lane(px, py) {
                v.end_drop();
            } else {
                v.track_drop(px, py);
            }
        });
    }
}

fn has(data: &IDataObject, cf: CLIPBOARD_FORMAT) -> bool {
    unsafe { data.QueryGetData(&format(cf)) == S_OK }
}

/// The text of a data object (CF_UNICODETEXT), with LF line breaks.
fn read_text(data: &IDataObject) -> Option<String> {
    unsafe {
        let mut medium = data.GetData(&format(CF_UNICODETEXT)).ok()?;
        let mem = medium.u.hGlobal;
        let p = GlobalLock(mem) as *const u16;
        let text = if p.is_null() {
            None
        } else {
            let max = GlobalSize(mem) / 2;
            let s = std::slice::from_raw_parts(p, max);
            let n = s.iter().position(|&u| u == 0).unwrap_or(max);
            let t = String::from_utf16_lossy(&s[..n]);
            let _ = GlobalUnlock(mem);
            Some(t)
        };
        ReleaseStgMedium(&mut medium);
        text.map(|t| t.replace("\r\n", "\n").replace('\r', "\n"))
    }
}

/// The paths of a data object's CF_HDROP.
fn read_files(data: &IDataObject) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    unsafe {
        let Ok(mut medium) = data.GetData(&format(CF_HDROP)) else { return paths };
        let hdrop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            let mut buf = vec![0u16; len as usize + 1];
            let got = DragQueryFileW(hdrop, i, Some(&mut buf));
            if got > 0 {
                paths.push(PathBuf::from(OsString::from_wide(&buf[..got as usize])));
            }
        }
        ReleaseStgMedium(&mut medium);
    }
    paths
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let what = match data.ok() {
            Ok(d) if has(d, CF_HDROP) => What::Files,
            Ok(d) if has(d, CF_UNICODETEXT) => What::Text,
            _ => What::None,
        };
        self.what.set(what);
        self.track(pt);
        unsafe { *effect = self.effect(keys, pt, *effect) };
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.track(pt);
        unsafe { *effect = self.effect(keys, pt, *effect) };
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.what.set(What::None);
        with_view(self.hwnd, |v: &mut View| v.end_drop());
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let chosen = self.effect(keys, pt, unsafe { *effect });
        let what = self.what.replace(What::None);
        with_view(self.hwnd, |v: &mut View| v.end_drop());
        unsafe { *effect = DROPEFFECT_NONE };
        if chosen == DROPEFFECT_NONE {
            return Ok(());
        }
        let data = data.ok()?;
        match what {
            What::None => {}
            What::Files => {
                let frame = unsafe { GetAncestor(self.hwnd, GA_ROOT) };
                for p in read_files(data).into_iter().filter(|p| p.is_file()) {
                    let _ = crate::file::open_path_in_app(Some(frame), p);
                }
                unsafe { *effect = DROPEFFECT_COPY };
            }
            What::Text => {
                let hwnd = self.hwnd;
                // A composition is committed first: it would otherwise land on the dropped text.
                if crate::ime::has_comp(hwnd) {
                    crate::ime::complete_composition(hwnd);
                }
                // Text dragged from this program is used whole (the data object's ends at a NUL).
                let own = DRAG.with(|d| d.borrow().as_ref().map(|d| (d.source, d.ranges.clone(), d.text.clone(), d.generation)));
                let Some(text) = own.as_ref().map(|o| o.2.clone()).or_else(|| read_text(data)) else { return Ok(()) };
                let (px, py) = self.client_point(pt);
                // A move within the document this drag came from is one edit.
                let inside = own.filter(|o| o.0 == hwnd).map(|o| (o.1, o.3));
                let done = with_view(hwnd, |v: &mut View| match &inside {
                    Some((ranges, generation)) if chosen == DROPEFFECT_MOVE => v.move_ranges(ranges, *generation, &text, px, py),
                    _ => v.insert_drop(&text, px, py),
                });
                if done == Some(true) {
                    if inside.is_some() && chosen == DROPEFFECT_MOVE {
                        DRAG.with(|d| d.borrow_mut().as_mut().map(|d| d.moved_inside = true));
                    }
                    unsafe { *effect = chosen };
                    unsafe {
                        let _ = SetFocus(Some(hwnd));
                    }
                }
            }
        }
        Ok(())
    }
}

// MARK: The editor's side

impl View {
    /// Whether a plain press at the point is on the (non-rectangular) selection.
    pub(crate) fn on_selection(&mut self, px: i32, py: i32, flags: usize) -> bool {
        use windows::Win32::System::SystemServices::MK_SHIFT;
        let alt = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
        if flags & (MK_SHIFT.0 | MK_CONTROL.0) as usize != 0 || alt || self.rect.is_some() || self.loading {
            return false;
        }
        let s = self.scale();
        let (x, y) = (px as f32 / s, py as f32 / s);
        if x < self.gutter_width() || x >= self.text_right() || y < self.top_inset() {
            return false;
        }
        let off = self.hit(px, py);
        self.model.selections().iter().any(|s| !s.is_empty() && s.range().start <= off && off <= s.range().end)
    }

    /// The drop caret follows the pointer; near the top or bottom the text scrolls.
    pub(crate) fn track_drop(&mut self, px: i32, py: i32) {
        let off = self.hit(px, py);
        if self.drop_caret != Some(off) {
            self.drop_caret = Some(off);
            self.invalidate();
        }
        let y = py as f32 / self.scale();
        let lh = self.m().line_height;
        let (_, h) = self.client_size();
        if y < self.top_inset() + lh / 2.0 {
            self.scroll_by_rows(-1.0);
        } else if y > h - lh / 2.0 {
            self.scroll_by_rows(1.0);
        }
    }

    pub(crate) fn end_drop(&mut self) {
        if self.drop_caret.take().is_some() {
            self.invalidate();
        }
    }

    /// Inserts dropped text at the point and selects it.
    pub(crate) fn insert_drop(&mut self, text: &str, px: i32, py: i32) -> bool {
        if self.loading || self.extra.read_only {
            return false;
        }
        let off = self.hit(px, py);
        self.set_selections(vec![Selection::caret(off)]);
        self.paste_payload(text, ClipboardKind::Normal);
        let head = self.head();
        self.set_selections(vec![Selection::new(off, head)]);
        self.scroll_to_caret();
        true
    }

    /// Moves the text of `ranges` (joined as `text`) to the point, as one undoable edit. A drop on
    /// the dragged text itself does nothing (`false`).
    pub(crate) fn move_ranges(&mut self, ranges: &[Range<usize>], generation: u64, text: &str, px: i32, py: i32) -> bool {
        let off = self.hit(px, py);
        // The ranges are those of the text when the drag began: not if it has changed since.
        if self.loading || self.extra.read_only || self.model.generation() != generation || ranges.iter().any(|r| r.start <= off && off <= r.end) {
            return false;
        }
        let mut edits: Vec<TextEdit> = ranges.iter().map(|r| TextEdit::new(r.clone(), "")).collect();
        edits.push(TextEdit::new(off..off, text));
        edits.sort_by_key(|e| e.range.start);
        let removed_before: usize = ranges.iter().filter(|r| r.end <= off).map(|r| r.len()).sum();
        let start = off - removed_before;
        let sel = Selection::new(start, start + text.len());
        self.model.break_undo_coalescing();
        let Ok(r) = self.model.try_apply(&edits, EditKind::Other, Some(vec![sel])) else { return false };
        self.after_apply(r);
        self.scroll_to_caret();
        true
    }

    /// Takes out the text a drag moved to another place.
    pub(crate) fn delete_ranges(&mut self, ranges: &[Range<usize>]) {
        if self.extra.read_only { return; }
        let mut ranges = ranges.to_vec();
        ranges.sort_by_key(|r| r.start);
        let Some(first) = ranges.first().map(|r| r.start) else { return };
        let edits: Vec<TextEdit> = ranges.into_iter().map(|r| TextEdit::new(r, "")).collect();
        self.model.break_undo_coalescing();
        if let Ok(r) = self.model.try_apply(&edits, EditKind::Other, Some(vec![Selection::caret(first)])) {
            self.after_apply(r);
            self.scroll_to_caret();
        }
    }
}
