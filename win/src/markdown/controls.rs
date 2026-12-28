//! Per-frame controls. The system Rich Edit module is loaded on the first preview only.
use super::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::UI::Controls::RichEdit::{
    EM_AUTOURLDETECT, EM_EXLIMITTEXT, EM_SETEVENTMASK, EM_SETUNDOLIMIT, ENM_LINK, MSFTEDIT_CLASS,
};
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED};
use windows::Win32::UI::HiDpi::GetDpiForWindow;

pub(super) const FORMAT: u16 = 710;
pub(super) const SMALLER: u16 = 711;
pub(super) const LARGER: u16 = 712;
pub(super) const RESET: u16 = 713;
pub(super) const SEARCH: u16 = 714;
pub(super) const QUERY: u16 = 715;
pub(super) const UP: u16 = 716;
pub(super) const DOWN: u16 = 717;
pub(super) const CLOSE: u16 = 718;
pub(super) const COUNT: u16 = 719;
pub(super) const READER: u16 = 720;

#[derive(Clone, Default)]
pub(super) struct Controls {
    items: Vec<(u16, HWND)>,
}

impl Controls {
    pub fn get(&self, id: u16) -> HWND {
        self.items
            .iter()
            .find(|(i, _)| *i == id)
            .map(|&(_, h)| h)
            .unwrap_or_default()
    }
    pub fn text(&self) -> HWND {
        self.get(READER)
    }
    pub fn button(&self, cmd: Command) -> HWND {
        self.get(cmd as u16)
    }
    pub fn close(self) {
        for (_, h) in self.items {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }
    pub fn apply(&self, font: HFONT) {
        for &(id, h) in &self.items {
            if id != READER {
                send(h, WM_SETFONT, font.0 as usize, 1);
            }
            darkmode::apply_control(
                h,
                match id {
                    READER => darkmode::Part::Scrolling,
                    QUERY => darkmode::Part::Edit,
                    _ => darkmode::Part::Button,
                },
            );
        }
    }
    fn add(&mut self, owner: HWND, class: PCWSTR, id: u16, label: &str, style: WINDOW_STYLE) -> Result<HWND> {
        let label = wide(label);
        let h = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR(label.as_ptr()),
                WS_CHILD | WS_TABSTOP | style,
                0,
                0,
                1,
                1,
                Some(owner),
                Some(HMENU(id as usize as *mut _)),
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?
        };
        self.items.push((id, h));
        Ok(h)
    }
    pub fn create(owner: HWND, reader: bool, font: HFONT) -> Result<Self> {
        let mut controls = Controls::default();
        let result = controls.make(owner, reader);
        if let Err(e) = result {
            controls.close();
            return Err(e);
        }
        controls.apply(font);
        Ok(controls)
    }
    fn make(&mut self, owner: HWND, reader: bool) -> Result<()> {
        use Command::*;
        if !reader {
            for (command, label) in [(MdEdit, "編集"), (MdSplit, "分割"), (MdPreview, "プレビュー")] {
                self.add(
                    owner,
                    w!("BUTTON"),
                    command as u16,
                    label,
                    WINDOW_STYLE((BS_RADIOBUTTON | BS_PUSHLIKE) as u32),
                )?;
            }
            self.add(owner, w!("BUTTON"), FORMAT, "書式 ▾", WINDOW_STYLE(0))?;
            return Ok(());
        }
        static MODULE: std::sync::OnceLock<Result<()>> = std::sync::OnceLock::new();
        MODULE
            .get_or_init(|| unsafe {
                LoadLibraryExW(w!("msftedit.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).map(|_| ())
            })
            .clone()?;
        let text = self.add(
            owner,
            MSFTEDIT_CLASS,
            READER,
            "",
            WS_VSCROLL | WS_HSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY | ES_NOHIDESEL) as u32),
        )?;
        send(text, EM_SETUNDOLIMIT, 0, 0);
        send(text, EM_EXLIMITTEXT, 0, 512 * 1024);
        send(text, EM_AUTOURLDETECT, 0, 0);
        send(text, EM_SETEVENTMASK, 0, ENM_LINK as isize);
        for (id, label) in [
            (MdContents as u16, "目次 ▾"),
            (MdSource as u16, "原文へ"),
            (MdRefresh as u16, "更新"),
            (SMALLER, "−"),
            (RESET, "100%"),
            (LARGER, "＋"),
            (SEARCH, "検索"),
            (MdPrior as u16, "前へ"),
            (MdNext as u16, "次へ"),
            (COUNT, ""),
            (UP, "↑"),
            (DOWN, "↓"),
            (CLOSE, "完了"),
        ] {
            self.add(owner, w!("BUTTON"), id, label, WINDOW_STYLE(0))?;
        }
        self.add(
            owner,
            w!("BUTTON"),
            MdFollow as u16,
            "追従",
            WINDOW_STYLE((BS_CHECKBOX | BS_PUSHLIKE) as u32),
        )?;
        let query = self.add(
            owner,
            w!("EDIT"),
            QUERY,
            "",
            WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )?;
        let tip = wide("プレビュー内を検索");
        send(query, 0x1501, 1, tip.as_ptr() as isize); // EM_SETCUEBANNER
        Ok(())
    }
}

pub(super) fn ui_font(owner: HWND) -> HFONT {
    unsafe {
        let height = -(13 * GetDpiForWindow(owner) as i32 / 96);
        CreateFontW(
            height,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Yu Gothic UI"),
        )
    }
}

pub(super) fn checked(hwnd: HWND, on: bool) {
    send(
        hwnd,
        BM_SETCHECK,
        if on { BST_CHECKED.0 } else { BST_UNCHECKED.0 } as usize,
        0,
    );
}

pub(super) fn show(h: HWND, rect: Option<RECT>) {
    unsafe {
        if let Some(r) = rect {
            let _ = MoveWindow(
                h,
                r.left,
                r.top,
                (r.right - r.left).max(1),
                (r.bottom - r.top).max(1),
                true,
            );
            let _ = ShowWindow(h, SW_SHOWNA);
        } else {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

pub(super) fn label(hwnd: HWND, s: &str) {
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide(s).as_ptr()));
    }
}

pub(super) fn layout(owner: HWND, mut area: RECT) -> Option<RECT> {
    use Command::*;
    let (bar, controls, mode, follow, searching, page, count, ratio) = state(owner, |m| {
        (
            m.bar.clone(),
            m.controls.clone(),
            m.mode,
            m.follow,
            m.searching,
            m.rendered.index,
            m.rendered.count,
            m.ratio,
        )
    })?;
    let dpi = unsafe { GetDpiForWindow(owner) } as i32;
    let px = |n: i32| n * dpi / 96;
    let control = |x: i32, y: i32, w: i32| RECT {
        left: x,
        top: y + px(4),
        right: x + px(w),
        bottom: y + px(30),
    };
    let (x, y) = (px(6), area.top);
    let compact = area.right < px(510);
    let widths = if compact { [40, 40, 78] } else { [54, 54, 96] };
    let mut left = x;
    for (cmd, w) in [MdEdit, MdSplit, MdPreview].into_iter().zip(widths) {
        let b = bar.button(cmd);
        show(b, Some(control(left, y, w)));
        checked(b, mode == cmd);
        left += px(w + 1);
    }
    show(
        bar.get(FORMAT),
        (mode != MdPreview).then(|| control(left + px(6), y, 60)),
    );
    area.top += px(34);
    let Some(c) = controls else { return Some(area) };
    let refresh_width = if compact { 84 } else { 118 };
    show(
        c.button(MdRefresh),
        Some(control(area.right - px(refresh_width + 6), y, refresh_width)),
    );
    let sync = c.button(MdFollow);
    show(
        sync,
        (mode == MdSplit && area.right >= px(410)).then(|| control(area.right - px(refresh_width + 66), y, 56)),
    );
    checked(sync, follow);

    let mut panel = area;
    if mode == MdSplit {
        let vertical = area.right >= px(780);
        let mut divider = area;
        if vertical {
            let mid = (area.right as f32 * ratio) as i32;
            area.right = mid - px(3);
            panel.left = mid + px(3);
            divider.left = area.right;
            divider.right = panel.left;
        } else {
            let mid = area.top + ((area.bottom - area.top) as f32 * ratio) as i32;
            area.bottom = mid - px(3);
            panel.top = mid + px(3);
            divider.top = area.bottom;
            divider.bottom = panel.top;
        }
        state(owner, |m| m.divider = Some((divider, vertical)));
    } else {
        state(owner, |m| m.divider = None);
    }
    let (x, y, r) = (panel.left + px(5), panel.top, panel.right - px(5));
    let zoom = r - x >= px(310);
    for (id, x, w, visible) in [
        (MdContents as u16, x, 58, !searching),
        (MdSource as u16, x + px(61), 64, !searching),
        (SMALLER, r - px(169), 30, zoom && !searching),
        (RESET, r - px(138), 54, zoom && !searching),
        (LARGER, r - px(83), 30, zoom && !searching),
        (SEARCH, r - px(50), 50, !searching),
        (UP, r - px(114), 30, searching),
        (DOWN, r - px(83), 30, searching),
        (CLOSE, r - px(50), 50, searching),
    ] {
        show(c.get(id), visible.then(|| control(x, y, w)));
    }
    show(
        c.get(QUERY),
        searching.then(|| RECT {
            left: x,
            top: y + px(5),
            right: r - px(117),
            bottom: y + px(29),
        }),
    );
    panel.top += px(34);
    if count > 1 {
        panel.bottom -= px(34);
        label(c.get(COUNT), &format!("{} / {}", page + 1, count));
        unsafe {
            let _ = EnableWindow(c.button(MdPrior), page > 0);
            let _ = EnableWindow(c.button(MdNext), page + 1 < count);
            let _ = EnableWindow(c.get(COUNT), false);
        }
    }
    let mid = (x + r) / 2;
    for (id, left, w) in [
        (MdPrior as u16, mid - px(104), 50),
        (COUNT, mid - px(50), 100),
        (MdNext as u16, mid + px(54), 50),
    ] {
        show(c.get(id), (count > 1).then(|| control(left, panel.bottom, w)));
    }
    show(c.text(), Some(panel));
    Some(area)
}
