//! The editor's scroll bars (docs/WINDOWS-PORT.md, stage 5e), drawn by the editor with its text
//! in place of the system's: a rounded thumb without arrow buttons, thin until the mouse is on
//! it, as in Windows 11's own apps.
//!
//! With "always show scroll bars" (the default, as on the Mac) each bar has a lane of its own at
//! the right and bottom edges, so it never covers text. Without it the bars lie over the text and
//! show only while scrolling or while the mouse is near them, then fade (the Mac's overlay
//! scrollers).
//!
//! A click on the track pages toward the click; dragging the thumb scrolls in proportion.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::{rect, with_state};
use crate::view::View;

/// The width of a bar's lane (DIPs), and of the zone that reaches an overlay bar.
pub(crate) const LANE: f32 = 12.0;
/// Thumb thickness at rest with lanes, at rest over the text, and with the mouse on the bar.
const REST: f32 = 4.0;
const THIN: f32 = 3.0;
const WIDE: f32 = 8.0;
/// Overlay bars keep this far from the window's edge.
const EDGE: f32 = 2.0;
const MIN_THUMB: f32 = 28.0;
/// Overlay bars stay this long after scrolling, the last part fading.
const SHOW_FOR: Duration = Duration::from_millis(1300);
const FADE: Duration = Duration::from_millis(300);
pub(crate) const TIMER_SCROLLBARS: usize = 6;
pub(crate) const TICK_MS: u32 = 50;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Axis {
    Vertical,
    Horizontal,
}

#[derive(Default)]
pub(crate) struct ScrollBars {
    pub(crate) hover: Option<Axis>,
    /// Dragging a thumb: its axis, the pointer then (DIPs along the axis), the scroll then.
    pub(crate) drag: Option<(Axis, f32, f64)>,
    /// Overlay bars show until then (after scrolling, or while the mouse is near).
    pub(crate) shown_until: Option<Instant>,
    /// The scroll position last seen: a change shows the overlay bars.
    last_pos: (usize, f32, f64),
    tracking_leave: bool,
}

/// Starts the timer that fades the overlay bars.
pub(crate) fn start_timer(hwnd: HWND) {
    unsafe {
        SetTimer(Some(hwnd), TIMER_SCROLLBARS, TICK_MS, None);
    }
}

/// The mouse moved over the view without a button: lights the bar under it, and asks for
/// `WM_MOUSELEAVE` to put it out again.
pub(crate) fn hover(hwnd: HWND, px: i32, py: i32) {
    let Some((timer, track)) = with_state(hwnd, |v: &mut View| {
        let timer = v.scroll_bar_hover(px, py);
        (timer, !std::mem::replace(&mut v.bars.tracking_leave, true))
    }) else {
        return;
    };
    if timer {
        start_timer(hwnd);
    }
    if track {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        unsafe {
            let _ = TrackMouseEvent(&mut tme);
        }
    }
}

/// A bar's track and thumb (DIPs).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bar {
    pub track: D2D_RECT_F,
    pub thumb: D2D_RECT_F,
}

fn mix(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32, alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: alpha }
}

fn along(axis: Axis, x: f32, y: f32) -> f32 {
    if axis == Axis::Vertical { y } else { x }
}

impl View {
    /// The whole client area in DIPs (the bars' lanes included; [`View::client_size`] is without).
    pub(crate) fn window_size(&self) -> (f32, f32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        let s = self.scale();
        ((r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s)
    }

    /// The lane kept at the right for the vertical bar (none when the bars lie over the text).
    pub(crate) fn v_lane(&self) -> f32 {
        if self.display.always_scroll_bars { LANE } else { 0.0 }
    }

    /// The lane kept at the bottom for the horizontal bar (none while wrapping: nothing to scroll).
    pub(crate) fn h_lane(&self) -> f32 {
        if self.display.always_scroll_bars && !self.wrap { LANE } else { 0.0 }
    }

    fn bar_needed(&self, axis: Axis) -> bool {
        match axis {
            Axis::Vertical => self.max_top_row() > 0,
            Axis::Horizontal => !self.wrap && self.max_scroll_x() > 0.0,
        }
    }

    /// The bars can be seen (with lanes always; over the text after scrolling or near the mouse).
    pub(crate) fn bars_visible(&self) -> bool {
        self.display.always_scroll_bars
            || self.bars.hover.is_some()
            || self.bars.drag.is_some()
            || self.bars.shown_until.is_some_and(|t| Instant::now() < t)
    }

    fn thickness(&self, axis: Axis) -> f32 {
        let active = self.bars.hover == Some(axis) || self.bars.drag.is_some_and(|(a, ..)| a == axis);
        if active {
            WIDE
        } else if self.display.always_scroll_bars {
            REST
        } else {
            THIN
        }
    }

    /// Where bar `axis` is, if there is anything to scroll that way.
    pub(crate) fn scroll_bar(&self, axis: Axis) -> Option<Bar> {
        if !self.bar_needed(axis) {
            return None;
        }
        let (w, h) = self.window_size();
        let t = self.thickness(axis);
        // The thumb's middle across the bar: the lane's middle, or near the edge over the text.
        let across = |edge: f32| if self.display.always_scroll_bars { edge - LANE / 2.0 } else { edge - EDGE - t / 2.0 };
        match axis {
            Axis::Vertical => {
                let other = self.h_lane().max(if self.bar_needed(Axis::Horizontal) { LANE } else { 0.0 });
                let (top, bottom) = (self.ruler_height(), (h - other).max(self.ruler_height() + 1.0));
                let visible = self.visible_rows() as f64;
                let max = self.max_top_row() as f64;
                let pos = self.scroll_row as f64 + self.scroll_sub as f64 / self.m().line_height as f64;
                let (start, len) = thumb_span(top, bottom, visible, max, pos);
                let cx = across(w);
                Some(Bar {
                    track: rect(w - LANE, top, w, bottom),
                    thumb: rect(cx - t / 2.0, start, cx + t / 2.0, start + len),
                })
            }
            Axis::Horizontal => {
                let (left, right) = (self.gutter_width(), self.text_right().max(self.gutter_width() + 1.0));
                let (start, len) = thumb_span(left, right, self.text_width() as f64, self.max_scroll_x(), self.scroll_x);
                let cy = across(h);
                Some(Bar {
                    track: rect(left, h - LANE, right, h),
                    thumb: rect(start, cy - t / 2.0, start + len, cy + t / 2.0),
                })
            }
        }
    }

    /// The bar at `(x, y)` (DIPs) and whether the point is on its thumb.
    pub(crate) fn scroll_bar_at(&self, x: f32, y: f32) -> Option<(Axis, bool)> {
        [Axis::Vertical, Axis::Horizontal].into_iter().find_map(|axis| {
            let b = self.scroll_bar(axis)?;
            let r = b.track;
            if !(x >= r.left && x < r.right && y >= r.top && y < r.bottom) {
                return None;
            }
            let p = along(axis, x, y);
            let on_thumb = match axis {
                Axis::Vertical => p >= b.thumb.top && p < b.thumb.bottom,
                Axis::Horizontal => p >= b.thumb.left && p < b.thumb.right,
            };
            Some((axis, on_thumb))
        })
    }

    fn dips(&self, px: i32, py: i32) -> (f32, f32) {
        (px as f32 / self.scale(), py as f32 / self.scale())
    }

    /// Whether client pixel `(px, py)` is on a scroll bar's lane (with lanes; the corner and the
    /// gutter's part included). Nothing there is text: clicks and dropped text do not reach it.
    pub(crate) fn on_scroll_lane(&self, px: i32, py: i32) -> bool {
        let (x, y) = self.dips(px, py);
        let (w, h) = self.window_size();
        (self.v_lane() > 0.0 && x >= w - self.v_lane()) || (self.h_lane() > 0.0 && y >= h - self.h_lane())
    }

    /// A button press at client pixel `(px, py)` with the mouse `flags` (and Alt): on a thumb it
    /// starts a drag, on a track it pages toward the press. Returns whether a bar (or a lane) took
    /// it. Bars over the text take only a plain press while they show: Shift / Ctrl / Alt and
    /// presses on hidden bars select text.
    pub(crate) fn scroll_bar_press(&mut self, px: i32, py: i32, flags: usize, alt: bool) -> bool {
        use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT};
        let (x, y) = self.dips(px, py);
        let lane = self.on_scroll_lane(px, py);
        if !self.display.always_scroll_bars {
            let selecting = flags & (MK_SHIFT.0 | MK_CONTROL.0) as usize != 0 || alt;
            if selecting || !self.bars_visible() {
                return false;
            }
        }
        let Some((axis, on_thumb)) = self.scroll_bar_at(x, y) else { return lane };
        if on_thumb {
            let pos = match axis {
                Axis::Vertical => self.scroll_row as f64 + self.scroll_sub as f64 / self.m().line_height as f64,
                Axis::Horizontal => self.scroll_x,
            };
            self.bars.drag = Some((axis, along(axis, x, y), pos));
            self.invalidate();
            return true;
        }
        let Some(b) = self.scroll_bar(axis) else { return true };
        match axis {
            Axis::Vertical => {
                let page = self.visible_rows().saturating_sub(1).max(1) as f64;
                self.scroll_by_rows(if y < b.thumb.top { -page } else { page });
            }
            Axis::Horizontal => {
                let page = self.text_width() as f64 * 0.9;
                self.scroll_x_by(if x < b.thumb.left { -page } else { page });
            }
        }
        true
    }

    /// The mouse moved with the button down: drags a thumb if one is held. Returns whether it did.
    pub(crate) fn scroll_bar_drag(&mut self, px: i32, py: i32) -> bool {
        let Some((axis, from, start)) = self.bars.drag else { return false };
        let Some(b) = self.scroll_bar(axis) else { return true };
        let (x, y) = self.dips(px, py);
        let (track_len, thumb_len) = match axis {
            Axis::Vertical => (b.track.bottom - b.track.top, b.thumb.bottom - b.thumb.top),
            Axis::Horizontal => (b.track.right - b.track.left, b.thumb.right - b.thumb.left),
        };
        // A thumb that fills its track cannot move (nor scroll a whole range by a pixel).
        if track_len - thumb_len < 1.0 {
            return true;
        }
        let travel = (track_len - thumb_len) as f64;
        let moved = (along(axis, x, y) - from) as f64;
        match axis {
            Axis::Vertical => {
                let max = self.max_top_row() as f64;
                let row = (start + moved / travel * max).clamp(0.0, max);
                self.scroll_row = row.floor() as usize;
                self.scroll_sub = ((row - row.floor()) * self.m().line_height as f64) as f32;
                self.scrollbars_changed = true;
                self.invalidate();
            }
            Axis::Horizontal => {
                let max = self.max_scroll_x();
                self.scroll_x = (start + moved / travel * max).clamp(0.0, max);
                self.scrollbars_changed = true;
                self.invalidate();
            }
        }
        true
    }

    /// Ends a thumb drag. Returns whether one was in progress.
    pub(crate) fn scroll_bar_release(&mut self) -> bool {
        if self.bars.drag.take().is_some() {
            if !self.display.always_scroll_bars {
                self.bars.shown_until = Some(Instant::now() + SHOW_FOR);
            }
            self.invalidate();
            return true;
        }
        false
    }

    /// The mouse moved without a button: lights the bar under it (and shows overlay bars near the
    /// pointer). Returns whether the overlay timer should run.
    pub(crate) fn scroll_bar_hover(&mut self, px: i32, py: i32) -> bool {
        let (x, y) = self.dips(px, py);
        let hover = self.scroll_bar_at(x, y).map(|(axis, _)| axis);
        if hover != self.bars.hover {
            self.bars.hover = hover;
            if hover.is_none() && !self.display.always_scroll_bars {
                self.bars.shown_until = Some(Instant::now() + SHOW_FOR);
            }
            self.invalidate();
            return !self.display.always_scroll_bars;
        }
        false
    }

    /// The mouse left the window.
    pub(crate) fn scroll_bar_leave(&mut self) -> bool {
        self.bars.tracking_leave = false;
        if self.bars.hover.take().is_some() {
            if !self.display.always_scroll_bars {
                self.bars.shown_until = Some(Instant::now() + SHOW_FOR);
            }
            self.invalidate();
            return !self.display.always_scroll_bars;
        }
        false
    }

    /// After a message that may have scrolled or changed the range: a new scroll position shows
    /// the overlay bars, and a bar that went away (rewrapped, resized) is no longer lit or held.
    /// Returns whether the overlay timer should start.
    pub(crate) fn note_scroll_position(&mut self) -> bool {
        let gone = |axis: Option<Axis>, v: &View| axis.is_some_and(|a| !v.bar_needed(a));
        let mut changed = false;
        if gone(self.bars.hover, self) {
            self.bars.hover = None;
            changed = true;
        }
        if gone(self.bars.drag.map(|(a, ..)| a), self) {
            self.bars.drag = None;
            changed = true;
        }
        let pos = (self.scroll_row, self.scroll_sub, self.scroll_x);
        if pos != self.bars.last_pos {
            self.bars.last_pos = pos;
            changed = true;
        }
        if !changed || self.display.always_scroll_bars {
            return false;
        }
        self.bars.shown_until = Some(Instant::now() + SHOW_FOR);
        true
    }

    /// The overlay timer: repaints while the bars fade. Returns whether it should keep running.
    /// It stops while a bar is lit or held (the bars do not fade then) and starts again after.
    pub(crate) fn scroll_bars_tick(&mut self) -> bool {
        if self.display.always_scroll_bars || self.bars.hover.is_some() || self.bars.drag.is_some() {
            return false;
        }
        let now = Instant::now();
        let fading = self.bars.shown_until.is_some_and(|t| t.saturating_duration_since(now) < FADE);
        if fading {
            self.invalidate();
        }
        match self.bars.shown_until {
            Some(t) if now < t => true,
            Some(_) => {
                self.bars.shown_until = None;
                self.invalidate();
                false
            }
            None => false,
        }
    }

    /// The opacity of overlay bars now (1 with lanes).
    fn bar_alpha(&self) -> f32 {
        if self.display.always_scroll_bars || self.bars.hover.is_some() || self.bars.drag.is_some() {
            return 1.0;
        }
        match self.bars.shown_until {
            Some(t) => {
                let left = t.saturating_duration_since(Instant::now());
                (left.as_secs_f32() / FADE.as_secs_f32()).min(1.0)
            }
            None => 0.0,
        }
    }

    /// Draws the bars (and, with a bottom lane, the gutter's part of it), last over the text.
    ///
    /// # Safety
    /// Between the target's `BeginDraw` and `EndDraw`.
    pub(crate) unsafe fn draw_scroll_bars(&self, rt: &ID2D1RenderTarget, brush: &ID2D1SolidColorBrush) {
        let c = &self.colors;
        let (w, h) = self.window_size();
        // The lanes cover what was drawn past the text's area (the last row's lower part, long
        // lines), the gutter keeping its colour down to the bottom.
        let (v_lane, h_lane) = (self.v_lane(), self.h_lane());
        brush.SetColor(&c.bg);
        if v_lane > 0.0 {
            rt.FillRectangle(&rect(w - v_lane, 0.0, w, h), brush);
        }
        if h_lane > 0.0 {
            rt.FillRectangle(&rect(0.0, h - h_lane, w - v_lane, h), brush);
            if self.display.line_numbers {
                let gutter = self.gutter_width();
                brush.SetColor(&c.gutter_bg);
                rt.FillRectangle(&rect(0.0, h - h_lane, gutter, h), brush);
                brush.SetColor(&c.gutter_border);
                rt.FillRectangle(&rect(gutter - 1.0, h - h_lane, gutter, h), brush);
            }
        }
        let alpha = self.bar_alpha();
        if alpha <= 0.0 {
            return;
        }
        for axis in [Axis::Vertical, Axis::Horizontal] {
            let Some(b) = self.scroll_bar(axis) else { continue };
            let active = self.bars.hover == Some(axis) || self.bars.drag.is_some_and(|(a, ..)| a == axis);
            if active {
                // The track shows while the mouse is on the bar.
                let t = b.track;
                let inset = 1.0;
                let track = rect(t.left + inset, t.top + inset, t.right - inset, t.bottom - inset);
                brush.SetColor(&mix(c.bg, c.fg, 0.07, alpha));
                let rr = D2D1_ROUNDED_RECT { rect: track, radiusX: 4.0, radiusY: 4.0 };
                rt.FillRoundedRectangle(&rr, brush);
            }
            let strength = if self.bars.drag.is_some_and(|(a, ..)| a == axis) {
                0.6
            } else if active {
                0.5
            } else {
                0.35
            };
            brush.SetColor(&mix(c.bg, c.fg, strength, alpha));
            let th = b.thumb;
            let radius = ((th.right - th.left).min(th.bottom - th.top) / 2.0).max(1.0);
            let rr = D2D1_ROUNDED_RECT { rect: th, radiusX: radius, radiusY: radius };
            rt.FillRoundedRectangle(&rr, brush);
        }
    }
}

/// The thumb's start and length on a track from `lo` to `hi` for a view of `page` out of
/// `max + page`, scrolled to `pos` (of `max`).
fn thumb_span(lo: f32, hi: f32, page: f64, max: f64, pos: f64) -> (f32, f32) {
    let len = (hi - lo).max(1.0);
    let thumb = ((len as f64 * page / (max + page).max(1.0)) as f32).max(MIN_THUMB).min(len);
    let fraction = if max > 0.0 { (pos / max).clamp(0.0, 1.0) } else { 0.0 };
    (lo + (len - thumb) * fraction as f32, thumb)
}

// MARK: Accessibility

const NODE_EDITOR: u64 = 1;
const NODE_VERTICAL: u64 = 2;
const NODE_HORIZONTAL: u64 = 3;

impl View {
    /// What screen readers see of the editor: the editor (its text is not exposed yet) and its
    /// scroll bars, with the position as a value (UI Automation's range value, read-only as
    /// AccessKit gives scroll bars): rows for the vertical bar, DIPs for the horizontal one.
    pub(crate) fn access_tree(&self) -> accesskit::TreeUpdate {
        use accesskit::{Orientation, Role};
        let s = self.scale() as f64;
        let px = |r: D2D_RECT_F| {
            crate::access::bounds(r.left as f64 * s, r.top as f64 * s, r.right as f64 * s, r.bottom as f64 * s)
        };
        let (w, h) = self.window_size();
        let mut root = crate::access::node(Role::ScrollView, "エディタ");
        // It takes the keyboard focus (a screen reader can move the focus to it).
        root.add_action(accesskit::Action::Focus);
        root.set_bounds(px(rect(0.0, 0.0, w, h)));
        let mut nodes = Vec::new();
        let mut children = Vec::new();
        for (id, axis) in [(NODE_VERTICAL, Axis::Vertical), (NODE_HORIZONTAL, Axis::Horizontal)] {
            let Some(b) = self.scroll_bar(axis) else { continue };
            let (label, orientation, value, max, step, page) = match axis {
                Axis::Vertical => (
                    "垂直スクロール バー",
                    Orientation::Vertical,
                    self.scroll_row as f64 + self.scroll_sub as f64 / self.m().line_height as f64,
                    self.max_top_row() as f64,
                    1.0,
                    self.visible_rows() as f64,
                ),
                Axis::Horizontal => (
                    "水平スクロール バー",
                    Orientation::Horizontal,
                    self.scroll_x,
                    self.max_scroll_x(),
                    self.m().half as f64 * 4.0,
                    self.text_width() as f64,
                ),
            };
            let mut n = crate::access::node(Role::ScrollBar, label);
            n.set_bounds(px(b.track));
            n.set_orientation(orientation);
            n.set_numeric_value((value * 100.0).round() / 100.0);
            n.set_min_numeric_value(0.0);
            n.set_max_numeric_value(max);
            n.set_numeric_value_step(step);
            n.set_numeric_value_jump(page);
            children.push(accesskit::NodeId(id));
            nodes.push((id, n));
        }
        root.set_children(children);
        let mut all = vec![(NODE_EDITOR, root)];
        all.extend(nodes);
        crate::access::tree(all, NODE_EDITOR)
    }
}
