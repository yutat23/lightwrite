//! Fonts and the layout grid: the text format (with the CJK fallback found in stage 1a), metrics,
//! and measuring a character's width in cells (as the Mac app's `CellWidthTable.measure`).

use lightwrite_core::{CharWidth, LayoutParams, MAX_ASCII_WIDTH};
use windows::core::*;
use windows::Win32::Graphics::DirectWrite::*;

pub use lightwrite_core::CELLS_PER_HALF;

#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    /// Space advance for tabs, padding and the ruler (DIPs).
    pub half: f32,
    /// One sixth of a fixed column or one font design unit (DIPs).
    pub cell: f32,
    pub proportional: bool,
    pub cells_per_space: usize,
    pub digit_width: f32,
    pub line_height: f32,
}

impl Metrics {
    pub fn params(self, tab_width: usize, wrap: Option<usize>) -> LayoutParams {
        LayoutParams::new(tab_width, wrap, self.cells_per_space).with_proportional(self.proportional)
    }
}

fn design_units(format: &IDWriteTextFormat, family: &str) -> Option<usize> {
    unsafe {
        let collection = format.GetFontCollection().ok()?;
        let (mut index, mut exists) = (0, BOOL(0));
        collection.FindFamilyName(&HSTRING::from(family), &mut index, &mut exists).ok()?;
        if !exists.as_bool() {
            return None;
        }
        let font = collection.GetFontFamily(index).ok()?.GetFirstMatchingFont(
            format.GetFontWeight(), format.GetFontStretch(), format.GetFontStyle(),
        ).ok()?;
        let mut metrics = DWRITE_FONT_METRICS::default();
        font.GetMetrics(&mut metrics);
        (metrics.designUnitsPerEm > 0).then_some(metrics.designUnitsPerEm as usize)
    }
}

pub struct Fonts {
    pub format: IDWriteTextFormat,
    pub gutter_format: IDWriteTextFormat,
    /// Small symbols of the invisibles ("↵", "[EOF]").
    pub symbol_format: IDWriteTextFormat,
    /// The ruler's column numbers.
    pub ruler_format: IDWriteTextFormat,
    pub cjk_families: String,
    pub m: Metrics,
}

/// CJK ranges sent to the monospaced Japanese fonts. Combining marks (U+3099/U+309A) are left out:
/// BIZ UDGothic cannot compose them (stage 1a).
const CJK_RANGES: [(u32, u32); 10] = [
    (0x2E80, 0x2FDF),
    (0x3000, 0x3098),
    (0x309B, 0x30FF),
    (0x3100, 0x33FF),
    (0x3400, 0x4DBF),
    (0x4E00, 0x9FFF),
    (0xF900, 0xFAFF),
    (0xFE30, 0xFE4F),
    (0xFF00, 0xFFEF),
    (0x20000, 0x3FFFF),
];

fn cjk_fallback(dw2: &IDWriteFactory2, families: &str) -> Result<IDWriteFontFallback> {
    unsafe {
        let builder = dw2.CreateFontFallbackBuilder()?;
        let ranges = CJK_RANGES.map(|(first, last)| DWRITE_UNICODE_RANGE { first, last });
        let names: Vec<HSTRING> = families.split(',').map(|f| HSTRING::from(f.trim())).collect();
        let ptrs: Vec<*const u16> = names.iter().map(|h| h.as_ptr()).collect();
        builder.AddMapping(&ranges, &ptrs, None, PCWSTR::null(), PCWSTR::null(), 1.0)?;
        builder.AddMappings(&dw2.GetSystemFontFallback()?)?;
        builder.CreateFontFallback()
    }
}

impl Fonts {
    /// `size` in DIPs; `cjk` comma-separated Japanese font families; `line_spacing` a multiplier.
    pub fn new(dw: &IDWriteFactory, family: &str, size: f32, cjk: &str, line_spacing: f32) -> Result<Fonts> {
        unsafe {
            let make = || {
                dw.CreateTextFormat(
                    &HSTRING::from(family),
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("ja-jp"),
                )
            };
            let format = make()?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let cjk_families = crate::settings::cjk_font_families(cjk);
            if let Ok(dw2) = dw.cast::<IDWriteFactory2>() {
                let fallback = cjk_fallback(&dw2, &cjk_families)?;
                format.cast::<IDWriteTextFormat1>()?.SetFontFallback(&fallback)?;
            }
            // The half-width advance and the natural line box, from "0".
            let zero: Vec<u16> = "0".encode_utf16().collect();
            let probe = dw.CreateTextLayout(&zero, &format, 1000.0, 1000.0)?;
            let mut n = 1u32;
            let mut cm = [DWRITE_CLUSTER_METRICS::default()];
            probe.GetClusterMetrics(Some(&mut cm), &mut n)?;
            let mut lm = [DWRITE_LINE_METRICS::default()];
            probe.GetLineMetrics(Some(&mut lm), &mut n)?;
            let line_height = (lm[0].height * line_spacing.max(1.0)).round();
            let baseline = (lm[0].baseline + (line_height - lm[0].height) / 2.0).round();
            format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line_height, baseline)?;
            // Check actual advances. Some coding fonts lack the fixed-pitch flag.
            let reference = cm[0].width.max(1.0);
            let mut digit_width = reference;
            let mut half = reference;
            let mut cell = half / CELLS_PER_HALF as f32;
            let mut cells_per_space = CELLS_PER_HALF;
            let mut proportional = false;
            if !family.eq_ignore_ascii_case("Consolas") {
                let ascii: Vec<u16> = (0x20..=0x7E).collect();
                let sample = dw.CreateTextLayout(&ascii, &format, 10000.0, 1000.0)?;
                let mut clusters = [DWRITE_CLUSTER_METRICS::default(); 95];
                sample.GetClusterMetrics(Some(&mut clusters), &mut n)?;
                let mut offset = 0;
                for cluster in &clusters[..n as usize] {
                    if cluster.length == 1 {
                        proportional |= (cluster.width - reference).abs() > 0.001;
                        if (0x30..=0x39).contains(&ascii[offset]) {
                            digit_width = digit_width.max(cluster.width);
                        }
                    }
                    offset += cluster.length as usize;
                }
                if proportional {
                    cell = size / design_units(&format, family).unwrap_or(4096) as f32;
                    cells_per_space = ((clusters[0].width.max(1.0) / cell).round() as usize).clamp(1, MAX_ASCII_WIDTH);
                    half = cells_per_space as f32 * cell;
                }
            }
            let gutter_format = make()?;
            gutter_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            gutter_format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line_height, baseline)?;
            let symbol_format = dw.CreateTextFormat(
                w!("Segoe UI Symbol"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size * 0.8,
                w!("ja-jp"),
            )?;
            symbol_format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            symbol_format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line_height, baseline)?;
            let ruler_format = dw.CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                12.0,
                w!("ja-jp"),
            )?;
            ruler_format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let m = Metrics { half, cell, proportional, cells_per_space, digit_width, line_height };
            Ok(Fonts { format, gutter_format, symbol_format, ruler_format, cjk_families, m })
        }
    }
}

/// Width in cells of a scalar the core rules do not settle, from the font (with fallback).
/// With a proportional font, the optional grid only aligns wide characters.
pub fn measure(dw: &IDWriteFactory, format: &IDWriteTextFormat, m: &Metrics, grid: bool, v: u32) -> usize {
    let half = m.cells_per_space;
    if m.proportional && grid && CharWidth::is_wide(v) {
        return ((2.0 * m.digit_width / m.cell).round() as usize).max(1);
    }
    let Some(c) = char::from_u32(v) else { return half };
    let mut buf = [0u16; 2];
    let units = c.encode_utf16(&mut buf);
    let width = unsafe {
        let Ok(layout) = dw.CreateTextLayout(units, format, 1000.0, 1000.0) else { return half };
        let mut tm = DWRITE_TEXT_METRICS::default();
        if layout.GetMetrics(&mut tm).is_err() {
            return half;
        }
        tm.widthIncludingTrailingWhitespace
    };
    if m.proportional {
        ((width / m.cell).round() as usize).max(1)
    } else if grid {
        if width > m.half * 1.4 { half * 2 } else { half }
    } else {
        // Natural advance, clamped to 1..2 half-width characters.
        ((width / m.cell).round() as usize).clamp(half / 2, half * 2)
    }
}
