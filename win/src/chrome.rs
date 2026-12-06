//! Drawing for the window chrome that LightWrite draws itself over standard controls: rounded
//! buttons and toggles, icon buttons and text field frames (docs/WINDOWS-PORT.md, stage 5).
//!
//! The controls stay standard windows, so focus, Tab, keyboard use and accessibility names are the
//! system's; only their look is drawn here, from `NM_CUSTOMDRAW` (buttons) or the parent's
//! `WM_PAINT` (field frames). A Direct2D DC render target is bound to the HDC, so edges are
//! antialiased and text goes through DirectWrite. All coordinates are pixels relative to the bound
//! rectangle. In high contrast the colors come from the system.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app;
use crate::settings::ThemeColors;
use crate::util::color;

/// Icon glyphs of Segoe Fluent Icons (Windows 11) and Segoe MDL2 Assets (Windows 10).
pub mod glyph {
    pub const CHEVRON_RIGHT: char = '\u{E76C}';
    pub const CHEVRON_DOWN: char = '\u{E70D}';
    pub const CHEVRON_UP: char = '\u{E70E}';
    pub const CLOSE: char = '\u{E8BB}';
    pub const SEARCH: char = '\u{E721}';
    pub const MINIMIZE: char = '\u{E921}';
    pub const MAXIMIZE: char = '\u{E922}';
    pub const RESTORE: char = '\u{E923}';
    /// GlobalNavButton (three lines).
    pub const MORE: char = '\u{E700}';
}

/// The colors of the chrome, from the editor theme (or the system in high contrast).
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// Behind the controls (the bar).
    pub bg: D2D1_COLOR_F,
    /// Inside text fields and push buttons.
    pub field: D2D1_COLOR_F,
    /// Text on `field` (text fields and push buttons).
    pub field_fg: D2D1_COLOR_F,
    /// Text and icons on `bg`.
    pub fg: D2D1_COLOR_F,
    /// Text and icons on `hover`, `pressed` and `accent_soft` (high contrast's highlight text).
    pub hot_fg: D2D1_COLOR_F,
    pub muted: D2D1_COLOR_F,
    pub border: D2D1_COLOR_F,
    pub hover: D2D1_COLOR_F,
    pub pressed: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    /// Behind a toggle that is on.
    pub accent_soft: D2D1_COLOR_F,
    pub separator: D2D1_COLOR_F,
    pub high_contrast: bool,
}

fn mix(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: 1.0 }
}

fn sys(index: SYS_COLOR_INDEX) -> D2D1_COLOR_F {
    let c = unsafe { GetSysColor(index) };
    D2D1_COLOR_F {
        r: (c & 0xFF) as f32 / 255.0,
        g: ((c >> 8) & 0xFF) as f32 / 255.0,
        b: ((c >> 16) & 0xFF) as f32 / 255.0,
        a: 1.0,
    }
}

impl Palette {
    pub fn from_theme(colors: &ThemeColors) -> Self {
        if crate::darkmode::high_contrast() {
            // Each color is used only with its pair: face/button text, window/window text,
            // highlight/highlight text.
            let bg = sys(COLOR_BTNFACE);
            let fg = sys(COLOR_BTNTEXT);
            let hl = sys(COLOR_HIGHLIGHT);
            return Self {
                bg,
                field: sys(COLOR_WINDOW),
                field_fg: sys(COLOR_WINDOWTEXT),
                fg,
                hot_fg: sys(COLOR_HIGHLIGHTTEXT),
                muted: sys(COLOR_GRAYTEXT),
                border: fg,
                hover: hl,
                pressed: hl,
                accent: hl,
                accent_soft: hl,
                separator: fg,
                high_contrast: true,
            };
        }
        let bg = colors.gutter_bg;
        let fg = colors.fg;
        let accent = colors.caret;
        Self {
            bg,
            field: colors.bg,
            field_fg: fg,
            fg,
            hot_fg: fg,
            muted: colors.gutter_fg,
            border: mix(colors.bg, fg, if colors.is_dark { 0.22 } else { 0.18 }),
            hover: mix(bg, fg, if colors.is_dark { 0.12 } else { 0.07 }),
            pressed: mix(bg, fg, if colors.is_dark { 0.18 } else { 0.12 }),
            accent,
            accent_soft: mix(bg, accent, if colors.is_dark { 0.30 } else { 0.16 }),
            separator: colors.gutter_border,
            high_contrast: false,
        }
    }
}

// MARK: Canvas

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Font {
    /// The UI font (Yu Gothic UI).
    Ui,
    /// The toggles' monospaced labels (Consolas, semibold).
    Mono,
    /// Segoe Fluent Icons, or Segoe MDL2 Assets.
    Icon,
}

thread_local! {
    static TARGET: RefCell<Option<(ID2D1DCRenderTarget, ID2D1SolidColorBrush)>> = const { RefCell::new(None) };
    /// The same with an alpha channel, for parts over the window's backdrop (Mica).
    static ALPHA_TARGET: RefCell<Option<(ID2D1DCRenderTarget, ID2D1SolidColorBrush)>> = const { RefCell::new(None) };
    static FORMATS: RefCell<HashMap<(Font, u32, bool), IDWriteTextFormat>> = RefCell::new(HashMap::new());
    static ICON_FAMILY: RefCell<Option<&'static str>> = const { RefCell::new(None) };
    /// Targets lost in a row (a target that keeps failing must not repaint forever).
    static LOST: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Segoe Fluent Icons where it is installed (Windows 11), else Segoe MDL2 Assets.
fn icon_family() -> &'static str {
    ICON_FAMILY.with(|f| {
        if let Some(name) = *f.borrow() {
            return name;
        }
        let sh = app::shared();
        let mut found = false;
        unsafe {
            let mut col: Option<IDWriteFontCollection> = None;
            if sh.dw.GetSystemFontCollection(&mut col, false).is_ok() {
                if let Some(col) = col {
                    let mut index = 0u32;
                    let mut exists = BOOL(0);
                    if col.FindFamilyName(w!("Segoe Fluent Icons"), &mut index, &mut exists).is_ok() {
                        found = exists.as_bool();
                    }
                }
            }
        }
        let name = if found { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" };
        *f.borrow_mut() = Some(name);
        name
    })
}

/// A text format: centered, or (`leading`) left-aligned and cut with an ellipsis.
fn text_format(font: Font, size_px: f32, leading: bool) -> Option<IDWriteTextFormat> {
    let key = (font, (size_px * 4.0).round() as u32, leading);
    if let Some(f) = FORMATS.with(|m| m.borrow().get(&key).cloned()) {
        return Some(f);
    }
    let (family, weight) = match font {
        Font::Ui => ("Yu Gothic UI", DWRITE_FONT_WEIGHT_NORMAL),
        Font::Mono => ("Consolas", DWRITE_FONT_WEIGHT_SEMI_BOLD),
        Font::Icon => (icon_family(), DWRITE_FONT_WEIGHT_NORMAL),
    };
    let sh = app::shared();
    let family = HSTRING::from(family);
    let fmt = unsafe {
        let fmt = sh
            .dw
            .CreateTextFormat(&family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size_px, w!("ja-jp"))
            .ok()?;
        let _ = fmt.SetTextAlignment(if leading { DWRITE_TEXT_ALIGNMENT_LEADING } else { DWRITE_TEXT_ALIGNMENT_CENTER });
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        if leading {
            if let Ok(sign) = sh.dw.CreateEllipsisTrimmingSign(&fmt) {
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
                let _ = fmt.SetTrimming(&trim, &sign);
            }
        }
        fmt
    };
    FORMATS.with(|m| m.borrow_mut().insert(key, fmt.clone()));
    Some(fmt)
}

/// A drawing surface bound to part of an HDC.
pub struct Canvas<'a> {
    rt: &'a ID2D1DCRenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    /// Pixels per DIP.
    pub scale: f32,
}

pub fn rect_f(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

impl Canvas<'_> {
    /// DIPs to pixels.
    pub fn px(&self, dip: f32) -> f32 {
        (dip * self.scale).round()
    }

    pub fn fill(&self, r: D2D_RECT_F, c: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&c);
            self.rt.FillRectangle(&r, self.brush);
        }
    }

    pub fn fill_round(&self, r: D2D_RECT_F, radius: f32, c: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&c);
            self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, self.brush);
        }
    }

    /// Strokes inside `r` (the stroke is centered on a rectangle inset by half its width).
    pub fn stroke_round(&self, r: D2D_RECT_F, radius: f32, width: f32, c: D2D1_COLOR_F) {
        let h = width / 2.0;
        let inner = rect_f(r.left + h, r.top + h, r.right - h, r.bottom - h);
        unsafe {
            self.brush.SetColor(&c);
            self.rt.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: inner, radiusX: radius, radiusY: radius },
                self.brush,
                width,
                None,
            );
        }
    }

    /// Draws one line of text centered in `r`.
    /// Sets every pixel to `c`, alpha included (with [`paint_alpha`], transparent shows the backdrop).
    pub fn clear(&self, c: D2D1_COLOR_F) {
        unsafe { self.rt.Clear(Some(&c)) };
    }

    pub fn text(&self, r: D2D_RECT_F, s: &str, font: Font, size_dip: f32, c: D2D1_COLOR_F) {
        self.draw_text(r, s, font, size_dip, c, false);
    }

    /// Draws one line of text left-aligned in `r`, cut with an ellipsis if it does not fit.
    pub fn text_leading(&self, r: D2D_RECT_F, s: &str, font: Font, size_dip: f32, c: D2D1_COLOR_F) {
        self.draw_text(r, s, font, size_dip, c, true);
    }

    fn draw_text(&self, r: D2D_RECT_F, s: &str, font: Font, size_dip: f32, c: D2D1_COLOR_F, leading: bool) {
        let Some(fmt) = text_format(font, size_dip * self.scale, leading) else { return };
        let units: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.brush.SetColor(&c);
            self.rt.DrawText(&units, &fmt, &r, self.brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    pub fn icon(&self, r: D2D_RECT_F, g: char, size_dip: f32, c: D2D1_COLOR_F) {
        let mut buf = [0u8; 4];
        self.text(r, g.encode_utf8(&mut buf), Font::Icon, size_dip, c);
    }
}

/// What [`paint`] did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Painted {
    Yes,
    /// Nothing was drawn (no render target): draw another way.
    No,
    /// The target was lost while drawing: a new one is made next time, so paint again.
    Retry,
}

/// The width in pixels of one line of `s` at `size_dip` and `dpi`.
pub fn text_width(s: &str, font: Font, size_dip: f32, dpi: u32) -> f32 {
    let Some(fmt) = text_format(font, size_dip * dpi.max(96) as f32 / 96.0, false) else { return 0.0 };
    let units: Vec<u16> = s.encode_utf16().collect();
    let sh = app::shared();
    unsafe {
        let Ok(layout) = sh.dw.CreateTextLayout(&units, &fmt, 1.0e6, 1.0e6) else { return 0.0 };
        let mut m = DWRITE_TEXT_METRICS::default();
        if layout.GetMetrics(&mut m).is_err() {
            return 0.0;
        }
        m.widthIncludingTrailingWhitespace.ceil()
    }
}

/// Binds the cached DC render target to `rc` of `hdc` and runs `f` between `BeginDraw` and
/// `EndDraw`. `dpi` sets [`Canvas::scale`].
pub fn paint(hdc: HDC, rc: &RECT, dpi: u32, f: impl FnOnce(&Canvas)) -> Painted {
    paint_with(&TARGET, false, hdc, rc, dpi, f)
}

/// [`paint`] onto a 32-bit DIB whose alpha is kept (a buffered paint over the window's backdrop):
/// what `f` leaves clear shows the backdrop. Text is antialiased in grayscale (ClearType needs an
/// opaque background).
pub fn paint_alpha(hdc: HDC, rc: &RECT, dpi: u32, f: impl FnOnce(&Canvas)) -> Painted {
    paint_with(&ALPHA_TARGET, true, hdc, rc, dpi, f)
}

type Slot = std::thread::LocalKey<RefCell<Option<(ID2D1DCRenderTarget, ID2D1SolidColorBrush)>>>;

fn paint_with(slot: &'static Slot, alpha: bool, hdc: HDC, rc: &RECT, dpi: u32, f: impl FnOnce(&Canvas)) -> Painted {
    if rc.right <= rc.left || rc.bottom <= rc.top {
        return Painted::Yes;
    }
    let target = slot.with(|t| {
        if t.borrow().is_none() {
            *t.borrow_mut() = create_target(alpha);
        }
        t.borrow().clone()
    });
    let Some((rt, brush)) = target else { return Painted::No };
    unsafe {
        if rt.BindDC(hdc, rc).is_err() {
            return Painted::No;
        }
        rt.BeginDraw();
        f(&Canvas { rt: &rt, brush: &brush, scale: dpi.max(96) as f32 / 96.0 });
        if rt.EndDraw(None, None).is_err() {
            // D2DERR_RECREATE_TARGET and the like: make a new one next time.
            slot.with(|t| *t.borrow_mut() = None);
            let lost = LOST.with(|l| {
                l.set(l.get() + 1);
                l.get()
            });
            return if lost <= 3 { Painted::Retry } else { Painted::No };
        }
    }
    LOST.with(|l| l.set(0));
    Painted::Yes
}

fn create_target(alpha: bool) -> Option<(ID2D1DCRenderTarget, ID2D1SolidColorBrush)> {
    let sh = app::shared();
    let mode = if alpha { D2D1_ALPHA_MODE_PREMULTIPLIED } else { D2D1_ALPHA_MODE_IGNORE };
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: mode },
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    unsafe {
        let rt = sh.d2d.CreateDCRenderTarget(&props).ok()?;
        if alpha {
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }
        let brush = rt.CreateSolidColorBrush(&color(0), None).ok()?;
        Some((rt, brush))
    }
}

// MARK: Buttons

/// How a custom-drawn button looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Look<'a> {
    /// A borderless icon button (hover and press show a rounded background).
    Icon(char),
    /// An on/off toggle with a short monospaced label (`BS_AUTOCHECKBOX | BS_PUSHLIKE`).
    Toggle(&'a str),
    /// A push button with its window text as the label.
    Push,
    /// The window's main push button (Search): filled with the accent color.
    Primary,
}

/// Relative luminance (WCAG 2): sRGB linearized.
fn luminance(c: D2D1_COLOR_F) -> f32 {
    let lin = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

fn contrast(a: D2D1_COLOR_F, b: D2D1_COLOR_F) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// The contrast of the primary button's label on its fill (for the self-test).
pub fn primary_contrast(palette: &Palette) -> f32 {
    contrast(ink_on(palette.accent), palette.accent)
}

/// Near-black or white, whichever has the higher contrast on `c`.
fn ink_on(c: D2D1_COLOR_F) -> D2D1_COLOR_F {
    let dark = crate::util::color(0x1B1B1B);
    let white = crate::util::color(0xFFFFFF);
    if contrast(dark, c) > contrast(white, c) {
        dark
    } else {
        white
    }
}

/// Draws a button from its parent's `NM_CUSTOMDRAW`, keeping the control's own state (hot,
/// pressed, focus, checked, enabled). Returns the notification's result.
///
/// # Safety
/// `nmcd` must be the `NMCUSTOMDRAW` of an `NM_CUSTOMDRAW` notification from a button.
pub unsafe fn draw_button(nmcd: *const NMCUSTOMDRAW, look: Look, palette: &Palette, dpi: u32) -> LRESULT {
    draw_button_sized(nmcd, look, palette, dpi, 12.0)
}

/// [`draw_button`] with the label at `text_dip` (the size of the window's other text).
///
/// # Safety
/// As [`draw_button`].
pub unsafe fn draw_button_sized(nmcd: *const NMCUSTOMDRAW, look: Look, palette: &Palette, dpi: u32, text_dip: f32) -> LRESULT {
    let cd = &*nmcd;
    if cd.dwDrawStage != CDDS_PREPAINT {
        return LRESULT(CDRF_DODEFAULT as isize);
    }
    let hwnd = cd.hdr.hwndFrom;
    let hot = cd.uItemState.contains(CDIS_HOT);
    let pressed = cd.uItemState.contains(CDIS_SELECTED);
    let disabled = cd.uItemState.contains(CDIS_DISABLED) || !IsWindowEnabled(hwnd).as_bool();
    let ui_state = SendMessageW(hwnd, WM_QUERYUISTATE, None, None).0 as u32;
    let focus = cd.uItemState.contains(CDIS_FOCUS) && ui_state & UISF_HIDEFOCUS == 0;
    let checked = SendMessageW(hwnd, BM_GETCHECK, None, None).0 as u32 == BST_CHECKED.0;
    let label = match look {
        Look::Push | Look::Primary => window_text(hwnd),
        _ => String::new(),
    };
    let rc = cd.rc;
    let painted = paint(cd.hdc, &rc, dpi, |c| {
        let w = (rc.right - rc.left) as f32;
        let h = (rc.bottom - rc.top) as f32;
        let full = rect_f(0.0, 0.0, w, h);
        let radius = c.px(4.0);
        let fg = if disabled { palette.muted } else { palette.fg };
        c.fill(full, palette.bg);
        match look {
            Look::Icon(g) => {
                let mut ink = fg;
                if pressed || hot {
                    c.fill_round(full, radius, if pressed { palette.pressed } else { palette.hover });
                    ink = if disabled { fg } else { palette.hot_fg };
                }
                c.icon(full, g, 12.0, ink);
            }
            Look::Toggle(text) => {
                let mut ink = fg;
                if checked {
                    c.fill_round(full, radius, palette.accent_soft);
                    c.stroke_round(full, radius, c.px(1.0), palette.accent);
                    ink = palette.hot_fg;
                } else if pressed || hot {
                    c.fill_round(full, radius, if pressed { palette.pressed } else { palette.hover });
                    ink = palette.hot_fg;
                }
                c.text(full, text, Font::Mono, 12.0, if disabled { palette.muted } else { ink });
            }
            Look::Push => {
                let (fill, ink) = if pressed {
                    (palette.pressed, palette.hot_fg)
                } else if hot {
                    (palette.hover, palette.hot_fg)
                } else {
                    (palette.field, palette.field_fg)
                };
                c.fill_round(full, radius, fill);
                c.stroke_round(full, radius, c.px(1.0), palette.border);
                c.text(full, &label, Font::Ui, text_dip, if disabled { palette.muted } else { ink });
            }
            Look::Primary if disabled => {
                c.fill_round(full, radius, palette.field);
                c.stroke_round(full, radius, c.px(1.0), palette.border);
                c.text(full, &label, Font::Ui, text_dip, palette.muted);
            }
            Look::Primary => {
                let (fill, ink) = if palette.high_contrast && pressed {
                    // Pressed: the face colors, so the press shows (each color with its pair).
                    (palette.bg, palette.fg)
                } else if palette.high_contrast {
                    (palette.accent, palette.hot_fg)
                } else {
                    let fill = if pressed {
                        mix(palette.accent, palette.bg, 0.25)
                    } else if hot {
                        mix(palette.accent, palette.fg, 0.12)
                    } else {
                        palette.accent
                    };
                    (fill, ink_on(fill))
                };
                c.fill_round(full, radius, fill);
                c.text(full, &label, Font::Ui, text_dip, ink);
                if focus {
                    // The accent ring would vanish on the accent fill: a ring in the label's color inside.
                    let inset = c.px(2.5);
                    let inner = rect_f(inset, inset, w - inset, h - inset);
                    c.stroke_round(inner, radius - c.px(1.0), c.px(1.0), ink);
                }
            }
        }
        if focus && !matches!(look, Look::Primary) {
            c.stroke_round(full, radius, c.px(2.0), palette.accent);
        }
    });
    match painted {
        Painted::Yes => LRESULT(CDRF_SKIPDEFAULT as isize),
        Painted::No => LRESULT(CDRF_DODEFAULT as isize),
        Painted::Retry => {
            // Show the system's button now, and ours again with the new target.
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(CDRF_DODEFAULT as isize)
        }
    }
}

/// Draws a text field's frame around `r` (the field, not the EDIT inside it): rounded, with the
/// accent line at the bottom while it has the focus, like Windows 11's text boxes.
pub fn draw_field(c: &Canvas, r: D2D_RECT_F, focused: bool, palette: &Palette) {
    let radius = c.px(4.0);
    c.fill_round(r, radius, palette.field);
    c.stroke_round(r, radius, c.px(1.0), palette.border);
    if focused {
        let line = c.px(2.0);
        c.fill(rect_f(r.left + radius * 0.5, r.bottom - line, r.right - radius * 0.5, r.bottom), palette.accent);
    }
}

fn window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(hwnd, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

// MARK: Tooltips

/// Creates a tooltip window for the child controls of `owner` (icon buttons have no visible
/// label, so their name shows here). It is destroyed with its owner.
pub fn create_tooltip(owner: HWND) -> Option<HWND> {
    unsafe {
        let tt = CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            PCWSTR::null(),
            WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            Some(owner),
            None,
            None,
            None,
        )
        .ok()?;
        crate::darkmode::apply_control(tt, crate::darkmode::Part::Button);
        Some(tt)
    }
}

fn tool_info(owner: HWND, control: HWND, text: &mut [u16]) -> TTTOOLINFOW {
    TTTOOLINFOW {
        cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
        uFlags: TTF_IDISHWND | TTF_SUBCLASS,
        hwnd: owner,
        uId: control.0 as usize,
        lpszText: PWSTR(text.as_mut_ptr()),
        ..Default::default()
    }
}

/// Shows `text` when the mouse rests on `control` (a child of `owner`).
pub fn add_tooltip(tt: HWND, owner: HWND, control: HWND, text: &str) {
    let mut buf: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let ti = tool_info(owner, control, &mut buf);
    unsafe {
        SendMessageW(tt, TTM_ADDTOOLW, None, Some(LPARAM(&ti as *const _ as isize)));
    }
}

/// Changes the text of a tool added with [`add_tooltip`].
pub fn set_tooltip_text(tt: HWND, owner: HWND, control: HWND, text: &str) {
    let mut buf: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let ti = tool_info(owner, control, &mut buf);
    unsafe {
        SendMessageW(tt, TTM_UPDATETIPTEXTW, None, Some(LPARAM(&ti as *const _ as isize)));
    }
}
