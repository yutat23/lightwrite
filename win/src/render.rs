//! Text drawn on the cell grid: DirectWrite shapes a row (with font fallback) and a custom
//! `IDWriteTextRenderer` moves each glyph cluster to the cell the core's layout gave it, as the Mac
//! app does with Core Text (stage 1a).

use std::ffi::c_void;

use lightwrite_core::layout::{CellWalker, LayoutParams, Mark};
use lightwrite_editor::layout::Widths;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows_numerics::Vector2;

/// A piece of one visual row, ready for DirectWrite: UTF-16 text and the cell of each unit.
pub struct RowText {
    /// The text as drawn (tabs as spaces, other controls as their pictures).
    pub units: Vec<u16>,
    /// Cell of each UTF-16 unit relative to `start_cell` (units of a character share its cell); len = units + 1.
    pub unit_cell: Vec<u32>,
    pub start_cell: usize,
    /// Byte (in the line) of each UTF-16 unit; len = units + 1.
    pub unit_byte: Vec<usize>,
}

impl RowText {
    /// The characters of `bytes` (a line) from `from` up to byte `end`.
    pub fn new(bytes: &[u8], params: LayoutParams, widths: &Widths, from: Mark, end: usize) -> RowText {
        let walker = CellWalker::with_params(bytes, params, |v| widths.cells(v));
        let end = end.min(bytes.len());
        let mut t = RowText { units: Vec::new(), unit_cell: Vec::new(), start_cell: from.cell, unit_byte: Vec::new() };
        let (mut i, mut cell) = (from.byte, from.cell);
        let mut buf = [0u16; 2];
        while i < end {
            let s = walker.step(i, cell);
            let shown = match s.scalar {
                9 => ' ',
                v if v < 0x20 => char::from_u32(0x2400 + v).unwrap_or(' '),
                0x7F => '\u{2421}',
                v => char::from_u32(v).unwrap_or('\u{FFFD}'),
            };
            for &u in shown.encode_utf16(&mut buf).iter() {
                t.units.push(u);
                t.unit_cell.push((cell - from.cell) as u32);
                t.unit_byte.push(i);
            }
            cell = cell.saturating_add(s.width);
            i += s.len;
        }
        t.unit_cell.push((cell - from.cell) as u32);
        t.unit_byte.push(i);
        t
    }
}

/// Passed through `IDWriteTextLayout::Draw` as the client drawing context.
pub struct DrawCtx<'a> {
    pub rt: &'a ID2D1RenderTarget,
    pub brush: &'a ID2D1SolidColorBrush,
    pub color_brush: &'a ID2D1SolidColorBrush,
    pub dw2: Option<&'a IDWriteFactory2>,
    pub unit_cell: &'a [u32],
    /// x of the run's first cell.
    pub origin_x: f32,
    pub cell: f32,
    pub proportional: bool,
    pub pixels_per_dip: f32,
}

#[implement(IDWriteTextRenderer)]
pub struct CellRenderer;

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
        effect: Ref<IUnknown>,
    ) -> Result<()> {
        // SAFETY: DirectWrite passes valid run/description pointers for the duration of the call;
        // `ctx` is our `DrawCtx`.
        unsafe {
            let ctx = &*(ctx as *const DrawCtx);
            // A token's color comes as the drawing effect set on its range (`decor::color_tokens`).
            let brush = effect
                .as_ref()
                .and_then(|u| u.cast::<ID2D1SolidColorBrush>().ok());
            let brush = brush.as_ref().unwrap_or(ctx.brush);
            let r = &*run;
            let d = &*desc;
            let n = r.glyphCount as usize;
            if n == 0 {
                return Ok(());
            }
            if r.bidiLevel & 1 == 1 {
                // Right-to-left runs keep DirectWrite's placement (outside the cell model).
                return draw_run(ctx, brush, baseline_x, baseline_y, r, d, mode);
            }
            let adv = std::slice::from_raw_parts(r.glyphAdvances, n);
            let cmap = std::slice::from_raw_parts(d.clusterMap, d.stringLength as usize);
            // Absolute x of each glyph: each cluster starts at its cell, centered if its natural width differs.
            let mut x = vec![0f32; n];
            let mut i = 0usize;
            let last = ctx.unit_cell.len() - 1;
            while i < cmap.len() {
                let g0 = cmap[i] as usize;
                let mut j = i + 1;
                while j < cmap.len() && cmap[j] as usize == g0 {
                    j += 1;
                }
                let g1 = if j < cmap.len() { cmap[j] as usize } else { n };
                let tp = d.textPosition as usize;
                let c0 = ctx.unit_cell[(tp + i).min(last)];
                let c1 = ctx.unit_cell[(tp + j).min(last)];
                let target = c1.saturating_sub(c0) as f32 * ctx.cell;
                let natural: f32 = adv[g0..g1.max(g0)].iter().sum();
                let slack = target - natural;
                let mut gx = ctx.origin_x + c0 as f32 * ctx.cell + if !ctx.proportional && slack.abs() > 0.5 { slack / 2.0 } else { 0.0 };
                for g in g0..g1.min(n) {
                    x[g] = gx;
                    gx += adv[g];
                }
                i = j;
            }
            let advances: Vec<f32> = (0..n).map(|g| if g + 1 < n { x[g + 1] - x[g] } else { adv[g] }).collect();
            let mut moved: DWRITE_GLYPH_RUN = std::ptr::read(run);
            moved.glyphAdvances = advances.as_ptr();
            draw_run(ctx, brush, x[0], baseline_y, &moved, d, mode)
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
unsafe fn draw_run(ctx: &DrawCtx, brush: &ID2D1SolidColorBrush, x: f32, y: f32, run: &DWRITE_GLYPH_RUN, desc: &DWRITE_GLYPH_RUN_DESCRIPTION, mode: DWRITE_MEASURING_MODE) -> Result<()> {
    unsafe {
        if let Some(f2) = ctx.dw2 {
            match f2.TranslateColorGlyphRun(x, y, run, Some(desc), mode, None, 0) {
                Ok(layers) => {
                    while layers.MoveNext()?.as_bool() {
                        let cr = &*layers.GetCurrentRun()?;
                        let brush = if cr.paletteIndex == 0xFFFF {
                            brush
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
        ctx.rt.DrawGlyphRun(Vector2 { X: x, Y: y }, run, brush, mode);
        Ok(())
    }
}
