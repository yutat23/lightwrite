//! Native read-only Rich Edit. Generate only our own RTF controls. Every character
//! of untrusted document text is escaped, and links are kept out of the RTF.
use super::*;
use lightwrite_core::markdown::{Kind, Page, BOLD, CODE, ITALIC, STRIKE};
use std::fmt::Write;
use windows::Win32::UI::Controls::RichEdit::*;
use windows::Win32::UI::Controls::{EM_GETFIRSTVISIBLELINE, EM_LINEINDEX, EM_LINESCROLL, EM_SCROLLCARET};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};

// Rich Edit wraps to one page width (twips). On a page with a wide table,
// give each ordinary paragraph a right margin equal to the overflow.
#[derive(Clone, Copy, Default)]
struct Measure {
    table: usize,
    overflow: usize,
}

impl Measure {
    fn new(hwnd: HWND, table: usize, zoom: usize) -> Self {
        if table == 0 {
            return Self::default();
        }
        let mut r = RECT::default();
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(1);
        let scrollbar = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) };
        unsafe {
            let _ = GetWindowRect(hwnd, &mut r);
        }
        let viewport = (r.right - r.left - scrollbar - 4).max(1) as usize * 144_000 / (dpi as usize * zoom);
        Self {
            table,
            overflow: table.saturating_sub(viewport),
        }
    }

    fn apply(self, hwnd: HWND) {
        if self.overflow == 0 {
            send(hwnd, EM_SETTARGETDEVICE, 0, 0);
        } else {
            unsafe {
                let dc = GetDC(Some(hwnd));
                send(hwnd, EM_SETTARGETDEVICE, dc.0 as usize, self.table as isize);
                ReleaseDC(Some(hwnd), dc);
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Location {
    pub source: usize,
    pub offset: usize,
}

#[derive(Default)]
pub(super) struct Rendered {
    pub index: usize,
    pub count: usize,
    blocks: Vec<Location>,
    pub links: Vec<(CHARRANGE, String)>,
    measure: Measure,
}

impl Rendered {
    pub fn needs_reflow(&self, hwnd: HWND, zoom: usize) -> bool {
        Measure::new(hwnd, self.measure.table, zoom).overflow != self.measure.overflow
    }

    pub fn at(&self, offset: usize) -> Location {
        let i = self.blocks.partition_point(|b| b.offset <= offset).saturating_sub(1);
        self.blocks.get(i).copied().unwrap_or_default()
    }

    pub fn offset(&self, source: usize) -> usize {
        let i = self.blocks.partition_point(|b| b.source <= source).saturating_sub(1);
        self.blocks.get(i).map_or(0, |b| b.offset)
    }
}

fn escape(out: &mut String, units: &[u16]) {
    for &u in units {
        match u {
            9 => out.push_str("\\tab "),
            10 => out.push_str("\\line "),
            92 | 123 | 125 => {
                out.push('\\');
                out.push(u as u8 as char);
            }
            32..=126 => out.push(u as u8 as char),
            _ => {
                let _ = write!(out, "\\u{}?", u as i16);
            }
        }
    }
}

fn rtf(page: Page<'_>, colors: settings::ThemeColors, measure: Measure) -> (String, Rendered) {
    let mut out = String::from("{\\rtf1\\ansi\\deff0\\uc1{\\fonttbl{\\f0\\fnil\\fcharset128 Yu Gothic UI;}{\\f1\\fmodern Consolas;}}{\\colortbl;");
    for color in [
        colors.fg,
        colors.current_line,
        colors.inactive_selection,
        colors.gutter_current,
    ]
    .into_iter()
    .chain(colors.tokens)
    {
        let rgb = darkmode::colorref(color).0;
        let _ = write!(
            out,
            "\\red{}\\green{}\\blue{};",
            rgb & 255,
            (rgb >> 8) & 255,
            (rgb >> 16) & 255
        );
    }
    out.push('}');
    let mut rendered = Rendered {
        index: page.index,
        count: page.count,
        measure,
        ..Default::default()
    };
    let mut offset = 0;
    for (i, b) in page.blocks.iter().enumerate() {
        if i > 0 {
            out.push_str("\\par ");
            offset += 1
        }
        rendered.blocks.push(Location {
            source: b.start,
            offset,
        });
        let margin = if b.columns.is_empty() {
            200 + measure.overflow
        } else {
            200
        };
        let _ = write!(out, "\\pard\\plain\\f0\\cf1\\fs23\\li200\\ri{margin}\\sa120");
        match b.kind {
            Kind::Heading => {
                let size = [42, 35, 30, 27, 25, 23][b.level.clamp(1, 6) - 1];
                let _ = write!(out, "\\b\\fs{size}\\sb140\\sa160");
            }
            Kind::Quote => out.push_str("\\li430\\cf4\\highlight2"),
            Kind::List => {
                let _ = write!(out, "\\li{}\\fi-220\\sa45", 200 + b.level.min(8) * 250);
            }
            Kind::Code => out.push_str("\\f1\\fs21\\li290\\highlight2"),
            Kind::TableHead | Kind::TableRow => {
                out.push_str("\\f1\\fs21\\sa35");
                if b.kind == Kind::TableHead {
                    out.push_str("\\b\\highlight3")
                } else if i % 2 == 0 {
                    out.push_str("\\highlight2")
                }
                let mut x = 200;
                for &col in b.columns.iter().take(32) {
                    x += 120 * (col + 3);
                    if x > 32000 {
                        break;
                    }
                    let _ = write!(out, "\\tx{x}");
                }
            }
            Kind::Rule => out.push_str("\\cf4"),
            _ => (),
        }
        out.push(' ');
        let units: Vec<u16> = b.text.encode_utf16().collect();
        let mut pos = 0;
        for s in &b.spans {
            if s.start < pos || s.start + s.len > units.len() {
                continue;
            }
            escape(&mut out, &units[pos..s.start]);
            out.push('{');
            if s.style & BOLD != 0 {
                out.push_str("\\b")
            }
            if s.style & ITALIC != 0 {
                out.push_str("\\i")
            }
            if s.style & STRIKE != 0 {
                out.push_str("\\strike")
            }
            if s.style & CODE != 0 {
                out.push_str("\\f1\\fs21\\highlight2")
            }
            if s.token != 0 {
                let _ = write!(out, "\\cf{}", 5 + s.token);
            }
            if let Some(url) = &s.link {
                out.push_str("\\ul\\cf17");
                let start = offset + s.start;
                rendered.links.push((
                    CHARRANGE {
                        cpMin: start as i32,
                        cpMax: (start + s.len) as i32,
                    },
                    url.clone(),
                ));
            }
            out.push(' ');
            pos = s.start + s.len;
            escape(&mut out, &units[s.start..pos]);
            out.push('}');
        }
        escape(&mut out, &units[pos..]);
        offset += units.len();
    }
    // Rich Edit applies the final paragraph's indent at its paragraph mark.
    out.push_str("\\par }\0");
    (out, rendered)
}

pub(super) fn install(hwnd: HWND, page: Page<'_>, preserve: bool, zoom: usize) -> Rendered {
    let colors = settings::active_colors();
    let table = page
        .blocks
        .iter()
        .filter(|b| !b.columns.is_empty())
        .map(|b| 480 + 120 * b.columns.iter().map(|col| col + 3).sum::<usize>())
        .max()
        .unwrap_or(0)
        .min(32_000);
    let measure = Measure::new(hwnd, table, zoom);
    let (stream, rendered) = rtf(page, colors, measure);
    let mut scroll = POINT::default();
    let selection = selection(hwnd);
    if preserve {
        send(hwnd, EM_GETSCROLLPOS, 0, &mut scroll as *mut _ as isize);
    }
    send(hwnd, WM_SETREDRAW, 0, 0);
    measure.apply(hwnd);
    send(hwnd, EM_SETBKGNDCOLOR, 0, darkmode::colorref(colors.bg).0 as isize);
    let options = SETTEXTEX {
        flags: ST_DEFAULT,
        codepage: 0,
    };
    send(
        hwnd,
        EM_SETTEXTEX,
        &options as *const _ as usize,
        stream.as_ptr() as isize,
    );
    let fmt = CHARFORMATW {
        cbSize: size_of::<CHARFORMATW>() as u32,
        dwMask: CFM_LINK,
        dwEffects: CFE_LINK,
        ..Default::default()
    };
    for (range, _) in &rendered.links {
        send(hwnd, EM_EXSETSEL, 0, range as *const _ as isize);
        send(
            hwnd,
            EM_SETCHARFORMAT,
            SCF_SELECTION as usize,
            &fmt as *const _ as isize,
        );
    }
    select(hwnd, if preserve { selection } else { CHARRANGE::default() });
    send(hwnd, EM_SETZOOM, zoom, 100);
    send(hwnd, EM_SETSCROLLPOS, 0, &scroll as *const _ as isize);
    send(hwnd, WM_SETREDRAW, 1, 0);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
    rendered
}

pub(super) fn selection(hwnd: HWND) -> CHARRANGE {
    let mut range = CHARRANGE::default();
    send(hwnd, EM_EXGETSEL, 0, &mut range as *mut _ as isize);
    range
}

pub(super) fn select(hwnd: HWND, range: CHARRANGE) {
    send(hwnd, EM_EXSETSEL, 0, &range as *const _ as isize);
}

pub(super) fn top(hwnd: HWND) -> usize {
    let first = send(hwnd, EM_GETFIRSTVISIBLELINE, 0, 0).max(0) as usize;
    send(hwnd, EM_LINEINDEX, first, 0).max(0) as usize
}

pub(super) fn visible(hwnd: HWND, offset: usize) -> bool {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    let mut pt = POINT::default();
    send(hwnd, WM_USER + 38, &mut pt as *mut _ as usize, offset as isize); // RichEdit EM_POSFROMCHAR
    pt.y >= 0 && pt.y + 16 < r.bottom
}

pub(super) fn reveal(hwnd: HWND, offset: usize, select_len: Option<usize>) {
    if let Some(n) = select_len {
        select(
            hwnd,
            CHARRANGE {
                cpMin: offset as i32,
                cpMax: (offset + n) as i32,
            },
        );
        send(hwnd, EM_SCROLLCARET, 0, 0);
    } else if !visible(hwnd, offset) {
        let first = send(hwnd, EM_GETFIRSTVISIBLELINE, 0, 0);
        let line = send(hwnd, EM_EXLINEFROMCHAR, 0, offset as isize);
        send(hwnd, EM_LINESCROLL, 0, line - first - 1);
    }
}
