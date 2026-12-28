//! Native read-only Rich Edit. Generate only our own RTF controls. Every character
//! of untrusted document text is escaped, and links are kept out of the RTF.
use super::*;
use lightwrite_core::markdown::{Kind, Page, BOLD, CODE, ITALIC, STRIKE};
use std::fmt::Write;
use windows::Win32::UI::Controls::RichEdit::*;
use windows::Win32::UI::Controls::{
    EM_GETFIRSTVISIBLELINE, EM_LINEINDEX, EM_LINESCROLL, EM_SCROLLCARET, EM_SETREADONLY,
};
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
        let viewport = Self::viewport(hwnd, zoom);
        Self {
            table,
            overflow: table.saturating_sub(viewport),
        }
    }

    fn viewport(hwnd: HWND, zoom: usize) -> usize {
        let mut r = RECT::default();
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(1);
        let scrollbar = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) };
        unsafe {
            let _ = GetWindowRect(hwnd, &mut r);
        }
        (r.right - r.left - scrollbar - 4).max(1) as usize * 144_000 / (dpi as usize * zoom)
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
    pub links: Vec<(CHARRANGE, String, bool)>,
    collapsed: Vec<(usize, usize)>,
    image_width: usize,
    measure: Measure,
}

impl Rendered {
    pub fn needs_reflow(&self, hwnd: HWND, zoom: usize) -> bool {
        (self.measure.table > 0 && Measure::new(hwnd, self.measure.table, zoom).overflow != self.measure.overflow)
            || (self.image_width > 0 && self.image_width != Measure::viewport(hwnd, zoom))
    }

    pub fn original(&self, mut pos: usize) -> usize {
        for &(start, len) in &self.collapsed {
            if pos <= start {
                break;
            }
            pos += len - 1;
        }
        pos
    }

    pub fn displayed(&self, original: usize, end: bool) -> usize {
        let mut pos = original;
        for &(start, len) in &self.collapsed {
            if original <= start {
                break;
            }
            if original < start + len {
                return pos - (original - start) + usize::from(end);
            }
            pos -= len - 1;
        }
        pos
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

// The RTF PNG importer retains compressed data across reader destruction.
// Insert thumbnails through the native image API after loading just the text.
struct Picture<'a> {
    position: i32,
    width: i32,
    height: i32,
    png: &'a [u8],
    alt: Vec<u16>,
}

impl Picture<'_> {
    fn insert(&self, hwnd: HWND) -> bool {
        // SAFETY: the stream and parameters live through the synchronous call.
        let Some(stream) = (unsafe { windows::Win32::UI::Shell::SHCreateMemStream(Some(self.png)) }) else {
            return false;
        };
        let params = RICHEDIT_IMAGE_PARAMETERS {
            xWidth: self.width,
            yHeight: self.height,
            Ascent: self.height,
            pwszAlternateText: PCWSTR(self.alt.as_ptr()),
            pIStream: std::mem::ManuallyDrop::new(Some(stream)),
            ..Default::default()
        };
        select(
            hwnd,
            CHARRANGE {
                cpMin: self.position,
                cpMax: self.position,
            },
        );
        let result = send(hwnd, EM_INSERTIMAGE, 0, &params as *const _ as isize);
        drop(std::mem::ManuallyDrop::into_inner(params.pIStream));
        result == 0
    }
}

fn rtf<'a>(
    page: &Page<'_>,
    colors: settings::ThemeColors,
    measure: Measure,
    images: &'a images::Cache,
    viewport: usize,
) -> (String, Rendered, Vec<Picture<'a>>) {
    let mut pictures = Vec::new();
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
    let mut removed = 0;
    let mut image_count = 0;
    let mut pixels = 0;
    for (i, b) in page.blocks.iter().enumerate() {
        if i > 0 {
            out.push_str("\\par ");
            offset += 1
        }
        rendered.blocks.push(Location {
            source: b.start,
            offset: offset - removed,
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
            let mut url = s.link.as_ref();
            let mut request = false;
            if let Some(image) = &s.image {
                image_count += 1;
                if image_count <= 16 {
                    if let Some(thumb) = images
                        .get(&image.src)
                        .filter(|t| pixels + t.width * t.height <= 4_194_304)
                    {
                        let start = offset + s.start;
                        let w = (image.width.map_or(thumb.width, u32::from).min(thumb.width) as usize * 15)
                            .min(viewport.saturating_sub(520 + b.level.min(8) * 250).max(180));
                        let h = (w * thumb.height as usize / thumb.width as usize).max(1);
                        pictures.push(Picture {
                            position: (start - removed) as i32,
                            width: w as i32,
                            height: h as i32,
                            png: &thumb.png,
                            alt: units[s.start..s.start + s.len].iter().copied().chain([0]).collect(),
                        });
                        if let Some(link) = url {
                            rendered.links.push((
                                CHARRANGE {
                                    cpMin: (start - removed) as i32,
                                    cpMax: (start - removed + 1) as i32,
                                },
                                link.clone(),
                                false,
                            ));
                        }
                        rendered.collapsed.push((start, s.len));
                        rendered.image_width = viewport;
                        pixels += thumb.width * thumb.height;
                        removed += s.len - 1;
                        pos = s.start + s.len;
                        continue;
                    }
                    if image.remote {
                        url = Some(&image.src);
                        request = true;
                    }
                }
            }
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
            if let Some(url) = url {
                out.push_str("\\ul\\cf17");
                let start = offset + s.start - removed;
                rendered.links.push((
                    CHARRANGE {
                        cpMin: start as i32,
                        cpMax: (start + s.len) as i32,
                    },
                    url.clone(),
                    request,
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
    (out, rendered, pictures)
}

pub(super) fn install(hwnd: HWND, page: Page<'_>, preserve: bool, zoom: usize, images: &images::Cache) -> Rendered {
    let colors = settings::active_colors();
    let table = page
        .blocks
        .iter()
        .filter(|b| !b.columns.is_empty())
        .map(|b| 480 + 120 * b.columns.iter().map(|col| col + 3).sum::<usize>())
        .max()
        .unwrap_or(0)
        .min(32_000);
    let measure = if table == 0 {
        Measure::default()
    } else {
        Measure::new(hwnd, table, zoom)
    };
    let viewport = if images.is_empty() {
        0
    } else {
        Measure::viewport(hwnd, zoom)
    };
    let (stream, mut rendered, pictures) = rtf(&page, colors, measure, images, viewport);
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
    let load = |stream: &str| {
        send(
            hwnd,
            EM_SETTEXTEX,
            &options as *const _ as usize,
            stream.as_ptr() as isize,
        );
    };
    load(&stream);
    if !pictures.is_empty() {
        send(hwnd, EM_SETREADONLY, 0, 0);
        let inserted = pictures.iter().all(|picture| picture.insert(hwnd));
        send(hwnd, EM_SETREADONLY, 1, 0);
        if !inserted {
            let (fallback, plain, _) = rtf(&page, colors, measure, &images::Cache::new(), 0);
            load(&fallback);
            rendered = plain;
        }
    }
    let fmt = CHARFORMATW {
        cbSize: size_of::<CHARFORMATW>() as u32,
        dwMask: CFM_LINK,
        dwEffects: CFE_LINK,
        ..Default::default()
    };
    for (range, _, _) in &rendered.links {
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
