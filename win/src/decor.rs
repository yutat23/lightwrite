//! What the editor shows besides the text itself: syntax colors (highlighted a little at a time,
//! as the Mac app does), the display options from the settings (line numbers, current line,
//! invisibles, page guide, caret), and the caret blink.

use std::rc::Rc;
use std::time::Duration;

use lightwrite_core::syntax::{SyntaxHighlighter, Token, TokenType};
use lightwrite_editor::settings::{AppSettings, InvisibleSettings};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::UI::WindowsAndMessaging::{GetCaretBlinkTime, KillTimer, SetTimer};
use windows_numerics::Vector2;

use crate::file;
use crate::render::RowText;
use crate::settings;
use crate::view::View;

pub(crate) const TIMER_HIGHLIGHT: usize = 4;
pub(crate) const TIMER_BLINK: usize = 5;

/// The display options of the settings that drawing reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Display {
    pub line_numbers: bool,
    pub current_line: bool,
    pub invisibles: InvisibleSettings,
    pub page_guide: Option<usize>,
    pub caret_blink: bool,
    pub caret_width: f32,
    pub ruler: bool,
    pub minimap: bool,
    pub ligatures: bool,
    pub scroll_past_end: bool,
    /// Scroll bars in lanes of their own (otherwise over the text, shown while scrolling).
    pub always_scroll_bars: bool,
}

impl Display {
    pub(crate) fn from_settings(s: &AppSettings) -> Display {
        Display {
            line_numbers: s.show_line_numbers,
            current_line: s.highlight_current_line,
            invisibles: s.invisibles,
            page_guide: s.show_page_guide.then_some(s.page_guide_column),
            caret_blink: s.caret_blink,
            caret_width: (s.caret_width as f32).clamp(1.0, 6.0),
            ruler: s.show_ruler,
            minimap: s.show_minimap,
            ligatures: s.use_ligatures,
            scroll_past_end: s.scroll_past_end,
            always_scroll_bars: s.always_show_scroll_bars,
        }
    }

    pub(crate) fn any_invisibles(&self) -> bool {
        self.invisibles != InvisibleSettings::all_off()
    }
}

/// Index of a token type in `TokenType::ALL` (and in the theme's token colors).
pub(crate) fn token_index(t: TokenType) -> usize {
    TokenType::ALL.iter().position(|&x| x == t).unwrap_or(0)
}

impl View {
    /// Sets the document's language: highlighting, the comment of "toggle comment", and the
    /// language's tab settings (Mac `languageDidChange`).
    pub(crate) fn set_language(&mut self, name: Option<String>) {
        let s = settings::current();
        let switch_wrap = (self.doc.language_name.as_deref() == Some("Markdown")) != (name.as_deref() == Some("Markdown"));
        self.doc.language_name = name;
        if switch_wrap { self.set_wrap(self.doc.initial_wrap_enabled(&s)); }
        let lang = self
            .doc
            .language_name
            .as_deref()
            .and_then(|n| file::language_registry().language(n));
        self.comment_prefix = lang
            .as_ref()
            .and_then(|l| l.definition().comment_prefix.clone());
        let enabled = self
            .doc
            .should_enable_highlighting(s.large_file_threshold_mb);
        self.highlighter = lang.filter(|_| enabled).map(SyntaxHighlighter::new);
        self.minimap.clear();
        self.token_cache.clear();
        self.soft_tabs = s.soft_tabs_for(self.doc.language_name.as_deref());
        let tab_width = s.tab_width_for(self.doc.language_name.as_deref());
        if tab_width != self.tab_width {
            self.tab_width = tab_width;
            self.reconfigure(false);
        }
        self.status_changed = true;
        self.invalidate();
    }

    /// Tokens of the visible lines `lines` (bytes as shown), and whether any line's start state is
    /// not known yet (its colors are provisional until the highlighter catches up).
    pub(crate) fn tokens_for(&mut self, lines: &[(usize, &[u8])]) -> (Vec<Rc<Vec<Token>>>, bool) {
        let mut pending = false;
        let comp_line = self.comp.as_ref().map(|c| c.line);
        let mut out = Vec::with_capacity(lines.len());
        for &(line, bytes) in lines {
            let known = self.highlighter.as_ref().is_some_and(|h| h.state_at_line(line).is_some());
            pending |= !known;
            // The line under a composition is shown with it: not the cached text.
            out.push(self.line_tokens(line, bytes, known && comp_line != Some(line)));
        }
        (out, pending)
    }

    /// Tokens of `line` (`bytes`), from the cache when `cache` (its start state is known and the
    /// bytes are the document's). Painting asks again on every frame (the caret blinks).
    pub(crate) fn line_tokens(&mut self, line: usize, bytes: &[u8], cache: bool) -> Rc<Vec<Token>> {
        let Some(h) = self.highlighter.as_mut() else { return Rc::new(Vec::new()) };
        let state = h.state_at_line(line);
        if cache {
            if let Some((s, t)) = self.token_cache.get(&line) {
                if Some(*s) == state {
                    return Rc::clone(t);
                }
            }
        }
        let tokens = Rc::new(h.tokens(bytes, line));
        if let (true, Some(s)) = (cache, state) {
            if self.token_cache.len() > 4096 {
                self.token_cache.clear();
            }
            self.token_cache.insert(line, (s, Rc::clone(&tokens)));
        }
        tokens
    }

    /// The text changed from `line` on: its colors and minimap blocks are made again.
    pub(crate) fn forget_lines_from(&mut self, line: usize) {
        self.token_cache.retain(|&l, _| l < line);
        self.minimap.invalidate_from(line);
    }

    /// Starts highlighting up to `line` in the background (a few milliseconds per timer tick).
    pub(crate) fn schedule_highlight(&mut self, line: usize) {
        let Some(h) = self.highlighter.as_ref() else {
            return;
        };
        // The last line's state is known once `valid_lines` reaches the line count.
        let line = line.min(self.model.table().line_count().saturating_sub(1));
        if h.valid_lines() > line || self.highlighting {
            return;
        }
        self.highlight_target = line;
        self.highlighting = true;
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_HIGHLIGHT, 1, None);
        }
    }

    pub(crate) fn highlight_tick(&mut self) {
        let target = self.highlight_target;
        let done = match self.highlighter.as_mut() {
            Some(h) => h.advance(self.model.table(), target, Duration::from_millis(8)),
            None => true,
        };
        if done {
            self.highlighting = false;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_HIGHLIGHT);
            }
            self.invalidate();
        }
    }

    /// Takes the settings: display options, colors, fonts, tab settings and wrapping.
    pub(crate) fn apply_settings(&mut self) {
        let s = settings::current();
        let display = Display::from_settings(&s);
        let gutter_changed = display.line_numbers != self.display.line_numbers
            || display.minimap != self.display.minimap
            || display.ruler != self.display.ruler
            || display.always_scroll_bars != self.display.always_scroll_bars;
        self.display = display;
        self.colors = settings::active_colors();
        let size = (s.font_size as f32).clamp(6.0, 72.0);
        let fonts_changed = settings::font_family(&s) != self.font_family
            || (s.line_spacing as f32) != self.line_spacing
            || s.full_width_grid != self.widths.full_width_grid()
            || size != self.base_font_size;
        if fonts_changed {
            // A changed default size also resets a window's own zoom.
            let size = if size != self.base_font_size {
                size
            } else {
                self.font_size
            };
            self.base_font_size = (s.font_size as f32).clamp(6.0, 72.0);
            self.rebuild_fonts(size, s.full_width_grid);
        }
        let lang = self.doc.language_name.clone();
        self.set_language(lang);
        if gutter_changed {
            self.reconfigure(false);
        }
        self.reset_blink();
        self.scrollbars_changed = true;
        self.invalidate();
    }

    // MARK: Caret blink

    /// Shows the caret and restarts its blinking (after typing, moving or clicking).
    pub(crate) fn reset_blink(&mut self) {
        self.caret_on = true;
        let ms = unsafe { GetCaretBlinkTime() };
        // INFINITE (u32::MAX) means the user turned blinking off.
        if self.focused && self.display.caret_blink && ms != u32::MAX && ms > 0 {
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_BLINK, ms, None);
            }
        } else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_BLINK);
            }
        }
    }

    pub(crate) fn blink_tick(&mut self) {
        self.caret_on = !self.caret_on;
        self.invalidate_carets();
    }

    pub(crate) fn set_focused(&mut self, on: bool) {
        self.focused = on;
        self.reset_blink();
        self.invalidate();
    }

    fn invalidate_carets(&self) {
        // The carets can be anywhere on the screen (several cursors): the whole view.
        self.invalidate();
    }
}

/// Draws the marks of tabs, spaces and full-width spaces in a drawn run (Mac `drawInvisibles`).
/// `x_of(cell)` gives the x of a cell of the row.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn draw_invisibles(
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    inv: &InvisibleSettings,
    bytes: &[u8],
    run: &RowText,
    x_of: impl Fn(usize) -> f32,
    half: f32,
    y: f32,
    lh: f32,
) {
    let my = y + lh / 2.0;
    let mut last = usize::MAX;
    for (k, &b) in run.unit_byte.iter().enumerate().take(run.units.len()) {
        if b == last {
            continue;
        }
        last = b;
        let x = x_of(run.start_cell + run.unit_cell[k] as usize);
        let at = &bytes[b.min(bytes.len())..];
        unsafe {
            match at.first() {
                Some(9) if inv.tabs => {
                    let mx = x + half * 0.25;
                    let p0 = Vector2 {
                        X: mx,
                        Y: my - half * 0.3,
                    };
                    let p1 = Vector2 {
                        X: mx + half * 0.35,
                        Y: my,
                    };
                    let p2 = Vector2 {
                        X: mx,
                        Y: my + half * 0.3,
                    };
                    rt.DrawLine(p0, p1, brush, 1.0, None);
                    rt.DrawLine(p1, p2, brush, 1.0, None);
                }
                Some(0x20) if inv.spaces => {
                    let d = (half * 0.18).max(1.5);
                    let e = D2D1_ELLIPSE {
                        point: Vector2 {
                            X: x + half / 2.0,
                            Y: my,
                        },
                        radiusX: d / 2.0,
                        radiusY: d / 2.0,
                    };
                    rt.FillEllipse(&e, brush);
                }
                Some(0xE3) if inv.fullwidth_spaces && at.starts_with(&[0xE3, 0x80, 0x80]) => {
                    let s = half * 1.3;
                    let left = x + half - s / 2.0 + 0.5;
                    let top = y + (lh - s) / 2.0 + 0.5;
                    let r = D2D_RECT_F {
                        left,
                        top,
                        right: left + s - 1.0,
                        bottom: top + s - 1.0,
                    };
                    rt.DrawRectangle(&r, brush, 1.0, None);
                }
                _ => {}
            }
        }
    }
}

/// Draws a small symbol (the line end "↵", "[EOF]") in the invisibles' color.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn draw_symbol(
    rt: &ID2D1RenderTarget,
    dw: &IDWriteFactory,
    format: &IDWriteTextFormat,
    brush: &ID2D1SolidColorBrush,
    s: &str,
    x: f32,
    y: f32,
    lh: f32,
) {
    let units: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        if let Ok(layout) = dw.CreateTextLayout(&units, format, 200.0, lh) {
            rt.DrawTextLayout(
                Vector2 { X: x, Y: y },
                &layout,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
    }
}

/// Gives each token of a drawn run its color brush (DirectWrite then splits the glyph runs there).
pub(crate) fn color_tokens(
    layout: &IDWriteTextLayout,
    run: &RowText,
    tokens: &[Token],
    brushes: &[ID2D1SolidColorBrush],
) {
    let (Some(&first), Some(&end)) = (run.unit_byte.first(), run.unit_byte.last()) else {
        return;
    };
    let n = run.units.len();
    // Only the tokens of the drawn part of the line.
    let from = tokens.partition_point(|t| t.range.end <= first);
    for t in &tokens[from..] {
        if t.range.start >= end {
            break;
        }
        if t.token_type == TokenType::Plain {
            continue;
        }
        let a = run.unit_byte[..n].partition_point(|&b| b < t.range.start);
        let b = run.unit_byte[..n].partition_point(|&b| b < t.range.end);
        if b > a {
            if let Some(brush) = brushes.get(token_index(t.token_type)) {
                let range = DWRITE_TEXT_RANGE {
                    startPosition: a as u32,
                    length: (b - a) as u32,
                };
                unsafe {
                    let _ = layout.SetDrawingEffect(brush, range);
                }
            }
        }
    }
}
