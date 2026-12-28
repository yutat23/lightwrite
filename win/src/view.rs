//! The editor: a child window that draws the document on the cell grid and edits it.
//!
//! Positions on screen are visual rows (wrapped rows when wrapping). The scroll position is the
//! first visible row plus a pixel offset inside it, so a 1 GB document (millions of rows) keeps
//! exact positions; cells and rows come only from the core's layout, as on the Mac.

use std::ffi::c_void;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lightwrite_core::layout::{CellWalker, LayoutParams, Mark};
use lightwrite_core::load::{LineEnding, TextEncoding};
use lightwrite_core::model::{EditKind, Selection, TextChange, TextEdit, TextModel};
use lightwrite_core::nav::TextNavigation;
use lightwrite_core::save::SaveOptions;
use lightwrite_core::syntax::{SyntaxHighlighter, TokenType};
use lightwrite_core::pairs::{self, BracketPair};
use lightwrite_core::PieceTable;
use lightwrite_editor::document::{format_status_bar_with_caret, DocumentState, StatusBarInfo};
use lightwrite_editor::layout::{EditorLayout, LineEntry, Widths};
use lightwrite_editor::rect::RectSelection;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

use crate::app;
use crate::clipboard;
use crate::scrollbar;
use crate::commands::Command;
use crate::decor::{self, Display, TIMER_BLINK, TIMER_HIGHLIGHT};
use crate::overview::{self, MinimapCache};
use crate::edit::beep;
use crate::file::LoadedDocument;
use crate::frame;
use crate::mouse::{self, MouseState};
use crate::ime::{self, complete_composition, has_comp, update_ime_windows, Comp};
use crate::render::{DrawCtx, RowText};
use crate::settings::{self, ThemeColors};
use crate::text::{self, Fonts, Metrics};
use crate::util::{log, rect, set_state, take_state, with_state};

const CLASS: PCWSTR = w!("LightWriteView");
/// Space above the first row (below the ruler when it is shown).
const TOP_INSET: f32 = 4.0;
const TEXT_INSET: f32 = 8.0;
const TIMER_MEASURE: usize = 2;

pub(crate) struct Target {
    rt: ID2D1HwndRenderTarget,
    fg: ID2D1SolidColorBrush,
    color: ID2D1SolidColorBrush,
    misc: ID2D1SolidColorBrush,
    /// One brush per token type (`TokenType::ALL` order), colored from the theme on each paint.
    tokens: Vec<ID2D1SolidColorBrush>,
    size: (u32, u32),
}

/// Result of matching a completed background load against the view's current state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadMatch {
    /// Request ID does not match (superseded by a newer load or no load in progress).
    Stale,
    /// Request ID matches and the document has not changed since the load began.
    Ready,
    /// Request ID matches, but the document was modified while the load was running.
    DocumentChanged,
}

pub struct View {
    pub(crate) hwnd: HWND,
    pub(crate) doc_id: u64,
    pub(crate) alive: Arc<AtomicBool>,
    pub(crate) load_req_id: u64,
    pub(crate) loading: bool,
    pub(crate) pending_load_path: Option<PathBuf>,
    pub(crate) load_base_state_id: u64,
    /// Where dragged text would be dropped (drawn as a caret while a drag is over the window).
    pub(crate) drop_caret: Option<usize>,
    pub model: TextModel,
    pub path: Option<PathBuf>,
    /// The file at `path` when it was last read or written (`file::changed_on_disk`).
    pub(crate) disk_stamp: Option<crate::file::DiskStamp>,
    pub doc: DocumentState,
    pub(crate) extra: crate::workspace::ViewState,
    pub(crate) tab_width: usize,
    pub(crate) soft_tabs: bool,
    pub(crate) colors: ThemeColors,
    pub(crate) layout: EditorLayout,
    pub(crate) widths: Widths,
    pub(crate) fonts: Fonts,
    pub(crate) font_size: f32,
    /// The settings' font size, family and spacing the fonts were made from.
    pub(crate) base_font_size: f32,
    pub(crate) font_family: String,
    pub(crate) line_spacing: f32,
    pub(crate) display: Display,
    pub(crate) highlighter: Option<SyntaxHighlighter>,
    pub(crate) highlighting: bool,
    pub(crate) highlight_target: usize,
    pub(crate) focused: bool,
    pub(crate) caret_on: bool,
    pub(crate) minimap: MinimapCache,
    /// Tokens of lines by their start state (`decor::line_tokens`).
    pub(crate) token_cache: std::collections::HashMap<usize, (u8, Rc<Vec<lightwrite_core::syntax::Token>>)>,
    pub(crate) wrap: bool,
    pub(crate) target: Option<Target>,
    pub(crate) lost_targets: u32,
    pub(crate) dpi: f32,
    /// First visible row and the pixels (DIPs) of it scrolled above the top.
    pub(crate) scroll_row: usize,
    pub(crate) scroll_sub: f32,
    /// Horizontal scroll in DIPs (f64: a 1 GB line is billions of DIPs wide).
    pub(crate) scroll_x: f64,
    /// Column (cells from the row start) kept by vertical moves.
    pub(crate) goal_x: Option<f64>,
    pub(crate) comp: Option<Comp>,
    /// Rectangular selection (its rows are also the model's selections).
    pub(crate) rect: Option<RectSelection>,
    /// Line comment of the document's language (set with syntax highlighting, 4g).
    pub(crate) comment_prefix: Option<String>,
    /// Find match highlights (`findbar.rs`).
    pub(crate) find_matches: Vec<std::ops::Range<usize>>,
    pub(crate) find_generation: Option<u64>,
    pub(crate) current_find_match: Option<std::ops::Range<usize>>,
    /// The pair of brackets at the caret, for the text (generation) and caret it was looked up for.
    pub(crate) brackets: Option<(u64, usize, Option<BracketPair>)>,
    pub(crate) high_surrogate: Option<u16>,
    pub(crate) mouse: MouseState,
    pub(crate) measuring: bool,
    // Work left for after the state is released (it sends messages).
    pub(crate) title_changed: bool,
    pub(crate) status_changed: bool,
    /// The scroll position or range may have changed (overlay scroll bars show for a while).
    pub(crate) scrollbars_changed: bool,
    pub(crate) text_changed: bool,
    pub(crate) bars: crate::scrollbar::ScrollBars,
    /// What screen readers see (`access.rs`): the scroll bars, which are drawn here.
    pub(crate) access: crate::access::Access,
    /// Time of each `render` up to `EndDraw` (the benchmark reads it).
    pub build_ms: Vec<f64>,
}

pub fn register() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_IBEAM)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(Error::from_thread());
        }
        Ok(())
    }
}

pub fn is_view(hwnd: HWND) -> bool {
    let mut name = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut name) } as usize;
    String::from_utf16_lossy(&name[..n]) == "LightWriteView"
}

pub fn create(parent: HWND, doc_id: u64) -> Result<HWND> {
    create_inner(parent, doc_id, None)
}

pub fn create_with_doc(
    parent: HWND,
    doc_id: u64,
    table: PieceTable,
    doc: DocumentState,
) -> Result<HWND> {
    create_inner(parent, doc_id, Some((table, doc)))
}

fn create_inner(
    parent: HWND,
    doc_id: u64,
    initial: Option<(PieceTable, DocumentState)>,
) -> Result<HWND> {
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
            100,
            Some(parent),
            None,
            Some(instance.into()),
            None,
        )?;
        let view = View::new(hwnd, doc_id, initial)?;
        set_state(hwnd, view);
        crate::dnd::register(hwnd);
        finish(hwnd);
        Ok(hwnd)
    }
}

/// File name and whether there are unsaved changes, for the window title.
pub fn title_info(view: HWND) -> Option<(String, bool)> {
    with_state(view, |v: &mut View| {
        let display_path = v.path.as_ref().or(v.pending_load_path.as_ref());
        let name = display_path.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        let mut title = name.unwrap_or_else(|| "名称未設定".into());
        title.push_str(v.extra.title_suffix());
        if v.extra.paused { title.push_str(&format!(" 一時停止中（+{} 行）", v.extra.unread)); }
        (title, v.is_dirty())
    })
}

/// Formatted status bar fields and whether a background load is in progress.
pub fn status_info(view: HWND) -> Option<(StatusBarInfo, bool)> {
    with_state(view, |v: &mut View| (v.status_bar_info(), v.loading))
}

pub fn is_dirty(view: HWND) -> bool {
    with_state(view, |v: &mut View| v.is_dirty()) == Some(true)
}

pub fn path_of(view: HWND) -> Option<PathBuf> {
    with_state(view, |v: &mut View| v.path.clone()).flatten()
}

pub fn pending_load_path(view: HWND) -> Option<PathBuf> {
    with_state(view, |v: &mut View| v.pending_load_path.clone()).flatten()
}

/// Committed and/or currently loading paths associated with this view.
pub fn open_paths(view: HWND) -> Vec<PathBuf> {
    with_state(view, |v: &mut View| {
        let mut out = Vec::new();
        if let Some(p) = &v.path {
            out.push(p.clone());
        }
        if let Some(p) = &v.pending_load_path {
            out.push(p.clone());
        }
        out
    })
    .unwrap_or_default()
}

pub fn is_read_only(view: HWND) -> bool {
    with_state(view, |v: &mut View| v.extra.read_only) == Some(true)
}

pub fn is_loading(view: HWND) -> bool {
    with_state(view, |v: &mut View| v.loading) == Some(true)
}

/// True if this view is an untouched, empty, untitled document that can host a newly opened file.
pub fn is_reusable_empty(view: HWND) -> bool {
    with_state(view, |v: &mut View| {
        v.path.is_none()
            && v.pending_load_path.is_none()
            && !v.loading
            && !v.extra.read_only
            && v.model.table().is_empty()
            && !v.is_dirty()
    }) == Some(true)
}

pub fn begin_load(view: HWND, path: PathBuf) -> Option<(u64, u64, u64, Arc<AtomicBool>)> {
    let ids = with_state(view, |v: &mut View| {
        v.load_req_id = v.load_req_id.wrapping_add(1);
        v.loading = true;
        // Reloading a changed file should keep the reader's place. The request ID
        // prevents a superseded reload from moving a later document's cursor.
        v.extra.restore = (v.path.as_ref() == Some(&path)).then(|| (v.load_req_id, v.head(), v.scroll_row));
        v.pending_load_path = Some(path);
        v.load_base_state_id = v.model.state_id();
        v.title_changed = true;
        v.status_changed = true;
        (v.doc_id, v.load_req_id, v.load_base_state_id, Arc::clone(&v.alive))
    });
    finish(view);
    ids
}

pub fn mark_closing(view: HWND) {
    with_state(view, |v: &mut View| {
        v.alive.store(false, Ordering::Release);
    });
}

pub fn check_load_result(view: HWND, req_id: u64, base_state_id: u64) -> LoadMatch {
    with_state(view, |v: &mut View| {
        if !v.loading || v.load_req_id != req_id {
            LoadMatch::Stale
        } else if v.model.state_id() != base_state_id || v.comp.is_some() {
            LoadMatch::DocumentChanged
        } else {
            LoadMatch::Ready
        }
    })
    .unwrap_or(LoadMatch::Stale)
}

pub fn cancel_load(view: HWND) {
    with_state(view, |v: &mut View| {
        v.loading = false;
        v.pending_load_path = None;
        v.title_changed = true;
        v.status_changed = true;
    });
    finish(view);
}

/// Applies a completed load to the view and returns any load warning message to flash.
pub fn apply_loaded_doc(view: HWND, path: PathBuf, loaded: LoadedDocument) -> Option<String> {
    let opening_markdown = loaded.language_name.as_deref() == Some("Markdown")
        && with_state(view, |v: &mut View| v.path.as_ref() != Some(&path)) == Some(true);
    let warning = with_state(view, |v: &mut View| v.apply_loaded(path, loaded)).flatten();
    finish(view);
    if opening_markdown {
        if let Ok(parent) = unsafe { GetParent(view) } {
            if frame::view_of(parent) == Some(view) {
                crate::markdown::opened(parent);
            }
        }
    }
    warning
}

pub fn save_target(view: HWND) -> Option<(Option<PathBuf>, SaveOptions)> {
    with_state(view, |v: &mut View| {
        if v.loading || v.extra.read_only {
            None
        } else {
            Some((v.path.clone(), v.doc.save_options()))
        }
    })
    .flatten()
}

pub fn snapshot_for_save(view: HWND) -> Option<(PieceTable, u64)> {
    with_state(view, |v: &mut View| {
        if v.loading || v.extra.read_only {
            None
        } else {
            Some((v.model.table().clone(), v.model.state_id()))
        }
    })
    .flatten()
}

pub fn revert_target(view: HWND) -> Option<(PathBuf, Option<TextEncoding>)> {
    with_state(view, |v: &mut View| {
        v.path.clone().map(|p| (p, v.doc.disk_encoding()))
    })
    .flatten()
}

pub fn mark_saved(
    view: HWND,
    path: PathBuf,
    encoding: TextEncoding,
    has_bom: bool,
    line_ending: LineEnding,
    state_id: u64,
    detected_lang: Option<String>,
) {
    with_state(view, |v: &mut View| {
        v.extra.external = false;
        v.path = Some(path);
        v.doc.apply_saved(encoding, has_bom, line_ending, state_id);
        if v.doc.language_name.is_none() && detected_lang.is_some() {
            // Highlighting, comments and tab settings follow the language found from the new name.
            v.set_language(detected_lang);
        }
        v.title_changed = true;
        v.status_changed = true;
        v.invalidate();
    });
    finish(view);
}

pub fn snapshot_for_duplicate(view: HWND) -> Option<(PieceTable, DocumentState)> {
    with_state(view, |v: &mut View| {
        let table = v.model.table().clone();
        let doc = v.doc.duplicated(0, !table.is_empty());
        (table, doc)
    })
}

pub fn set_colors(view: HWND, colors: ThemeColors) {
    with_state(view, |v: &mut View| {
        v.colors = colors;
        v.invalidate();
    });
}

/// Wrapping and the language, for the View menu's check marks.
pub fn menu_state(view: HWND) -> Option<(bool, Option<String>)> {
    with_state(view, |v: &mut View| (v.wrap, v.doc.language_name.clone()))
}

/// The settings changed (`frame::apply_settings`).
pub fn apply_settings(view: HWND) {
    with_view(view, |v: &mut View| v.apply_settings());
}

/// After the settings are applied (`frame::apply_settings`, wrapping included): the text may have
/// moved under a composition (wrapping, the scroll bar lanes, the font), and the IME's windows
/// follow it.
pub fn follow_composition(view: HWND) {
    if has_comp(view) {
        update_ime_windows(view);
    }
}

pub fn command(view: HWND, cmd: Command) {
    if matches!(cmd, Command::Cut | Command::Paste) && is_read_only(view) {
        beep();
        return;
    }
    // An edit must not move the text under a composition: commit it first (with the state released).
    if has_comp(view) {
        complete_composition(view);
    }
    match cmd {
        // The clipboard can send messages (delayed rendering by its owner): the state is not
        // borrowed while it is open, and the selection is checked again afterwards.
        Command::Copy | Command::Cut => {
            let Some((payload, sels, rect, state)) = with_state(view, |v: &mut View| {
                (v.copy_payload(), v.model.selections().to_vec(), v.rect, v.model.state_id())
            }) else {
                return;
            };
            // CF_UNICODETEXT ends at a NUL: the rest would be lost on the way back.
            if payload.text.is_empty() || payload.text.contains('\0') {
                beep();
                return;
            }
            if clipboard::set_payload(view, &payload) && cmd == Command::Cut {
                with_state(view, |v: &mut View| {
                    if v.model.state_id() == state && v.model.selections() == sels.as_slice() && v.rect == rect {
                        v.cut_selection();
                    }
                });
            }
        }
        Command::Paste => {
            let Some(before) = with_state(view, |v: &mut View| (v.model.state_id(), v.model.selections().to_vec(), v.rect))
            else {
                return;
            };
            if let Some((text, kind)) = clipboard::get_payload(view) {
                with_state(view, |v: &mut View| {
                    // The clipboard owner may have sent us messages while rendering its data.
                    if (v.model.state_id(), v.model.selections().to_vec(), v.rect) == before {
                        v.paste_payload(&text, kind);
                    }
                });
            }
        }
        _ => {
            with_state(view, |v: &mut View| v.command(cmd));
        }
    }
    finish(view);
}

/// Runs `f` on the view's state, then the work that must wait until it is released.
pub fn with_view<R>(view: HWND, f: impl FnOnce(&mut View) -> R) -> Option<R> {
    let r = with_state(view, f);
    finish(view);
    r
}

/// Work that sends messages (title, status bar, the overlay scroll bars' timer), done with the
/// state released.
fn finish(hwnd: HWND) {
    let Some((title, status, bars, text_changed, access, markdown)) = with_state(hwnd, |v: &mut View| {
        // The scroll bars moved or changed: so did what screen readers see of them.
        let access = (v.scrollbars_changed && v.access.is_active()).then(|| {
            let tree = v.access_tree();
            v.access.update(tree)
        });
        let r = (
            v.title_changed,
            v.status_changed,
            v.scrollbars_changed && v.note_scroll_position(),
            v.text_changed,
            access.flatten(),
            v.doc.language_name.as_deref() == Some("Markdown"),
        );
        v.title_changed = false;
        v.status_changed = false;
        v.scrollbars_changed = false;
        v.text_changed = false;
        r
    }) else {
        return;
    };
    crate::access::raise(access);
    unsafe {
        if bars {
            // The overlay bars show for a while after scrolling.
            SetTimer(Some(hwnd), scrollbar::TIMER_SCROLLBARS, scrollbar::TICK_MS, None);
        }
        if title || status || text_changed || (markdown && bars) {
            if let Ok(parent) = GetParent(hwnd) {
                if frame::view_of(parent) == Some(hwnd) && (markdown || crate::markdown::mode(parent).is_some()) {
                    crate::markdown::sync(parent, markdown, text_changed, status, bars);
                }
                if title {
                    frame::update_title(parent);
                }
                if status {
                    frame::update_status(parent);
                }
                if text_changed {
                    frame::on_text_changed(parent);
                }
            }
        }
    }
}

pub(crate) fn utf8_len(units: &[u16]) -> usize {
    char::decode_utf16(units.iter().copied()).map(|c| c.map_or(3, char::len_utf8)).sum()
}

impl View {
    pub(crate) fn new(
        hwnd: HWND,
        doc_id: u64,
        initial: Option<(PieceTable, DocumentState)>,
    ) -> Result<View> {
        let s = settings::current();
        let (table, mut doc, mark_clean) = match initial {
            Some((t, d)) => (t, d, false),
            None => (PieceTable::new(), DocumentState::new(&s), true),
        };
        let model = TextModel::new(table);
        if mark_clean {
            doc.mark_saved(model.state_id());
        }
        let tab_width = s.tab_width_for(doc.language_name.as_deref());
        let soft_tabs = s.soft_tabs_for(doc.language_name.as_deref());
        let font_size = (s.font_size as f32).clamp(6.0, 72.0);
        let sh = app::shared();
        let fonts = Fonts::new(
            &sh.dw,
            settings::font_family(&s),
            font_size,
            "BIZ UDGothic,MS Gothic",
            s.line_spacing as f32,
        )?;
        let widths = make_widths(&sh.dw, &fonts, s.full_width_grid);
        let params = fonts.m.params(tab_width, None);
        let layout = EditorLayout::new(params, model.table(), &widths);
        let wrap = doc.initial_wrap_enabled(&s);
        let mut view = View {
            hwnd,
            doc_id,
            alive: Arc::new(AtomicBool::new(true)),
            load_req_id: 0,
            loading: false,
            pending_load_path: None,
            load_base_state_id: 0,
            drop_caret: None,
            model,
            path: None,
            disk_stamp: None,
            doc,
            extra: Default::default(),
            tab_width,
            soft_tabs,
            colors: settings::active_colors(),
            layout,
            widths,
            fonts,
            font_size,
            base_font_size: font_size,
            font_family: settings::font_family(&s).to_string(),
            line_spacing: s.line_spacing as f32,
            display: Display::from_settings(&s),
            highlighter: None,
            highlighting: false,
            highlight_target: 0,
            focused: false,
            caret_on: true,
            minimap: MinimapCache::default(),
            token_cache: Default::default(),
            wrap,
            target: None,
            lost_targets: 0,
            dpi: unsafe { GetDpiForWindow(hwnd) } as f32,
            scroll_row: 0,
            scroll_sub: 0.0,
            scroll_x: 0.0,
            goal_x: None,
            comp: None,
            rect: None,
            comment_prefix: None,
            find_matches: Vec::new(),
            find_generation: None,
            current_find_match: None,
            brackets: None,
            high_surrogate: None,
            mouse: MouseState::default(),
            measuring: false,
            title_changed: true,
            status_changed: true,
            scrollbars_changed: true,
            bars: Default::default(),
            access: crate::access::Access::new(hwnd),
            text_changed: false,
            build_ms: Vec::new(),
        };
        if view.wrap {
            view.reconfigure(false);
        }
        let lang = view.doc.language_name.clone();
        view.set_language(lang);
        Ok(view)
    }

    pub fn is_dirty(&self) -> bool {
        self.doc.is_dirty(&self.model)
    }

    pub fn status_bar_info(&mut self) -> StatusBarInfo {
        let head = self.head();
        let table_len = self.model.table().len();
        let caret_line = self.model.table().line_at(head.min(table_len));
        let rel = head.min(table_len) - self.model.table().line_start(caret_line);
        let e = self.entry(caret_line);
        let (caret_cell, _) = self.layout.cell_and_row(&e, rel, &self.widths);
        let mut info = format_status_bar_with_caret(
            self.model.table(),
            self.model.selections(),
            caret_line,
            caret_cell,
            self.layout.params(),
            self.rect,
            &self.doc,
            self.tab_width,
            self.soft_tabs,
        );
        let bytes: usize = self.model.selections().iter().map(|s| s.range().len()).sum();
        if bytes != 0 {
            info.selection.push_str(&format!(" · {bytes} B (UTF-8)"));
        }
        info
    }

    /// Replaces the document contents and metadata after a load completes, returning any warning.
    pub(crate) fn apply_loaded(&mut self, path: PathBuf, loaded: LoadedDocument) -> Option<String> {
        let s = settings::current();
        self.loading = false;
        self.pending_load_path = None;
        self.comp = None;
        // The old text's rectangle and drag do not apply to the new one.
        self.rect = None;
        self.mouse.cancel();
        self.find_matches.clear();
        self.find_generation = None;
        self.current_find_match = None;
        let same_file = self.path.as_ref() == Some(&path);
        self.extra.external = false;
        if !same_file {
            self.extra.bookmarks.clear();
            self.extra.markers.clear();
        }
        self.model.reset(loaded.table);
        let state_id = self.model.state_id();
        self.doc.apply_loaded_metadata(
            loaded.encoding,
            loaded.has_bom,
            loaded.line_ending,
            loaded.mixed_line_endings,
            loaded.invalid_sequences,
            loaded.file_size,
            loaded.language_name,
            state_id,
        );
        self.path = Some(path);
        self.tab_width = s.tab_width_for(self.doc.language_name.as_deref());
        self.wrap = self.doc.initial_wrap_enabled(&s);
        self.scroll_row = 0;
        self.scroll_sub = 0.0;
        self.scroll_x = 0.0;
        self.goal_x = None;
        self.layout = EditorLayout::new(self.params(), self.model.table(), &self.widths);
        let lang = self.doc.language_name.clone();
        self.set_language(lang);
        self.schedule_measure();
        self.title_changed = true;
        self.status_changed = true;
        self.scrollbars_changed = true;
        self.text_changed = true;
        crate::workspace::loaded(self);
        self.invalidate();
        self.doc.load_warning_message(s.large_file_threshold_mb)
    }

    pub(crate) fn m(&self) -> Metrics {
        self.fonts.m
    }

    pub(crate) fn scale(&self) -> f32 {
        self.dpi / 96.0
    }

    /// Size of the text's area in DIPs: the client area less the scroll bars' lanes.
    pub(crate) fn client_size(&self) -> (f32, f32) {
        let (w, h) = self.window_size();
        ((w - self.v_lane()).max(0.0), (h - self.h_lane()).max(0.0))
    }

    /// y of the first row's top when not scrolled within it (DIPs).
    pub(crate) fn top_inset(&self) -> f32 {
        TOP_INSET + self.ruler_height()
    }

    pub(crate) fn gutter_width(&self) -> f32 {
        if !self.display.line_numbers {
            return 0.0;
        }
        let digits = self.model.table().line_count().to_string().len().max(3) as f32;
        let m = self.m();
        ((digits + 2.2) * m.digit_width).ceil()
    }

    /// x of cell 0 of an unwrapped line, in DIPs (far left of the window when scrolled).
    pub(crate) fn origin_x(&self) -> f64 {
        (self.gutter_width() + TEXT_INSET) as f64 - self.scroll_x
    }

    pub(crate) fn text_width(&self) -> f32 {
        (self.text_right() - self.gutter_width() - TEXT_INSET - self.m().half).max(self.m().half * 8.0)
    }

    pub(crate) fn visible_rows(&self) -> usize {
        ((self.client_size().1 - self.top_inset()) / self.m().line_height).floor().max(1.0) as usize
    }

    pub(crate) fn params(&self) -> LayoutParams {
        let m = self.m();
        let wrap = self.wrap.then(|| ((self.text_width() / m.cell).floor() as usize).max(m.cells_per_space * 8));
        m.params(self.tab_width, wrap)
    }

    pub(crate) fn total_rows(&self) -> usize {
        self.layout.total_rows(self.model.table())
    }

    /// Lays out again after a change of parameters (window width while wrapping, fonts).
    pub(crate) fn reconfigure(&mut self, widths_changed: bool) {
        // Keep the text at the top in view: its row changes when lines rewrap.
        let top = self.offset_at(self.scroll_row, 0.0);
        self.reconfigure_at(top, widths_changed);
    }

    fn reconfigure_at(&mut self, top: usize, widths_changed: bool) {
        self.layout.configure(self.params(), widths_changed, self.model.table(), &self.widths);
        self.scroll_row = self.visual_of(top).0.min(self.max_top_row());
        self.schedule_measure();
        self.scrollbars_changed = true;
        self.invalidate();
    }

    pub(crate) fn schedule_measure(&mut self) {
        if !self.measuring && self.layout.is_measuring_wrap(self.model.table()) {
            self.measuring = true;
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_MEASURE, 1, None);
            }
        }
    }

    pub(crate) fn measure_tick(&mut self) {
        let more = self.layout.measure_step(self.model.table(), &self.widths, Duration::from_millis(12));
        self.scrollbars_changed = true;
        self.invalidate();
        if !more {
            self.measuring = false;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_MEASURE);
            }
        }
    }

    pub(crate) fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub(crate) fn entry(&mut self, line: usize) -> Rc<LineEntry> {
        self.layout.entry(line, self.model.table(), &self.widths)
    }

    // MARK: Positions

    /// Visual row and cells from the row start of a document offset (with the composition at the caret).
    pub(crate) fn visual_of(&mut self, offset: usize) -> (usize, f64) {
        let table = self.model.table();
        let line = table.line_at(offset.min(table.len()));
        let mut rel = offset - table.line_start(line);
        if let Some(c) = &self.comp {
            if c.line == line && rel >= c.at {
                rel += utf8_len(&c.text[..c.cursor]);
            }
        }
        let e = self.entry(line);
        let (cell, sub) = self.layout.cell_and_row(&e, rel, &self.widths);
        let start = EditorLayout::row_start(&e, sub);
        (self.layout.first_row(line) + sub, cell as f64 - start.cell as f64)
    }

    /// Document offset nearest to a visual row and cells from its start.
    pub(crate) fn offset_at(&mut self, row: usize, x: f64) -> usize {
        let row = row.min(self.total_rows().saturating_sub(1));
        let pos = self.layout.position(row, self.model.table());
        let e = self.entry(pos.line);
        let start = EditorLayout::row_start(&e, pos.sub);
        let mut rel = self.layout.byte_at(&e, pos.sub, start.cell as f64 + x.max(0.0), &self.widths);
        // Bytes of the line as shown include the composition: map them back to the document.
        if let Some(c) = self.comp.as_ref().filter(|c| c.line == pos.line) {
            let len = utf8_len(&c.text);
            rel = if rel <= c.at { rel } else if rel < c.at + len { c.at } else { rel - len };
        }
        let table = self.model.table();
        table.line_start(pos.line) + rel.min(table.line_range(pos.line).len())
    }

    /// Visual positions of the cursors on lines `first..=last`.
    pub(crate) fn visible_carets(&mut self, first: usize, last: usize) -> Vec<(usize, f64)> {
        let table = self.model.table();
        let (lo, hi) = (table.line_start(first), table.line_end(last));
        let heads: Vec<usize> = self.model.selections().iter().map(|s| s.head).filter(|&h| h >= lo && h <= hi).collect();
        heads.into_iter().map(|h| self.visual_of(h)).collect()
    }

    /// Where the brackets paired at the caret are drawn: visual row, x and width (cells) of each.
    fn bracket_marks(&mut self, first: usize, last: usize) -> Vec<(usize, f64, f64)> {
        let [s] = self.model.selections() else { return Vec::new() };
        if !s.is_empty() || self.rect.is_some() || self.comp.is_some() || !settings::current().highlight_brackets {
            return Vec::new();
        }
        let (generation, head) = (self.model.generation(), s.head);
        if self.brackets.as_ref().is_none_or(|b| (b.0, b.1) != (generation, head)) {
            // Looked up on every move of the caret: not too far.
            self.brackets = Some((generation, head, pairs::matching(self.model.table(), head, 256 << 10)));
        }
        let Some((_, _, Some(pair))) = self.brackets.clone() else { return Vec::new() };
        let table = self.model.table();
        let (lo, hi) = (table.line_start(first), table.line_end(last));
        let visible: Vec<_> = [pair.open, pair.close].into_iter().filter(|r| r.start >= lo && r.start <= hi).collect();
        let half = self.m().cells_per_space as f64;
        visible
            .into_iter()
            .map(|r| {
                let (row, x) = self.visual_of(r.start);
                let (end_row, end) = self.visual_of(r.end);
                // At the end of a wrapped row the next offset is on the row below.
                (row, x, if end_row == row { end - x } else { r.len().min(2) as f64 * half })
            })
            .collect()
    }

    pub(crate) fn head(&self) -> usize {
        self.model.selections().last().map_or(0, |s| s.head)
    }

    // MARK: Scrolling

    /// The last row that can be at the top: with "scroll past end" the last line can rise to
    /// the third row from the top (as on the Mac), otherwise it stays at the bottom.
    pub(crate) fn max_top_row(&self) -> usize {
        if self.display.scroll_past_end {
            self.total_rows().saturating_sub(3)
        } else {
            self.total_rows().saturating_sub(self.visible_rows())
        }
    }

    pub(crate) fn scroll_by_rows(&mut self, delta: f64) {
        let lh = self.m().line_height as f64;
        let pos = (self.scroll_row as f64 + self.scroll_sub as f64 / lh + delta).clamp(0.0, self.max_top_row() as f64);
        self.scroll_row = pos.floor() as usize;
        self.scroll_sub = ((pos - pos.floor()) * lh) as f32;
        self.scrollbars_changed = true;
        self.invalidate();
    }

    /// Widest scroll: the widest line seen so far, or the rectangle's right edge when it is past
    /// that, plus a few characters past the right edge.
    pub(crate) fn max_scroll_x(&self) -> f64 {
        if self.wrap {
            return 0.0;
        }
        let m = self.m();
        let rect_cells = self.rect.map_or(0.0, |r| r.anchor_cell.max(r.head_cell));
        let cells = (self.layout.max_cells() as f64).max(rect_cells);
        (cells * m.cell as f64 + m.half as f64 * 8.0 - self.text_width() as f64).max(0.0)
    }

    pub(crate) fn scroll_x_by(&mut self, dx: f64) {
        self.scroll_x = (self.scroll_x + dx).clamp(0.0, self.max_scroll_x().max(self.scroll_x));
        self.scrollbars_changed = true;
        self.invalidate();
    }

    pub(crate) fn scroll_to_caret(&mut self) {
        let (row, x) = self.visual_of(self.head());
        let visible = self.visible_rows();
        if row < self.scroll_row || (row == self.scroll_row && self.scroll_sub > 0.0) {
            self.scroll_row = row;
            self.scroll_sub = 0.0;
        } else if row >= self.scroll_row + visible {
            self.scroll_row = row + 1 - visible;
            self.scroll_sub = 0.0;
        }
        if !self.wrap {
            let m = self.m();
            // A rectangle's moving corner can be past the end of its line.
            let x = self.rect.map_or(x, |r| r.head_cell);
            let px = x * m.cell as f64;
            let w = self.text_width() as f64;
            let margin = m.half as f64 * 8.0;
            if px < self.scroll_x {
                self.scroll_x = (px - margin).max(0.0);
            } else if px > self.scroll_x + w {
                self.scroll_x = px - w + margin;
            }
        } else {
            self.scroll_x = 0.0;
        }
        // The caret moved: it shows at once and blinks again from there.
        self.reset_blink();
        self.scrollbars_changed = true;
        self.invalidate();
    }


    // MARK: Editing

    pub(crate) fn after_change(&mut self, change: Option<TextChange>) {
        // A drag in progress holds offsets of the old text.
        self.mouse.cancel();
        if let Some(change) = change {
            self.extra.adjust_bookmarks(change);
            if let Some(h) = self.highlighter.as_mut() {
                h.apply(&change);
            }
            self.forget_lines_from(change.first_line);
            self.layout.apply(change, self.model.table(), &self.widths);
            self.schedule_measure();
            self.text_changed = true;
        }
        self.goal_x = None;
        self.title_changed = true;
        self.status_changed = true;
        self.scroll_to_caret();
    }

    /// Replaces every selection with `text`.
    pub fn insert_text(&mut self, text: &str, kind: EditKind) {
        if self.extra.read_only { return; }
        self.rect = None;
        // In selection order: the carets come back in the same order (the last stays the primary).
        let edits: Vec<TextEdit> = self.model.selections().iter().map(|s| TextEdit::new(s.range(), text)).collect();
        let r = self.model.apply(&edits, kind);
        self.after_change(r.change);
    }

    pub fn selected_text(&self) -> String {
        let table = self.model.table();
        let mut sels: Vec<&Selection> = self.model.selections().iter().filter(|s| !s.is_empty()).collect();
        sels.sort_by_key(|s| s.range().start);
        sels.iter().map(|s| table.string_in(s.range())).collect::<Vec<_>>().join("\n")
    }

    pub fn command(&mut self, cmd: Command) {
        if self.extra.read_only && matches!(cmd, Command::Undo | Command::Redo) {
            beep();
            return;
        }
        match cmd {
            Command::Undo => {
                self.rect = None;
                let c = self.model.undo();
                self.after_change(c);
            }
            Command::Redo => {
                self.rect = None;
                let c = self.model.redo();
                self.after_change(c);
            }
            Command::SelectAll => {
                let len = self.model.table().len();
                self.set_selections(vec![Selection::new(0, len)]);
                self.status_changed = true;
            }
            Command::ToggleWrap => self.set_wrap(!self.wrap),
            Command::FontBigger => self.set_font_size(self.font_size + 1.0),
            Command::FontSmaller => self.set_font_size(self.font_size - 1.0),
            Command::FontReset => self.set_font_size(settings::current().font_size as f32),
            // The clipboard is used with the state released (`view::command`).
            Command::Copy | Command::Cut | Command::Paste => {}
            Command::NewWindow
            | Command::Open
            | Command::Save
            | Command::SaveAs
            | Command::Revert
            | Command::Duplicate
            | Command::RevealInExplorer
            | Command::Find
            | Command::Replace
            | Command::FindNext
            | Command::FindPrevious
            | Command::UseSelectionForFind
            | Command::ReplaceAll
            | Command::Grep
            | Command::GoToLine
            | Command::Close
            | Command::Exit => {}
            _ => {
                self.edit_command(cmd);
            }
        }
    }

    pub fn set_wrap(&mut self, on: bool) {
        if self.wrap == on {
            return;
        }
        self.wrap = on;
        self.scroll_x = 0.0;
        self.reconfigure(false);
        self.scroll_to_caret();
    }

    pub fn is_wrapping(&self) -> bool {
        self.wrap
    }

    pub(crate) fn set_font_size(&mut self, size: f32) {
        let grid = self.widths.full_width_grid();
        self.rebuild_fonts(size, grid);
    }

    /// Makes the fonts and the width table again (size, or the settings' family, spacing, grid).
    pub(crate) fn rebuild_fonts(&mut self, size: f32, grid: bool) {
        let size = size.clamp(6.0, 72.0);
        let s = settings::current();
        let sh = app::shared();
        let Ok(fonts) = Fonts::new(
            &sh.dw,
            settings::font_family(&s),
            size,
            "BIZ UDGothic,MS Gothic",
            s.line_spacing as f32,
        ) else {
            return;
        };
        let top = self.offset_at(self.scroll_row, 0.0);
        if fonts.m.proportional || self.m().proportional {
            // Column coordinates change units. Keep the underlying text selections.
            self.rect = None;
            self.goal_x = None;
            self.status_changed = true;
        }
        self.font_size = size;
        self.font_family = settings::font_family(&s).to_string();
        self.line_spacing = s.line_spacing as f32;
        self.widths = make_widths(&sh.dw, &fonts, grid);
        self.fonts = fonts;
        self.reconfigure_at(top, true);
        self.scroll_to_caret();
    }

    // MARK: Caret movement

    pub(crate) fn set_caret(&mut self, offset: usize, extend: bool) {
        // Typing after moving away and back is a new undo step.
        self.model.break_undo_coalescing();
        self.rect = None;
        let anchor = if extend { self.model.selections().last().map_or(offset, |s| s.anchor) } else { offset };
        self.model.set_selections(vec![Selection::new(anchor, offset)]);
        self.status_changed = true;
        self.scroll_to_caret();
    }

    pub(crate) fn move_vertical(&mut self, rows: isize, extend: bool) {
        let (row, x) = self.visual_of(self.head());
        let goal = self.goal_x.unwrap_or(x);
        let target = (row as isize + rows).clamp(0, self.total_rows() as isize - 1) as usize;
        let offset = if rows < 0 && row == 0 {
            0
        } else if rows > 0 && row + 1 >= self.total_rows() {
            self.model.table().len()
        } else {
            self.offset_at(target, goal)
        };
        self.set_caret(offset, extend);
        self.goal_x = Some(goal);
    }

    /// Handles a navigation or editing key; false if it is not one.
    pub fn key(&mut self, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> bool {
        let table = self.model.table();
        let head = self.head();
        let sel = self.model.selections().last().copied().unwrap_or(Selection::caret(0));
        match vk {
            VK_LEFT => {
                let to = if !sel.is_empty() && !shift {
                    sel.range().start
                } else if ctrl {
                    TextNavigation::previous_word(table, head)
                } else {
                    TextNavigation::previous_character(table, head)
                };
                self.set_caret(to, shift);
                self.goal_x = None;
            }
            VK_RIGHT => {
                let to = if !sel.is_empty() && !shift {
                    sel.range().end
                } else if ctrl {
                    TextNavigation::next_word(table, head)
                } else {
                    TextNavigation::next_character(table, head)
                };
                self.set_caret(to, shift);
                self.goal_x = None;
            }
            VK_UP => self.move_vertical(-1, shift),
            VK_DOWN => self.move_vertical(1, shift),
            VK_PRIOR => self.move_vertical(-(self.visible_rows() as isize - 1).max(1), shift),
            VK_NEXT => self.move_vertical((self.visible_rows() as isize - 1).max(1), shift),
            VK_HOME | VK_END if ctrl => {
                let to = if vk == VK_HOME { 0 } else { table.len() };
                self.set_caret(to, shift);
                self.goal_x = None;
            }
            VK_HOME => {
                let (row, _) = self.visual_of(head);
                let to = self.offset_at(row, 0.0);
                self.set_caret(to, shift);
                self.goal_x = None;
            }
            VK_END => {
                let (row, _) = self.visual_of(head);
                let to = self.offset_at(row, f64::MAX / 4.0);
                self.set_caret(to, shift);
                self.goal_x = None;
            }
            VK_BACK => self.delete_key(false, ctrl),
            VK_DELETE => self.delete_key(true, ctrl),
            VK_RETURN => self.newline(),
            VK_TAB if !ctrl => self.tab(shift),
            VK_ESCAPE => {
                if !self.escape() {
                    return false;
                }
            }
            _ => return false,
        }
        self.invalidate();
        true
    }

    pub(crate) fn char_input(&mut self, u: u16) {
        // A character outside the BMP comes as two WM_CHAR messages.
        if (0xD800..0xDC00).contains(&u) {
            self.high_surrogate = Some(u);
            return;
        }
        let units: Vec<u16> = match self.high_surrogate.take() {
            Some(h) if (0xDC00..0xE000).contains(&u) => vec![h, u],
            _ => vec![u],
        };
        if units.len() == 1 && (units[0] < 0x20 || units[0] == 0x7F) {
            return; // controls come as keys
        }
        let s = String::from_utf16_lossy(&units);
        self.type_text(&s);
    }

    // MARK: Drawing

    pub(crate) fn ensure_target(&mut self) -> Result<()> {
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
            // A target that cannot resize is made again.
            self.target = None;
        }
        let sh = app::shared();
        unsafe {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: self.dpi,
                dpiY: self.dpi,
                ..Default::default()
            };
            let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width: size.0, height: size.1 },
                // The benchmark measures drawing, not waiting for the display's refresh.
                presentOptions: if std::env::var_os("LIGHTWRITE_BENCH_FILE").is_some() {
                    D2D1_PRESENT_OPTIONS_IMMEDIATELY
                } else {
                    D2D1_PRESENT_OPTIONS_NONE
                },
            };
            let rt = sh.d2d.CreateHwndRenderTarget(&props, &hprops)?;
            let fg = rt.CreateSolidColorBrush(&self.colors.fg, None)?;
            let colorb = rt.CreateSolidColorBrush(&self.colors.fg, None)?;
            let misc = rt.CreateSolidColorBrush(&self.colors.fg, None)?;
            let tokens = TokenType::ALL.iter().map(|_| rt.CreateSolidColorBrush(&self.colors.fg, None)).collect::<Result<Vec<_>>>()?;
            self.target = Some(Target { rt, fg, color: colorb, misc, tokens, size });
        }
        Ok(())
    }

    pub fn render(&mut self) -> Result<()> {
        let (w, h) = self.client_size();
        if w < 1.0 || h < 1.0 {
            return Ok(()); // minimized
        }
        let t0 = Instant::now();
        // Wrap width follows the window.
        if self.wrap && self.params() != self.layout.params() {
            self.reconfigure(false);
        }
        self.ensure_target()?;
        let sh = app::shared();
        let m = self.m();
        let lh = m.line_height;
        let gutter = self.gutter_width();
        let origin_x = self.origin_x();
        let params = self.layout.params();
        let table_len = self.model.table().len();
        let line_count = self.model.table().line_count();
        let head = self.head();
        let caret_line = self.model.table().line_at(head.min(table_len));
        let selections: Vec<std::ops::Range<usize>> =
            self.model.selections().iter().filter(|s| !s.is_empty()).map(|s| s.range()).collect();
        // Cells visible horizontally (with a margin for wide characters).
        let cellw = m.cell as f64;
        let first_cell = ((self.scroll_x / cellw).floor() as usize).saturating_sub(m.cells_per_space * 2);
        let last_cell = ((self.scroll_x + w as f64) / cellw).ceil() as usize + m.cells_per_space * 2;
        let max_cells = self.layout.max_cells();
        // A wider window may leave less to scroll.
        if self.scroll_x > self.max_scroll_x() {
            self.scroll_x = self.max_scroll_x();
            self.scrollbars_changed = true;
        }
        // The scroll position may be past the end after a rewrap or a deletion.
        if self.scroll_row > self.max_top_row() {
            self.scroll_row = self.max_top_row();
            self.scroll_sub = 0.0;
            self.scrollbars_changed = true;
        }

        struct RowDraw {
            y: f32,
            line: usize,
            sub: usize,
            entry: Rc<LineEntry>,
        }
        let mut rows = Vec::new();
        let mut pos = self.layout.position(self.scroll_row, self.model.table());
        let top_inset = self.top_inset();
        let mut y = top_inset - self.scroll_sub;
        while y < h && pos.line < line_count {
            let e = self.entry(pos.line);
            for sub in pos.sub..e.layout.row_count() {
                if y >= h {
                    break;
                }
                rows.push(RowDraw { y, line: pos.line, sub, entry: Rc::clone(&e) });
                y += lh;
            }
            pos.line += 1;
            pos.sub = 0;
        }
        let (first_line, last_line) = (rows.first().map_or(0, |r| r.line), rows.last().map_or(0, |r| r.line));
        let carets = self.visible_carets(first_line, last_line);
        let brackets = self.bracket_marks(first_line, last_line);
        let word = if settings::current().highlight_same_word && self.rect.is_none() && self.comp.is_none() {
            lightwrite_editor::commands::selected_word(self.model.table(), self.model.selections())
        } else {
            None
        };
        let drop_caret = self.drop_caret.map(|o| self.visual_of(o.min(self.model.table().len())));
        let disp = self.display;
        // Tokens of each visible line (once per line, not per wrapped row).
        let mut token_lines: Vec<(usize, Rc<LineEntry>)> = Vec::new();
        if self.highlighter.is_some() {
            for r in &rows {
                if token_lines.last().is_none_or(|(l, _)| *l != r.line) {
                    token_lines.push((r.line, Rc::clone(&r.entry)));
                }
            }
        }
        // After an edit only a few line states are missing: get them now, so this frame is final.
        if let Some(h) = self.highlighter.as_mut() {
            if h.valid_lines() <= last_line && h.valid_lines() + 2000 > last_line {
                h.advance(self.model.table(), last_line, std::time::Duration::from_millis(2));
            }
        }
        let refs: Vec<(usize, &[u8])> = token_lines.iter().map(|(l, e)| (*l, e.bytes.as_slice())).collect();
        let (tokens, provisional) = self.tokens_for(&refs);
        let tokens_of = |line: usize| token_lines.binary_search_by_key(&line, |(l, _)| *l).ok().map(|i| tokens[i].as_slice());
        let last_line = last_line.min(line_count.saturating_sub(1));
        // Lines whose start state is not known yet are colored again once the highlighter gets there.
        if provisional || self.highlighter.as_ref().is_some_and(|h| h.valid_lines() <= last_line) {
            self.schedule_highlight(last_line);
        }
        // Lines with a caret (current-line highlight), and the lines whose numbers stand out.
        let mut caret_lines: Vec<usize> = Vec::new();
        if disp.current_line && self.rect.is_none() {
            let table = self.model.table();
            caret_lines = self
                .model
                .selections()
                .iter()
                .filter(|s| s.is_empty())
                .map(|s| table.line_at(s.head.min(table_len)))
                .filter(|l| (first_line..=last_line).contains(l))
                .collect();
        }
        let active_lines: Vec<usize> = if caret_lines.is_empty() { vec![caret_line] } else { caret_lines.clone() };
        let text_right = self.text_right();
        let ruler_caret = disp.ruler.then(|| self.ruler_caret_x());
        let minimap = self.minimap_shown().then(|| (self.minimap_lines().1, self.minimap_region()));
        let find_colors = (self.find_generation == Some(self.model.generation()) && !self.find_matches.is_empty())
            .then(crate::findbar::match_colors);

        let t = self.target.as_ref().unwrap();
        let rt: &ID2D1RenderTarget = &t.rt;
        let colors = self.colors;
        unsafe {
            rt.BeginDraw();
            t.fg.SetColor(&colors.fg);
            for (b, c) in t.tokens.iter().zip(colors.tokens.iter()) {
                b.SetColor(c);
            }
            let selection_color = if self.focused {
                colors.selection
            } else {
                colors.inactive_selection
            };
            rt.Clear(Some(&colors.bg));
            rt.PushAxisAlignedClip(&rect(gutter, 0.0, text_right, h), D2D1_ANTIALIAS_MODE_ALIASED);
            for r in &rows {
                let start = EditorLayout::row_start(&r.entry, r.sub);
                let row_range = r.entry.layout.row_range(r.sub);
                // x of the row's cell 0, in f64 (local coordinates are cast to f32 when drawn).
                let x0 = origin_x - start.cell as f64 * cellw;
                let xs = |c: usize| (x0 + c as f64 * cellw) as f32;
                // The visible bytes of the row (cell positions are walked from `from` only).
                let walker = CellWalker::with_params(&r.entry.bytes, params, |v| self.widths.cells(v));
                let (from, to) = if self.wrap {
                    (start, Mark { byte: row_range.end, cell: walker.cell_at_byte(row_range.end, start) })
                } else {
                    let from = walker.byte_at_or_after_cell(first_cell, r.entry.layout.mark_before_cell(first_cell).max_by_byte(start), row_range.end);
                    let to = walker.byte_at_or_after_cell(last_cell, r.entry.layout.mark_before_cell(last_cell).max_by_byte(from), row_range.end);
                    (from, to)
                };
                if caret_lines.contains(&r.line) {
                    t.misc.SetColor(&colors.current_line);
                    rt.FillRectangle(&rect(gutter, r.y, w, r.y + lh), &t.misc);
                }
                // Marker searches only touch visible bytes, with enough context for a
                // literal that overlaps the edge of a wrapped or horizontally scrolled row.
                for (needle, tint) in &self.extra.markers {
                    let bytes = &r.entry.bytes;
                    let mut lo = from.byte.saturating_sub(needle.len() - 1);
                    let mut hi = (to.byte + needle.len() - 1).min(bytes.len());
                    while lo < from.byte && (bytes[lo] & 0xc0) == 0x80 { lo += 1; }
                    while hi > to.byte && hi < bytes.len() && (bytes[hi] & 0xc0) == 0x80 { hi -= 1; }
                    let Ok(text) = std::str::from_utf8(&bytes[lo..hi]) else { continue };
                    let mut cursor = from;
                    let mut col = crate::util::color(*tint);
                    col.a = 0.40;
                    t.misc.SetColor(&col);
                    for (at, _) in text.match_indices(needle) {
                        let a = (lo + at).max(from.byte);
                        let b = (lo + at + needle.len()).min(to.byte);
                        if a >= b { continue; }
                        let left = Mark { byte: a, cell: walker.cell_at_byte(a, cursor) };
                        cursor = Mark { byte: b, cell: walker.cell_at_byte(b, left) };
                        rt.FillRectangle(&rect(xs(left.cell), r.y + 1., xs(cursor.cell), r.y + lh - 1.), &t.misc);
                    }
                }
                // The other places of the selected word.
                if let Some(word) = &word {
                    let table = self.model.table();
                    let line_start = table.line_start(r.line);
                    let mut cursor = from;
                    let mut col = colors.fg;
                    col.a = 0.14;
                    t.misc.SetColor(&col);
                    let lo = from.byte.saturating_sub(word.len() - 1);
                    let hi = (to.byte + word.len() - 1).min(r.entry.bytes.len());
                    for (at, found) in r.entry.bytes[lo..hi].windows(word.len()).enumerate() {
                        if found != word.as_bytes() {
                            continue;
                        }
                        let (a, b) = (lo + at, lo + at + word.len());
                        let whole = line_start + a..line_start + b;
                        if a < from.byte || b > to.byte || TextNavigation::word_range(table, whole.start) != whole {
                            continue;
                        }
                        let left = Mark { byte: a, cell: walker.cell_at_byte(a, cursor) };
                        cursor = Mark { byte: b, cell: walker.cell_at_byte(b, left) };
                        rt.FillRectangle(&rect(xs(left.cell), r.y + 1., xs(cursor.cell), r.y + lh - 1.), &t.misc);
                    }
                }
                // A rectangle is painted by its cells, also past the ends of short lines (Mac `drawRect`).
                if let Some(rc) = self.rect.filter(|rc| rc.lines().contains(&r.line)) {
                    let (c0, c1) = rc.cells();
                    let row_end = if r.sub + 1 < r.entry.layout.row_count() {
                        EditorLayout::row_start(&r.entry, r.sub + 1).cell
                    } else {
                        usize::MAX
                    };
                    let (a, b) = (c0.max(start.cell), c1.min(row_end));
                    if a < b {
                        t.misc.SetColor(&selection_color);
                        rt.FillRectangle(&rect(xs(a), r.y, xs(b), r.y + lh), &t.misc);
                    } else if a == b && c0 == c1 && a != row_end && self.focused && self.caret_on {
                        // An empty rectangle is a caret on each of its lines.
                        let cw = disp.caret_width;
                        let left = (xs(a) - cw / 2.0).round();
                        t.misc.SetColor(&colors.caret);
                        rt.FillRectangle(&rect(left, r.y, left + cw, r.y + lh), &t.misc);
                    }
                }
                // Find match highlights sit under the selection.
                if let Some((match_col, current_col)) = find_colors {
                    self.draw_find_matches(
                        rt,
                        &t.misc,
                        match_col,
                        current_col,
                        r.line,
                        r.sub,
                        &r.entry,
                        row_range.clone(),
                        from,
                        to,
                        &walker,
                        xs,
                        r.y,
                        lh,
                        last_cell,
                    );
                }
                // Selections crossing this row.
                let line_start = self.model.table().line_start(r.line);
                let line_len = self.model.table().line_range(r.line).len();
                for s in selections.iter().filter(|_| self.rect.is_none()) {
                    let a = s.start.max(line_start).saturating_sub(line_start);
                    let b = s.end.min(line_start + line_len + 1).saturating_sub(line_start);
                    if s.end < line_start || s.start > line_start + line_len || a >= b && s.end <= line_start + line_len {
                        continue;
                    }
                    let lo_b = a.max(row_range.start);
                    let hi_b = b.min(row_range.end);
                    let past_end = s.end > line_start + line_len && r.sub + 1 == r.entry.layout.row_count();
                    if lo_b > hi_b || (lo_b == hi_b && !past_end) {
                        continue;
                    }
                    // Only the visible part: a selection over a long line is not walked from its start.
                    if lo_b > to.byte && to.byte < row_range.end {
                        continue;
                    }
                    let c0 = if lo_b <= from.byte { from.cell } else { walker.cell_at_byte(lo_b, from) };
                    let c1 = if hi_b <= from.byte {
                        from.cell
                    } else if hi_b >= to.byte {
                        if hi_b > to.byte { last_cell.max(to.cell) } else { to.cell }
                    } else {
                        walker.cell_at_byte(hi_b, from)
                    };
                    if c1 < c0 || (hi_b <= from.byte && !past_end && lo_b < from.byte) {
                        continue;
                    }
                    let extra = if past_end { m.half } else { 0.0 };
                    t.misc.SetColor(&selection_color);
                    rt.FillRectangle(&rect(xs(c0), r.y, xs(c1) + extra, r.y + lh), &t.misc);
                }
                let comp = self.comp.as_ref().filter(|c| c.line == r.line);
                if let Some(c) = comp {
                    self.draw_comp_marks(rt, &t.misc, r.entry.as_ref(), r.sub, c, x0, r.y, params, false);
                }
                // Text: only the visible cells of the row.
                let end = to.byte;
                if end > from.byte {
                    let run = RowText::new(&r.entry.bytes, params, &self.widths, from, end);
                    // Between BeginDraw and EndDraw nothing returns early: a failed row is skipped.
                    let Ok(layout) = sh.dw.CreateTextLayout(&run.units, &self.fonts.format, 1.0e7, lh) else { continue };
                    if !self.display.ligatures {
                        if let Some(typo) = no_ligatures(&sh.dw) {
                            let _ = layout.SetTypography(&typo, DWRITE_TEXT_RANGE { startPosition: 0, length: run.units.len() as u32 });
                        }
                    }
                    if let Some(tk) = tokens_of(r.line) {
                        decor::color_tokens(&layout, &run, tk, &t.tokens);
                    }
                    let ctx = DrawCtx {
                        rt,
                        brush: &t.fg,
                        color_brush: &t.color,
                        dw2: sh.dw2.as_ref(),
                        unit_cell: &run.unit_cell,
                        origin_x: xs(run.start_cell),
                        cell: m.cell,
                        proportional: m.proportional,
                        pixels_per_dip: self.dpi / 96.0,
                    };
                    let _ = layout.Draw(Some(&ctx as *const DrawCtx as *const c_void), &sh.renderer, ctx.origin_x, r.y);
                    if disp.any_invisibles() {
                        t.misc.SetColor(&colors.invisible);
                        decor::draw_invisibles(rt, &t.misc, &disp.invisibles, &r.entry.bytes, &run, xs, m.half, r.y, lh);
                    }
                }
                // The line end and the end of the file, when the row's end is on the screen.
                let last_row = r.sub + 1 == r.entry.layout.row_count();
                if last_row && to.byte == row_range.end {
                    let symbol = if r.line + 1 < line_count {
                        disp.invisibles.newlines.then_some("↵")
                    } else {
                        disp.invisibles.end_of_file.then_some("[EOF]")
                    };
                    if let Some(sym) = symbol {
                        t.misc.SetColor(&colors.invisible);
                        decor::draw_symbol(rt, &sh.dw, &self.fonts.symbol_format, &t.misc, sym, xs(to.cell) + 2.0, r.y, lh);
                    }
                }
                if let Some(c) = comp {
                    self.draw_comp_marks(rt, &t.misc, r.entry.as_ref(), r.sub, c, x0, r.y, params, true);
                }
            }
            if let Some(col) = disp.page_guide {
                let x = ((origin_x + (col * m.cells_per_space) as f64 * cellw) as f32).floor();
                t.misc.SetColor(&colors.page_guide);
                rt.FillRectangle(&rect(x, 0.0, x + 1.0, h), &t.misc);
            }
            // The bracket at the caret and its partner.
            for &(row, x, width) in &brackets {
                let y = top_inset + (row as f64 - self.scroll_row as f64) as f32 * lh - self.scroll_sub;
                let left = (origin_x + x * cellw) as f32;
                let mut col = colors.fg;
                col.a = 0.16;
                t.misc.SetColor(&col);
                let r = rect(left, y + 1.0, left + (width * cellw) as f32, y + lh - 1.0);
                rt.FillRectangle(&r, &t.misc);
                col.a = 0.45;
                t.misc.SetColor(&col);
                rt.DrawRectangle(&r, &t.misc, 1.0, None);
            }
            // Carets (every cursor on the screen), while focused and in the blink's "on" phase.
            if self.focused && self.caret_on && self.rect.is_none() {
                t.misc.SetColor(&colors.caret);
                let cw = disp.caret_width;
                for (row, x) in &carets {
                    let cy = top_inset + (*row as f64 - self.scroll_row as f64) as f32 * lh - self.scroll_sub;
                    if cy > -lh && cy < h {
                        let cx = ((origin_x + *x * cellw) as f32).round();
                        let left = (cx - cw / 2.0).round();
                        rt.FillRectangle(&rect(left, cy, left + cw, cy + lh), &t.misc);
                    }
                }
            }
            // Where a drag would drop its text: always shown, at least 2 DIPs wide.
            if let Some((row, x)) = drop_caret {
                t.misc.SetColor(&colors.caret);
                let cw = disp.caret_width.max(2.0);
                let cy = top_inset + (row as f64 - self.scroll_row as f64) as f32 * lh - self.scroll_sub;
                let left = (((origin_x + x * cellw) as f32) - cw / 2.0).round();
                rt.FillRectangle(&rect(left, cy, left + cw, cy + lh), &t.misc);
            }
            rt.PopAxisAlignedClip();

            // Gutter: line numbers on each line's first row.
            if disp.line_numbers {
                t.misc.SetColor(&colors.gutter_bg);
                rt.FillRectangle(&rect(0.0, 0.0, gutter, h), &t.misc);
                t.misc.SetColor(&colors.gutter_border);
                rt.FillRectangle(&rect(gutter - 1.0, 0.0, gutter, h), &t.misc);
                for r in rows.iter().filter(|r| r.sub == 0) {
                    if self.extra.bookmarks.contains(&r.line) {
                        t.misc.SetColor(&crate::util::color(0x3182eb));
                        rt.FillRectangle(&rect(1., r.y + 1., 5., r.y + lh - 1.), &t.misc);
                    }
                    let num: Vec<u16> = (r.line + 1).to_string().encode_utf16().collect();
                    let Ok(layout) = sh.dw.CreateTextLayout(&num, &self.fonts.gutter_format, gutter - m.digit_width * 1.1, lh) else { continue };
                    t.misc.SetColor(if active_lines.contains(&r.line) { &colors.gutter_current } else { &colors.gutter_fg });
                    rt.DrawTextLayout(Vector2 { X: 0.0, Y: r.y }, &layout, &t.misc, D2D1_DRAW_TEXT_OPTIONS_NONE);
                }
            }
            if let Some((lines, region)) = &minimap {
                overview::draw_minimap(rt, &t.misc, &colors, text_right, w, h, lines, *region);
            }
            if let Some(cx) = ruler_caret {
                let text_left = if disp.line_numbers { gutter } else { 0.0 };
                overview::draw_ruler(rt, &t.misc, &sh.dw, &self.fonts.ruler_format, &colors, text_left, text_right, origin_x, m.half, cx);
            }
            self.draw_scroll_bars(rt, &t.misc);
            self.build_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            // Drawing found a wider line: the horizontal range grows.
            if self.layout.max_cells() != max_cells {
                self.scrollbars_changed = true;
                self.invalidate();
            }
            match rt.EndDraw(None, None) {
                Ok(()) => self.lost_targets = 0,
                Err(e) if e.code() == D2DERR_RECREATE_TARGET => {
                    // Device lost: drop the target and its brushes; draw again (a few times at most).
                    log("render target lost; recreating");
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

trait MarkExt {
    fn max_by_byte(self, other: Mark) -> Mark;
}

impl MarkExt for Mark {
    fn max_by_byte(self, other: Mark) -> Mark {
        if self.byte >= other.byte { self } else { other }
    }
}

fn make_widths(dw: &IDWriteFactory, fonts: &Fonts, grid: bool) -> Widths {
    let (dw, format, m) = (dw.clone(), fonts.format.clone(), fonts.m);
    let measure = Box::new(move |v| text::measure(&dw, &format, &m, grid, v));
    if m.proportional {
        Widths::proportional(m.cells_per_space, grid, measure)
    } else {
        Widths::new(grid, Some(measure))
    }
}

// MARK: Window procedure

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let r = handle(hwnd, msg, wparam, lparam);
    if msg != WM_NCDESTROY {
        finish(hwnd);
    }
    r
}

fn handle(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                if let Some(Err(e)) = with_state(hwnd, |v: &mut View| v.render()) {
                    log(&format!("render error: {e}"));
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                with_state(hwnd, |v: &mut View| {
                    v.scrollbars_changed = true;
                    v.invalidate();
                });
                LRESULT(0)
            }
            WM_DPICHANGED_AFTERPARENT => {
                with_state(hwnd, |v: &mut View| {
                    v.dpi = GetDpiForWindow(hwnd) as f32;
                    v.target = None;
                    v.scrollbars_changed = true;
                    v.invalidate();
                });
                update_ime_windows(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_MEASURE => {
                with_state(hwnd, |v: &mut View| v.measure_tick());
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_HIGHLIGHT => {
                with_state(hwnd, |v: &mut View| v.highlight_tick());
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_BLINK => {
                with_state(hwnd, |v: &mut View| v.blink_tick());
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == scrollbar::TIMER_SCROLLBARS => {
                if with_state(hwnd, |v: &mut View| v.scroll_bars_tick()) != Some(true) {
                    let _ = KillTimer(Some(hwnd), scrollbar::TIMER_SCROLLBARS);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                with_state(hwnd, |v: &mut View| {
                    if ctrl && msg == WM_MOUSEWHEEL {
                        v.set_font_size(v.font_size + delta.signum());
                    } else if msg == WM_MOUSEHWHEEL || shift {
                        let sign = if msg == WM_MOUSEHWHEEL { 1.0 } else { -1.0 };
                        v.scroll_x_by((delta * v.m().half * 8.0 * sign) as f64);
                    } else {
                        v.scroll_by_rows(-(delta as f64) * 3.0);
                    }
                });
                update_ime_windows(hwnd);
                LRESULT(0)
            }
            WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
                let in_gutter = with_state(hwnd, |v: &mut View| {
                    let (x, y) = (pt.x as f32 / v.scale(), pt.y as f32 / v.scale());
                    x < v.gutter_width()
                        || x >= v.text_right()
                        || y < v.ruler_height()
                        || y >= v.client_size().1
                        || v.scroll_bar_at(x, y).is_some()
                }) == Some(true);
                let _ = SetCursor(LoadCursorW(None, if in_gutter { IDC_ARROW } else { IDC_IBEAM }).ok());
                LRESULT(1)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_MOUSEMOVE | WM_LBUTTONUP | WM_CAPTURECHANGED | WM_CANCELMODE
            | WM_MOUSELEAVE => {
                mouse::handle(hwnd, msg, wparam, lparam).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam))
            }
            WM_TIMER => mouse::handle(hwnd, msg, wparam, lparam).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam)),
            WM_KEYDOWN => {
                let vk = VIRTUAL_KEY(wparam.0 as u16);
                // A key the IME did not take (it would be VK_PROCESSKEY) ends the composition first.
                if vk != VK_PROCESSKEY && has_comp(hwnd) {
                    let confirm = vk == VK_RETURN
                        && with_state(hwnd, |v: &mut View| v.doc.language_name.as_deref() == Some("Markdown")) == Some(true);
                    complete_composition(hwnd);
                    if confirm { return LRESULT(0); }
                }
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                if with_state(hwnd, |v: &mut View| v.key(vk, ctrl, shift)) == Some(true) {
                    update_ime_windows(hwnd);
                    return LRESULT(0);
                }
                if vk == VK_ESCAPE && crate::findbar::hide_if_visible_for_view(hwnd) {
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_SYSKEYDOWN => {
                // Alt+Shift+arrows grow a rectangular selection (Alt alone goes to the menu).
                let vk = VIRTUAL_KEY(wparam.0 as u16);
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                let (dl, dc) = match vk {
                    VK_UP => (-1, 0),
                    VK_DOWN => (1, 0),
                    VK_LEFT => (0, -1),
                    VK_RIGHT => (0, 1),
                    _ => (0, 0),
                };
                if shift && (dl, dc) != (0, 0) {
                    with_state(hwnd, |v: &mut View| v.extend_rect(dl, dc));
                    update_ime_windows(hwnd);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CHAR => {
                if has_comp(hwnd) {
                    complete_composition(hwnd);
                }
                with_state(hwnd, |v: &mut View| v.char_input(wparam.0 as u16));
                LRESULT(0)
            }
            WM_SETFOCUS => {
                with_state(hwnd, |v: &mut View| v.set_focused(true));
                crate::access::raise(with_state(hwnd, |v: &mut View| v.access.focus(true)).flatten());
                LRESULT(0)
            }
            crate::access::WM_APP_ACCESS_ACTION => {
                // A screen reader moving the focus to the editor.
                let request = with_state(hwnd, |v: &mut View| v.access.take_action()).flatten();
                if request.is_some_and(|r| r.action == accesskit::Action::Focus) {
                    let _ = SetFocus(Some(hwnd));
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                let active = with_state(hwnd, |v: &mut View| v.access.is_active()).unwrap_or(false);
                crate::access::disconnect(hwnd, active);
                LRESULT(0)
            }
            WM_GETOBJECT => {
                let answer = with_state(hwnd, |v: &mut View| {
                    let tree = v.access_tree();
                    v.access.get_object(wparam, lparam, tree)
                });
                match answer.flatten() {
                    Some(a) => a.into(),
                    None => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            WM_KILLFOCUS => {
                // Not every IME commits on its own when the focus leaves.
                if has_comp(hwnd) {
                    complete_composition(hwnd);
                }
                app::set_composing(false);
                with_state(hwnd, |v: &mut View| v.set_focused(false));
                crate::access::raise(with_state(hwnd, |v: &mut View| v.access.focus(false)).flatten());
                LRESULT(0)
            }
            WM_IME_SETCONTEXT | WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION | WM_IME_ENDCOMPOSITION | WM_IME_REQUEST => {
                ime::handle(hwnd, msg, wparam, lparam).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam))
            }
            WM_NCDESTROY => {
                crate::dnd::revoke(hwnd);
                let _ = take_state::<View>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

thread_local! {
    static NO_LIGATURES: std::cell::RefCell<Option<IDWriteTypography>> = const { std::cell::RefCell::new(None) };
}

/// Font features that turn ligatures off (DirectWrite turns them on by default; the setting is
/// off by default, as on the Mac).
fn no_ligatures(dw: &IDWriteFactory) -> Option<IDWriteTypography> {
    NO_LIGATURES.with(|cell| {
        if let Some(t) = cell.borrow().as_ref() {
            return Some(t.clone());
        }
        let typo = unsafe { dw.CreateTypography() }.ok()?;
        for tag in [
            DWRITE_FONT_FEATURE_TAG_STANDARD_LIGATURES,
            DWRITE_FONT_FEATURE_TAG_CONTEXTUAL_LIGATURES,
            DWRITE_FONT_FEATURE_TAG_DISCRETIONARY_LIGATURES,
            DWRITE_FONT_FEATURE_TAG_CONTEXTUAL_ALTERNATES,
        ] {
            unsafe { typo.AddFontFeature(DWRITE_FONT_FEATURE { nameTag: tag, parameter: 0 }) }.ok()?;
        }
        *cell.borrow_mut() = Some(typo.clone());
        Some(typo)
    })
}
