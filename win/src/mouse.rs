//! Mouse in the editor window, as on the Mac: click, Shift+click, double / triple click (word /
//! line, then dragging by words / lines), the line-number area (whole lines), Ctrl+click (another
//! cursor), Alt+drag (rectangle), and scrolling while dragging outside the window.

use lightwrite_core::model::Selection;
use lightwrite_core::nav::TextNavigation;
use lightwrite_editor::rect::RectSelection;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_LBUTTON, MK_SHIFT};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::scrollbar;
use crate::ime::{complete_composition, has_comp, update_ime_windows};
use crate::util::{hi, lo, with_state};
use crate::view::View;

const TIMER_AUTOSCROLL: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum DragMode {
    #[default]
    None,
    Text,
    Gutter,
    Rect,
    /// Dragging the minimap's box (from `MouseState::grab`).
    Minimap,
}

#[derive(Default)]
pub(crate) struct MouseState {
    mode: DragMode,
    anchor: Option<Selection>,
    /// 1 = characters, 2 = words, 3 = lines.
    granularity: u8,
    last: (i32, i32),
    /// The last double click (for a triple click): time and position.
    double_at: Option<(u32, i32, i32)>,
    timer_on: bool,
    /// Where a minimap drag started: pointer y (DIPs) and the editor's top row then.
    grab: (f32, f64),
}

impl MouseState {
    pub(crate) fn is_dragging(&self) -> bool {
        self.mode != DragMode::None
    }

    /// Ends a drag (the text changed under it).
    pub(crate) fn cancel(&mut self) {
        self.mode = DragMode::None;
        self.anchor = None;
    }
}

fn line_range(v: &View, line: usize) -> std::ops::Range<usize> {
    let t = v.model.table();
    t.line_start(line)..t.len().min(t.line_end(line) + 1)
}

impl View {
    /// Visual row under client pixel `py` (may be past the end) and the cells from the row start.
    fn row_and_cells(&self, px: i32, py: i32) -> (usize, f64) {
        let s = self.scale();
        let (x, y) = (px as f32 / s, py as f32 / s);
        let m = self.m();
        let rows_down = ((y - self.top_inset() + self.scroll_sub) / m.line_height).floor().max(0.0) as usize;
        (self.scroll_row + rows_down, (x as f64 - self.origin_x()) / m.cell as f64)
    }

    pub(crate) fn hit(&mut self, px: i32, py: i32) -> usize {
        let (row, cells) = self.row_and_cells(px, py);
        if row >= self.total_rows() {
            return self.model.table().len();
        }
        self.offset_at(row, cells)
    }

    fn hit_line(&mut self, py: i32) -> usize {
        let (row, _) = self.row_and_cells(0, py);
        let row = row.min(self.total_rows().saturating_sub(1));
        self.layout.position(row, self.model.table()).line
    }

    /// Logical line and cell (from the line start) under a point, for rectangles.
    fn hit_line_cell(&mut self, px: i32, py: i32) -> (usize, f64) {
        let (row, cells) = self.row_and_cells(px, py);
        let row = row.min(self.total_rows().saturating_sub(1));
        let pos = self.layout.position(row, self.model.table());
        let e = self.entry(pos.line);
        let start = lightwrite_editor::layout::EditorLayout::row_start(&e, pos.sub);
        (pos.line, (start.cell as f64 + cells).max(0.0))
    }

    pub(crate) fn mouse_down(&mut self, px: i32, py: i32, flags: usize, clicks: u8) {
        let shift = flags & MK_SHIFT.0 as usize != 0;
        let ctrl = flags & MK_CONTROL.0 as usize != 0;
        let alt = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
        self.goal_x = None;
        self.mouse.last = (px, py);
        let (x, y) = (px as f32 / self.scale(), py as f32 / self.scale());
        if x >= self.text_right() && self.minimap_shown() {
            // Grab the box where it is, or first center it on the pointer; the drag moves it from there.
            let (vy, vh) = self.minimap_region();
            self.mouse.mode = DragMode::Minimap;
            if !(y >= vy && y <= vy + vh) {
                self.scroll_from_minimap(y - vh / 2.0);
            }
            self.mouse.grab = (y, self.scroll_row as f64);
            return;
        }
        if y < self.ruler_height() {
            return;
        }
        self.model.break_undo_coalescing();

        if (px as f32 / self.scale()) < self.gutter_width() {
            let line = self.hit_line(py);
            let r = line_range(self, line);
            let anchor = Selection::new(r.start, r.end);
            self.mouse.mode = DragMode::Gutter;
            let sel = match self.model.selections().last().copied() {
                Some(s) if shift => {
                    // The gesture keeps the selection's anchor.
                    self.mouse.anchor = Some(Selection::caret(s.anchor));
                    if r.start >= s.anchor { Selection::new(s.anchor, r.end) } else { Selection::new(s.anchor, r.start) }
                }
                _ => {
                    self.mouse.anchor = Some(anchor);
                    anchor
                }
            };
            self.select(vec![sel]);
            return;
        }

        if alt {
            let (line, cell) = self.hit_line_cell(px, py);
            self.mouse.mode = DragMode::Rect;
            let r = match self.rect {
                Some(r) if shift => RectSelection::new(r.anchor_line, r.anchor_cell, line, cell),
                _ => RectSelection::new(line, cell, line, cell),
            };
            self.set_rect(r);
            return;
        }

        let off = self.hit(px, py);
        self.mouse.granularity = clicks.min(3);
        let range = match self.mouse.granularity {
            2 => TextNavigation::word_range(self.model.table(), off),
            3 => line_range(self, self.model.table().line_at(off)),
            _ => off..off,
        };
        self.mouse.mode = DragMode::Text;
        let mut sels = self.model.selections().to_vec();
        match sels.last().copied() {
            Some(s) if shift && self.rect.is_none() => {
                self.mouse.anchor = Some(Selection::caret(s.anchor));
                let head = if off >= s.anchor { range.end } else { range.start };
                *sels.last_mut().unwrap() = Selection::new(s.anchor, head);
            }
            _ if ctrl && self.rect.is_none() => {
                self.mouse.anchor = Some(Selection::from_range(range.clone()));
                sels.push(Selection::from_range(range));
            }
            _ => {
                self.mouse.anchor = Some(Selection::from_range(range.clone()));
                sels = vec![Selection::from_range(range)];
            }
        }
        self.select(sels);
    }

    /// Selections from the mouse (no scrolling to the caret: the user is pointing at it).
    fn select(&mut self, sels: Vec<Selection>) {
        self.rect = None;
        let table = self.model.table();
        let sels = lightwrite_editor::commands::normalize_selections(table, &sels);
        self.model.set_selections(sels);
        self.status_changed = true;
        self.reset_blink();
        self.invalidate();
    }

    fn mouse_drag(&mut self, px: i32, py: i32) {
        self.mouse.last = (px, py);
        let (_, h) = self.client_size();
        let py = py.clamp(-1, (h * self.scale()) as i32 + 1);
        match self.mouse.mode {
            DragMode::None => {}
            DragMode::Minimap => {
                let y = py as f32 / self.scale();
                let (y0, row0) = self.mouse.grab;
                self.scroll_to_row(row0 + (y - y0) as f64 * self.minimap_rows_per_dip());
            }
            DragMode::Rect => {
                let Some(mut r) = self.rect else { return };
                let (line, cell) = self.hit_line_cell(px, py);
                r.head_line = line;
                r.head_cell = cell;
                if Some(r) != self.rect {
                    self.set_rect(r);
                }
            }
            DragMode::Gutter => {
                let Some(a) = self.mouse.anchor else { return };
                let line = self.hit_line(py);
                let r = line_range(self, line);
                let sel = if r.start >= a.anchor { Selection::new(a.anchor, r.end) } else { Selection::new(a.head, r.start) };
                self.select(vec![sel]);
            }
            DragMode::Text => {
                let Some(a) = self.mouse.anchor else { return };
                let off = self.hit(px, py);
                let ar = a.range();
                let (anchor, head) = match self.mouse.granularity {
                    2 => {
                        let w = TextNavigation::word_range(self.model.table(), off);
                        if off >= ar.start { (ar.start, w.end.max(ar.end)) } else { (ar.end, w.start) }
                    }
                    3 => {
                        let r = line_range(self, self.model.table().line_at(off));
                        if off >= ar.start { (ar.start, r.end.max(ar.end)) } else { (ar.end, r.start) }
                    }
                    _ => (a.anchor, off),
                };
                let mut sels = self.model.selections().to_vec();
                if let Some(last) = sels.last_mut() {
                    *last = Selection::new(anchor, head);
                }
                // A Ctrl+drag may reach other cursors: overlapping selections are merged.
                let sels = lightwrite_editor::commands::normalize_selections(self.model.table(), &sels);
                self.model.set_selections(sels);
                self.status_changed = true;
                self.invalidate();
            }
        }
    }

    /// Scrolls toward the pointer while it is outside the window during a drag. False when inside.
    fn autoscroll(&mut self) -> bool {
        let (px, py) = self.mouse.last;
        if self.mouse.mode == DragMode::Minimap {
            return false;
        }
        let s = self.scale();
        let (_, h) = self.client_size();
        let w = self.text_right();
        let top = self.ruler_height();
        let (x, y) = (px as f32 / s, py as f32 / s);
        let speed = |d: f32| d.signum() * (d.abs() * 0.6 + 4.0).min(300.0);
        let dy = if y < top { y - top } else if y > h { y - h } else { 0.0 };
        let left = self.gutter_width();
        let dx = if self.is_wrapping() { 0.0 } else if x < left { x - left } else if x > w { x - w } else { 0.0 };
        if dx == 0.0 && dy == 0.0 {
            return false;
        }
        if dy != 0.0 {
            self.scroll_by_rows((speed(dy) / self.m().line_height) as f64);
        }
        if dx != 0.0 {
            self.scroll_x_by(speed(dx) as f64);
        }
        self.mouse_drag(px, py);
        true
    }

    pub(crate) fn mouse_up(&mut self) {
        self.mouse.cancel();
        self.mouse.timer_on = false;
    }
}

/// Click count for a button-down: 2 for WM_LBUTTONDBLCLK, 3 for a click right after one.
fn click_count(hwnd: HWND, msg: u32, flags: usize, px: i32, py: i32) -> u8 {
    let now = unsafe { GetMessageTime() } as u32;
    let mods = flags & (MK_CONTROL.0 | MK_SHIFT.0) as usize != 0;
    with_state(hwnd, |v: &mut View| {
        if mods {
            // Ctrl / Shift clicks are their own gestures, not part of a click sequence.
            v.mouse.double_at = None;
            return 1;
        }
        if msg == WM_LBUTTONDBLCLK {
            v.mouse.double_at = Some((now, px, py));
            return 2;
        }
        let triple = v.mouse.double_at.take().is_some_and(|(t, x, y)| unsafe {
            now.wrapping_sub(t) <= GetDoubleClickTime()
                && (px - x).abs() <= GetSystemMetrics(SM_CXDOUBLECLK) / 2
                && (py - y).abs() <= GetSystemMetrics(SM_CYDOUBLECLK) / 2
        });
        if triple { 3 } else { 1 }
    })
    .unwrap_or(1)
}

/// The mouse messages of the view; `None` lets the default procedure have it.
pub(crate) fn handle(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let (px, py) = (lo(lparam.0), hi(lparam.0));
    unsafe {
        match msg {
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let _ = SetFocus(Some(hwnd));
                // A press on a scroll bar (or its lane) pages or takes the thumb, and leaves a
                // composition alone, as the system's scroll bars did.
                let alt = GetKeyState(VK_MENU.0 as i32) < 0;
                if with_state(hwnd, |v: &mut View| v.scroll_bar_press(px, py, wparam.0, alt)) == Some(true) {
                    SetCapture(hwnd);
                    update_ime_windows(hwnd);
                    return Some(LRESULT(0));
                }
                // Commit first: the result may rewrap the line, so hit-test afterwards.
                if has_comp(hwnd) {
                    complete_composition(hwnd);
                }
                let clicks = click_count(hwnd, msg, wparam.0, px, py);
                // A press on the selection may start dragging it.
                if clicks == 1 && crate::dnd::press(hwnd, px, py, wparam.0) {
                    update_ime_windows(hwnd);
                    return Some(LRESULT(0));
                }
                with_state(hwnd, |v: &mut View| v.mouse_down(px, py, wparam.0, clicks));
                SetCapture(hwnd);
                update_ime_windows(hwnd);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                if wparam.0 & MK_LBUTTON.0 as usize == 0 {
                    scrollbar::hover(hwnd, px, py);
                    return Some(LRESULT(0));
                }
                if with_state(hwnd, |v: &mut View| v.scroll_bar_drag(px, py)) == Some(true) {
                    update_ime_windows(hwnd);
                    return Some(LRESULT(0));
                }
                let outside = with_state(hwnd, |v: &mut View| {
                    v.mouse_drag(px, py);
                    // Outside the text: past the window's edges, over the ruler or over the minimap.
                    let (_, h) = v.client_size();
                    let s = v.scale();
                    let (x, y) = (px as f32 / s, py as f32 / s);
                    let selecting = v.mouse.is_dragging() && v.mouse.mode != DragMode::Minimap;
                    selecting && (x < 0.0 || y < v.ruler_height() || x > v.text_right() || y > h)
                });
                // Armed once when the pointer leaves (re-arming would keep postponing it).
                let outside = outside == Some(true);
                let was_on = with_state(hwnd, |v: &mut View| std::mem::replace(&mut v.mouse.timer_on, outside)).unwrap_or(false);
                if outside && !was_on {
                    SetTimer(Some(hwnd), TIMER_AUTOSCROLL, 40, None);
                } else if !outside && was_on {
                    let _ = KillTimer(Some(hwnd), TIMER_AUTOSCROLL);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_AUTOSCROLL => {
                let going = with_state(hwnd, |v: &mut View| v.mouse.is_dragging() && v.autoscroll());
                if going != Some(true) {
                    let _ = KillTimer(Some(hwnd), TIMER_AUTOSCROLL);
                    with_state(hwnd, |v: &mut View| v.mouse.timer_on = false);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                if with_state(hwnd, |v: &mut View| v.scroll_bar_release()) == Some(true) {
                    let _ = ReleaseCapture();
                    scrollbar::hover(hwnd, px, py);
                    scrollbar::start_timer(hwnd);
                    return Some(LRESULT(0));
                }
                let _ = KillTimer(Some(hwnd), TIMER_AUTOSCROLL);
                with_state(hwnd, |v: &mut View| v.mouse_up());
                let _ = ReleaseCapture();
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                if with_state(hwnd, |v: &mut View| v.scroll_bar_leave()) == Some(true) {
                    scrollbar::start_timer(hwnd);
                }
                Some(LRESULT(0))
            }
            WM_CAPTURECHANGED | WM_CANCELMODE => {
                if with_state(hwnd, |v: &mut View| v.scroll_bar_release()) == Some(true) {
                    scrollbar::start_timer(hwnd);
                }
                let _ = KillTimer(Some(hwnd), TIMER_AUTOSCROLL);
                with_state(hwnd, |v: &mut View| v.mouse_up());
                None
            }
            _ => None,
        }
    }
}
