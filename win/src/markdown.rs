//! Per-document Markdown UI. OS controls and the worker only exist when requested.
//! Never hold a window state borrow while sending messages to native controls.
mod controls;
mod images;
mod rich;

use crate::commands::{Command, TABLE};
use crate::util::{wide, with_state};
use crate::{darkmode, frame, settings, view};
use controls::*;
use lightwrite_core::markdown::{Preview, AUTO_LIMIT, MAX_BYTES, TOO_LARGE};
use lightwrite_core::search::CancelToken;
use lightwrite_core::Selection;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::RichEdit::{EM_SETZOOM, ENLINK, EN_LINK};
use windows::Win32::UI::Controls::{EM_SETSEL, NMHDR};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const TIMER: usize = 23;
type ParseResult = std::result::Result<Preview, &'static str>;

struct Job {
    generation: u64,
    cancel: CancelToken,
    rx: Receiver<(ParseResult, Duration)>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub struct Markdown {
    font: HFONT,
    bar: Controls,
    controls: Option<Controls>,
    mode: Command,
    follow: bool,
    searching: bool,
    zoom: usize,
    doc: Option<Rc<Preview>>,
    shown: Option<u64>,
    rendered: rich::Rendered,
    images: images::Images,
    pending: Option<Instant>,
    job: Option<Job>,
    slow: bool,
    ratio: f32,
    divider: Option<(RECT, bool)>,
    dragging: bool,
}

fn state<T>(owner: HWND, f: impl FnOnce(&mut Markdown) -> T) -> Option<T> {
    with_state(owner, |frame: &mut frame::Frame| frame.markdown.as_deref_mut().map(f)).flatten()
}

fn send(h: HWND, msg: u32, w: usize, l: isize) -> isize {
    unsafe { SendMessageW(h, msg, Some(WPARAM(w)), Some(LPARAM(l))).0 }
}

pub fn mode(owner: HWND) -> Option<Command> {
    state(owner, |m| m.mode)
}

fn controls(owner: HWND) -> Option<Controls> {
    state(owner, |m| m.controls.clone()).flatten()
}

pub fn reader(owner: HWND) -> Option<HWND> {
    state(owner, |m| m.controls.as_ref().map(Controls::text)).flatten()
}

pub fn focus(owner: HWND) -> Option<HWND> {
    if mode(owner) == Some(Command::MdPreview) {
        reader(owner)
    } else {
        frame::view_of(owner)
    }
}

pub fn reading(owner: HWND) -> bool {
    let h = unsafe { GetFocus() };
    state(owner, |m| {
        m.controls
            .as_ref()
            .is_some_and(|c| m.mode == Command::MdPreview || h == c.text() || h == c.get(QUERY))
    })
    .unwrap_or(false)
}

fn input<T>(owner: HWND, f: impl FnOnce(&mut view::View) -> T) -> Option<T> {
    with_state(frame::view_of(owner)?, f)
}

pub fn detach(owner: HWND) {
    let Some(md) = with_state(owner, |frame: &mut frame::Frame| frame.markdown.take()).flatten() else {
        return;
    };
    unsafe {
        let _ = KillTimer(Some(owner), TIMER);
    }
    if let Some(c) = md.controls {
        c.close()
    }
    md.bar.close();
    unsafe {
        let _ = DeleteObject(md.font.into());
    }
}

fn attach(owner: HWND) -> Result<()> {
    let font = ui_font(owner);
    let bar = match Controls::create(owner, false, font) {
        Ok(c) => c,
        Err(e) => {
            unsafe {
                let _ = DeleteObject(font.into());
            }
            return Err(e);
        }
    };
    let md = Markdown {
        font,
        bar,
        controls: None,
        mode: Command::MdEdit,
        follow: true,
        searching: false,
        zoom: 100,
        doc: None,
        shown: None,
        rendered: rich::Rendered::default(),
        images: images::Images::default(),
        job: None,
        pending: None,
        slow: false,
        ratio: 0.5,
        divider: None,
        dragging: false,
    };
    with_state(owner, |frame: &mut frame::Frame| frame.markdown = Some(Box::new(md)));
    frame::relayout(owner);
    Ok(())
}

pub fn opened(owner: HWND) {
    if mode(owner) == Some(Command::MdEdit) && settings::current().markdown_open_in_preview {
        change_mode(owner, Command::MdPreview);
    }
}

pub fn sync(owner: HWND, is_markdown: bool, changed: bool, selection: bool, scrolled: bool) {
    let old = mode(owner);
    if !is_markdown {
        if old.is_some() {
            detach(owner);
            frame::relayout(owner);
            if let Some(h) = frame::view_of(owner) {
                unsafe {
                    let _ = SetFocus(Some(h));
                }
            }
        }
        return;
    }
    if old.is_none() {
        if let Err(e) = attach(owner) {
            frame::flash_status(owner, &e.to_string())
        }
        return;
    }
    if old == Some(Command::MdEdit) {
        return;
    }
    if changed {
        schedule(owner, false, false);
    } else if selection || scrolled {
        follow(owner, scrolled && !selection);
    }
}

pub fn layout(owner: HWND, area: RECT) -> Option<RECT> {
    let available = controls::layout(owner, area)?;
    reflow(owner);
    Some(available)
}

fn reflow(owner: HWND) {
    let Some(text) = reader(owner) else { return };
    let Some(Some((doc, index, zoom))) = state(owner, |m| {
        if m.rendered.needs_reflow(text, m.zoom) {
            Some((m.doc.clone()?, m.rendered.index, m.zoom))
        } else {
            None
        }
    }) else {
        return;
    };
    let cache = state(owner, |m| m.images.cache.clone()).unwrap_or_default();
    let rendered = rich::install(text, doc.page(index), true, zoom, &cache);
    state(owner, |m| m.rendered = rendered);
}

pub fn theme(owner: HWND) {
    let Some((bar, controls, old)) = state(owner, |m| (m.bar.clone(), m.controls.clone(), m.font)) else {
        return;
    };
    let font = ui_font(owner);
    state(owner, |m| m.font = font);
    bar.apply(font);
    if let Some(c) = controls {
        c.apply(font);
        if let Some(i) = state(owner, |m| m.rendered.index) {
            page(owner, i, true);
        }
    }
    unsafe {
        let _ = DeleteObject(old.into());
    }
}

fn change_mode(owner: HWND, next: Command) {
    use Command::*;
    let Some((old, font)) = state(owner, |m| (m.mode, m.font)) else {
        return;
    };
    if old == next {
        return;
    }
    let Some(view) = frame::view_of(owner) else {
        return;
    };
    if next != MdEdit && input(owner, |v| v.model.table().len() > MAX_BYTES) == Some(true) {
        frame::flash_status(owner, TOO_LARGE);
        return;
    }
    if crate::ime::has_comp(view) {
        crate::ime::complete_composition(view);
    }
    if next == MdEdit {
        unsafe {
            let _ = KillTimer(Some(owner), TIMER);
        }
        let c = state(owner, |m| {
            m.mode = next;
            m.doc = None;
            m.shown = None;
            m.rendered = rich::Rendered::default();
            m.images = images::Images::default();
            m.job = None;
            m.pending = None;
            m.slow = false;
            m.searching = false;
            m.zoom = 100;
            m.divider = None;
            m.dragging = false;
            m.controls.take()
        })
        .flatten();
        if let Some(c) = c {
            c.close()
        }
    } else {
        if old == MdEdit {
            match Controls::create(owner, true, font) {
                Ok(c) => {
                    state(owner, |m| m.controls = Some(c));
                }
                Err(e) => {
                    frame::flash_status(owner, &format!("プレビューを開けません。{e}"));
                    return;
                }
            }
        }
        if next == MdPreview {
            crate::findbar::hide_if_visible_for_view(view);
        }
        state(owner, |m| {
            m.mode = next;
            m.searching = false;
        });
    }
    frame::relayout(owner);
    unsafe {
        let _ = SetFocus(focus(owner));
    }
    if old == MdEdit {
        schedule(owner, true, false)
    }
}

fn schedule(owner: HWND, immediate: bool, forced: bool) {
    let Some(c) = controls(owner) else { return };
    let Some(bytes) = input(owner, |v| v.model.table().len()) else {
        return;
    };
    if bytes > MAX_BYTES {
        change_mode(owner, Command::MdEdit);
        frame::flash_status(owner, TOO_LARGE);
        return;
    }
    let manual = bytes > AUTO_LIMIT || state(owner, |m| m.slow).unwrap_or(false);
    let defer = manual && !forced;
    let delay = if immediate { 0 } else { 180 };
    let empty = state(owner, |m| {
        if forced {
            m.images = images::Images::default();
        }
        if let Some(j) = &m.job {
            j.cancel.cancel()
        }
        m.pending = (!defer).then(|| Instant::now() + Duration::from_millis(delay));
        if defer {
            m.job = None
        }
        m.doc.is_none()
    })
    .unwrap_or(false);
    unsafe {
        let _ = EnableWindow(c.button(Command::MdSource), false);
        let _ = KillTimer(Some(owner), TIMER);
    }
    label(
        c.button(Command::MdRefresh),
        if defer { "未反映・更新" } else { "更新中…" },
    );
    if defer {
        if empty {
            label(c.text(), "この文書は手動更新です。「未反映・更新」を押すと表示します。")
        }
        return;
    }
    if immediate {
        timer(owner)
    } else {
        unsafe {
            SetTimer(Some(owner), TIMER, delay as u32, None);
        }
    }
}

pub fn timer(owner: HWND) {
    unsafe {
        let _ = KillTimer(Some(owner), TIMER);
    }
    let Some(c) = controls(owner) else { return };
    let Some((generation, composing, bytes)) = input(owner, |v| {
        (v.model.generation(), v.comp.is_some(), v.model.table().len())
    }) else {
        return;
    };
    let mut completed = None;
    let launch = state(owner, |m| {
        if let Some(job) = &m.job {
            match job.rx.try_recv() {
                Err(TryRecvError::Empty) => return false,
                result => {
                    if job.generation == generation && !job.cancel.is_cancelled() {
                        if composing {
                            m.pending = Some(Instant::now() + Duration::from_millis(180));
                        } else {
                            completed = Some(result.unwrap_or((Err("解析を完了できませんでした。"), Duration::ZERO)));
                        }
                    }
                    m.job = None;
                }
            }
        }
        let launch = !composing && m.pending.is_some_and(|when| when <= Instant::now());
        if launch {
            m.pending = None;
        }
        launch
    })
    .unwrap_or(false);

    if launch {
        let Some(table) = input(owner, |v| v.model.table().clone()) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let cancel = CancelToken::new();
        let token = cancel.clone();
        state(owner, |m| m.job = Some(Job { generation, cancel, rx }));
        // The worker owns an immutable table. A closed frame drops the receiver.
        let _ = std::thread::Builder::new().name("markdown".into()).spawn(move || {
            let start = Instant::now();
            let result = Preview::from_table(&table, &token);
            if !token.is_cancelled() {
                let _ = tx.send((result, start.elapsed()));
            }
        });
    }
    if let Some((result, elapsed)) = completed {
        match result {
            Ok(document) => {
                let slow = elapsed > Duration::from_millis(350);
                let head = input(owner, |v| v.head()).unwrap_or(0);
                let top = rich::top(c.text());
                let source = state(owner, |m| {
                    let target = if m.mode == Command::MdSplit && m.follow {
                        Some(head)
                    } else {
                        None
                    };
                    let index = document.page_index(target.unwrap_or_else(|| m.rendered.at(top).source));
                    m.doc = Some(Rc::new(document));
                    m.shown = Some(generation);
                    m.slow = slow;
                    (index, target)
                });
                if let Some((index, target)) = source {
                    page(owner, index, true);
                    if let Some(offset) = target {
                        reveal(owner, offset, None)
                    }
                }
                unsafe {
                    let _ = EnableWindow(c.button(Command::MdSource), true);
                }
                label(
                    c.button(Command::MdRefresh),
                    if slow || bytes > AUTO_LIMIT {
                        "手動更新"
                    } else {
                        "更新"
                    },
                );
            }
            Err(error) => {
                state(owner, |m| {
                    m.doc = None;
                    m.shown = None;
                    m.images = images::Images::default();
                    m.rendered = rich::Rendered::default()
                });
                label(c.text(), error);
                label(c.button(Command::MdRefresh), "更新");
                frame::relayout(owner);
            }
        }
    }
    if let Some(Some(index)) = state(owner, |m| m.images.poll().then_some(m.rendered.index)) {
        page(owner, index, true);
    }
    if state(owner, |m| m.job.is_some() || m.pending.is_some() || m.images.pending()) == Some(true) {
        unsafe {
            SetTimer(Some(owner), TIMER, if composing { 100 } else { 12 }, None);
        }
    }
}

fn page(owner: HWND, index: usize, preserve: bool) {
    let Some(text) = reader(owner) else { return };
    let Some((Some(doc), old, zoom)) = state(owner, |m| (m.doc.clone(), m.rendered.index, m.zoom)) else {
        return;
    };
    let path = frame::view_of(owner).and_then(view::path_of);
    let Some((cache, pending)) = state(owner, |m| {
        m.images.show(doc.page(index), path);
        (m.images.cache.clone(), m.images.pending())
    }) else {
        return;
    };
    if pending {
        unsafe {
            SetTimer(Some(owner), TIMER, 20, None);
        }
    }
    let rendered = rich::install(text, doc.page(index), preserve && old == index, zoom, &cache);
    state(owner, |m| m.rendered = rendered);
    frame::relayout(owner);
}

fn reveal(owner: HWND, source: usize, selection: Option<(usize, usize)>) {
    let Some(text) = reader(owner) else { return };
    let Some((Some(index), current)) = state(owner, |m| {
        (m.doc.as_ref().map(|d| d.page_index(source)), m.rendered.index)
    }) else {
        return;
    };
    if index != current {
        page(owner, index, false);
    }
    if let Some((offset, len)) = state(owner, |m| {
        let r = &m.rendered;
        let base = r.original(r.offset(source));
        let start = base + selection.map_or(0, |s| s.0);
        let at = r.displayed(start, false);
        (at, selection.map(|s| r.displayed(start + s.1, true) - at))
    }) {
        rich::reveal(text, offset, len);
    }
}

fn follow(owner: HWND, scroll: bool) {
    let Some(Some(shown)) = state(owner, |m| {
        if m.follow && m.mode == Command::MdSplit {
            m.shown
        } else {
            None
        }
    }) else {
        return;
    };
    let target = input(owner, |v| {
        if v.comp.is_some() || v.model.generation() != shown {
            return None;
        }
        let t = v.model.table();
        Some(if scroll {
            t.line_start(v.layout.position(v.scroll_row, t).line)
        } else {
            v.head()
        })
    })
    .flatten();
    if let Some(offset) = target {
        reveal(owner, offset, None)
    }
}

fn jump(owner: HWND) {
    let Some(text) = reader(owner) else { return };
    let Some(view) = frame::view_of(owner) else {
        return;
    };
    let range = rich::selection(text);
    let mut pos = range.cpMin.max(0) as usize;
    if range.cpMin == range.cpMax && !rich::visible(text, pos) {
        pos = rich::top(text);
    }
    let Some((Some(shown), source)) = state(owner, |m| (m.shown, m.rendered.at(pos).source)) else {
        return;
    };
    if input(owner, |v| v.model.generation()) != Some(shown) {
        frame::flash_status(owner, "先にプレビューを更新してください。");
        return;
    }
    if mode(owner) == Some(Command::MdPreview) {
        change_mode(owner, Command::MdSplit);
    }
    view::with_view(view, |v| v.set_selections(vec![Selection::caret(source)]));
    unsafe {
        let _ = SetFocus(Some(view));
    }
}

fn zoom(owner: HWND, delta: i32) {
    let Some(c) = controls(owner) else { return };
    let Some(percent) = state(owner, |m| {
        m.zoom = if delta == 0 {
            100
        } else {
            (m.zoom as i32 + delta).clamp(60, 240) as usize
        };
        m.zoom
    }) else {
        return;
    };
    send(c.text(), EM_SETZOOM, percent, 100);
    reflow(owner);
    label(c.get(RESET), &format!("{percent}%"));
    unsafe {
        let _ = SetFocus(Some(c.text()));
    }
}

fn show_find(owner: HWND, show: bool) {
    let Some(c) = controls(owner) else { return };
    state(owner, |m| m.searching = show);
    frame::relayout(owner);
    let q = c.get(QUERY);
    unsafe {
        let _ = SetFocus(Some(if show { q } else { c.text() }));
    }
    if show {
        send(q, EM_SETSEL, 0, -1);
    }
}

fn find(owner: HWND, backwards: bool) {
    let Some(c) = controls(owner) else { return };
    let query = c.get(QUERY);
    let mut buffer = vec![0u16; unsafe { GetWindowTextLengthW(query) }.max(0) as usize + 1];
    let n = unsafe { GetWindowTextW(query, &mut buffer) } as usize;
    if n == 0 {
        show_find(owner, true);
        return;
    }
    let s = String::from_utf16_lossy(&buffer[..n]);
    let sel = rich::selection(c.text());
    let pos = if backwards { sel.cpMin } else { sel.cpMax }.max(0) as usize;
    let Some((Some(doc), at)) = state(owner, |m| (m.doc.clone(), m.rendered.at(pos))) else {
        return;
    };
    let offset = state(owner, |m| m.rendered.original(pos) - m.rendered.original(at.offset)).unwrap_or(0);
    if let Some(hit) = doc.find(&s, at.source, offset, backwards) {
        reveal(owner, hit.start, Some((hit.offset, hit.length)));
    } else {
        frame::flash_status(owner, "プレビュー内に一致する文字列がありません。");
    }
}

fn popup(owner: HWND, button: HWND, rows: impl IntoIterator<Item = (usize, String)>) -> usize {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        for (id, name) in rows {
            let s = wide(&name.replace('&', "&&"));
            let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(s.as_ptr()));
        }
        let mut rect = RECT::default();
        let _ = GetWindowRect(button, &mut rect);
        let id = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY,
            rect.left,
            rect.bottom,
            None,
            owner,
            None,
        )
        .0 as usize;
        let _ = DestroyMenu(menu);
        id
    }
}

fn outline(owner: HWND) {
    let Some(c) = controls(owner) else { return };
    let Some(Some(doc)) = state(owner, |m| m.doc.clone()) else {
        return;
    };
    let count = doc.heading_count();
    if count == 0 {
        frame::flash_status(owner, "見出しがありません。");
        return;
    }
    let b = c.button(Command::MdContents);
    let start = if count > 100 {
        let headings = doc.outline(0, 100, usize::MAX);
        let id = popup(
            owner,
            b,
            headings.iter().enumerate().map(|(i, h)| {
                (
                    i + 1,
                    format!("{}–{}  {}", i * 100 + 1, ((i + 1) * 100).min(count), h.title),
                )
            }),
        );
        if id == 0 {
            return;
        }
        (id - 1) * 100
    } else {
        0
    };
    let headings = doc.outline(start, 1, 100);
    let id = popup(
        owner,
        b,
        headings
            .iter()
            .enumerate()
            .map(|(i, h)| (i + 1, format!("{}{}", "  ".repeat(h.level - 1), h.title))),
    );
    if let Some(h) = headings.get(id.wrapping_sub(1)) {
        reveal(owner, h.start, Some((0, 0)));
        unsafe {
            let _ = SetFocus(Some(c.text()));
        }
    }
}

pub fn button(owner: HWND, id: u16) -> bool {
    match id {
        FORMAT => {
            if let Some(b) = state(owner, |m| m.bar.get(FORMAT)) {
                let selected = popup(
                    owner,
                    b,
                    TABLE
                        .iter()
                        .filter(|e| format_name(e.cmd).is_some())
                        .map(|e| (e.cmd as usize, e.title.into())),
                );
                if let Some(cmd) = Command::from_id(selected as u16) {
                    command(owner, cmd);
                }
            }
        }
        SMALLER => zoom(owner, -10),
        RESET => zoom(owner, 0),
        LARGER => zoom(owner, 10),
        SEARCH => show_find(owner, true),
        CLOSE => show_find(owner, false),
        UP => find(owner, true),
        DOWN => find(owner, false),
        QUERY | COUNT | READER => {}
        _ => return false,
    }
    true
}

fn format_name(cmd: Command) -> Option<&'static str> {
    Some(match cmd {
        Command::MdHeading1 => "h1",
        Command::MdHeading2 => "h2",
        Command::MdHeading3 => "h3",
        Command::MdHeading4 => "h4",
        Command::MdHeading5 => "h5",
        Command::MdHeading6 => "h6",
        Command::MdBold => "bold",
        Command::MdItalic => "italic",
        Command::MdStrike => "strike",
        Command::MdLink => "link",
        Command::MdCode => "code",
        Command::MdFence => "fence",
        Command::MdQuote => "quote",
        Command::MdBullet => "bullet",
        Command::MdNumber => "number",
        Command::MdTask => "task",
        Command::MdTable => "table",
        Command::MdAlign => "alignTable",
        _ => return None,
    })
}

pub fn command(owner: HWND, cmd: Command) -> bool {
    use Command::*;
    let Some(mode) = mode(owner) else {
        return false;
    };
    match cmd {
        MdEdit | MdSplit | MdPreview => change_mode(owner, cmd),
        MdFollow => {
            let checked = state(owner, |m| {
                m.follow = !m.follow;
                m.follow
            })
            .unwrap_or(false);
            if let Some(c) = controls(owner) {
                controls::checked(c.button(cmd), checked);
            }
            if checked {
                follow(owner, false)
            }
        }
        MdSource => jump(owner),
        MdRefresh => schedule(owner, true, true),
        MdDefault => {
            settings::update(|s| s.markdown_open_in_preview = !s.markdown_open_in_preview);
        }
        MdContents => outline(owner),
        MdPrior | MdNext => {
            if let Some(index) = state(owner, |m| m.rendered.index) {
                page(
                    owner,
                    if cmd == MdPrior {
                        index.saturating_sub(1)
                    } else {
                        index + 1
                    },
                    false,
                );
                unsafe {
                    let _ = SetFocus(reader(owner));
                }
            }
        }
        Split if mode != MdEdit => change_mode(owner, MdEdit),
        Replace | GoToLine if mode == MdPreview => {
            change_mode(owner, MdSplit);
            return false;
        }
        _ if format_name(cmd).is_some() => {
            let Some(view) = frame::view_of(owner) else {
                return true;
            };
            if reading(owner) || frame::reference_of(owner) == Some(unsafe { GetFocus() }) || view::is_loading(view) {
                return true;
            }
            let name = format_name(cmd).unwrap();
            if let Some(Err(error)) = view::with_view(view, |v| v.markdown_edit(name)) {
                frame::flash_status(owner, error);
            }
            unsafe {
                let _ = SetFocus(Some(view));
            }
        }
        _ if reading(owner) => {
            let Some(text) = reader(owner) else {
                return false;
            };
            match cmd {
                Find => show_find(owner, true),
                FindNext | FindPrevious => find(owner, cmd == FindPrevious),
                Copy => {
                    send(text, WM_COPY, 0, 0);
                }
                SelectAll => {
                    send(text, EM_SETSEL, 0, -1);
                }
                FontBigger => zoom(owner, 10),
                FontSmaller => zoom(owner, -10),
                FontReset => zoom(owner, 0),
                Undo
                | Redo
                | Cut
                | Paste
                | Delete
                | Indent
                | Outdent
                | ToggleComment
                | DuplicateLine
                | DeleteLine
                | MoveLineUp
                | MoveLineDown
                | SortLines
                | RemoveDuplicateLines
                | TrimTrailingWhitespace
                | Uppercase
                | Lowercase
                | Capitalize
                | ToHalfWidth
                | ToFullWidth
                | ReplaceAll
                | SelectLine
                | SelectWord
                | AddNextMatch
                | UseSelectionForFind => frame::flash_status(owner, "原文で操作してください。"),
                _ => return false,
            }
        }
        _ => return false,
    }
    true
}

pub fn key(owner: HWND, msg: &MSG) -> bool {
    let vk = VIRTUAL_KEY(msg.wParam.0 as u16);
    if !matches!(vk, VK_RETURN | VK_ESCAPE | VK_F6) {
        return false;
    }
    let Some(c) = controls(owner) else {
        return false;
    };
    let h = unsafe { GetFocus() };
    if h == c.get(QUERY) {
        match vk {
            VK_RETURN => {
                find(owner, unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0);
                return true;
            }
            VK_ESCAPE => {
                show_find(owner, false);
                return true;
            }
            _ => {}
        }
    }
    if vk == VK_F6 && mode(owner) == Some(Command::MdSplit) {
        let next = if h == c.text() {
            frame::view_of(owner)
        } else {
            Some(c.text())
        };
        unsafe {
            let _ = SetFocus(next);
        }
        return true;
    }
    false
}

pub fn update_menu(owner: HWND, menu: HMENU) {
    use Command::*;
    let mode = mode(owner);
    let following = state(owner, |m| m.follow).unwrap_or(false);
    let read_only = frame::view_of(owner).is_some_and(view::is_read_only);
    let active = mode.is_some() && mode != Some(MdEdit);
    for e in TABLE
        .iter()
        .filter(|e| (MdEdit as u16..=MdAlign as u16).contains(&(e.cmd as u16)))
    {
        let enabled = mode.is_some()
            && match e.cmd {
                MdEdit | MdSplit | MdPreview | MdDefault => true,
                MdFollow => mode == Some(MdSplit),
                MdSource | MdRefresh | MdContents | MdPrior | MdNext => active,
                _ => mode != Some(MdPreview) && !read_only,
            };
        let check = match e.cmd {
            MdFollow => following,
            MdDefault => settings::current().markdown_open_in_preview,
            _ => mode == Some(e.cmd),
        };
        unsafe {
            let _ = EnableMenuItem(
                menu,
                e.cmd as u32,
                MF_BYCOMMAND | if enabled { MF_ENABLED } else { MF_GRAYED },
            );
            let _ = CheckMenuItem(
                menu,
                e.cmd as u32,
                (MF_BYCOMMAND | if check { MF_CHECKED } else { MF_UNCHECKED }).0,
            );
        }
    }
    unsafe {
        let _ = EnableMenuItem(
            menu,
            Split as u32,
            MF_BYCOMMAND | if active { MF_GRAYED } else { MF_ENABLED },
        );
    }
}

/// # Safety
/// Only called with WM_NOTIFY's live lParam, while handling that message.
pub unsafe fn notify(owner: HWND, l: LPARAM) -> bool {
    if l.0 == 0 {
        return false;
    }
    let header = unsafe { (l.0 as *const NMHDR).read_unaligned() };
    if header.code != EN_LINK || reader(owner) != Some(header.hwndFrom) {
        return false;
    }
    let e = unsafe { (l.0 as *const ENLINK).read_unaligned() };
    if e.msg == WM_LBUTTONUP {
        let range = rich::selection(header.hwndFrom);
        if range.cpMin != range.cpMax {
            return true;
        }
        let first = e.chrg.cpMin;
        let url = state(owner, |m| {
            m.rendered
                .links
                .iter()
                .find(|(r, _, _)| r.cpMin <= first && first < r.cpMax)
                .map(|(_, s, image)| (s.clone(), *image))
        })
        .flatten();
        if let Some((url, image)) = url.filter(|(s, _)| s.starts_with("https://") || s.starts_with("http://")) {
            if image {
                state(owner, |m| m.images.request(&url, true));
                unsafe {
                    SetTimer(Some(owner), TIMER, 20, None);
                }
                return true;
            }
            unsafe {
                let _ = windows::Win32::UI::Shell::ShellExecuteW(
                    Some(owner),
                    w!("open"),
                    PCWSTR(wide(&url).as_ptr()),
                    None,
                    None,
                    SW_SHOWNORMAL,
                );
            }
        }
    }
    true
}

pub fn drag(owner: HWND, msg: u32, l: LPARAM) -> bool {
    let Some((Some((d, vertical)), dragging)) = state(owner, |m| (m.divider, m.dragging)) else {
        return false;
    };
    let x = crate::util::lo(l.0);
    let y = crate::util::hi(l.0);
    let hit = x >= d.left && x < d.right && y >= d.top && y < d.bottom;
    unsafe {
        if msg == WM_CAPTURECHANGED || msg == WM_LBUTTONUP && dragging {
            state(owner, |m| m.dragging = false);
            if GetCapture() == owner {
                let _ = ReleaseCapture();
            }
            return dragging;
        }
        if !hit && !dragging {
            return false;
        }
        if let Ok(cursor) = LoadCursorW(None, if vertical { IDC_SIZEWE } else { IDC_SIZENS }) {
            SetCursor(Some(cursor));
        }
        if msg == WM_LBUTTONDOWN {
            state(owner, |m| m.dragging = true);
            let _ = SetCapture(owner);
        } else if dragging && msg == WM_MOUSEMOVE {
            let mut area = RECT::default();
            let _ = GetClientRect(owner, &mut area);
            let ratio = if vertical {
                x as f32 / area.right.max(1) as f32
            } else {
                let bottom = area.bottom - crate::statusbar::height_px(owner, settings::current().show_status_bar);
                let top = crate::titlebar::height_px(owner)
                    + frame::findbar_of(owner).map_or(0, crate::findbar::height_px)
                    + 34 * windows::Win32::UI::HiDpi::GetDpiForWindow(owner) as i32 / 96;
                (y - top) as f32 / (bottom - top).max(1) as f32
            };
            state(owner, |m| m.ratio = ratio.clamp(0.3, 0.7));
            frame::relayout(owner);
        }
    }
    true
}

pub(crate) fn image_count(owner: HWND) -> usize {
    state(owner, |m| m.images.cache.len()).unwrap_or(0)
}

pub(crate) fn ready(owner: HWND) -> bool {
    let generation = input(owner, |v| v.model.generation());
    state(owner, |m| {
        m.doc.is_some() && !m.images.pending() && m.pending.is_none() && m.job.is_none() && m.shown == generation
    })
    .unwrap_or(false)
}

pub(crate) fn check_find(owner: HWND, query: &str) -> Option<(i32, i32)> {
    let c = controls(owner)?;
    show_find(owner, true);
    label(c.get(QUERY), query);
    find(owner, false);
    let r = rich::selection(c.text());
    show_find(owner, false);
    Some((r.cpMin, r.cpMax))
}

pub(crate) fn metrics(owner: HWND) -> Option<(usize, usize, usize, bool)> {
    state(owner, |m| (m.rendered.index, m.rendered.count, m.zoom, m.follow))
}
