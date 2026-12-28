//! The column ruler above the text and the minimap beside it (Mac `RulerView`, `MinimapView`).
//! Both are drawn by the editor window itself: the ruler takes a strip at the top, the minimap a
//! column on the right.

use std::collections::HashMap;

use lightwrite_core::syntax::{SyntaxHighlighter, TokenType};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows_numerics::Vector2;

use crate::decor::token_index;
use crate::util::rect;
use crate::view::View;

pub(crate) const RULER_HEIGHT: f32 = 18.0;
pub(crate) const MINIMAP_WIDTH: f32 = 110.0;
/// Vertical pitch of one line and the width of one half-width character in the minimap.
const LINE_PITCH: f32 = 2.5;
const CHAR_WIDTH: f32 = 1.2;
const MAX_CHARS: usize = 160;
const PLAIN: u8 = 255;

/// Runs of non-blank characters of a line: start column, columns, token color (`PLAIN` for none).
pub(crate) type Blocks = Vec<(u32, u32, u8)>;

#[derive(Default)]
pub(crate) struct MinimapCache {
    lines: HashMap<usize, Blocks>,
}

impl MinimapCache {
    /// Forgets the lines from `line` on (they changed or moved).
    pub(crate) fn invalidate_from(&mut self, line: usize) {
        self.lines.retain(|&l, _| l < line);
    }

    pub(crate) fn clear(&mut self) {
        self.lines.clear();
    }
}

fn with_alpha(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a, ..c }
}

/// One UTF-8 scalar at `i` (a broken sequence is one byte of U+FFFD).
fn decode(b: &[u8], i: usize) -> (u32, usize) {
    let w = match b[i] {
        0..=0x7F => 1,
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => 1,
    };
    match b.get(i..i + w).and_then(|s| std::str::from_utf8(s).ok()).and_then(|s| s.chars().next()) {
        Some(c) => (c as u32, w),
        None => (0xFFFD, 1),
    }
}

impl View {
    pub(crate) fn ruler_height(&self) -> f32 {
        if self.display.ruler { RULER_HEIGHT } else { 0.0 }
    }

    /// The minimap's width: none when it would leave the text too narrow.
    pub(crate) fn minimap_width(&self) -> f32 {
        let room = self.client_size().0 - self.gutter_width() - MINIMAP_WIDTH;
        if self.display.minimap && room >= self.m().half * 16.0 { MINIMAP_WIDTH } else { 0.0 }
    }

    pub(crate) fn minimap_shown(&self) -> bool {
        self.minimap_width() > 0.0
    }

    /// x where the text area ends (the minimap starts), in DIPs.
    pub(crate) fn text_right(&self) -> f32 {
        (self.client_size().0 - self.minimap_width()).max(self.gutter_width())
    }

    // MARK: Minimap geometry

    fn minimap_capacity(&self) -> usize {
        ((self.client_size().1 / LINE_PITCH) as usize).max(1)
    }

    /// Document lines in the editor now: the first and how many.
    fn editor_viewport(&self) -> (usize, usize) {
        let first = self.layout.position(self.scroll_row, self.model.table()).line;
        let last = self.layout.position(self.scroll_row + self.visible_rows().saturating_sub(1), self.model.table()).line;
        (first, (last.saturating_sub(first) + 1).max(1))
    }

    /// First line at the top of the minimap (it scrolls in proportion for long documents).
    fn minimap_top(&self, viewport: (usize, usize)) -> usize {
        let n = self.model.table().line_count();
        let cap = self.minimap_capacity();
        if n <= cap {
            return 0;
        }
        let scrollable = n.saturating_sub(viewport.1).max(1);
        let fraction = (viewport.0 as f64 / scrollable as f64).min(1.0);
        ((n - cap) as f64 * fraction) as usize
    }

    /// The visible-region box of the minimap: top and height in DIPs.
    pub(crate) fn minimap_region(&self) -> (f32, f32) {
        let viewport = self.editor_viewport();
        let top = self.minimap_top(viewport);
        let vy = (viewport.0 - top) as f32 * LINE_PITCH;
        (vy, (viewport.1 as f32 * LINE_PITCH).max(LINE_PITCH * 2.0))
    }

    /// How far the minimap's box travels from the first scroll position to the last (DIPs).
    fn minimap_travel(&self) -> f32 {
        let n = self.model.table().line_count();
        let vis = self.editor_viewport().1;
        // The box moves one pitch per line while the whole document fits; else over the minimap less its height.
        n.min(self.minimap_capacity()).saturating_sub(vis) as f32 * LINE_PITCH
    }

    /// Visual rows the editor scrolls for each DIP the box moves (0 when it cannot move).
    pub(crate) fn minimap_rows_per_dip(&self) -> f64 {
        let travel = self.minimap_travel();
        if travel < 1.0 { 0.0 } else { self.max_top_row() as f64 / travel as f64 }
    }

    /// Scrolls the editor so that the minimap's box starts at `region_top` (DIPs): the box's travel
    /// covers the editor's whole scroll range (visual rows, so wrapped lines scroll too).
    pub(crate) fn scroll_from_minimap(&mut self, region_top: f32) {
        let row = region_top.max(0.0) as f64 * self.minimap_rows_per_dip();
        self.scroll_to_row(row);
    }

    /// Puts visual row `row` (fractional) at the top.
    pub(crate) fn scroll_to_row(&mut self, row: f64) {
        let row = row.clamp(0.0, self.max_top_row() as f64);
        self.scroll_row = row.floor() as usize;
        self.scroll_sub = 0.0;
        self.scrollbars_changed = true;
        self.invalidate();
    }

    /// Puts `line`'s first row at the top of the editor.
    pub(crate) fn scroll_to_line(&mut self, line: usize) {
        self.scroll_row = self.layout.first_row(line).min(self.max_top_row());
        self.scroll_sub = 0.0;
        self.scrollbars_changed = true;
        self.invalidate();
    }

    /// The minimap's blocks of `line` (from the cache when its colors are final).
    fn minimap_blocks(&mut self, line: usize) -> Blocks {
        if let Some(b) = self.minimap.lines.get(&line) {
            return b.clone();
        }
        let t = self.model.table();
        let r = t.line_range(line);
        // The whole line is tokenized (a token's pattern may look past the minimap's width), as the editor does.
        let whole = r.len() <= SyntaxHighlighter::MAX_TOKENIZED_LINE && self.highlighter.is_some();
        let bytes = t.bytes_in(r.start..if whole { r.end } else { r.end.min(r.start + MAX_CHARS * 3) });
        let known = self.highlighter.as_ref().is_none_or(|h| h.state_at_line(line).is_some());
        let tokens = if whole && known { self.line_tokens(line, &bytes, true) } else { std::rc::Rc::new(Vec::new()) };
        let tab = self.tab_width.max(1);
        let mut out = Vec::new();
        let (mut col, mut run_start, mut run_color, mut tk, mut i) = (0usize, None::<usize>, PLAIN, 0usize, 0usize);
        while i < bytes.len() && col < MAX_CHARS {
            let (v, len) = decode(&bytes, i);
            while tk < tokens.len() && tokens[tk].range.end <= i {
                tk += 1;
            }
            let color = match tokens.get(tk) {
                Some(t) if t.range.start <= i && t.token_type != TokenType::Plain => token_index(t.token_type) as u8,
                _ => PLAIN,
            };
            let w = if v == 9 {
                tab - col % tab
            } else if self.m().proportional {
                lightwrite_core::CharWidth::cells(v)
            } else {
                self.widths.cells(v).div_ceil(self.m().cells_per_space)
            };
            let blank = v == 32 || v == 9 || v == 0x3000;
            if blank || color != run_color {
                if let Some(s) = run_start {
                    out.push((s as u32, (col - s) as u32, run_color));
                }
                run_start = (!blank).then_some(col);
                run_color = color;
            } else if run_start.is_none() {
                run_start = Some(col);
            }
            col += w;
            i += len;
        }
        if let Some(s) = run_start {
            out.push((s as u32, (col - s) as u32, run_color));
        }
        // Lines whose highlight state is not known yet are drawn again later, with colors.
        if known {
            if self.minimap.lines.len() > 20_000 {
                self.minimap.clear();
            }
            self.minimap.lines.insert(line, out.clone());
        }
        out
    }

    /// The blocks of the lines shown in the minimap, from its first line.
    pub(crate) fn minimap_lines(&mut self) -> (usize, Vec<Blocks>) {
        let top = self.minimap_top(self.editor_viewport());
        let end = self.model.table().line_count().min(top + self.minimap_capacity() + 1);
        self.schedule_highlight(end.saturating_sub(1));
        (top, (top..end).map(|l| self.minimap_blocks(l)).collect())
    }

    /// x of the caret's column for the ruler (the rectangle's head while there is one).
    pub(crate) fn ruler_caret_x(&mut self) -> f32 {
        let cells = match self.rect {
            Some(r) => r.head_cell,
            None => self.visual_of(self.head()).1,
        };
        (self.origin_x() + cells * self.m().cell as f64) as f32
    }
}

/// Draws the ruler over the top strip (`w` wide, `h` high).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn draw_ruler(
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    dw: &IDWriteFactory,
    format: &IDWriteTextFormat,
    colors: &crate::settings::ThemeColors,
    text_left: f32,
    right: f32,
    origin: f64,
    half: f32,
    caret_x: f32,
) {
    let h = RULER_HEIGHT;
    unsafe {
        brush.SetColor(&colors.gutter_bg);
        rt.FillRectangle(&rect(0.0, 0.0, right, h), brush);
        brush.SetColor(&colors.gutter_border);
        rt.FillRectangle(&rect(0.0, h - 1.0, right, h), brush);
        if text_left > 0.0 {
            rt.FillRectangle(&rect(text_left - 1.0, 0.0, text_left, h), brush);
        }
        rt.PushAxisAlignedClip(&rect(text_left, 0.0, right, h), D2D1_ANTIALIAS_MODE_ALIASED);
        brush.SetColor(&colors.selection);
        rt.FillRectangle(&rect(caret_x.round(), 0.0, caret_x.round() + half.round().max(1.0), h - 1.0), brush);
        let first = (((text_left as f64 - origin) / half as f64).floor() as i64 - 1).max(0);
        let last = ((right as f64 - origin) / half as f64).ceil() as i64 + 1;
        brush.SetColor(&colors.gutter_fg);
        for col in first..=last {
            let x = (origin + col as f64 * half as f64).floor() as f32;
            let len = if col % 10 == 0 { h - 3.0 } else if col % 5 == 0 { 6.0 } else { 3.0 };
            rt.FillRectangle(&rect(x, h - 1.0 - len, x + 1.0, h - 1.0), brush);
        }
        // Numbers at every tenth column, right of the tick (from a little left: a label is wider than a column).
        let mut col = ((first - 4).max(0) / 10 * 10).max(10);
        while col <= last + 10 {
            let x = (origin + col as f64 * half as f64).floor() as f32;
            let units: Vec<u16> = col.to_string().encode_utf16().collect();
            if let Ok(layout) = dw.CreateTextLayout(&units, format, 60.0, h) {
                rt.DrawTextLayout(Vector2 { X: x + 2.0, Y: 1.0 }, &layout, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            col += 10;
        }
        rt.PopAxisAlignedClip();
    }
}

/// Draws the minimap in the column from `left` to `right`, `h` high.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn draw_minimap(
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    colors: &crate::settings::ThemeColors,
    left: f32,
    right: f32,
    h: f32,
    lines: &[Blocks],
    region: (f32, f32),
) {
    unsafe {
        brush.SetColor(&colors.bg);
        rt.FillRectangle(&rect(left, 0.0, right, h), brush);
        brush.SetColor(&colors.gutter_border);
        rt.FillRectangle(&rect(left, 0.0, left + 1.0, h), brush);
        let plain = with_alpha(colors.fg, 0.45);
        let bh = (LINE_PITCH - 1.0).max(1.0);
        let x0 = left + 6.0;
        for (k, blocks) in lines.iter().enumerate() {
            let y = k as f32 * LINE_PITCH;
            if y > h {
                break;
            }
            for &(start, cols, color) in blocks {
                let c = if color == PLAIN { plain } else { with_alpha(colors.tokens[color as usize], 0.8) };
                brush.SetColor(&c);
                let x = x0 + start as f32 * CHAR_WIDTH;
                let w = (cols as f32 * CHAR_WIDTH).max(1.0);
                rt.FillRectangle(&rect(x, y, (x + w).min(right), y + bh), brush);
            }
        }
        let (vy, vh) = region;
        brush.SetColor(&with_alpha(colors.fg, 0.08));
        rt.FillRectangle(&rect(left + 1.0, vy, right, vy + vh), brush);
        brush.SetColor(&with_alpha(colors.fg, 0.18));
        rt.FillRectangle(&rect(left + 1.0, vy, right, vy + 1.0), brush);
        rt.FillRectangle(&rect(left + 1.0, vy + vh - 1.0, right, vy + vh), brush);
    }
}
