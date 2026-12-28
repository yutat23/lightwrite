//! Per-window navigation, file monitoring and commands which operate on snapshots.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

use lightwrite_core::{ByteBuffer, PieceTable, Selection, TextChange, TextSnapshot};
use lightwrite_editor::find::clamp_to_char_boundary;
use lightwrite_editor::session::{self, SessionDocument};
use lightwrite_editor::{DocumentState, ALL_ENCODINGS, ALL_LINE_ENDINGS};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::SetTimer;

use crate::commands::Command;
use crate::file::{DiskStamp, LoadedDocument};
use crate::view::View;
use crate::{app, clipboard, dialog, file, findbar, frame, settings, view};

pub const TIMER: usize = 18;

type PendingTransform = Receiver<Result<(PieceTable, Option<&'static str>), String>>;

#[derive(Default)]
pub struct ViewState {
    pub read_only: bool,
    pub following: bool,
    pub paused: bool,
    pub unread: usize,
    verified: Option<DiskStamp>,
    pub external: bool,
    pub bookmarks: BTreeSet<usize>,
    pub markers: Vec<(String, u32)>,
    manual_read_only: bool,
    poll: Option<Receiver<Poll>>,
    pub(crate) restore: Option<(u64, usize, usize)>,
    processing: Option<PendingTransform>,
}

impl ViewState {
    pub fn title_suffix(&self) -> &'static str {
        match (self.external, self.following, self.read_only) {
            (true, true, _) => " [追従待ち]",
            (true, _, true) => " [外部変更・読み取り専用]",
            (true, _, false) => " [外部変更]",
            (_, true, _) => " [ログ追従]",
            (_, _, true) => " [読み取り専用]",
            _ => "",
        }
    }

    pub fn adjust_bookmarks(&mut self, change: TextChange) {
        if self.bookmarks.is_empty() || change.line_delta() == 0 {
            return;
        }
        self.bookmarks = self
            .bookmarks
            .iter()
            .map(|&line| {
                if line > change.old_last_line {
                    line.saturating_add_signed(change.line_delta())
                } else {
                    line.min(change.new_last_line)
                }
            })
            .collect();
    }
}

thread_local! {
    static CLOSED: RefCell<Vec<(PathBuf, usize, usize)>> = const { RefCell::new(Vec::new()) };
}

pub fn remember_closed(hwnd: HWND) {
    let Some(view) = frame::view_of(hwnd) else { return };
    if let Some(Some(entry)) = view::with_view(view, |v| v.path.clone().map(|path| (path, v.head(), v.scroll_row))) {
        CLOSED.with(|items| {
            let mut items = items.borrow_mut();
            items.retain(|e| e.0 != entry.0);
            items.insert(0, entry);
            items.truncate(20);
        });
    }
}

pub fn can_reopen() -> bool {
    CLOSED.with(|items| !items.borrow().is_empty())
}

fn reopen(hwnd: HWND) {
    let entry = CLOSED.with(|items| {
        let mut items = items.borrow_mut();
        (!items.is_empty()).then(|| items.remove(0))
    });
    if let Some((path, caret, row)) = entry {
        if let Err(e) = restore_path(path, caret, row, None) {
            dialog::error(hwnd, "ファイルを開けませんでした", &e);
        }
    }
}

fn restore_path(
    path: PathBuf,
    caret: usize,
    row: usize,
    encoding: Option<lightwrite_core::TextEncoding>,
) -> Result<(), String> {
    if let Some(existing) = file::find_open_frame_for_path(&path) {
        file::bring_frame_to_front(existing);
        return Ok(());
    }
    if !path.is_file() {
        return Err(file::display_path(&path));
    }
    let hwnd = frame::open(None).map_err(|e| e.to_string())?;
    file::start_async_load(hwnd, path, encoding);
    if let Some(view) = frame::view_of(hwnd) {
        view::with_view(view, |v| v.extra.restore = Some((v.load_req_id, caret, row)));
    }
    Ok(())
}

fn restore_position(v: &mut View, caret: usize, row: usize) {
    let offset = clamp_to_char_boundary(v.model.table(), caret);
    v.set_selections(vec![Selection::caret(offset)]);
    v.scroll_row = row.min(v.max_top_row());
    v.scroll_sub = 0.;
    v.scrollbars_changed = true;
    v.invalidate();
}

pub fn loaded(v: &mut View) {
    if let Some((request, caret, row)) = v.extra.restore.take() {
        if request == v.load_req_id {
            restore_position(v, caret, row);
        }
    }
    v.extra.verified = None;
    if v.extra.following && !v.extra.paused {
        jump_to_end(v);
    }
    v.extra.bookmarks.retain(|&line| line < v.model.table().line_count());
}

fn save_session(hwnd: HWND, path: PathBuf) {
    if !dialog::confirm(hwnd, "現在のセッションを保存しますか？",
        &format!("開いているファイルのパス、カーソル位置、未保存の文書の本文を次のファイルに平文で保存します。以前のセッションは上書きされます。\n{}", path.display()),
        "保存する(&S)") {
        return;
    }
    let mut snapshot = Vec::new();
    for f in app::open_frames() {
        let Some(view) = frame::view_of(f) else { continue };
        if crate::ime::has_comp(view) {
            crate::ime::complete_composition(view);
        }
        let Some(Some(doc)) = view::with_view(view, |v| {
            if v.loading || v.comp.is_some() {
                return None;
            }
            Some(SessionDocument {
                path: v.path.clone(),
                caret: v.head(),
                first_row: v.scroll_row,
                encoding: v.doc.encoding.display_name().into(),
                line_ending: v.doc.line_ending.display_name().into(),
                bom: v.doc.has_bom,
                draft: v.is_dirty().then(|| v.model.table().string()),
            })
        }) else {
            frame::flash_status(hwnd, "読み込みまたは日本語入力の終了後にもう一度保存してください");
            return;
        };
        if doc.path.is_some() || doc.draft.is_some() {
            snapshot.push(doc);
        }
    }
    if snapshot.is_empty() {
        frame::flash_status(hwnd, "保存する文書がありません");
        return;
    }
    match session::save(&path, &snapshot) {
        Ok(()) => frame::flash_status(hwnd, &format!("{} 件の文書のセッションを保存しました", snapshot.len())),
        Err(e) => dialog::error(hwnd, "セッションを保存できませんでした", &e.to_string()),
    }
}

fn restore_session(hwnd: HWND, path: PathBuf) {
    let docs = match session::load(&path) {
        Ok(docs) => docs,
        Err(e) => return dialog::error(hwnd, "セッションを復元できませんでした", &e.to_string()),
    };
    let mut errors = Vec::new();
    for d in docs {
        let encoding = ALL_ENCODINGS.into_iter().find(|e| e.display_name() == d.encoding);
        if let Some(text) = d.draft {
            let mut state = DocumentState::new(&settings::current());
            if let Some(enc) = encoding {
                state.encoding = enc;
                state.has_bom = d.bom && enc.supports_bom();
            }
            if let Some(eol) = ALL_LINE_ENDINGS.into_iter().find(|e| e.display_name() == d.line_ending) {
                state.line_ending = eol;
            }
            let table = PieceTable::from_buffer(std::sync::Arc::new(ByteBuffer::from_vec(text.into_bytes())));
            if let Some(path) = &d.path {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                state.language_name = DocumentState::detect_language(&table, name, file::language_registry());
            }
            let mut copy = state.duplicated(0, true);
            copy.file_size = table.len();
            match frame::open_duplicated(table, copy) {
                Ok(f) => {
                    if let Some(view) = frame::view_of(f) {
                        view::with_view(view, |v| restore_position(v, d.caret, d.first_row));
                    }
                    let source = d.path.map_or_else(|| "名称未設定".into(), |p| file::display_path(&p));
                    frame::flash_status(f, &format!("未保存のコピーを復元しました（{source}）"));
                }
                Err(e) => errors.push(e.to_string()),
            }
        } else if let Some(path) = d.path {
            if let Err(e) = restore_path(path, d.caret, d.first_row, encoding) {
                errors.push(e);
            }
        }
    }
    if !errors.is_empty() {
        dialog::error(hwnd, "一部の文書を復元できませんでした", &errors.join("\n"));
    }
}

fn jump_to_end(v: &mut View) {
    v.set_selections(vec![Selection::caret(v.model.table().len())]);
    v.scroll_row = v.total_rows().saturating_sub(v.visible_rows());
    v.scroll_sub = 0.;
    v.scroll_x = 0.;
    v.scrollbars_changed = true;
    v.invalidate();
}

fn at_end(v: &View) -> bool {
    v.scroll_row + v.visible_rows() >= v.total_rows()
}

struct Poll {
    path: PathBuf,
    request: u64,
    previous: DiskStamp,
    now: Option<DiskStamp>,
    loaded: Option<LoadedDocument>,
    appended: bool,
}

// Poll metadata on a worker. Editors without follow mode never reload automatically.
// Re-read a changed file into a private snapshot to handle truncation and log rotation.
pub fn poll(hwnd: HWND) {
    let Some(view) = frame::view_of(hwnd) else { return };
    let mut message = None;
    view::with_view(view, |v| {
        if v.extra.following && !v.extra.paused && !at_end(v) {
            v.extra.paused = true;
            v.title_changed = true;
        }
        if let Some(rx) = &v.extra.poll {
            let result = rx.try_recv();
            if matches!(result, Err(mpsc::TryRecvError::Empty)) {
                return;
            }
            v.extra.poll = None;
            if let Ok(check) = result {
                if !v.loading
                    && v.load_req_id == check.request
                    && v.disk_stamp == Some(check.previous)
                    && v.path.as_ref() == Some(&check.path)
                {
                    if let Some(doc) = check
                        .loaded
                        .filter(|_| v.extra.following && v.extra.read_only && !v.is_dirty() && v.comp.is_none())
                    {
                        let added = doc.table.line_count().saturating_sub(v.model.table().line_count());
                        let (caret, row, x) = (v.head(), v.scroll_row, v.scroll_x);
                        let verified = v.extra.verified.or(v.disk_stamp);
                        let selection = v.model.selections().to_vec();
                        let _ = v.apply_loaded(check.path, doc);
                        v.disk_stamp = check.now;
                        if check.appended {
                            v.extra.verified = verified;
                        }
                        if v.extra.paused {
                            v.extra.unread += added;
                            restore_position(v, caret, row);
                            v.scroll_x = x;
                        }
                        if check.appended && (v.extra.paused || selection.iter().any(|s| !s.is_empty())) {
                            v.model.set_selections(selection);
                        }
                    } else {
                        let changed = check.now != Some(check.previous);
                        if changed && !v.extra.external {
                            message = Some(if v.extra.following {
                                "変更されたログを読み込めません。再試行します"
                            } else {
                                "ファイルが外部で変更されました。再読み込みは「最後に保存した状態に戻す」から行えます"
                            });
                        }
                        v.title_changed |= changed != v.extra.external;
                        v.extra.external = changed;
                    }
                }
            }
        }
        if v.loading || v.extra.poll.is_some() {
            return;
        }
        let (Some(path), Some(previous)) = (v.path.clone(), v.disk_stamp) else { return };
        let request = v.load_req_id;
        let encoding = v.doc.disk_encoding();
        let follow = v.extra.following && !v.is_dirty();
        if !follow
            && unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } != hwnd
            && !crate::util::env_flag("LIGHTWRITE_SELFTEST")
        {
            return;
        }
        let source = (follow
            && encoding == Some(lightwrite_core::TextEncoding::Utf8)
            && v.doc.invalid_sequences == 0
            && !v.doc.mixed_line_endings)
            .then(|| (v.model.table().clone(), v.doc.clone()));
        let (tx, rx) = mpsc::channel();
        v.extra.poll = Some(rx);
        std::thread::spawn(move || {
            let now = file::disk_stamp(&path);
            let mut appended = false;
            let loaded = now.filter(|stamp| follow && *stamp != previous).and_then(|stamp| {
                if let Some((table, doc)) =
                    source.filter(|_| stamp.identity.is_some() && stamp.identity == previous.identity)
                {
                    if let Some((table, line_ending)) =
                        lightwrite_editor::follow::append_utf8(&path, previous.len, stamp.len, table, doc.line_ending)
                    {
                        appended = true;
                        return Some(LoadedDocument {
                            table,
                            line_ending,
                            encoding: doc.encoding,
                            has_bom: doc.has_bom,
                            mixed_line_endings: false,
                            invalid_sequences: 0,
                            file_size: stamp.len as usize,
                            language_name: doc.language_name,
                        });
                    }
                }
                let doc = file::load_path_blocking(&path, encoding).ok()?;
                (file::disk_stamp(&path) == Some(stamp)).then_some(doc)
            });
            let _ = tx.send(Poll { path, request, previous, now, loaded, appended });
        });
    });
    if let Some(message) = message {
        frame::flash_status(hwnd, message);
    }
}

fn flag(v: &mut View, cmd: Command) -> Option<&'static str> {
    if v.loading || v.comp.is_some() {
        return Some("読み込みまたは日本語入力の終了後に切り替えてください");
    }
    if v.is_dirty() {
        return Some("変更を保存してから切り替えてください");
    }
    match cmd {
        Command::ReadOnly => {
            if v.extra.following {
                return Some("ログ追従中は編集できません");
            }
            v.extra.manual_read_only = !v.extra.read_only;
        }
        Command::Follow => {
            v.extra.following = !v.extra.following;
            if v.extra.following && v.path.is_none() {
                v.extra.following = false;
                return Some("ファイルを開いてからログの追従を開始してください");
            }
            v.extra.paused = false;
            v.extra.unread = 0;
            if v.extra.following {
                jump_to_end(v);
            }
        }
        Command::PauseFollow => {
            if !v.extra.following {
                return None;
            }
            v.extra.paused = !v.extra.paused;
            v.extra.unread = 0;
            if !v.extra.paused {
                jump_to_end(v);
            }
        }
        _ => unreachable!(),
    }
    v.extra.read_only = v.extra.manual_read_only || v.extra.following;
    v.title_changed = true;
    v.status_changed = true;
    None
}

fn annotate(v: &mut View, cmd: Command) -> Option<&'static str> {
    let line = v.model.table().line_at(v.head());
    let marks = &mut v.extra.bookmarks;
    match cmd {
        Command::ToggleBookmark => {
            if !marks.remove(&line) {
                marks.insert(line);
            }
        }
        Command::ClearBookmarks => marks.clear(),
        Command::NextBookmark | Command::PreviousBookmark => {
            let target = if cmd == Command::NextBookmark {
                marks.range(line + 1..).next().or_else(|| marks.first())
            } else {
                marks.range(..line).next_back().or_else(|| marks.last())
            };
            let Some(&target) = target else { return Some("ブックマークがありません") };
            v.set_selections(vec![Selection::caret(v.model.table().line_start(target))]);
        }
        Command::ClearMarkers => v.extra.markers.clear(),
        _ => {
            let Some(sel) = v.model.selections().last().filter(|s| (1..=4096).contains(&s.range().len())) else {
                return Some("マーカーを付ける文字列を選択してください（最大 4096 バイト）");
            };
            let term = v.model.table().string_in(sel.range());
            if term.contains('\n') {
                return Some("1 行内の文字列を選択してください");
            }
            let tint = match cmd {
                Command::MarkRed => 0xf04343,
                Command::MarkBlue => 0x3498ff,
                Command::MarkGreen => 0x39c361,
                Command::MarkYellow => 0xfac720,
                Command::MarkPurple => 0xb861ff,
                _ => unreachable!(),
            };
            let existing = v.extra.markers.iter().any(|(text, color)| text == &term && tint == *color);
            v.extra.markers.retain(|(text, _)| text != &term);
            if !existing {
                if v.extra.markers.len() >= 32 {
                    return Some("マーカーは 32 個まで設定できます");
                }
                v.extra.markers.push((term, tint));
            }
        }
    }
    v.invalidate();
    None
}

pub fn command(hwnd: HWND, cmd: Command) {
    let Some(view) = frame::view_of(hwnd) else { return };
    let message = match cmd {
        Command::ReopenClosed => return reopen(hwnd),
        Command::CopyPath => {
            if let Some(path) = view::path_of(view) {
                if clipboard::set_text(view, &file::display_path(&path)) {
                    return frame::flash_status(hwnd, "ファイルのパスをコピーしました");
                }
            }
            Some("ファイルのパスをコピーできませんでした")
        }
        Command::ReadOnly | Command::Follow | Command::PauseFollow => {
            if crate::ime::has_comp(view) {
                crate::ime::complete_composition(view);
            }
            let message = view::with_view(view, |v| flag(v, cmd)).flatten();
            // Append mode verifies the *tail* of the original. Re-read the whole
            // file before editing and keep the last verified save guard if it fails.
            if let Some(Some((path, enc))) = view::with_view(view, |v| {
                if v.extra.following {
                    return None;
                }
                v.disk_stamp = Some(v.extra.verified.take()?);
                Some((v.path.clone()?, v.doc.disk_encoding()))
            }) {
                file::start_async_load(hwnd, path, enc);
            }
            message
        }
        Command::ToggleBookmark
        | Command::ClearBookmarks
        | Command::NextBookmark
        | Command::PreviousBookmark
        | Command::MarkRed
        | Command::MarkBlue
        | Command::MarkGreen
        | Command::MarkYellow
        | Command::MarkPurple
        | Command::ClearMarkers => {
            if crate::ime::has_comp(view) {
                crate::ime::complete_composition(view);
            }
            let result = view::with_view(view, |v| annotate(v, cmd)).flatten();
            frame::sync_reference(hwnd);
            result
        }
        Command::SaveSession | Command::RestoreSession => {
            let Some(dir) = settings::app_data_dir() else {
                return dialog::error(hwnd, "セッションを保存する場所がありません", "APPDATA が未設定です");
            };
            let path = dir.join("session.json");
            if cmd == Command::SaveSession {
                save_session(hwnd, path);
            } else {
                restore_session(hwnd, path);
            }
            None
        }
        Command::CsvColumn => return findbar::open_csv_column(hwnd),
        _ => return process(hwnd, cmd, None),
    };
    if let Some(text) = message {
        frame::flash_status(hwnd, text);
    }
}

pub const PROCESS_TIMER: usize = 19;

pub fn process(hwnd: HWND, cmd: Command, csv_column: Option<String>) {
    use lightwrite_core::tools::{transform, Tool};
    let Some(view) = frame::view_of(hwnd) else { return };
    let tool = match cmd {
        Command::Filter => Tool::Filter,
        Command::FilterNumbered => Tool::FilterNumbered,
        Command::Exclude => Tool::Exclude,
        Command::Extract => Tool::Extract,
        Command::Count => Tool::Count,
        Command::CsvToTsv => Tool::CsvToTsv,
        Command::TsvToCsv => Tool::TsvToCsv,
        Command::CsvColumn => Tool::CsvColumn,
        Command::PrettyJson => Tool::PrettyJson,
        Command::MinifyJson => Tool::MinifyJson,
        Command::DiffSaved | Command::DiffFile => Tool::Diff,
        _ => return,
    };
    let uses_find = matches!(tool, Tool::Filter | Tool::FilterNumbered | Tool::Exclude | Tool::Extract | Tool::Count);
    let find = findbar::shared_state();
    if uses_find && find.query.is_empty() {
        findbar::show_for_frame(hwnd, matches!(tool, Tool::Extract | Tool::Count));
        return frame::flash_status(hwnd, "検索条件を入力してから、もう一度実行してください");
    }
    let compare = match cmd {
        Command::DiffSaved => {
            let Some(target) = view::revert_target(view) else { return };
            Some(target)
        }
        Command::DiffFile => {
            let path = match file::run_open_dialog(hwnd) {
                Ok(mut paths) if paths.len() == 1 => paths.remove(0),
                Ok(paths) if paths.is_empty() => return,
                Ok(_) => return frame::flash_status(hwnd, "比較先のファイルを 1 つ選択してください"),
                Err(e) => return dialog::error(hwnd, "ファイルを選択できませんでした", &e.to_string()),
            };
            Some((path, None))
        }
        _ => None,
    };
    let (tx, rx) = mpsc::channel();
    let Some(Some((table, range))) = view::with_view(view, |v| {
        if v.loading || v.extra.processing.is_some() {
            return None;
        }
        let table = v.model.table().clone();
        // A find operation selects the current match. Filtering only that selection
        // would silently lose the rest of the file.
        let range = if uses_find || tool == Tool::Diff {
            0..table.len()
        } else {
            v.model.selections().last().filter(|s| !s.is_empty()).map_or(0..table.len(), |s| s.range())
        };
        v.extra.processing = Some(rx);
        Some((table, range))
    }) else {
        return frame::flash_status(hwnd, "処理の終了を待ってから実行してください");
    };
    if uses_find {
        findbar::remember();
    }
    frame::flash_status(hwnd, "処理中…");
    unsafe {
        SetTimer(Some(hwnd), PROCESS_TIMER, 80, None);
    }
    std::thread::spawn(move || {
        let result = (|| {
            let snapshot = TextSnapshot::new(&table).map_err(|e| e.to_string())?;
            let text = std::str::from_utf8(&snapshot.as_bytes()[range]).map_err(|e| e.to_string())?;
            let other;
            let pattern = match compare {
                Some((path, encoding)) => {
                    let doc = file::load_path_blocking(&path, encoding)?;
                    other = TextSnapshot::new(&doc.table).map_err(|e| e.to_string())?;
                    std::str::from_utf8(other.as_bytes()).map_err(|e| e.to_string())?
                }
                None => csv_column.as_deref().unwrap_or(&find.query),
            };
            let output = transform(tool, text, pattern, &find.replacement, find.options)?;
            let language = match tool {
                Tool::Diff => Some("Diff"),
                Tool::PrettyJson | Tool::MinifyJson => Some("JSON"),
                _ => None,
            };
            let buffer = ByteBuffer::from_vec(output.into_bytes());
            Ok((PieceTable::from_buffer(std::sync::Arc::new(buffer)), language))
        })();
        let _ = tx.send(result);
    });
}

pub fn finish_processing(hwnd: HWND, view: HWND) {
    let result = view::with_view(view, |v| {
        let rx = v.extra.processing.as_ref()?;
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(_) => Err("処理が中断されました".into()),
        };
        v.extra.processing = None;
        Some(result)
    })
    .flatten();
    let Some(result) = result else { return };
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(Some(hwnd), PROCESS_TIMER);
    }
    match result {
        Ok((table, _)) if table.is_empty() => frame::flash_status(hwnd, "結果は空です"),
        Ok((table, language)) => {
            let mut state = DocumentState::new(&settings::current());
            state.language_name = language.map(str::to_string);
            let mut copy = state.duplicated(0, true);
            copy.file_size = table.len();
            if let Err(e) = frame::open_duplicated(table, copy) {
                dialog::error(hwnd, "結果を表示できませんでした", &e.to_string());
            }
        }
        Err(e) => dialog::error(hwnd, "処理できませんでした", &e),
    }
}
