//! Throwaway prototype for the Windows port (docs/WINDOWS-PORT.md, stage 1a).
//!
//! Checks two risks before the real port:
//! - Text drawn on a cell grid with DirectWrite: shaping and font fallback come from
//!   `IDWriteTextLayout`, and a custom `IDWriteTextRenderer` moves each glyph cluster to its
//!   cell position (the macOS build does the same with Core Text).
//! - Japanese input through IMM32 with inline composition and a correctly placed candidate window.
//!
//! Environment variables (for automated checks):
//! - `LW_PROTO_FILE`        UTF-8 file to open (else a built-in sample)
//! - `LW_PROTO_FONT`, `LW_PROTO_SIZE`   font family and size in DIPs
//! - `LW_PROTO_CJK_FONT`    comma-separated fonts for CJK text (default "BIZ UDGothic,MS Gothic")
//! - `LW_PROTO_LOG`         append IME events and results to this file
//! - `LW_PROTO_IME_ON=1`    turn the IME on (hiragana) at startup
//! - `LW_PROTO_CARET=l:c`   initial caret (0-based line, UTF-16 column)
//! - `LW_PROTO_SCROLL=n`    initial top line
//! - `LW_PROTO_GRID=1`      draw the half-width column grid
//! - `LW_PROTO_SNAP=1`      snap full-width characters to two half-width columns
//! - `LW_PROTO_BENCH=1`     run the scroll benchmark after the first paint, then log the result
//! - `LW_PROTO_EXIT_AFTER=s` log the caret line and quit after `s` seconds
//!
//! An argument `@path` reads `KEY=VALUE` lines (UTF-8) from a file into the environment first.
//!
//! Keys: arrows, Home/End, PageUp/PageDown, Backspace, Delete, Enter; F2 grid, F3 snap, F5 benchmark.
#![windows_subsystem = "windows"]
#![allow(non_snake_case)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::time::Instant;

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::Ime::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

/// A cell is 1/6 of a half-width character, as in the macOS build.
const CELLS_PER_HALF: u32 = 6;
const TAB_WIDTH: u32 = 4;
const TOP_INSET: f32 = 4.0;
const TEXT_INSET: f32 = 8.0;
const WM_APP_BENCH: u32 = WM_APP + 1;
const TIMER_EXIT: usize = 1;

// "Paper" theme colors.
const BG: u32 = 0xFCFCFB;
const FG: u32 = 0x24292F;
const CURRENT_LINE: u32 = 0xF2F4F7;
const CARET: u32 = 0x1F6FEB;
const GUTTER_BG: u32 = 0xF7F7F5;
const GUTTER_FG: u32 = 0xA0A6AD;
const GUTTER_CURRENT: u32 = 0x3B4148;
const GUTTER_BORDER: u32 = 0xECECEA;
const TARGET_CLAUSE: u32 = 0xB4D7FF;
const GRID: u32 = 0xE8E8E6;

fn color(hex: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 255) as f32 / 255.0,
        g: ((hex >> 8) & 255) as f32 / 255.0,
        b: (hex & 255) as f32 / 255.0,
        a: 1.0,
    }
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

fn log(s: &str) {
    if let Ok(path) = std::env::var("LW_PROTO_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{s}");
        }
    }
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).map(|v| !v.is_empty() && v != "0").unwrap_or(false)
}

const SAMPLE: &str = "LightWrite Windows prototype — 桁そろえと IME の確認\n\
ASCII:      0123456789 abcdefghij ABCDEFGHIJ\n\
全角:       日本語テキストエディタ、かなカナ漢字。\n\
混在:       abc日本def語ghi\n\
半角カナ:   ｱｲｳｴｵ ﾊﾟﾋﾟﾌﾟ\n\
全角空白:   [　] 全角数字 ０１２３\n\
\tタブ1\tタブ2\tend\n\
a\tbb\tccc\tdddd\t|\n\
結合文字:   e\u{0301} a\u{0308} が(か\u{3099})\n\
サロゲート: 𠮷野家 𩸽\n\
絵文字:     😀 👍🏽 🇯🇵 👨‍👩‍👧 ✔\u{FE0F}\n\
双方向:     abc עברית def العربية\n\
罫線:       ┌──┬──┐ │ab│あ│ └──┴──┘\n\
\n\
ここにカーソルを置いて日本語を入力: ";

// MARK: Text geometry

#[derive(Clone, Copy)]
struct Metrics {
    half: f32,
    cell: f32,
    line_height: f32,
}

/// One laid-out line: the DirectWrite layout plus our own cell positions.
struct Geom {
    layout: IDWriteTextLayout,
    /// Cell position of each UTF-16 unit (units inside a cluster share the cluster's start); len = text + 1.
    unit_cell: Vec<u32>,
    /// Cluster boundaries in UTF-16 units, ascending, from 0 to the text length.
    bounds: Vec<u32>,
}

impl Geom {
    fn cell_at(&self, unit: usize) -> u32 {
        self.unit_cell[unit.min(self.unit_cell.len() - 1)]
    }

    fn nearest_bound(&self, cell: f32) -> usize {
        let mut best = 0usize;
        let mut best_d = f32::MAX;
        for &b in &self.bounds {
            let d = (self.unit_cell[b as usize] as f32 - cell).abs();
            if d < best_d {
                best_d = d;
                best = b as usize;
            }
        }
        best
    }

    fn prev_bound(&self, unit: usize) -> usize {
        self.bounds.iter().rev().map(|&b| b as usize).find(|&b| b < unit).unwrap_or(0)
    }

    fn next_bound(&self, unit: usize) -> usize {
        self.bounds.iter().map(|&b| b as usize).find(|&b| b > unit).unwrap_or(unit)
    }
}

fn cells_for_width(m: &Metrics, width: f32, snap: bool) -> u32 {
    if width < 0.01 {
        0
    } else if snap {
        if width > m.half * 1.4 { CELLS_PER_HALF * 2 } else { CELLS_PER_HALF }
    } else {
        ((width / m.cell).round() as u32).clamp(CELLS_PER_HALF / 2, CELLS_PER_HALF * 2)
    }
}

fn build_geom(dw: &IDWriteFactory, format: &IDWriteTextFormat, m: &Metrics, snap: bool, text: &[u16]) -> Result<Geom> {
    // Tabs are laid out as spaces (we place them ourselves); other controls become visible pictures.
    let render: Vec<u16> = text
        .iter()
        .map(|&c| if c == 9 { 32 } else if c < 32 { 0x2400 + c } else { c })
        .collect();
    unsafe {
        let layout = dw.CreateTextLayout(&render, format, 1.0e7, m.line_height)?;
        layout.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let mut n = 0u32;
        let _ = layout.GetClusterMetrics(None, &mut n); // E_NOT_SUFFICIENT_BUFFER: just the count
        let mut cms = vec![DWRITE_CLUSTER_METRICS::default(); n as usize];
        if n > 0 {
            layout.GetClusterMetrics(Some(&mut cms), &mut n)?;
        }
        let mut unit_cell = vec![0u32; text.len() + 1];
        let mut bounds = Vec::with_capacity(cms.len() + 1);
        let (mut pos, mut cell) = (0usize, 0u32);
        for cm in &cms {
            let len = cm.length as usize;
            if len == 0 || pos + len > text.len() {
                break;
            }
            bounds.push(pos as u32);
            for u in &mut unit_cell[pos..pos + len] {
                *u = cell;
            }
            let cells = if text[pos] == 9 {
                let tab = TAB_WIDTH * CELLS_PER_HALF;
                tab - cell % tab
            } else {
                cells_for_width(m, cm.width, snap)
            };
            cell += cells;
            pos += len;
        }
        for u in &mut unit_cell[pos..] {
            *u = cell;
        }
        bounds.push(text.len() as u32);
        Ok(Geom { layout, unit_cell, bounds })
    }
}

fn cjk_fallback(dw2: &IDWriteFactory2, families: &str) -> Result<IDWriteFontFallback> {
    unsafe {
        let builder = dw2.CreateFontFallbackBuilder()?;
        let ranges = [
            (0x2E80, 0x2FDF), (0x3000, 0x30FF), (0x3100, 0x33FF), (0x3400, 0x4DBF), (0x4E00, 0x9FFF),
            (0xF900, 0xFAFF), (0xFE30, 0xFE4F), (0xFF00, 0xFFEF), (0x20000, 0x3FFFF),
        ]
        .map(|(first, last)| DWRITE_UNICODE_RANGE { first, last });
        let names: Vec<HSTRING> = families.split(',').map(|f| HSTRING::from(f.trim())).collect();
        let ptrs: Vec<*const u16> = names.iter().map(|h| h.as_ptr()).collect();
        builder.AddMapping(&ranges, &ptrs, None, PCWSTR::null(), PCWSTR::null(), 1.0)?;
        builder.AddMappings(&dw2.GetSystemFontFallback()?)?;
        builder.CreateFontFallback()
    }
}

// MARK: Cell-grid text renderer

/// Passed through `IDWriteTextLayout::Draw` as the client drawing context.
struct DrawCtx<'a> {
    rt: &'a ID2D1RenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    color_brush: &'a ID2D1SolidColorBrush,
    dw2: Option<&'a IDWriteFactory2>,
    unit_cell: &'a [u32],
    origin_x: f32,
    cell: f32,
    pixels_per_dip: f32,
}

#[implement(IDWriteTextRenderer)]
struct CellRenderer;

impl IDWritePixelSnapping_Impl for CellRenderer_Impl {
    fn IsPixelSnappingDisabled(&self, _ctx: *const c_void) -> Result<BOOL> {
        Ok(FALSE)
    }

    fn GetCurrentTransform(&self, _ctx: *const c_void, transform: *mut DWRITE_MATRIX) -> Result<()> {
        unsafe { *transform = DWRITE_MATRIX { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, dx: 0.0, dy: 0.0 } };
        Ok(())
    }

    fn GetPixelsPerDip(&self, ctx: *const c_void) -> Result<f32> {
        // SAFETY: `ctx` is the `DrawCtx` passed to `IDWriteTextLayout::Draw`, alive for the call.
        Ok(unsafe { (*(ctx as *const DrawCtx)).pixels_per_dip })
    }
}

impl IDWriteTextRenderer_Impl for CellRenderer_Impl {
    fn DrawGlyphRun(
        &self,
        ctx: *const c_void,
        baseline_x: f32,
        baseline_y: f32,
        mode: DWRITE_MEASURING_MODE,
        run: *const DWRITE_GLYPH_RUN,
        desc: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _effect: Ref<IUnknown>,
    ) -> Result<()> {
        // SAFETY: DirectWrite passes valid run/description pointers for the duration of the call;
        // `ctx` is our `DrawCtx`.
        unsafe {
            let ctx = &*(ctx as *const DrawCtx);
            let r = &*run;
            let d = &*desc;
            let n = r.glyphCount as usize;
            if n == 0 {
                return Ok(());
            }
            if r.bidiLevel & 1 == 1 {
                // Right-to-left runs keep DirectWrite's placement (outside the cell model for now).
                return draw_run(ctx, baseline_x, baseline_y, r, d, mode);
            }
            let adv = std::slice::from_raw_parts(r.glyphAdvances, n);
            let cmap = std::slice::from_raw_parts(d.clusterMap, d.stringLength as usize);
            // Absolute x of each glyph: each cluster starts at its cell, centered if its natural width differs.
            let mut x = vec![0f32; n];
            let mut i = 0usize;
            while i < cmap.len() {
                let g0 = cmap[i] as usize;
                let mut j = i + 1;
                while j < cmap.len() && cmap[j] as usize == g0 {
                    j += 1;
                }
                let g1 = if j < cmap.len() { cmap[j] as usize } else { n };
                let tp = d.textPosition as usize;
                let c0 = ctx.unit_cell[(tp + i).min(ctx.unit_cell.len() - 1)];
                let c1 = ctx.unit_cell[(tp + j).min(ctx.unit_cell.len() - 1)];
                let target = c1.saturating_sub(c0) as f32 * ctx.cell;
                let natural: f32 = adv[g0..g1.max(g0)].iter().sum();
                let slack = target - natural;
                let mut gx = ctx.origin_x + c0 as f32 * ctx.cell + if slack.abs() > 0.5 { slack / 2.0 } else { 0.0 };
                for g in g0..g1.min(n) {
                    x[g] = gx;
                    gx += adv[g];
                }
                i = j;
            }
            let advances: Vec<f32> = (0..n).map(|g| if g + 1 < n { x[g + 1] - x[g] } else { adv[g] }).collect();
            let mut moved: DWRITE_GLYPH_RUN = std::ptr::read(run);
            moved.glyphAdvances = advances.as_ptr();
            draw_run(ctx, x[0], baseline_y, &moved, d, mode)
        }
    }

    fn DrawUnderline(&self, _: *const c_void, _: f32, _: f32, _: *const DWRITE_UNDERLINE, _: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }

    fn DrawStrikethrough(&self, _: *const c_void, _: f32, _: f32, _: *const DWRITE_STRIKETHROUGH, _: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }

    fn DrawInlineObject(&self, _: *const c_void, _: f32, _: f32, _: Ref<IDWriteInlineObject>, _: BOOL, _: BOOL, _: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
}

/// Draws a glyph run, splitting color glyphs (emoji) into their colored layers.
unsafe fn draw_run(ctx: &DrawCtx, x: f32, y: f32, run: &DWRITE_GLYPH_RUN, desc: &DWRITE_GLYPH_RUN_DESCRIPTION, mode: DWRITE_MEASURING_MODE) -> Result<()> {
    unsafe {
        if let Some(f2) = ctx.dw2 {
            match f2.TranslateColorGlyphRun(x, y, run, Some(desc), mode, None, 0) {
                Ok(layers) => {
                    while layers.MoveNext()?.as_bool() {
                        let cr = &*layers.GetCurrentRun()?;
                        let brush = if cr.paletteIndex == 0xFFFF {
                            ctx.brush
                        } else {
                            let c = cr.runColor;
                            ctx.color_brush.SetColor(&D2D1_COLOR_F { r: c.r, g: c.g, b: c.b, a: c.a });
                            ctx.color_brush
                        };
                        ctx.rt.DrawGlyphRun(Vector2 { X: cr.baselineOriginX, Y: cr.baselineOriginY }, &cr.glyphRun, brush, mode);
                    }
                    return Ok(());
                }
                Err(e) if e.code() == DWRITE_E_NOCOLOR => {}
                Err(e) => return Err(e),
            }
        }
        ctx.rt.DrawGlyphRun(Vector2 { X: x, Y: y }, run, ctx.brush, mode);
        Ok(())
    }
}

// MARK: App state

struct Comp {
    text: Vec<u16>,
    attrs: Vec<u8>,
    cursor: usize,
}

struct Target {
    rt: ID2D1HwndRenderTarget,
    fg: ID2D1SolidColorBrush,
    color: ID2D1SolidColorBrush,
    misc: ID2D1SolidColorBrush,
}

#[derive(Default)]
struct Stats {
    paints: u32,
    total_ms: f64,
    max_ms: f64,
    layout_ms: f64,
}

struct App {
    hwnd: HWND,
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    dw2: Option<IDWriteFactory2>,
    format: IDWriteTextFormat,
    gutter_format: IDWriteTextFormat,
    renderer: IDWriteTextRenderer,
    target: Option<Target>,
    dpi: f32,
    m: Metrics,
    snap: bool,
    show_grid: bool,
    lines: Vec<Vec<u16>>,
    geoms: Vec<Option<Geom>>,
    caret: (usize, usize),
    goal: Option<u32>,
    scroll: (f32, f32),
    comp: Option<Comp>,
    stats: Stats,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` with the app state; `None` if it is missing or already borrowed (re-entrant message).
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        guard.as_mut().map(f)
    })
}

impl App {
    fn new(hwnd: HWND, text: String) -> Result<App> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let dw2 = dw.cast::<IDWriteFactory2>().ok();
            let family = std::env::var("LW_PROTO_FONT").unwrap_or_else(|_| "Consolas".into());
            let size: f32 = std::env::var("LW_PROTO_SIZE").ok().and_then(|s| s.parse().ok()).unwrap_or(15.0);
            let format = dw.CreateTextFormat(&HSTRING::from(family.as_str()), None, DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("ja-jp"))?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            // Windows falls back to the proportional "Yu Gothic UI" for Japanese; prefer monospaced CJK fonts.
            if let Some(f2) = &dw2 {
                let cjk = std::env::var("LW_PROTO_CJK_FONT").unwrap_or_else(|_| "BIZ UDGothic,MS Gothic".into());
                let fallback = cjk_fallback(f2, &cjk)?;
                format.cast::<IDWriteTextFormat1>()?.SetFontFallback(&fallback)?;
            }
            // Measure the half-width advance and the natural line box with "0".
            let zero: Vec<u16> = "0".encode_utf16().collect();
            let probe = dw.CreateTextLayout(&zero, &format, 1000.0, 1000.0)?;
            let mut n = 1u32;
            let mut cm = [DWRITE_CLUSTER_METRICS::default()];
            probe.GetClusterMetrics(Some(&mut cm), &mut n)?;
            let mut lm = [DWRITE_LINE_METRICS::default()];
            probe.GetLineMetrics(Some(&mut lm), &mut n)?;
            let line_height = (lm[0].height * 1.3).round();
            let baseline = (lm[0].baseline + (line_height - lm[0].height) / 2.0).round();
            format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line_height, baseline)?;
            let half = cm[0].width;
            let m = Metrics { half, cell: half / CELLS_PER_HALF as f32, line_height };
            let gutter_format = dw.CreateTextFormat(&HSTRING::from(family.as_str()), None, DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("ja-jp"))?;
            gutter_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            gutter_format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line_height, baseline)?;

            let lines: Vec<Vec<u16>> = text
                .replace("\r\n", "\n")
                .split('\n')
                .map(|l| l.encode_utf16().collect())
                .collect();
            let count = lines.len();
            let mut app = App {
                hwnd,
                d2d,
                dw,
                dw2,
                format,
                gutter_format,
                renderer: CellRenderer.into(),
                target: None,
                dpi: GetDpiForWindow(hwnd) as f32,
                m,
                snap: env_flag("LW_PROTO_SNAP"),
                show_grid: env_flag("LW_PROTO_GRID"),
                lines,
                geoms: (0..count).map(|_| None).collect(),
                caret: (0, 0),
                goal: None,
                scroll: (0.0, 0.0),
                comp: None,
                stats: Stats::default(),
            };
            if let Some((l, c)) = std::env::var("LW_PROTO_CARET").ok().and_then(|s| {
                let (a, b) = s.split_once(':')?;
                Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?))
            }) {
                let l = l.min(app.lines.len() - 1);
                app.caret = (l, c.min(app.lines[l].len()));
            } else {
                let l = app.lines.len() - 1;
                app.caret = (l, app.lines[l].len());
            }
            if let Some(top) = std::env::var("LW_PROTO_SCROLL").ok().and_then(|s| s.parse::<f32>().ok()) {
                app.scroll.1 = top * app.m.line_height;
            }
            Ok(app)
        }
    }

    fn scale(&self) -> f32 {
        self.dpi / 96.0
    }

    fn gutter_width(&self) -> f32 {
        let digits = self.lines.len().to_string().len().max(3) as f32;
        (digits * self.m.half + self.m.half * 2.2).ceil()
    }

    fn origin_x(&self) -> f32 {
        self.gutter_width() + TEXT_INSET - self.scroll.0
    }

    fn line_y(&self, line: usize) -> f32 {
        TOP_INSET + line as f32 * self.m.line_height - self.scroll.1
    }

    fn client_size(&self) -> (f32, f32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        let s = self.scale();
        ((r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s)
    }

    fn ensure_geom(&mut self, line: usize) -> Result<()> {
        if self.geoms[line].is_none() {
            let t = Instant::now();
            let g = build_geom(&self.dw, &self.format, &self.m, self.snap, &self.lines[line])?;
            if std::env::var("LW_PROTO_DUMP").is_ok_and(|v| v == (line + 1).to_string()) {
                let mut n = 0u32;
                unsafe {
                    let _ = g.layout.GetClusterMetrics(None, &mut n);
                    let mut cms = vec![DWRITE_CLUSTER_METRICS::default(); n as usize];
                    let _ = g.layout.GetClusterMetrics(Some(&mut cms), &mut n);
                    let widths: Vec<String> = cms.iter().map(|c| format!("{}:{:.2}", c.length, c.width)).collect();
                    log(&format!("DUMP line {} {:?} half {:.2}\n  clusters {:?}\n  unit_cell {:?}", line + 1,
                        utf16(&self.lines[line]), self.m.half, widths, g.unit_cell));
                }
            }
            self.stats.layout_ms += t.elapsed().as_secs_f64() * 1000.0;
            self.geoms[line] = Some(g);
        }
        Ok(())
    }

    fn geom(&mut self, line: usize) -> Result<&Geom> {
        self.ensure_geom(line)?;
        Ok(self.geoms[line].as_ref().unwrap())
    }

    /// Layout of the caret line with the composition string inserted at the caret.
    fn comp_geom(&self) -> Result<Option<Geom>> {
        let Some(c) = &self.comp else { return Ok(None) };
        let (l, col) = self.caret;
        let mut text = self.lines[l][..col].to_vec();
        text.extend_from_slice(&c.text);
        text.extend_from_slice(&self.lines[l][col..]);
        Ok(Some(build_geom(&self.dw, &self.format, &self.m, self.snap, &text)?))
    }

    /// Caret (or composition position `comp_unit`) in client DIPs: (x, y of line top).
    fn caret_point(&mut self, comp_unit: Option<usize>) -> Result<(f32, f32)> {
        let (l, col) = self.caret;
        let cell = match (comp_unit, self.comp_geom()?) {
            (Some(u), Some(g)) => g.cell_at(col + u),
            (None, Some(g)) => g.cell_at(col + self.comp.as_ref().unwrap().cursor),
            _ => self.geom(l)?.cell_at(col),
        };
        Ok((self.origin_x() + cell as f32 * self.m.cell, self.line_y(l)))
    }

    fn caret_cell(&mut self) -> u32 {
        let (l, c) = self.caret;
        self.geom(l).map(|g| g.cell_at(c)).unwrap_or(0)
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn update_title(&mut self) {
        let col = self.caret_cell() / CELLS_PER_HALF + 1;
        let avg = if self.stats.paints > 0 { self.stats.total_ms / self.stats.paints as f64 } else { 0.0 };
        let title = format!(
            "LightWrite proto — 行 {}, 桁 {} | paint avg {:.2} ms, max {:.2} ms | F2 grid{} F3 snap{}",
            self.caret.0 + 1, col, avg, self.stats.max_ms,
            if self.show_grid { "●" } else { "○" }, if self.snap { "●" } else { "○" }
        );
        let hwnd = self.hwnd;
        // SetWindowTextW sends WM_SETTEXT synchronously; that path never borrows the state.
        unsafe {
            let _ = SetWindowTextW(hwnd, &HSTRING::from(title));
        }
    }

    // MARK: Rendering

    fn ensure_target(&mut self) -> Result<()> {
        if self.target.is_some() {
            return Ok(());
        }
        unsafe {
            let mut r = RECT::default();
            GetClientRect(self.hwnd, &mut r)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: self.dpi,
                dpiY: self.dpi,
                ..Default::default()
            };
            let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width: (r.right - r.left) as u32, height: (r.bottom - r.top) as u32 },
                presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            };
            let rt = self.d2d.CreateHwndRenderTarget(&props, &hprops)?;
            let fg = rt.CreateSolidColorBrush(&color(FG), None)?;
            let colorb = rt.CreateSolidColorBrush(&color(FG), None)?;
            let misc = rt.CreateSolidColorBrush(&color(FG), None)?;
            self.target = Some(Target { rt, fg, color: colorb, misc });
        }
        Ok(())
    }

    fn render(&mut self) -> Result<()> {
        let t0 = Instant::now();
        self.ensure_target()?;
        let (w, h) = self.client_size();
        let lh = self.m.line_height;
        let first = ((self.scroll.1 - TOP_INSET) / lh).floor().max(0.0) as usize;
        let last = (((self.scroll.1 + h) / lh).ceil() as usize + 1).min(self.lines.len());
        for i in first..last {
            self.ensure_geom(i)?;
        }
        let comp_geom = self.comp_geom()?;
        let gutter = self.gutter_width();
        let origin_x = self.origin_x();
        let t = self.target.as_ref().unwrap();
        let rt: &ID2D1RenderTarget = &t.rt;
        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&color(BG)));
            rt.PushAxisAlignedClip(&rect(gutter, 0.0, w, h), D2D1_ANTIALIAS_MODE_ALIASED);
            if self.show_grid {
                t.misc.SetColor(&color(GRID));
                let step = self.m.half;
                let mut col = (-origin_x / step).floor().max(0.0);
                loop {
                    let x = (origin_x + col * step).floor();
                    if x > w {
                        break;
                    }
                    rt.FillRectangle(&rect(x, 0.0, x + 1.0 / self.scale(), h), &t.misc);
                    col += 1.0;
                }
            }
            for i in first..last {
                let y = self.line_y(i);
                if i == self.caret.0 && self.comp.is_none() {
                    t.misc.SetColor(&color(CURRENT_LINE));
                    rt.FillRectangle(&rect(gutter, y, w, y + lh), &t.misc);
                }
                let geom = match (&comp_geom, i == self.caret.0) {
                    (Some(g), true) => g,
                    _ => self.geoms[i].as_ref().unwrap(),
                };
                if let (Some(c), true) = (&self.comp, i == self.caret.0) {
                    self.draw_comp_marks(rt, &t.misc, geom, c, origin_x, y);
                }
                let ctx = DrawCtx {
                    rt,
                    brush: &t.fg,
                    color_brush: &t.color,
                    dw2: self.dw2.as_ref(),
                    unit_cell: &geom.unit_cell,
                    origin_x,
                    cell: self.m.cell,
                    pixels_per_dip: self.scale(),
                };
                geom.layout.Draw(Some(&ctx as *const DrawCtx as *const c_void), &self.renderer, origin_x, y)?;
            }
            // Caret.
            let (l, col) = self.caret;
            let cell = match (&comp_geom, &self.comp) {
                (Some(g), Some(c)) => g.cell_at(col + c.cursor),
                _ => self.geoms.get(l).and_then(|g| g.as_ref()).map(|g| g.cell_at(col)).unwrap_or(0),
            };
            let cx = (origin_x + cell as f32 * self.m.cell).round();
            let cy = self.line_y(l);
            t.misc.SetColor(&color(CARET));
            rt.FillRectangle(&rect(cx - 1.0, cy, cx + 1.0, cy + lh), &t.misc);
            rt.PopAxisAlignedClip();

            // Gutter.
            t.misc.SetColor(&color(GUTTER_BG));
            rt.FillRectangle(&rect(0.0, 0.0, gutter, h), &t.misc);
            t.misc.SetColor(&color(GUTTER_BORDER));
            rt.FillRectangle(&rect(gutter - 1.0, 0.0, gutter, h), &t.misc);
            for i in first..last {
                let num: Vec<u16> = (i + 1).to_string().encode_utf16().collect();
                let layout = self.dw.CreateTextLayout(&num, &self.gutter_format, gutter - self.m.half * 1.1, lh)?;
                t.misc.SetColor(&color(if i == self.caret.0 { GUTTER_CURRENT } else { GUTTER_FG }));
                rt.DrawTextLayout(Vector2 { X: 0.0, Y: self.line_y(i) }, &layout, &t.misc, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            if let Err(e) = rt.EndDraw(None, None) {
                if e.code() == D2DERR_RECREATE_TARGET {
                    log("render target lost; recreating");
                    self.target = None;
                    self.invalidate();
                } else {
                    return Err(e);
                }
            }
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        self.stats.paints += 1;
        self.stats.total_ms += ms;
        self.stats.max_ms = self.stats.max_ms.max(ms);
        Ok(())
    }

    /// Target-clause background and clause underlines for the composition string.
    fn draw_comp_marks(&self, rt: &ID2D1RenderTarget, brush: &ID2D1SolidColorBrush, g: &Geom, c: &Comp, origin_x: f32, y: f32) {
        let col = self.caret.1;
        let lh = self.m.line_height;
        let mut k = 0;
        while k < c.text.len() {
            let a = c.attrs.get(k).copied().unwrap_or(0);
            let mut e = k + 1;
            while e < c.text.len() && c.attrs.get(e).copied().unwrap_or(0) == a {
                e += 1;
            }
            let x0 = origin_x + g.cell_at(col + k) as f32 * self.m.cell;
            let x1 = origin_x + g.cell_at(col + e) as f32 * self.m.cell;
            let target = a == ATTR_TARGET_CONVERTED as u8 || a == ATTR_TARGET_NOTCONVERTED as u8;
            unsafe {
                if a == ATTR_TARGET_CONVERTED as u8 {
                    brush.SetColor(&color(TARGET_CLAUSE));
                    rt.FillRectangle(&rect(x0, y + 1.0, x1, y + lh - 1.0), brush);
                }
                brush.SetColor(&color(FG));
                let th = if target { 2.0 } else { 1.0 };
                rt.FillRectangle(&rect(x0 + 1.0, y + lh - th - 1.0, x1 - 1.0, y + lh - 1.0), brush);
            }
            k = e;
        }
    }

    // MARK: Editing

    fn insert(&mut self, s: &[u16]) {
        let (l, c) = self.caret;
        self.lines[l].splice(c..c, s.iter().copied());
        self.geoms[l] = None;
        self.caret.1 = c + s.len();
        self.goal = None;
    }

    fn newline(&mut self) {
        let (l, c) = self.caret;
        let tail = self.lines[l].split_off(c);
        self.lines.insert(l + 1, tail);
        self.geoms[l] = None;
        self.geoms.insert(l + 1, None);
        self.caret = (l + 1, 0);
        self.goal = None;
    }

    fn backspace(&mut self) {
        let (l, c) = self.caret;
        if c > 0 {
            let p = self.geom(l).map(|g| g.prev_bound(c)).unwrap_or(c - 1);
            self.lines[l].drain(p..c);
            self.geoms[l] = None;
            self.caret.1 = p;
        } else if l > 0 {
            let cur = self.lines.remove(l);
            self.geoms.remove(l);
            let pl = self.lines[l - 1].len();
            self.lines[l - 1].extend(cur);
            self.geoms[l - 1] = None;
            self.caret = (l - 1, pl);
        }
        self.goal = None;
    }

    fn delete(&mut self) {
        let (l, c) = self.caret;
        if c < self.lines[l].len() {
            let n = self.geom(l).map(|g| g.next_bound(c)).unwrap_or(c + 1);
            self.lines[l].drain(c..n);
            self.geoms[l] = None;
        } else if l + 1 < self.lines.len() {
            let next = self.lines.remove(l + 1);
            self.geoms.remove(l + 1);
            self.lines[l].extend(next);
            self.geoms[l] = None;
        }
        self.goal = None;
    }

    fn move_vertical(&mut self, delta: isize) {
        let goal = match self.goal {
            Some(g) => g,
            None => self.caret_cell(),
        };
        let l = (self.caret.0 as isize + delta).clamp(0, self.lines.len() as isize - 1) as usize;
        let c = self.geom(l).map(|g| g.nearest_bound(goal as f32)).unwrap_or(0);
        self.caret = (l, c);
        self.goal = Some(goal);
    }

    fn key(&mut self, vk: u16) -> bool {
        let (l, c) = self.caret;
        let page = ((self.client_size().1 / self.m.line_height) as isize - 1).max(1);
        match VIRTUAL_KEY(vk) {
            VK_LEFT => {
                if c > 0 {
                    self.caret.1 = self.geom(l).map(|g| g.prev_bound(c)).unwrap_or(c - 1);
                } else if l > 0 {
                    self.caret = (l - 1, self.lines[l - 1].len());
                }
                self.goal = None;
            }
            VK_RIGHT => {
                if c < self.lines[l].len() {
                    self.caret.1 = self.geom(l).map(|g| g.next_bound(c)).unwrap_or(c + 1);
                } else if l + 1 < self.lines.len() {
                    self.caret = (l + 1, 0);
                }
                self.goal = None;
            }
            VK_UP => self.move_vertical(-1),
            VK_DOWN => self.move_vertical(1),
            VK_PRIOR => self.move_vertical(-page),
            VK_NEXT => self.move_vertical(page),
            VK_HOME => {
                self.caret.1 = 0;
                self.goal = None;
            }
            VK_END => {
                self.caret.1 = self.lines[l].len();
                self.goal = None;
            }
            VK_BACK => self.backspace(),
            VK_DELETE => self.delete(),
            VK_RETURN => self.newline(),
            VK_F2 => self.show_grid = !self.show_grid,
            VK_F3 => {
                self.snap = !self.snap;
                self.geoms.iter_mut().for_each(|g| *g = None);
            }
            _ => return false,
        }
        self.scroll_to_caret();
        true
    }

    fn scroll_to_caret(&mut self) {
        let (w, h) = self.client_size();
        let lh = self.m.line_height;
        let y = TOP_INSET + self.caret.0 as f32 * lh;
        if y < self.scroll.1 {
            self.scroll.1 = y - TOP_INSET;
        } else if y + lh > self.scroll.1 + h {
            self.scroll.1 = y + lh - h + TOP_INSET;
        }
        let x = self.caret_cell() as f32 * self.m.cell;
        let text_w = w - self.gutter_width() - TEXT_INSET - self.m.half * 2.0;
        if x < self.scroll.0 {
            self.scroll.0 = (x - self.m.half * 8.0).max(0.0);
        } else if x > self.scroll.0 + text_w {
            self.scroll.0 = x - text_w + self.m.half * 8.0;
        }
        self.clamp_scroll();
    }

    fn clamp_scroll(&mut self) {
        let max_y = (self.lines.len().saturating_sub(1)) as f32 * self.m.line_height;
        self.scroll.1 = self.scroll.1.clamp(0.0, max_y);
        self.scroll.0 = self.scroll.0.max(0.0);
    }

    fn click(&mut self, px: i32, py: i32) {
        let s = self.scale();
        let (x, y) = (px as f32 / s, py as f32 / s);
        let line = ((y + self.scroll.1 - TOP_INSET) / self.m.line_height).floor().max(0.0) as usize;
        let line = line.min(self.lines.len() - 1);
        let cell = (x - self.origin_x()) / self.m.cell;
        let c = self.geom(line).map(|g| g.nearest_bound(cell)).unwrap_or(0);
        self.caret = (line, c);
        self.goal = None;
    }

    // MARK: Benchmark

    fn bench(&mut self) -> String {
        let (_, h) = self.client_size();
        let visible = ((h / self.m.line_height) as usize).max(1);
        let pages = (self.lines.len() / visible).clamp(1, 200);
        let saved = (self.scroll, self.caret);
        let mut cold = Vec::new();
        self.stats.layout_ms = 0.0;
        for p in 0..pages {
            self.geoms.iter_mut().for_each(|g| *g = None);
            self.scroll.1 = (p * visible) as f32 * self.m.line_height;
            let t = Instant::now();
            let _ = self.render();
            cold.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let layout_per_page = self.stats.layout_ms / pages as f64;
        let mut warm = Vec::new();
        self.scroll.1 = 0.0;
        for _ in 0..300 {
            self.scroll.1 += self.m.line_height;
            self.clamp_scroll();
            let t = Instant::now();
            let _ = self.render();
            warm.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        (self.scroll, self.caret) = saved;
        let summary = |v: &mut Vec<f64>| {
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let avg = v.iter().sum::<f64>() / v.len() as f64;
            let p95 = v[(v.len() * 95 / 100).min(v.len() - 1)];
            format!("avg {:.2} ms, p95 {:.2} ms, max {:.2} ms", avg, p95, v[v.len() - 1])
        };
        format!(
            "BENCH lines/page={} | new page each frame (cold, {} frames): {} [layout {:.2} ms/page] | scroll 1 line (warm, 300 frames): {}",
            visible, pages, summary(&mut cold), layout_per_page, summary(&mut warm)
        )
    }

    fn ime_rects(&mut self) -> Option<(POINT, RECT)> {
        // Anchor the candidate window at the target clause if there is one, else at the caret.
        let unit = self.comp.as_ref().map(|c| {
            c.attrs
                .iter()
                .position(|&a| a == ATTR_TARGET_CONVERTED as u8 || a == ATTR_TARGET_NOTCONVERTED as u8)
                .unwrap_or(c.cursor)
        });
        let (x, y) = self.caret_point(unit).ok()?;
        let s = self.scale();
        let lh = self.m.line_height;
        let pt = POINT { x: (x * s) as i32, y: (y * s) as i32 };
        let area = RECT { left: pt.x, top: pt.y, right: pt.x + 1, bottom: ((y + lh) * s) as i32 };
        Some((pt, area))
    }
}

// MARK: IME helpers (called with the state *not* borrowed)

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

fn update_ime_windows(hwnd: HWND) {
    let Some(Some((pt, area))) = with_app(|a| a.ime_rects()) else { return };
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

fn complete_composition(hwnd: HWND) {
    unsafe {
        let himc = ImmGetContext(hwnd);
        if !himc.is_invalid() {
            let _ = ImmNotifyIME(himc, NI_COMPOSITIONSTR, CPS_COMPLETE, 0);
            let _ = ImmReleaseContext(hwnd, himc);
        }
    }
}

fn utf16(s: &[u16]) -> String {
    String::from_utf16_lossy(s)
}

// MARK: Window procedure

fn lo(l: isize) -> i32 {
    (l & 0xFFFF) as i16 as i32
}

fn hi(l: isize) -> i32 {
    ((l >> 16) & 0xFFFF) as i16 as i32
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                let r = with_app(|a| {
                    let r = a.render();
                    a.update_title();
                    r
                });
                if let Some(Err(e)) = r {
                    log(&format!("render error: {e}"));
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                let (w, h) = (lo(lparam.0) as u32 & 0xFFFF, hi(lparam.0) as u32 & 0xFFFF);
                with_app(|a| {
                    if let Some(t) = &a.target {
                        let _ = t.rt.Resize(&D2D_SIZE_U { width: w, height: h });
                    }
                    a.clamp_scroll();
                    a.invalidate();
                });
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let dpi = (wparam.0 & 0xFFFF) as f32;
                with_app(|a| {
                    a.dpi = dpi;
                    a.target = None;
                });
                let r = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                update_ime_windows(hwnd);
                log(&format!("dpi changed: {dpi}"));
                LRESULT(0)
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                with_app(|a| {
                    if msg == WM_MOUSEHWHEEL || shift {
                        a.scroll.0 += delta * a.m.half * 8.0 * if msg == WM_MOUSEHWHEEL { 1.0 } else { -1.0 };
                    } else {
                        a.scroll.1 -= delta * 3.0 * a.m.line_height;
                    }
                    a.clamp_scroll();
                    a.invalidate();
                });
                update_ime_windows(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let _ = SetFocus(Some(hwnd));
                if with_app(|a| a.comp.is_some()) == Some(true) {
                    complete_composition(hwnd);
                }
                with_app(|a| {
                    a.click(lo(lparam.0), hi(lparam.0));
                    a.invalidate();
                });
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                if vk == VK_F5.0 {
                    if let Some(s) = with_app(|a| a.bench()) {
                        log(&s);
                        with_app(|a| a.invalidate());
                    }
                    return LRESULT(0);
                }
                if with_app(|a| {
                    let handled = a.key(vk);
                    if handled {
                        a.invalidate();
                    }
                    handled
                }) == Some(true)
                {
                    update_ime_windows(hwnd);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CHAR => {
                let c = wparam.0 as u16;
                if c >= 0x20 && c != 0x7F || c == 9 {
                    with_app(|a| {
                        a.insert(&[c]);
                        a.scroll_to_caret();
                        a.invalidate();
                    });
                }
                LRESULT(0)
            }
            WM_IME_SETCONTEXT => {
                // Draw the composition ourselves: hide the IME's default composition window.
                let l = LPARAM(lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
                DefWindowProcW(hwnd, msg, wparam, l)
            }
            WM_IME_STARTCOMPOSITION => {
                log("IME start");
                update_ime_windows(hwnd);
                LRESULT(0)
            }
            WM_IME_COMPOSITION => {
                let flags = lparam.0 as u32;
                let himc = ImmGetContext(hwnd);
                let result = if flags & GCS_RESULTSTR.0 != 0 { Some(read_comp_string(himc, GCS_RESULTSTR)) } else { None };
                let comp = if flags & GCS_COMPSTR.0 != 0 {
                    let text = read_comp_string(himc, GCS_COMPSTR);
                    let attrs = if flags & GCS_COMPATTR.0 != 0 { read_comp_attrs(himc) } else { Vec::new() };
                    let cursor = if flags & GCS_CURSORPOS.0 != 0 {
                        ImmGetCompositionStringW(himc, GCS_CURSORPOS, None, 0).max(0) as usize
                    } else {
                        text.len()
                    };
                    Some(Comp { cursor: cursor.min(text.len()), text, attrs })
                } else {
                    None
                };
                let _ = ImmReleaseContext(hwnd, himc);
                log(&format!(
                    "IME composition flags={flags:#x} result={:?} comp={:?} attrs={:?} cursor={:?}",
                    result.as_deref().map(utf16),
                    comp.as_ref().map(|c| utf16(&c.text)),
                    comp.as_ref().map(|c| c.attrs.clone()),
                    comp.as_ref().map(|c| c.cursor)
                ));
                with_app(|a| {
                    // The result comes first: a notification can carry a result and the next composition.
                    if let Some(r) = &result {
                        a.comp = None;
                        a.insert(r);
                    }
                    if flags & GCS_COMPSTR.0 != 0 {
                        a.comp = comp.filter(|c| !c.text.is_empty());
                    } else if result.is_none() {
                        a.comp = None; // cancelled
                    }
                    a.scroll_to_caret();
                    a.invalidate();
                });
                update_ime_windows(hwnd);
                LRESULT(0)
            }
            WM_IME_ENDCOMPOSITION => {
                log("IME end");
                with_app(|a| {
                    a.comp = None;
                    a.invalidate();
                });
                LRESULT(0)
            }
            WM_IME_REQUEST if wparam.0 as u32 == IMR_QUERYCHARPOSITION => {
                let p = &mut *(lparam.0 as *mut IMECHARPOSITION);
                let pos = p.dwCharPos as usize;
                let info = with_app(|a| {
                    let (x, y) = a.caret_point(Some(pos)).ok()?;
                    let s = a.scale();
                    let (w, h) = a.client_size();
                    let doc = RECT { left: (a.gutter_width() * s) as i32, top: 0, right: (w * s) as i32, bottom: (h * s) as i32 };
                    Some((POINT { x: (x * s) as i32, y: (y * s) as i32 }, (a.m.line_height * s) as u32, doc))
                })
                .flatten();
                let Some((mut pt, line_h, mut doc)) = info else { return DefWindowProcW(hwnd, msg, wparam, lparam) };
                let _ = ClientToScreen(hwnd, &mut pt);
                let mut tl = POINT { x: doc.left, y: doc.top };
                let mut br = POINT { x: doc.right, y: doc.bottom };
                let _ = ClientToScreen(hwnd, &mut tl);
                let _ = ClientToScreen(hwnd, &mut br);
                doc = RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y };
                p.pt = pt;
                p.cLineHeight = line_h;
                p.rcDocument = doc;
                log(&format!("IME query char {pos}: screen ({}, {}), line height {line_h}", pt.x, pt.y));
                LRESULT(1)
            }
            WM_KILLFOCUS => {
                log("focus lost");
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_APP_BENCH => {
                if let Some(s) = with_app(|a| a.bench()) {
                    log(&s);
                    with_app(|a| a.invalidate());
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_EXIT => {
                with_app(|a| {
                    log(&format!("FINAL caret line {}: {:?}", a.caret.0 + 1, utf16(&a.lines[a.caret.0])));
                    let cell = a.caret_cell();
                    log(&format!("FINAL caret col {} (cell {})", a.caret.1, cell));
                });
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn main() -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        for arg in std::env::args().skip(1).filter(|a| a.starts_with('@')) {
            let text = std::fs::read_to_string(&arg[1..]).unwrap_or_default();
            for line in text.trim_start_matches('\u{FEFF}').lines() {
                if let Some((k, v)) = line.split_once('=') {
                    std::env::set_var(k.trim(), v.trim());
                }
            }
        }
        let path = std::env::args().skip(1).find(|a| !a.starts_with('@')).or_else(|| std::env::var("LW_PROTO_FILE").ok());
        let text = match &path {
            Some(p) => String::from_utf8_lossy(&std::fs::read(p).map_err(|e| Error::new(E_FAIL, e.to_string()))?).into_owned(),
            None => SAMPLE.to_string(),
        };
        let instance = GetModuleHandleW(None)?;
        let class = w!("LightWriteProto");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_IBEAM)?,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE::default(), class, w!("LightWrite proto"), WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT, CW_USEDEFAULT, 1000, 700, None, None, Some(instance.into()), None)?;
        let app = App::new(hwnd, text)?;
        let scale = app.scale();
        APP.with(|cell| *cell.borrow_mut() = Some(app));
        let _ = SetWindowPos(hwnd, None, 80, 60, (1000.0 * scale) as i32, (700.0 * scale) as i32, SWP_NOZORDER);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        log(&format!("started: dpi {}, file {:?}", GetDpiForWindow(hwnd), path));

        if env_flag("LW_PROTO_IME_ON") {
            let himc = ImmGetContext(hwnd);
            let _ = ImmSetOpenStatus(himc, true);
            let _ = ImmSetConversionStatus(himc, IME_CMODE_NATIVE | IME_CMODE_FULLSHAPE, IME_SMODE_PHRASEPREDICT);
            let _ = ImmReleaseContext(hwnd, himc);
            log("IME turned on");
        }
        if env_flag("LW_PROTO_BENCH") {
            let _ = PostMessageW(Some(hwnd), WM_APP_BENCH, WPARAM(0), LPARAM(0));
        }
        if let Some(secs) = std::env::var("LW_PROTO_EXIT_AFTER").ok().and_then(|s| s.parse::<u32>().ok()) {
            SetTimer(Some(hwnd), TIMER_EXIT, secs * 1000, None);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}
