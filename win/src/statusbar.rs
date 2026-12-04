//! Minimal status bar: a child window of the frame drawn with Direct2D using the active theme.
//! Displays caret line/column, selection/line count, transient load warnings, encoding (+ BOM),
//! and line ending, formatted by `lightwrite_editor::document::format_status_bar_*`.

use lightwrite_editor::document::StatusBarInfo;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

use crate::app;
use crate::settings::{self, ThemeColors};
use crate::util::{log, rect, set_state, take_state, with_state};

const CLASS: PCWSTR = w!("LightWriteStatusBar");
pub const HEIGHT_DIP: f32 = 24.0;
const FONT_SIZE_DIP: f32 = 11.5;
const PAD_X: f32 = 10.0;
const GAP_X: f32 = 12.0;
const TIMER_FLASH: usize = 1;
const FLASH_MS: u32 = 8000;

struct Target {
    rt: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
    size: (u32, u32),
}

struct StatusBar {
    hwnd: HWND,
    dpi: f32,
    colors: ThemeColors,
    info: StatusBarInfo,
    flash: Option<String>,
    loading: bool,
    format: IDWriteTextFormat,
    target: Option<Target>,
    lost_targets: u32,
}

pub fn register() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(Error::from_thread());
        }
        Ok(())
    }
}

pub fn create(parent: HWND) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            0,
            0,
            100,
            HEIGHT_DIP as i32,
            Some(parent),
            None,
            Some(instance.into()),
            None,
        )?;
        let sh = app::shared();
        let format = make_format(&sh.dw)?;
        let dpi = GetDpiForWindow(hwnd) as f32;
        let colors = settings::active_colors();
        let state = StatusBar {
            hwnd,
            dpi,
            colors,
            info: StatusBarInfo {
                position: "行 1, 桁 1".into(),
                selection: "1 行".into(),
                language: "プレーンテキスト".into(),
                indent: "タブ: 4".into(),
                encoding: "UTF-8".into(),
                line_ending: "CRLF".into(),
            },
            flash: None,
            loading: false,
            format,
            target: None,
            lost_targets: 0,
        };
        set_state(hwnd, state);
        Ok(hwnd)
    }
}

pub fn height_px(frame_hwnd: HWND, show: bool) -> i32 {
    if !show {
        return 0;
    }
    let dpi = unsafe { GetDpiForWindow(frame_hwnd) } as f32;
    (HEIGHT_DIP * dpi / 96.0).round() as i32
}

pub fn set_info(hwnd: HWND, info: StatusBarInfo, loading: bool) {
    with_state(hwnd, |sb: &mut StatusBar| {
        if sb.info != info || sb.loading != loading {
            sb.info = info;
            sb.loading = loading;
            sb.invalidate();
        }
    });
}

pub fn flash(hwnd: HWND, message: &str) {
    let text = message.to_string();
    with_state(hwnd, |sb: &mut StatusBar| {
        sb.flash = Some(text);
        sb.invalidate();
    });
    unsafe {
        let _ = SetTimer(Some(hwnd), TIMER_FLASH, FLASH_MS, None);
    }
}

pub fn set_colors(hwnd: HWND, colors: ThemeColors) {
    with_state(hwnd, |sb: &mut StatusBar| {
        sb.colors = colors;
        sb.invalidate();
    });
}

/// Renders immediately (used by selftest to verify the status bar draws without error).
pub fn render_now(hwnd: HWND) -> bool {
    with_state(hwnd, |sb: &mut StatusBar| sb.render().is_ok()) == Some(true)
}

fn make_format(dw: &IDWriteFactory) -> Result<IDWriteTextFormat> {
    unsafe {
        let fmt = dw.CreateTextFormat(
            w!("Yu Gothic UI"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            FONT_SIZE_DIP,
            w!("ja-jp"),
        )?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let trim = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        if let Ok(ellipsis) = dw.CreateEllipsisTrimmingSign(&fmt) {
            let _ = fmt.SetTrimming(&trim, &ellipsis);
        }
        Ok(fmt)
    }
}

impl StatusBar {
    fn scale(&self) -> f32 {
        self.dpi / 96.0
    }

    fn client_size(&self) -> (f32, f32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        let s = self.scale();
        ((r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s)
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn ensure_target(&mut self) -> Result<()> {
        let mut r = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut r)? };
        let size = ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32);
        if let Some(t) = &mut self.target {
            if t.size == size {
                return Ok(());
            }
            if unsafe { t.rt.Resize(&D2D_SIZE_U { width: size.0, height: size.1 }) }.is_ok() {
                t.size = size;
                return Ok(());
            }
            self.target = None;
        }
        let sh = app::shared();
        unsafe {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: self.dpi,
                dpiY: self.dpi,
                ..Default::default()
            };
            let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width: size.0, height: size.1 },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let rt = sh.d2d.CreateHwndRenderTarget(&props, &hprops)?;
            let brush = rt.CreateSolidColorBrush(&self.colors.gutter_current, None)?;
            self.target = Some(Target { rt, brush, size });
        }
        Ok(())
    }

    fn measure_layout(&self, dw: &IDWriteFactory, text: &str, max_w: f32, h: f32) -> Option<(IDWriteTextLayout, f32)> {
        if max_w <= 1.0 || text.is_empty() {
            return None;
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = dw.CreateTextLayout(&units, &self.format, max_w, h).ok()?;
            let mut tm = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut tm).ok()?;
            Some((layout, tm.widthIncludingTrailingWhitespace.ceil()))
        }
    }

    fn render(&mut self) -> Result<()> {
        let (w, h) = self.client_size();
        if w < 1.0 || h < 1.0 {
            return Ok(());
        }
        self.ensure_target()?;
        let sh = app::shared();
        let right_items = [self.info.line_ending.as_str(), self.info.encoding.as_str()];
        let mut measured_right: Vec<(IDWriteTextLayout, f32)> = Vec::with_capacity(right_items.len());
        for item in right_items {
            if let Some(m) = self.measure_layout(&sh.dw, item, w, h) {
                measured_right.push(m);
            }
        }

        let t = self.target.as_ref().unwrap();
        let rt: &ID2D1RenderTarget = &t.rt;
        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&self.colors.gutter_bg));

            // Top hairline border.
            t.brush.SetColor(&self.colors.gutter_border);
            rt.FillRectangle(&rect(0.0, 0.0, w, 1.0), &t.brush);

            // Right-side items: line ending (rightmost) and encoding (+ BOM).
            let mut rx = w - PAD_X;
            for (idx, (layout, tw)) in measured_right.iter().enumerate() {
                if idx > 0 {
                    rx -= GAP_X * 0.5;
                    t.brush.SetColor(&self.colors.gutter_border);
                    rt.FillRectangle(&rect(rx - 1.0, 5.0, rx, h - 5.0), &t.brush);
                    rx -= GAP_X * 0.5 + 1.0;
                }
                let x = (rx - *tw).max(PAD_X);
                t.brush.SetColor(&self.colors.gutter_current);
                rt.DrawTextLayout(Vector2 { X: x, Y: 0.5 }, layout, &t.brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                rx = x;
            }

            // Left-side items: caret position, selection/line count, and transient warning/loading message.
            let left_limit = (rx - GAP_X).max(PAD_X);
            let mut lx = PAD_X;
            let left_base = [self.info.position.as_str(), self.info.selection.as_str()];
            for text in left_base {
                let avail = left_limit - lx;
                if avail <= 4.0 {
                    break;
                }
                if let Some((layout, tw)) = self.measure_layout(&sh.dw, text, avail, h) {
                    t.brush.SetColor(&self.colors.gutter_current);
                    rt.DrawTextLayout(Vector2 { X: lx, Y: 0.5 }, &layout, &t.brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                    lx += tw + GAP_X;
                }
            }

            let status_note = if self.loading {
                Some(("読み込み中...", false))
            } else {
                self.flash.as_deref().map(|m| (m, true))
            };
            if let Some((note, is_warn)) = status_note {
                let avail = left_limit - lx;
                if avail > 8.0 {
                    if let Some((layout, _)) = self.measure_layout(&sh.dw, note, avail, h) {
                        t.brush.SetColor(if is_warn { &self.colors.status_warn } else { &self.colors.gutter_fg });
                        rt.DrawTextLayout(Vector2 { X: lx, Y: 0.5 }, &layout, &t.brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                    }
                }
            }

            match rt.EndDraw(None, None) {
                Ok(()) => self.lost_targets = 0,
                Err(e) if e.code() == D2DERR_RECREATE_TARGET => {
                    log("statusbar render target lost; recreating");
                    self.target = None;
                    self.lost_targets += 1;
                    if self.lost_targets < 4 {
                        self.invalidate();
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                if let Some(Err(e)) = with_state(hwnd, |sb: &mut StatusBar| sb.render()) {
                    log(&format!("statusbar render error: {e}"));
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                with_state(hwnd, |sb: &mut StatusBar| sb.invalidate());
                LRESULT(0)
            }
            WM_DPICHANGED_AFTERPARENT => {
                with_state(hwnd, |sb: &mut StatusBar| {
                    sb.dpi = GetDpiForWindow(hwnd) as f32;
                    sb.target = None;
                    sb.invalidate();
                });
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_FLASH => {
                let _ = KillTimer(Some(hwnd), TIMER_FLASH);
                with_state(hwnd, |sb: &mut StatusBar| {
                    sb.flash = None;
                    sb.invalidate();
                });
                LRESULT(0)
            }
            WM_NCDESTROY => {
                let _ = take_state::<StatusBar>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
