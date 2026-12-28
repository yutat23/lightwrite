//! IMM32: the composition drawn inside the text, the candidate window position, and committing.
//! Functions outside `impl View` are called with the view state not borrowed (the IME sends
//! messages back synchronously).

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::Input::Ime::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use std::ffi::c_void;

use lightwrite_core::layout::{CellWalker, LayoutParams};
use lightwrite_core::model::EditKind;
use lightwrite_editor::layout::{EditorLayout, LineEntry, Overlay};

use crate::app;
use crate::util::{rect, with_state};
use crate::view::{utf8_len, View};

/// IME composition shown inside the caret line.
pub(crate) struct Comp {
    pub(crate) text: Vec<u16>,
    pub(crate) attrs: Vec<u8>,
    /// Cursor in UTF-16 units of `text`.
    pub(crate) cursor: usize,
    /// Line and byte in the line where the composition sits.
    pub(crate) line: usize,
    pub(crate) at: usize,
}

/// What a `WM_IME_COMPOSITION` changes in the composition.
pub(crate) enum CompUpdate {
    /// New text (`GCS_COMPSTR`): text, clause attributes, cursor. Empty text ends the composition.
    Text(Vec<u16>, Vec<u8>, usize),
    /// Only the cursor or the clause attributes changed (the text stays).
    Marks(Option<Vec<u8>>, Option<usize>),
    /// The composition ended (committed or canceled).
    End,
}

impl View {
    /// Applies a composition notification: the committed result first, then the composition.
    pub(crate) fn composition(&mut self, result: Option<Vec<u16>>, update: CompUpdate) {
        if self.extra.read_only { return; }
        if let Some(r) = result {
            self.set_comp(None);
            if !r.is_empty() {
                // A commit is its own undo step, apart from typing before and after it.
                self.model.break_undo_coalescing();
                self.type_text(&String::from_utf16_lossy(&r));
                self.model.break_undo_coalescing();
            }
        }
        match update {
            CompUpdate::Text(text, attrs, cursor) if !text.is_empty() => {
                if self.comp.is_none() {
                    self.start_composition();
                }
                let (line, at) = match &self.comp {
                    Some(c) => (c.line, c.at),
                    None => {
                        let table = self.model.table();
                        let head = self.head();
                        let line = table.line_at(head);
                        (line, head - table.line_start(line))
                    }
                };
                self.set_comp(Some(Comp { cursor: cursor.min(text.len()), text, attrs, line, at }));
            }
            CompUpdate::Text(..) | CompUpdate::End => self.set_comp(None),
            CompUpdate::Marks(attrs, cursor) => {
                if let Some(mut c) = self.comp.take() {
                    if let Some(a) = attrs {
                        c.attrs = a;
                    }
                    if let Some(k) = cursor {
                        c.cursor = k.min(c.text.len());
                    }
                    self.set_comp(Some(c));
                }
            }
        }
        self.scroll_to_caret();
        self.invalidate();
    }

    /// A composition starting over selected text deletes it first, as its own undo step (as on
    /// the Mac), so undoing the committed text leaves the deletion.
    fn start_composition(&mut self) {
        if self.model.selections().iter().any(|s| !s.is_empty()) {
            self.insert_text("", EditKind::Other);
        }
        self.model.break_undo_coalescing();
    }

    pub(crate) fn set_comp(&mut self, comp: Option<Comp>) {
        let overlay = comp.as_ref().map(|c| Overlay { line: c.line, at: c.at, bytes: String::from_utf16_lossy(&c.text).into_bytes() });
        self.layout.set_overlay(overlay, self.model.table(), &self.widths);
        self.comp = comp;
        self.scrollbars_changed = true;
    }

    /// Caret (or `unit` of the composition) in client pixels: top-left and line height.
    pub(crate) fn ime_point(&mut self, unit: Option<usize>) -> (POINT, i32) {
        let (row, x) = match (&self.comp, unit) {
            (Some(c), Some(u)) => {
                let line = c.line;
                let rel = c.at + utf8_len(&c.text[..u.min(c.text.len())]);
                let e = self.entry(line);
                let (cell, sub) = self.layout.cell_and_row(&e, rel, &self.widths);
                let start = EditorLayout::row_start(&e, sub);
                (self.layout.first_row(line) + sub, cell as f64 - start.cell as f64)
            }
            _ => self.visual_of(self.head()),
        };
        let m = self.m();
        let s = self.scale();
        let y = self.top_inset() + (row as f64 - self.scroll_row as f64) as f32 * m.line_height - self.scroll_sub;
        let x = (self.origin_x() + x * m.cell as f64) as f32;
        // A caret scrolled out of view keeps the IME windows at the nearest edge of the text.
        let (w, h) = (self.text_right(), self.client_size().1);
        let x = x.clamp(self.gutter_width(), w.max(self.gutter_width()));
        // Within the text: below the ruler, above the bottom edge.
        let top = self.ruler_height();
        let y = y.clamp(top, (h - m.line_height).max(top));
        (POINT { x: (x * s) as i32, y: (y * s) as i32 }, (m.line_height * s) as i32)
    }

    pub(crate) fn ime_rects(&mut self) -> (POINT, RECT) {
        // The candidate window goes under the target clause if there is one, else the cursor.
        let unit = self.comp.as_ref().map(|c| {
            c.attrs.iter().position(|&a| a == ATTR_TARGET_CONVERTED as u8 || a == ATTR_TARGET_NOTCONVERTED as u8).unwrap_or(c.cursor)
        });
        let (pt, lh) = self.ime_point(unit);
        (pt, RECT { left: pt.x, top: pt.y, right: pt.x + 1, bottom: pt.y + lh })
    }

    /// Composition marks on row `sub`: the target-clause background (drawn before the text) or the
    /// clause underlines (`underlines`, drawn after it).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_comp_marks(&self, rt: &ID2D1RenderTarget, brush: &ID2D1SolidColorBrush, e: &LineEntry, sub: usize, c: &Comp, x0: f64, y: f32, params: LayoutParams, underlines: bool) {
        let m = self.m();
        let lh = m.line_height;
        let walker = CellWalker::with_params(&e.bytes, params, |v| self.widths.cells(v));
        let mut k = 0;
        while k < c.text.len() {
            let a = c.attrs.get(k).copied().unwrap_or(0);
            let mut end = k + 1;
            while end < c.text.len() && c.attrs.get(end).copied().unwrap_or(0) == a {
                end += 1;
            }
            let b0 = c.at + utf8_len(&c.text[..k]);
            let b1 = c.at + utf8_len(&c.text[..end]);
            let (r0, r1) = (e.layout.row_for_byte(b0), e.layout.row_for_byte(b1.saturating_sub(1).max(b0)));
            if r0 <= sub && sub <= r1 {
                let rr = e.layout.row_range(sub);
                let start = e.layout.rows()[sub];
                let c0 = walker.cell_at_byte(b0.max(rr.start), start);
                let c1 = walker.cell_at_byte(b1.min(rr.end), start);
                let (x_a, x_b) = ((x0 + c0 as f64 * m.cell as f64) as f32, (x0 + c1 as f64 * m.cell as f64) as f32);
                let target = a == ATTR_TARGET_CONVERTED as u8 || a == ATTR_TARGET_NOTCONVERTED as u8;
                unsafe {
                    if !underlines {
                        if a == ATTR_TARGET_CONVERTED as u8 {
                            brush.SetColor(&self.colors.selection);
                            rt.FillRectangle(&rect(x_a, y + 1.0, x_b, y + lh - 1.0), brush);
                        }
                    } else {
                        brush.SetColor(&self.colors.fg);
                        let th = if target { 2.0 } else { 1.0 };
                        rt.FillRectangle(&rect(x_a + 1.0, y + lh - th - 1.0, x_b - 1.0, y + lh - 1.0), brush);
                    }
                }
            }
            k = end;
        }
    }
}


fn read_comp_string(himc: HIMC, kind: IME_COMPOSITION_STRING) -> Vec<u16> {
    unsafe {
        let bytes = ImmGetCompositionStringW(himc, kind, None, 0);
        if bytes <= 0 {
            return Vec::new();
        }
        let mut buf = vec![0u16; bytes as usize / 2];
        ImmGetCompositionStringW(himc, kind, Some(buf.as_mut_ptr() as *mut c_void), bytes as u32);
        buf
    }
}

fn read_comp_attrs(himc: HIMC) -> Vec<u8> {
    unsafe {
        let bytes = ImmGetCompositionStringW(himc, GCS_COMPATTR, None, 0);
        if bytes <= 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; bytes as usize];
        ImmGetCompositionStringW(himc, GCS_COMPATTR, Some(buf.as_mut_ptr() as *mut c_void), bytes as u32);
        buf
    }
}

pub(crate) fn update_ime_windows(hwnd: HWND) {
    let Some((pt, area)) = with_state(hwnd, |v: &mut View| v.ime_rects()) else { return };
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_invalid() {
            return;
        }
        let cf = COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: pt, rcArea: RECT::default() };
        let _ = ImmSetCompositionWindow(himc, &cf);
        let cand = CANDIDATEFORM { dwIndex: 0, dwStyle: CFS_EXCLUDE, ptCurrentPos: POINT { x: pt.x, y: area.bottom }, rcArea: area };
        let _ = ImmSetCandidateWindow(himc, &cand);
        let _ = ImmReleaseContext(hwnd, himc);
    }
}

/// Commits the composition (it arrives as a result through WM_IME_COMPOSITION, synchronously).
/// If the IME does not commit, the composition is canceled, so nothing stays overlaid on the text
/// (a click is hit-tested afterwards).
pub fn complete_composition(hwnd: HWND) {
    unsafe {
        let himc = ImmGetContext(hwnd);
        if !himc.is_invalid() {
            let _ = ImmNotifyIME(himc, NI_COMPOSITIONSTR, CPS_COMPLETE, 0);
            if has_comp(hwnd) {
                let _ = ImmNotifyIME(himc, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
            }
            let _ = ImmReleaseContext(hwnd, himc);
        }
    }
    with_state(hwnd, |v: &mut View| {
        if v.comp.is_some() {
            v.set_comp(None);
            v.invalidate();
        }
    });
}

pub(crate) fn has_comp(hwnd: HWND) -> bool {
    with_state(hwnd, |v: &mut View| v.comp.is_some()) == Some(true)
}


/// The IME messages of the view; `None` lets the default procedure have it.
pub(crate) fn handle(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    unsafe {
        Some(match msg {
        WM_IME_SETCONTEXT => {
            // We draw the composition: hide the IME's own composition window.
            let l = LPARAM(lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
            DefWindowProcW(hwnd, msg, wparam, l)
        }
        WM_IME_STARTCOMPOSITION => {
            app::set_composing(true);
            update_ime_windows(hwnd);
            LRESULT(0)
        }
        WM_IME_COMPOSITION => {
            let flags = lparam.0 as u32;
            let himc = ImmGetContext(hwnd);
            let result = (flags & GCS_RESULTSTR.0 != 0).then(|| read_comp_string(himc, GCS_RESULTSTR));
            let update = if flags == 0 || (result.is_some() && flags & GCS_COMPSTR.0 == 0) {
                // Canceled, or committed with nothing left.
                CompUpdate::End
            } else {
                // Any other change (text, cursor, clauses, or only some of them): read the whole
                // composition again, so nothing the flags left out is lost. Empty text ends it.
                let text = read_comp_string(himc, GCS_COMPSTR);
                let attrs = read_comp_attrs(himc);
                let cursor = ImmGetCompositionStringW(himc, GCS_CURSORPOS, None, 0);
                let cursor = if cursor < 0 { text.len() } else { cursor as usize };
                CompUpdate::Text(text, attrs, cursor)
            };
            let _ = ImmReleaseContext(hwnd, himc);
            // A notification can carry the result and the next composition: the result comes first.
            with_state(hwnd, |v: &mut View| v.composition(result, update));
            update_ime_windows(hwnd);
            LRESULT(0)
        }
        WM_IME_ENDCOMPOSITION => {
            app::set_composing(false);
            with_state(hwnd, |v: &mut View| {
                if v.comp.is_some() {
                    v.set_comp(None);
                    v.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_IME_REQUEST if wparam.0 as u32 == IMR_QUERYCHARPOSITION => {
            let p = &mut *(lparam.0 as *mut IMECHARPOSITION);
            let pos = p.dwCharPos as usize;
            let ((mut pt, lh), doc) = with_state(hwnd, |v: &mut View| {
                let pl = v.ime_point(Some(pos));
                let s = v.scale();
                let (w, h) = (v.text_right(), v.client_size().1);
                (pl, RECT { left: (v.gutter_width() * s) as i32, top: (v.top_inset() * s) as i32, right: (w * s) as i32, bottom: (h * s) as i32 })
            })?;
            let _ = ClientToScreen(hwnd, &mut pt);
            let mut tl = POINT { x: doc.left, y: doc.top };
            let mut br = POINT { x: doc.right, y: doc.bottom };
            let _ = ClientToScreen(hwnd, &mut tl);
            let _ = ClientToScreen(hwnd, &mut br);
            p.pt = pt;
            p.cLineHeight = lh as u32;
            p.rcDocument = RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y };
            LRESULT(1)
        }
            _ => return None,
        })
    }
}
