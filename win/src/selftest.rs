//! In-app checks (`LIGHTWRITE_SELFTEST=1`) and the benchmark (`LIGHTWRITE_BENCH_FILE=path`).
//! Both run in a real window on the UI thread, log to `LIGHTWRITE_LOG`, close their windows and
//! leave the result in the process exit code.

use std::ffi::{c_void, OsString};
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lightwrite_core::load::{LineEnding, TextEncoding};
use lightwrite_core::model::{EditKind, Selection};
use lightwrite_core::search::SearchOptions;
use lightwrite_core::PieceTable;
use lightwrite_editor::commands::ClipboardKind;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_LBUTTON, MK_SHIFT};
use lightwrite_core::save::{encode_to_vec, SaveError, SaveOptions};
use lightwrite_editor::document::{
    unencodable_warning_message, DocumentState, LoadWarning, ALL_ENCODINGS, ALL_LINE_ENDINGS,
};
use lightwrite_editor::settings::{AppSettings, Platform};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromWindow, UpdateWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::Input::Ime::{ATTR_INPUT, ATTR_TARGET_CONVERTED};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::commands::Command;
use crate::file::{LoadedDocument, MutexAcquire, COPYDATA_GREP_FOLDER, COPYDATA_OPEN_FILES};
use crate::grep::{GrepForm, TestResultRow};
use crate::ime::CompUpdate;
use crate::text::CELLS_PER_HALF;
use crate::util::{log, wide};
use crate::view::View;
use crate::{app, clipboard, darkmode, file, findbar, frame, grep, prefs, settings, statusbar, titlebar, view};

mod markdown;

struct Checks {
    failed: usize,
    run: usize,
}

impl Checks {
    fn check(&mut self, name: &str, ok: bool) {
        self.run += 1;
        if !ok {
            self.failed += 1;
            log(&format!("FAIL {name}"));
        }
    }

    fn eq<T: PartialEq + std::fmt::Debug>(&mut self, name: &str, got: T, want: T) {
        self.run += 1;
        if got != want {
            self.failed += 1;
            log(&format!("FAIL {name}: got {got:?}, want {want:?}"));
        }
    }
}

fn text(v: &View) -> String {
    let t = v.model.table();
    t.string_in(0..t.len())
}

fn close(hwnd: HWND) {
    frame::force_close(hwnd);
}

/// Measures the whole wrap layout now (the timer does this in slices otherwise).
fn finish_measuring(v: &mut View) {
    for _ in 0..100_000 {
        if !v.measuring {
            break;
        }
        v.measure_tick();
    }
}

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Composition as the IME messages drive it (`ime::handle` reads them and calls these).
fn ime_checks(v: &mut View, c: &mut Checks) {
    v.command(Command::SelectAll);
    v.insert_text("abc", EditKind::Other);
    v.model.break_undo_coalescing();
    // Starting over a selection deletes it as its own undo step.
    v.model.set_selections(vec![Selection::new(1, 2)]);
    v.composition(None, CompUpdate::Text(units("かな"), vec![ATTR_INPUT as u8; 2], 2));
    c.eq("composition deletes the selection", text(v), "ac".to_string());
    c.check("composition shown", v.comp.as_ref().is_some_and(|k| k.at == 1 && k.line == 0));
    // The caret is drawn after the composition cursor ("a" and both characters, at the font's widths).
    let kana = v.widths.cells('か' as u32) + v.widths.cells('な' as u32);
    c.eq("caret in composition", v.visual_of(v.head()), (0, (CELLS_PER_HALF + kana) as f64));
    // Cursor and clause changes alone keep the text.
    v.composition(None, CompUpdate::Marks(Some(vec![ATTR_TARGET_CONVERTED as u8; 2]), Some(1)));
    c.check("marks keep the text", v.comp.as_ref().is_some_and(|k| k.text == units("かな") && k.cursor == 1));
    // Clicks inside the composition land at its start; after it, on the document's text.
    c.eq("hit inside composition", v.offset_at(0, (2 * CELLS_PER_HALF) as f64), 1);
    c.eq("hit after composition", v.offset_at(0, (CELLS_PER_HALF + kana) as f64), 1);
    c.eq("hit past composition", v.offset_at(0, (2 * CELLS_PER_HALF + kana) as f64), 2);
    c.check("render with composition", v.render().is_ok());
    // Commit, then undo the commit and the deletion separately.
    v.composition(Some(units("仮名")), CompUpdate::End);
    c.eq("commit", text(v), "a仮名c".to_string());
    c.check("composition ends with the commit", v.comp.is_none());
    // Typing right after the commit is a separate undo step.
    v.type_text("x");
    v.command(Command::Undo);
    c.eq("typing after a commit undoes alone", text(v), "a仮名c".to_string());
    v.command(Command::Undo);
    c.eq("undo the commit", text(v), "ac".to_string());
    v.command(Command::Undo);
    c.eq("undo the deletion", text(v), "abc".to_string());
    // Canceling leaves the text alone.
    v.set_caret(3, false);
    v.composition(None, CompUpdate::Text(units("x"), Vec::new(), 1));
    v.composition(None, CompUpdate::End);
    c.check("cancel", v.comp.is_none() && text(v) == "abc");

    // With wrapping, the composition's extra rows count everywhere.
    v.command(Command::SelectAll);
    v.insert_text(&format!("{}\nnext", "y".repeat(20)), EditKind::Other);
    v.set_wrap(true);
    finish_measuring(v);
    let rows = v.total_rows();
    let next_row = v.visual_of(21).0;
    v.set_caret(20, false);
    let cols = v.layout.params().wrap_columns.unwrap_or(0) / CELLS_PER_HALF;
    v.composition(None, CompUpdate::Text(units(&"z".repeat(cols)), Vec::new(), cols));
    c.eq("composition adds a row", v.total_rows(), rows + 1);
    c.eq("next line moves down", v.visual_of(21).0, next_row + 1);
    v.composition(None, CompUpdate::End);
    c.eq("rows come back", v.total_rows(), rows);
    v.set_wrap(false);
    finish_measuring(v);
}

/// Client pixel of a document offset (middle of its row).
fn point_of(v: &mut View, offset: usize) -> (i32, i32) {
    let (row, x) = v.visual_of(offset);
    let m = v.m();
    let s = v.scale();
    let px = (v.origin_x() + x * m.cell as f64) as f32 + m.cell / 2.0;
    let py = v.top_inset() + (row as f64 - v.scroll_row as f64) as f32 * m.line_height - v.scroll_sub + m.line_height / 2.0;
    ((px * s) as i32, (py * s) as i32)
}

fn send_mouse(view: HWND, msg: u32, flags: usize, (x, y): (i32, i32)) {
    let l = ((y as u32 as usize & 0xFFFF) << 16) | (x as u32 as usize & 0xFFFF);
    unsafe {
        SendMessageW(view, msg, Some(WPARAM(flags)), Some(LPARAM(l as isize)));
    }
}

fn set_text(v: &mut View, t: &str) {
    v.command(Command::SelectAll);
    v.insert_text(t, EditKind::Other);
    v.model.break_undo_coalescing();
}

fn sel(v: &View) -> Vec<(usize, usize)> {
    v.model.selections().iter().map(|s| (s.anchor, s.head)).collect()
}

/// Editing commands, cursors and rectangles (stage 4d).
fn edit_checks(view: HWND, c: &mut Checks) {
    view::with_view(view, |v| {
        set_text(v, "b\na\nb\n");
        v.set_caret(0, false);
        v.command(Command::DuplicateLine);
        c.eq("duplicate line", text(v), "b\nb\na\nb\n".to_string());
        v.command(Command::DeleteLine);
        c.eq("delete line", text(v), "b\na\nb\n".to_string());
        v.set_caret(0, false);
        v.command(Command::MoveLineDown);
        c.eq("move line down", text(v), "a\nb\nb\n".to_string());
        v.command(Command::RemoveDuplicateLines);
        c.eq("remove duplicate lines", text(v), "a\nb\n".to_string());
        set_text(v, "c  \nb\na\t\n");
        v.command(Command::SelectAll);
        v.command(Command::SortLines);
        c.eq("sort lines", text(v), "a\t\nb\nc  \n".to_string());
        v.command(Command::SelectAll);
        v.command(Command::TrimTrailingWhitespace);
        c.eq("trim trailing whitespace", text(v), "a\nb\nc\n".to_string());
        v.command(Command::SelectAll);
        v.command(Command::Indent);
        c.eq("indent", text(v), "\ta\n\tb\n\tc\n".to_string());
        v.command(Command::Outdent);
        c.eq("outdent", text(v), "a\nb\nc\n".to_string());
        set_text(v, "abc ＡＢ");
        v.command(Command::SelectAll);
        v.command(Command::Uppercase);
        c.eq("uppercase", text(v), "ABC ＡＢ".to_string());
        v.command(Command::ToHalfWidth);
        c.eq("to half width", text(v), "ABC AB".to_string());
        v.command(Command::Lowercase);
        c.eq("lowercase", text(v), "abc ab".to_string());

        // Enter keeps the indentation; Tab and Backspace.
        set_text(v, "\tx");
        v.set_caret(2, false);
        v.key(VK_RETURN, false, false);
        c.eq("auto indent", text(v), "\tx\n\t".to_string());
        v.key(VK_BACK, true, false);
        c.eq("ctrl+backspace", text(v), "\tx\n".to_string());

        // Next match adds cursors; typing goes to all of them; Esc goes back to one.
        set_text(v, "ab ab ab");
        v.set_caret(0, false);
        v.command(Command::AddNextMatch);
        v.command(Command::AddNextMatch);
        c.eq("add next match", sel(v), vec![(0, 2), (3, 5)]);
        v.type_text("X");
        c.eq("type at every cursor", text(v), "X X ab".to_string());
        c.check("escape drops extra cursors", v.escape() && v.model.selections().len() == 1);

        // Every match at once; brackets; line order and joining.
        set_text(v, "ab (ab) ab");
        v.set_caret(5, false);
        v.command(Command::AllMatches);
        c.eq("all matches, the one at the caret last", sel(v), vec![(0, 2), (8, 10), (4, 6)]);
        v.type_text("X");
        c.eq("type at every match", text(v), "X (X) X".to_string());
        v.set_caret(2, false);
        c.check("brackets at the caret are marked", v.render().is_ok() && v.brackets.as_ref().is_some_and(|b| b.2.is_some()));
        v.command(Command::GoToBracket);
        c.eq("go to bracket", v.head(), 4);
        v.command(Command::SelectInBrackets);
        c.eq("select in brackets", sel(v), vec![(3, 4)]);
        c.check("render with the selected word marked", v.render().is_ok());
        set_text(v, "a1\n  a10\na2");
        v.set_caret(0, false);
        v.command(Command::JoinLines);
        c.eq("join lines", text(v), "a1 a10\na2".to_string());
        v.command(Command::ReverseLines);
        c.eq("reverse lines", text(v), "a2\na1 a10".to_string());
        v.command(Command::SortLinesDescending);
        c.eq("sort lines descending", text(v), "a2\na1 a10".to_string());

        // Rectangle: Alt+Shift+arrows, typing in each row, rectangular copy.
        set_text(v, "abcd\nefgh\nijkl");
        v.set_caret(1, false);
        v.extend_rect(1, 0);
        v.extend_rect(1, 0);
        v.extend_rect(0, 1);
        c.eq("rectangle rows", v.model.selections().len(), 3);
        let p = v.copy_payload();
        c.eq("rectangular copy", (p.text.as_str(), p.kind), ("b\nf\nj", ClipboardKind::Rectangular));
        v.type_text("_");
        c.eq("typing in a rectangle", text(v), "a_cd\ne_gh\ni_kl".to_string());
        c.check("escape leaves the rectangle", v.escape() && v.rect.is_none());
        // Undo leaves the rectangle; ordinary text pasted into one goes to every row.
        v.set_caret(1, false);
        v.extend_rect(1, 0);
        v.extend_rect(0, 1);
        v.command(Command::Undo);
        c.check("undo ends the rectangle", v.rect.is_none());
        v.set_caret(1, false);
        v.extend_rect(1, 0);
        v.extend_rect(0, 1);
        v.paste_payload("X", ClipboardKind::Normal);
        c.eq("plain paste into a rectangle", text(v), "aXcd\neXgh\nijkl".to_string());
        // A rectangle past the longest line still scrolls to its moving corner.
        set_text(v, "ab\ncd");
        v.set_caret(0, false);
        v.extend_rect(1, 0);
        v.extend_rect(0, 400);
        c.check("rectangle scrolls past the longest line", v.scroll_x > 0.0 && v.scroll_x <= v.max_scroll_x());
        v.escape();
        v.scroll_x = 0.0;

        // Copy without a selection takes the line.
        set_text(v, "one\ntwo\n");
        v.set_caret(5, false);
        let p = v.copy_payload();
        c.eq("line copy", (p.text.as_str(), p.kind), ("two\n", ClipboardKind::FullLine));
    });

    // Whole-line paste goes above the caret's line (through the clipboard and its marker).
    view::command(view, Command::Copy);
    view::with_view(view, |v| v.set_caret(0, false));
    view::command(view, Command::Paste);
    view::with_view(view, |v| c.eq("line paste", text(v), "two\none\ntwo\n".to_string()));

    // Mouse: double click selects a word, a click right after it the line, the line numbers a
    // line; Ctrl+click adds a cursor.
    let (pt_word, pt_line2, gutter) = view::with_view(view, |v| {
        set_text(v, "alpha beta\ngamma");
        v.scroll_row = 0;
        v.scroll_x = 0.0;
        let p = point_of(v, 7);
        let q = point_of(v, 13);
        (p, q, (2, q.1))
    })
    .unwrap();
    send_mouse(view, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, pt_word);
    send_mouse(view, WM_LBUTTONUP, 0, pt_word);
    view::with_view(view, |v| c.eq("click", sel(v), vec![(7, 7)]));
    send_mouse(view, WM_LBUTTONDBLCLK, MK_LBUTTON.0 as usize, pt_word);
    send_mouse(view, WM_LBUTTONUP, 0, pt_word);
    view::with_view(view, |v| c.eq("double click", sel(v), vec![(6, 10)]));
    send_mouse(view, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, pt_word);
    send_mouse(view, WM_LBUTTONUP, 0, pt_word);
    view::with_view(view, |v| c.eq("triple click", sel(v), vec![(0, 11)]));
    send_mouse(view, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, gutter);
    send_mouse(view, WM_LBUTTONUP, 0, gutter);
    view::with_view(view, |v| c.eq("line number click", sel(v), vec![(11, 16)]));
    send_mouse(view, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, pt_word);
    send_mouse(view, WM_LBUTTONUP, 0, pt_word);
    send_mouse(view, WM_LBUTTONDOWN, (MK_LBUTTON.0 | MK_CONTROL.0) as usize, pt_line2);
    send_mouse(view, WM_LBUTTONUP, 0, pt_line2);
    view::with_view(view, |v| c.eq("ctrl+click", sel(v), vec![(7, 7), (13, 13)]));
    // Shift+click extends.
    send_mouse(view, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, pt_word);
    send_mouse(view, WM_LBUTTONUP, 0, pt_word);
    send_mouse(view, WM_LBUTTONDOWN, (MK_LBUTTON.0 | MK_SHIFT.0) as usize, pt_line2);
    send_mouse(view, WM_LBUTTONUP, 0, pt_line2);
    view::with_view(view, |v| c.eq("shift+click", sel(v), vec![(7, 13)]));
}

pub fn start() -> Result<()> {
    if std::env::var("LIGHTWRITE_SELFTEST").as_deref() == Ok("isolated") {
        clipboard::isolate_for_test();
    }
    let hwnd = frame::open(None)?;
    let view = frame::view_of(hwnd).ok_or_else(|| Error::new(E_FAIL, "no view"))?;
    let mut c = Checks { failed: 0, run: 0 };

    // Both scenarios run without using the system clipboard.
    if std::env::var("LIGHTWRITE_SELFTEST").as_deref() == Ok("markdown") {
        markdown::run(hwnd, view, &mut c);
        finish_checks(c, Some(hwnd));
        return Ok(());
    }
    if std::env::var("LIGHTWRITE_SELFTEST").as_deref() == Ok("prefs") {
        prefs_checks(hwnd, view, &mut c);
        finish_checks(c, Some(hwnd));
        return Ok(());
    }

    view::with_view(view, |v| {
        // A new document saves with Windows line endings.
        c.eq("new document line ending", v.doc.line_ending, LineEnding::Crlf);
        c.check("new document is UTF-8", v.doc.encoding == TextEncoding::Utf8 && !v.doc.has_bom);

        // Typing, Enter and undo/redo.
        v.insert_text("abc", EditKind::Typing);
        v.key(VK_RETURN, false, false);
        v.insert_text("あいう", EditKind::Typing);
        c.eq("typed", text(v), "abc\nあいう".to_string());
        c.check("dirty after typing", v.is_dirty());
        v.command(Command::Undo);
        c.check("undo removed something", text(v).len() < "abc\nあいう".len());
        while v.model.can_undo() {
            v.command(Command::Undo);
        }
        c.eq("undo all", text(v), String::new());
        c.check("clean after undoing all", !v.is_dirty());
        while v.model.can_redo() {
            v.command(Command::Redo);
        }
        c.eq("redo all", text(v), "abc\nあいう".to_string());

        // Characters outside the BMP come as surrogate pairs.
        v.set_caret(v.model.table().len(), false);
        v.char_input(0xD83D);
        v.char_input(0xDE00);
        c.check("surrogate pair", text(v).ends_with("あいう😀"));

        // Caret moves.
        v.key(VK_HOME, true, false);
        c.eq("ctrl+home", v.head(), 0);
        v.key(VK_DOWN, false, false);
        c.eq("down to line 2", v.head(), 4);
        v.key(VK_END, false, false);
        c.eq("end of line 2", v.head(), text(v).len());
        v.key(VK_UP, false, false);
        c.check("up keeps to line 1", v.head() <= 3);
        v.key(VK_BACK, false, false);
        c.check("backspace", text(v).len() < "abc\nあいう😀".len());

        // Visual positions round-trip.
        v.command(Command::SelectAll);
        v.insert_text("", EditKind::Other);
        let line = "0123456789".repeat(40);
        v.insert_text(&format!("{line}\nshort\n"), EditKind::Other);
        for off in [0, 5, 399, 401, 405] {
            let (row, x) = v.visual_of(off);
            c.eq(&format!("offset {off} round trip"), v.offset_at(row, x), off);
        }

        // Wrapping splits the long line into rows and keeps positions.
        let rows_unwrapped = v.total_rows();
        v.set_wrap(true);
        finish_measuring(v);
        c.check("wrapping", v.is_wrapping());
        c.check("wrap adds rows", v.total_rows() > rows_unwrapped);
        let (row, x) = v.visual_of(300);
        c.check("wrapped offset is on a later row", row > 0);
        c.eq("wrapped round trip", v.offset_at(row, x), 300);
        v.set_wrap(false);
        finish_measuring(v);
        c.eq("unwrap restores rows", v.total_rows(), rows_unwrapped);

        // Selection (the clipboard follows, with the state released).
        v.model.set_selections(vec![Selection::new(401, 406)]);
        c.eq("selected text", v.selected_text(), "short".to_string());
    });

    view::command(view, Command::Copy);
    view::with_view(view, |v| v.set_caret(0, false));
    view::command(view, Command::Paste);
    view::with_view(view, |v| {
        c.check("paste", text(v).starts_with("short0123"));
        // Cut takes the selection out; text with a NUL is not cut (the clipboard would end there).
        v.model.set_selections(vec![Selection::new(0, 5)]);
    });
    view::command(view, Command::Cut);
    view::with_view(view, |v| {
        c.check("cut", text(v).starts_with("0123"));
        v.insert_text("a\0b", EditKind::Other);
        let len = text(v).len();
        v.model.set_selections(vec![Selection::new(0, 3)]);
        c.eq("NUL text before cut", text(v).len(), len);
    });
    view::command(view, Command::Cut);
    view::with_view(view, |v| {
        c.check("NUL text is not cut", text(v).starts_with("a\0b"));

        // Undo steps break when the caret moves away and back.
        v.command(Command::SelectAll);
        v.insert_text("", EditKind::Other);
        v.insert_text("abc", EditKind::Typing);
        v.key(VK_LEFT, false, false);
        v.key(VK_RIGHT, false, false);
        v.insert_text("d", EditKind::Typing);
        v.command(Command::Undo);
        c.eq("undo after moving back", text(v), "abc".to_string());

        ime_checks(v, &mut c);

        // Drawing (the window is shown) and scrolling far down.
        v.insert_text(&"line\n".repeat(5000), EditKind::Other);
        c.check("render", v.render().is_ok());
        v.scroll_by_rows(4000.0);
        c.check("render after scrolling", v.render().is_ok());
    });

    // Clipboard text with Windows line endings comes in with LF.
    if clipboard::set_text(view, "x\ny") {
        c.eq("clipboard round trip", clipboard::get_text(view), Some("x\ny".to_string()));
    }

    edit_checks(view, &mut c);
    file_and_status_checks(hwnd, view, &mut c);
    file_review_fix_checks(hwnd, view, &mut c);
    display_checks(hwnd, view, &mut c);
    titlebar_checks(hwnd, view, &mut c);
    access_checks(hwnd, view, &mut c);
    findbar_checks(hwnd, view, &mut c);
    prefs_checks(hwnd, view, &mut c);
    grep_checks(hwnd, view, &mut c);
    dnd_checks(view, &mut c);
    shell_checks(&mut c);
    manifest_checks(&mut c);
    grep_request_checks(&mut c);
    grep_jump_checks(view, &mut c);
    workspace_checks(&mut c);
    let final_frame = last_window_copydata_check(hwnd, &mut c);
    finish_checks(c, final_frame);
    Ok(())
}

fn finish_checks(c: Checks, final_frame: Option<HWND>) {
    log(&format!("selftest: {} checks, {} failed", c.run, c.failed));
    app::set_exit_code(if c.failed == 0 { 0 } else { 1 });
    if let Some(f) = final_frame {
        close(f);
    }
    for f in app::open_frames() {
        close(f);
    }
    app::quit_if_no_windows();
}

/// Syntax highlighting, toggle comment through the language, and the display settings (4g).
/// The title bar: no system menu bar, the menus' mnemonics, where the caption and its buttons
/// are, the editor below it, Alt alone, and maximizing (the client area then starts at the top of
/// the work area).
/// What screen readers get of the parts LightWrite draws (stage 5f): names, roles and the focus.
fn access_checks(frame_hwnd: HWND, view: HWND, c: &mut Checks) {
    use accesskit::Role;
    let names = |t: &accesskit::TreeUpdate, role: Role| -> Vec<String> {
        t.nodes.iter().filter(|(_, n)| n.role() == role).map(|(_, n)| n.label().unwrap_or("").to_string()).collect()
    };
    let Some(tb) = frame::titlebar_of(frame_hwnd) else { return };
    let _ = unsafe { SetFocus(Some(view)) };
    if let Some(t) = titlebar::access_tree_of(tb) {
        c.eq("access: menu titles", names(&t, Role::MenuItem), ["ファイル", "編集", "検索", "表示", "ヘルプ"].map(String::from).to_vec());
        c.eq("access: caption buttons", names(&t, Role::Button), ["最小化", "最大化", "閉じる"].map(String::from).to_vec());
        c.check("access: a menu bar", !names(&t, Role::MenuBar).is_empty());
        c.check("access: title bar named after the window", names(&t, Role::TitleBar).first().is_some_and(|n| n.contains("LightWrite")));
        c.eq("access: no title has the focus outside keyboard mode", t.focus.0, 1);
        c.check("access: menus open by expanding", t.nodes.iter().any(|(_, n)| n.role() == Role::MenuItem && n.is_expanded() == Some(false)));
    }
    unsafe {
        let _ = SendMessageW(frame_hwnd, WM_SYSCOMMAND, Some(WPARAM(SC_KEYMENU as usize)), Some(LPARAM(0)));
        if let Some(t) = titlebar::access_tree_of(tb) {
            let focused = t.nodes.iter().find(|(id, _)| *id == t.focus).map(|(_, n)| n.label().unwrap_or("").to_string());
            c.eq("access: keyboard menu mode focuses the first title", focused.as_deref(), Some("ファイル"));
        }
        // Folding the titles (and unfolding) in keyboard menu mode: the focus stays on what is
        // shown (a focus outside the tree would stop the program).
        let focused = |tb: HWND| {
            titlebar::access_tree_of(tb).and_then(|t| {
                t.nodes.iter().find(|(id, _)| *id == t.focus).map(|(_, n)| n.label().unwrap_or("").to_string())
            })
        };
        let s = |dip: i32| (dip as f32 * windows::Win32::UI::HiDpi::GetDpiForWindow(frame_hwnd) as f32 / 96.0).round() as i32;
        let mut wr = RECT::default();
        let _ = GetWindowRect(frame_hwnd, &mut wr);
        c.check("access: keyboard mode before folding", GetFocus() == tb && titlebar::keyboard_selection(tb) == Some(0));
        let _ = SetWindowPos(frame_hwnd, None, 0, 0, s(330), wr.bottom - wr.top, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        c.check("access: folded in keyboard mode", titlebar::is_folded(tb) && GetFocus() == tb);
        c.eq("access: folding moves the focus to the menu button", focused(tb).as_deref(), Some("メニュー"));
        let _ = SetWindowPos(frame_hwnd, None, 0, 0, wr.right - wr.left, wr.bottom - wr.top, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        c.eq("access: unfolding moves the focus to the first title", focused(tb).as_deref(), Some("ファイル"));
        // Leaves keyboard menu mode.
        let _ = SendMessageW(frame_hwnd, WM_SYSCOMMAND, Some(WPARAM(SC_KEYMENU as usize)), Some(LPARAM(0)));
        // A screen reader focuses a title: UI Automation gives the title bar the focus (at its own
        // time) and asks the title to take it. Either way: keyboard menu mode on that title, and
        // the focus back in the editor when it ends.
        let _ = SetFocus(Some(view));
        let _ = SetFocus(Some(tb));
        c.check("access: the title bar focused by UI Automation is in keyboard mode", titlebar::keyboard_selection(tb) == Some(0));
        let request = |action| accesskit::ActionRequest {
            action,
            target_tree: accesskit::TreeId::ROOT,
            target_node: accesskit::NodeId(titlebar::NODE_MENU + 1),
            data: None,
        };
        titlebar::act(tb, request(accesskit::Action::Focus));
        c.eq("access: focusing a title selects it", focused(tb).as_deref(), Some("編集"));
        let _ = SendMessageW(frame_hwnd, WM_SYSCOMMAND, Some(WPARAM(SC_KEYMENU as usize)), Some(LPARAM(0)));
        c.check("access: leaving gives the focus back to the editor", GetFocus() == view);
        titlebar::act(tb, request(accesskit::Action::Focus));
        c.check("access: focusing a title from the editor", GetFocus() == tb && titlebar::keyboard_selection(tb) == Some(1));
        let _ = SendMessageW(frame_hwnd, WM_SYSCOMMAND, Some(WPARAM(SC_KEYMENU as usize)), Some(LPARAM(0)));
        c.check("access: and back", GetFocus() == view);
    }
    let v_tree = view::with_view(view, |v| {
        let t = v.access_tree();
        (t, v.max_top_row(), v.scroll_row)
    });
    if let Some((t, max, row)) = v_tree {
        let bar = t.nodes.iter().find(|(_, n)| n.role() == Role::ScrollBar && n.label() == Some("垂直スクロール バー"));
        c.check("access: vertical scroll bar when there is more than a screen", (max > 0) == bar.is_some());
        if let Some((_, n)) = bar {
            c.eq("access: scroll bar value is the top row", n.numeric_value().map(|v| v.floor() as usize), Some(row));
            c.eq("access: scroll bar maximum is the last top row", n.max_numeric_value(), Some(max as f64));
        }
    }
    if let Some(sb) = frame::statusbar_of(frame_hwnd) {
        crate::statusbar::render_now(sb);
        if let Some(t) = crate::statusbar::access_tree_of(sb) {
            c.check("access: status bar", !names(&t, Role::Status).is_empty());
            let buttons = names(&t, Role::Button);
            c.check(&format!("access: status bar items are buttons ({buttons:?})"), buttons.len() >= 2 && buttons.iter().any(|b| b.starts_with('行')));
            // Each item keeps its node whatever else fits (the position is the first item kind).
            let position = t.nodes.iter().find(|(_, n)| n.role() == Role::Button && n.label().is_some_and(|l| l.starts_with('行')));
            c.eq("access: the position's node is the same at any width", position.map(|(id, _)| id.0), Some(100));
        }
    }
}

fn titlebar_checks(frame_hwnd: HWND, view: HWND, c: &mut Checks) {
    c.eq("mnemonic: Japanese", titlebar::split_mnemonic("ファイル(&F)"), ("ファイル".to_string(), Some('F')));
    c.eq("mnemonic: inline", titlebar::split_mnemonic("&View"), ("View".to_string(), Some('V')));
    c.eq("mnemonic: none", titlebar::split_mnemonic("Help"), ("Help".to_string(), None));
    let tw = crate::chrome::text_width("ファイル", crate::chrome::Font::Ui, 12.0, 96);
    c.check(&format!("menu title width ({tw})"), (20.0..80.0).contains(&tw));
    let Some(tb) = frame::titlebar_of(frame_hwnd) else {
        c.check("frame has a title bar", false);
        return;
    };
    unsafe {
        c.check("no system menu bar", GetMenu(frame_hwnd).is_invalid());
        c.eq("menu for F", titlebar::menu_for_mnemonic(tb, 'f'), Some(0));
        c.eq("menu for E", titlebar::menu_for_mnemonic(tb, 'E'), Some(1));
        c.eq("menu for S", titlebar::menu_for_mnemonic(tb, 'S'), Some(2));
        c.eq("menu for V", titlebar::menu_for_mnemonic(tb, 'V'), Some(3));
        c.eq("no menu for Z", titlebar::menu_for_mnemonic(tb, 'Z'), None);

        let layout = |c: &mut Checks, label: &str| {
            let mut client = RECT::default();
            let _ = GetClientRect(frame_hwnd, &mut client);
            let mut tr = RECT::default();
            let _ = GetWindowRect(tb, &mut tr);
            let mut vr = RECT::default();
            let _ = GetWindowRect(view, &mut vr);
            let mut origin = POINT::default();
            let _ = ClientToScreen(frame_hwnd, &mut origin);
            let h = titlebar::height_px(frame_hwnd);
            c.eq(&format!("{label}: title bar at the top"), (tr.left - origin.x, tr.top - origin.y), (0, 0));
            c.eq(&format!("{label}: title bar size"), (tr.right - tr.left, tr.bottom - tr.top), (client.right, h));
            c.check(&format!("{label}: editor below the title bar"), vr.top - origin.y >= h);
            (client.right, h, origin)
        };
        let (w, h, origin) = layout(c, "title bar");
        let s = |dip: i32| (dip as f32 * windows::Win32::UI::HiDpi::GetDpiForWindow(frame_hwnd) as f32 / 96.0).round() as i32;
        let y = h / 2 + 2;
        // Over the backdrop (Mica, Windows 11 22H2 and later) the caption buttons are the system's.
        let mica = frame::backdrop(frame_hwnd, None);
        c.eq("backdrop where it can be used", mica, crate::backdrop::available());
        if mica {
            let nc_hit = |x: i32, y: i32| {
                let lp = (((origin.y + y) as u16 as isize) << 16) | ((origin.x + x) as u16 as isize);
                SendMessageW(frame_hwnd, WM_NCHITTEST, None, Some(LPARAM(lp))).0 as u32
            };
            c.eq("backdrop: title bar leaves the buttons to the system", titlebar::hit_test(tb, POINT { x: w - 2, y }), HTCAPTION);
            c.eq("backdrop: the system's close button", nc_hit(w - s(23), s(12)), HTCLOSE);
            c.eq("backdrop: the system's maximize button", nc_hit(w - s(46) - s(23), s(12)), HTMAXBUTTON);
            c.eq("backdrop: the system's minimize button", nc_hit(w - s(92) - s(23), s(12)), HTMINBUTTON);
            c.eq("backdrop: caption", nc_hit(w / 2, y), HTCAPTION);
            c.eq("backdrop: menu title", titlebar::hit_test(tb, POINT { x: s(40) + s(12), y }), HTCLIENT);
            // Maximized, the system draws its buttons but does not hit-test them: they must still work.
            let _ = ShowWindow(frame_hwnd, SW_MAXIMIZE);
            pump_messages_once();
            let (mw, _, mo) = layout(c, "backdrop maximized");
            let max_hit = |x: i32, y: i32| {
                let lp = (((mo.y + y) as u16 as isize) << 16) | ((mo.x + x) as u16 as isize);
                SendMessageW(frame_hwnd, WM_NCHITTEST, None, Some(LPARAM(lp))).0 as u32
            };
            c.eq("backdrop maximized: close button", max_hit(mw - s(23), s(12)), HTCLOSE);
            c.eq("backdrop maximized: close button in the corner", max_hit(mw - 1, 0), HTCLOSE);
            c.eq("backdrop maximized: restore button", max_hit(mw - s(46) - s(23), s(12)), HTMAXBUTTON);
            c.eq("backdrop maximized: minimize button", max_hit(mw - s(92) - s(23), s(12)), HTMINBUTTON);
            c.eq("backdrop maximized: caption", max_hit(mw / 2, y), HTCAPTION);
            let at = POINT { x: mw - s(46) - s(23), y: s(12) };
            let screen = LPARAM(lparam_of(POINT { x: mo.x + at.x, y: mo.y + at.y }));
            let _ = SendMessageW(frame_hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTMAXBUTTON as usize)), Some(screen));
            let _ = SendMessageW(frame_hwnd, WM_LBUTTONUP, None, Some(LPARAM(lparam_of(at))));
            pump_messages_once();
            c.check("backdrop maximized: the restore button restores", !IsZoomed(frame_hwnd).as_bool());
            let _ = ShowWindow(frame_hwnd, SW_RESTORE);
            c.check("backdrop: off on request", !frame::backdrop(frame_hwnd, Some(false)));
        }
        // The title bar's own buttons (without the backdrop) from here on.
        let hits = [
            ("close", w - 2, HTCLOSE),
            ("maximize", w - s(46) - 2, HTMAXBUTTON),
            ("minimize", w - s(46) * 2 - 2, HTMINBUTTON),
            ("icon", s(8), HTSYSMENU),
            ("first menu", s(40) + s(12), HTCLIENT),
            ("caption", w / 2, HTCAPTION),
        ];
        for (name, x, want) in hits {
            c.eq(&format!("hit test: {name}"), titlebar::hit_test(tb, POINT { x, y }), want);
        }
        c.eq("hit test: below", titlebar::hit_test(tb, POINT { x: w / 2, y: h + 4 }), HTCLIENT);
        let nc_hit = |x: i32, y: i32| {
            let lp = (((origin.y + y) as u16 as isize) << 16) | ((origin.x + x) as u16 as isize);
            SendMessageW(frame_hwnd, WM_NCHITTEST, None, Some(LPARAM(lp))).0 as u32
        };
        c.eq("frame hit test: caption", nc_hit(w / 2, y), HTCAPTION);
        c.eq("frame hit test: top edge", nc_hit(w / 2, 1), HTTOP);
        c.eq("frame hit test: close", nc_hit(w - 2, y), HTCLOSE);

        // Alt alone: keyboard menu mode on the title bar, and again back to the editor.
        let _ = SetFocus(Some(view));
        let _ = SendMessageW(frame_hwnd, WM_SYSCOMMAND, Some(WPARAM(SC_KEYMENU as usize)), Some(LPARAM(0)));
        c.check("Alt focuses the title bar", GetFocus() == tb);
        let _ = SendMessageW(frame_hwnd, WM_SYSCOMMAND, Some(WPARAM(SC_KEYMENU as usize)), Some(LPARAM(0)));
        c.check("Alt again gives the focus back", GetFocus() == view);

        // The maximize button.
        titlebar::nc_button_down(tb, HTMAXBUTTON);
        titlebar::nc_button_up(tb, HTMAXBUTTON);
        pump_messages_once();
        c.check("maximize button maximizes", IsZoomed(frame_hwnd).as_bool());
        if IsZoomed(frame_hwnd).as_bool() {
            let (_, _, origin) = layout(c, "maximized");
            let monitor = MonitorFromWindow(frame_hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(monitor, &mut mi);
            c.eq("maximized: client starts at the work area's top", origin.y, mi.rcWork.top);
            titlebar::nc_button_down(tb, HTMAXBUTTON);
            titlebar::nc_button_up(tb, HTMAXBUTTON);
            pump_messages_once();
            c.check("maximize button restores", !IsZoomed(frame_hwnd).as_bool());
        }

        // A held button: leaving it and coming back keeps the press; releasing elsewhere does nothing.
        let max_pt = POINT { x: w - s(46) - 2, y };
        let caption_pt = POINT { x: w / 2, y };
        titlebar::nc_button_down(tb, HTMAXBUTTON);
        c.check("press: frame has the mouse", GetCapture() == frame_hwnd);
        let _ = SendMessageW(frame_hwnd, WM_MOUSEMOVE, None, Some(LPARAM(lparam_of(caption_pt))));
        let _ = SendMessageW(frame_hwnd, WM_MOUSEMOVE, None, Some(LPARAM(lparam_of(max_pt))));
        let _ = SendMessageW(frame_hwnd, WM_LBUTTONUP, None, Some(LPARAM(lparam_of(max_pt))));
        pump_messages_once();
        c.check("press: left and came back, released on the button", IsZoomed(frame_hwnd).as_bool());
        c.check("press: mouse released", GetCapture() != frame_hwnd);
        let _ = ShowWindow(frame_hwnd, SW_RESTORE);
        titlebar::nc_button_down(tb, HTMAXBUTTON);
        let _ = SendMessageW(frame_hwnd, WM_LBUTTONUP, None, Some(LPARAM(lparam_of(caption_pt))));
        pump_messages_once();
        c.check("press: released elsewhere does nothing", !IsZoomed(frame_hwnd).as_bool() && !titlebar::is_pressing(tb));

        // The title bar window takes only the menu titles; the rest goes to the frame.
        let child_hit = |x: i32, y: i32| {
            let lp = (((origin.y + y) as u16 as isize) << 16) | ((origin.x + x) as u16 as isize);
            SendMessageW(tb, WM_NCHITTEST, None, Some(LPARAM(lp))).0 as u32
        };
        c.eq("child hit test: menu", child_hit(s(40) + s(12), y), HTCLIENT);
        c.eq("child hit test: caption", child_hit(w / 2, y), HTTRANSPARENT as u32);
        c.eq("child hit test: close", child_hit(w - 2, y), HTTRANSPARENT as u32);
        c.check("wide: menus not folded", !titlebar::is_folded(tb));

        // Narrow: the titles fold into one button, which never covers the caption buttons.
        let mut wr = RECT::default();
        let _ = GetWindowRect(frame_hwnd, &mut wr);
        let _ = SetWindowPos(frame_hwnd, None, 0, 0, s(330), wr.bottom - wr.top, SWP_NOMOVE | SWP_NOZORDER);
        let (nw, _, norigin) = layout(c, "narrow");
        c.check("narrow: menus folded", titlebar::is_folded(tb));
        let mut overlap = 0;
        for x in 0..nw {
            let lp = (((norigin.y + y) as u16 as isize) << 16) | ((norigin.x + x) as u16 as isize);
            let child = SendMessageW(tb, WM_NCHITTEST, None, Some(LPARAM(lp))).0 as u32;
            let frame_hit = titlebar::hit_test(tb, POINT { x, y });
            if child == HTCLIENT && frame_hit != HTCLIENT {
                overlap += 1;
            }
        }
        c.eq("narrow: no title over a button", overlap, 0);
        c.eq("narrow: more button", titlebar::hit_test(tb, POINT { x: s(40) + s(10), y }), HTCLIENT);
        c.eq("narrow: minimize", titlebar::hit_test(tb, POINT { x: nw - s(46) * 2 - 2, y }), HTMINBUTTON);
        c.eq("narrow: mnemonic still works", titlebar::menu_for_mnemonic(tb, 'V'), Some(3));
        let _ = SetWindowPos(frame_hwnd, None, 0, 0, wr.right - wr.left, wr.bottom - wr.top, SWP_NOMOVE | SWP_NOZORDER);
        c.check("wide again: menus not folded", !titlebar::is_folded(tb));
        if mica {
            c.check("backdrop: on again", frame::backdrop(frame_hwnd, Some(true)));
        }
    }
    let _ = unsafe { SetFocus(Some(view)) };
}

fn lparam_of(pt: POINT) -> isize {
    ((pt.y as u16 as isize) << 16) | (pt.x as u16 as isize)
}

fn display_checks(frame_hwnd: HWND, view: HWND, c: &mut Checks) {
    use lightwrite_core::syntax::TokenType;
    view::with_view(view, |v| {
        set_text(v, "fn main() {\n    let s = \"x\"; // note\n}\n");
        v.set_language(Some("Rust".to_string()));
        c.check("rust is highlighted", v.highlighter.is_some());
        c.eq(
            "rust comment prefix",
            v.comment_prefix.clone(),
            Some("//".to_string()),
        );
        // Highlight the whole document (the timer does this a little at a time).
        while v.highlighting || v.highlighter.as_ref().is_some_and(|h| h.valid_lines() <= 3) {
            v.schedule_highlight(3);
            v.highlight_tick();
        }
        let line1 = "    let s = \"x\"; // note".as_bytes();
        let (tokens, pending) = v.tokens_for(&[(1, line1)]);
        c.check("line states known", !pending);
        let kinds: Vec<TokenType> = tokens[0].iter().map(|t| t.token_type).collect();
        c.check("keyword token", kinds.contains(&TokenType::Keyword));
        c.check("string token", kinds.contains(&TokenType::String));
        c.check("comment token", kinds.contains(&TokenType::Comment));
        c.check("render with colors", v.render().is_ok());

        // An edit forgets the line states from its line on.
        v.model.set_selections(vec![Selection::caret(0)]);
        v.insert_text("/*", EditKind::Other);
        c.check(
            "states cut at the edit",
            v.highlighter.as_ref().is_some_and(|h| h.valid_lines() <= 1),
        );
        v.command(Command::Undo);

        // Toggle comment uses the language's prefix.
        v.model.set_selections(vec![Selection::caret(0)]);
        v.command(Command::ToggleComment);
        c.check("toggle comment", text(v).starts_with("// fn main()"));
        v.command(Command::ToggleComment);
        c.check("toggle comment back", text(v).starts_with("fn main()"));

        // The status bar follows a rectangle and reports its size.
        v.model.set_selections(vec![Selection::caret(0)]);
        v.status_changed = false;
        v.extend_rect(1, 0);
        v.extend_rect(0, 1);
        c.check("rectangle flags the status", v.status_changed);
        c.check("status shows the rectangle", v.status_bar_info().selection.starts_with("矩形 2 行"));
        v.escape();
        // A rectangle reaching past a short line's end is painted there too.
        set_text(v, "abcdef\nx\nabcdef\n");
        v.set_caret(4, false);
        v.extend_rect(1, 0);
        v.extend_rect(1, 0);
        v.extend_rect(0, 1);
        c.check("render rectangle past line ends", v.rect.is_some() && v.render().is_ok());
        v.escape();

        // Plain text: no highlighting, no comment.
        v.set_language(None);
        c.check(
            "plain text not highlighted",
            v.highlighter.is_none() && v.comment_prefix.is_none(),
        );
        let before = text(v);
        v.command(Command::ToggleComment);
        c.eq("no comment in plain text", text(v), before);
        // A language's own tab settings (YAML: 2, soft tabs).
        v.set_language(Some("YAML".to_string()));
        c.check("yaml tab settings", v.tab_width == 2 && v.soft_tabs);
        v.set_language(None);
        c.eq("plain tab width", v.tab_width, 4);
    });

    // The View menu's settings reach the editor and settings.json (here a temporary APPDATA).
    let before = with_settings(|s| {
        (
            s.show_line_numbers,
            s.invisibles.any_primary_enabled(),
            s.show_status_bar,
        )
    });
    frame_command(frame_hwnd, Command::ToggleLineNumbers);
    view::with_view(view, |v| {
        c.eq("line numbers hidden", v.display.line_numbers, !before.0);
        c.check(
            "no gutter without line numbers",
            (v.gutter_width() == 0.0) == before.0,
        );
        c.check("render without gutter", v.render().is_ok());
    });
    frame_command(frame_hwnd, Command::ToggleLineNumbers);
    frame_command(frame_hwnd, Command::ToggleInvisibles);
    view::with_view(view, |v| {
        c.eq("invisibles toggled", v.display.any_invisibles(), !before.1);
        set_text(v, "a\tb c\u{3000}d\n");
        c.check("render with invisibles", v.render().is_ok());
    });
    frame_command(frame_hwnd, Command::ToggleInvisibles);
    let saved = crate::settings::settings_path().and_then(|p| fs::read(p).ok());
    c.check("settings saved", saved.is_some());
    if let Some(bytes) = saved {
        let back = AppSettings::decode_merging_with_defaults(
            &bytes,
            &AppSettings::default_for(Platform::Windows),
        );
        c.check(
            "saved settings read back",
            back.is_some_and(|s| s.show_line_numbers == before.0),
        );
    }
    crate::settings::update(|s| {
        s.show_page_guide = true;
        s.caret_width = 3.0;
    });
    view::with_view(view, |v| {
        c.eq("page guide setting", v.display.page_guide, Some(80));
        c.check("render with page guide", v.render().is_ok());
    });
    crate::settings::update(|s| s.show_page_guide = false);

    // The ruler takes a strip at the top; the minimap a column on the right, and scrolls the editor.
    crate::settings::update(|s| {
        s.show_ruler = true;
        s.show_minimap = true;
    });
    view::with_view(view, |v| {
        c.check("ruler moves the text down", v.top_inset() > crate::overview::RULER_HEIGHT);
        let (w, _) = v.client_size();
        c.check("minimap narrows the text", (w - v.text_right() - crate::overview::MINIMAP_WIDTH).abs() < 0.5);
        set_text(v, &"fn main() { let x = 1; }\n".repeat(3000));
        v.set_language(Some("Rust".to_string()));
        while v.highlighter.as_ref().is_some_and(|h| h.valid_lines() <= 200) {
            v.schedule_highlight(200);
            v.highlight_tick();
        }
        v.set_caret(0, false);
        v.scroll_to_line(0);
        let (top, lines) = v.minimap_lines();
        c.eq("minimap starts at the top", top, 0);
        c.check("minimap has blocks", lines.first().is_some_and(|b| b.len() >= 3));
        c.check("minimap colors keywords", lines.first().is_some_and(|b| b.iter().any(|&(_, _, color)| color != 255)));
        c.check("render with ruler and minimap", v.render().is_ok());
        let before = v.scroll_row;
        v.scroll_from_minimap(200.0);
        c.check("minimap scrolls the editor", v.scroll_row > before);
        let (vy, _) = v.minimap_region();
        c.check("box follows the scroll", vy > 0.0);
        v.set_caret(4, false);
        v.scroll_to_line(0);
        let x = v.ruler_caret_x();
        c.check("ruler caret column", (x as f64 - (v.origin_x() + 4.0 * crate::text::CELLS_PER_HALF as f64 * v.m().cell as f64)).abs() < 0.5);
        c.check("render after minimap scroll", v.render().is_ok());
        // The box's travel covers the whole scroll range.
        v.scroll_from_minimap(1.0e6);
        c.eq("minimap reaches the end", v.scroll_row, v.max_top_row());
        // "Scroll past end" lets the last line rise to the third row; without it the last line
        // stays at the bottom.
        let saved = v.display.scroll_past_end;
        v.display.scroll_past_end = true;
        c.eq("scroll past end: last line on the third row", v.max_top_row(), v.total_rows().saturating_sub(3));
        v.display.scroll_past_end = false;
        c.eq("no scroll past end: last line at the bottom", v.max_top_row(), v.total_rows().saturating_sub(v.visible_rows()));
        scroll_bar_checks(c, v);
        v.display.scroll_past_end = saved;
        v.display.ligatures = false;
        c.check("render without ligatures", v.render().is_ok());
        v.display.ligatures = true;
        c.check("render with ligatures", v.render().is_ok());
        // Colors of a line are cached between paints (the caret blinks).
        let line0 = b"fn main() { let x = 1; }".to_vec();
        let (a1, _) = v.tokens_for(&[(0, line0.as_slice())]);
        let (a2, _) = v.tokens_for(&[(0, line0.as_slice())]);
        c.check("tokens cached", std::rc::Rc::ptr_eq(&a1[0], &a2[0]));
        v.model.set_selections(vec![Selection::caret(0)]);
        v.insert_text("// ", EditKind::Other);
        let edited = text(v).lines().next().unwrap_or("").as_bytes().to_vec();
        let (a3, _) = v.tokens_for(&[(0, edited.as_slice())]);
        c.check("edit forgets cached tokens", !std::rc::Rc::ptr_eq(&a1[0], &a3[0]) && a3[0].iter().any(|t| t.token_type == TokenType::Comment));
        v.command(Command::Undo);
        // A short document highlighted to its end does not keep the timer going.
        set_text(v, "fn a() {}\n");
        while v.highlighting || v.highlighter.as_ref().is_some_and(|h| h.valid_lines() < 2) {
            v.schedule_highlight(1);
            v.highlight_tick();
        }
        let _ = v.minimap_lines();
        c.check("no highlighting left at the end", !v.highlighting);
        v.set_language(None);
    });
    crate::settings::update(|s| s.show_minimap = false);

    // The status bar's menus: language, indentation, encoding, BOM and line ending.
    use crate::statusbar::{self as sb, Item};
    if let Some(bar) = frame::statusbar_of(frame_hwnd) {
        view::with_view(view, |v| set_text(v, "abc\n"));
        frame::update_status(frame_hwnd);
        sb::render_now(bar);
        let items = sb::drawn_items(bar);
        c.check(
            "status bar items",
            [Item::Position, Item::Language, Item::Indent, Item::Encoding, Item::LineEnding].iter().all(|i| items.contains(i)),
        );
    }
    let rust = crate::commands::language_names().iter().position(|n| n == "Rust").unwrap_or(0) as u16;
    sb::choose(frame_hwnd, Item::Language, crate::commands::ID_LANG_BASE + 1 + rust);
    view::with_view(view, |v| c.eq("status: language", v.doc.language_name.clone(), Some("Rust".to_string())));
    sb::choose(frame_hwnd, Item::Indent, 10); // width 2, for Rust only
    view::with_view(view, |v| c.eq("status: tab width", v.tab_width, 2));
    c.check("status: tab width is the language's", with_settings(|s| s.tab_width_for(Some("Rust")) == 2 && s.tab_width == 4));
    let soft = view::with_view(view, |v| v.soft_tabs).unwrap_or(false);
    sb::choose(frame_hwnd, Item::Indent, 1);
    view::with_view(view, |v| c.eq("status: soft tabs", v.soft_tabs, !soft));
    sb::choose(frame_hwnd, Item::Language, crate::commands::ID_LANG_BASE);
    let lf = ALL_LINE_ENDINGS.iter().position(|&l| l == LineEnding::Lf).unwrap_or(0) as u16;
    sb::choose(frame_hwnd, Item::LineEnding, 200 + lf);
    view::with_view(view, |v| {
        c.eq("status: line ending", v.doc.line_ending, LineEnding::Lf);
        c.check("line ending change is unsaved", v.is_dirty());
    });
    let sjis = ALL_ENCODINGS.iter().position(|&e| e == TextEncoding::ShiftJis).unwrap_or(0) as u16;
    sb::choose(frame_hwnd, Item::Encoding, 100 + sjis);
    view::with_view(view, |v| c.eq("status: encoding", v.doc.encoding, TextEncoding::ShiftJis));
    let utf8 = ALL_ENCODINGS.iter().position(|&e| e == TextEncoding::Utf8).unwrap_or(0) as u16;
    sb::choose(frame_hwnd, Item::Encoding, 100 + utf8);
    sb::choose(frame_hwnd, Item::Encoding, 99);
    view::with_view(view, |v| c.check("status: BOM", v.doc.encoding == TextEncoding::Utf8 && v.doc.has_bom));
    sb::choose(frame_hwnd, Item::Encoding, 99);

    // Theme submenu: picking a theme changes the colors.
    let list = crate::commands::theme_list();
    if let Some(i) = list
        .iter()
        .position(|(n, dark)| !dark && n != &with_settings(|s| s.light_theme.clone()))
    {
        let name = list[i].0.clone();
        crate::settings::update(|s| s.light_theme = name.clone());
        c.eq(
            "light theme chosen",
            with_settings(|s| s.light_theme.clone()),
            name,
        );
    }
    c.eq(
        "syntax menu: plain",
        crate::commands::language_at(crate::commands::ID_LANG_BASE),
        Some(None),
    );
    c.check(
        "syntax menu: languages",
        crate::commands::language_at(crate::commands::ID_LANG_BASE + 1)
            .is_some_and(|l| l.is_some()),
    );
}

fn with_settings<R>(f: impl FnOnce(&AppSettings) -> R) -> R {
    f(&crate::settings::current())
}

/// Runs a command as the menu would (through the frame).
fn frame_command(frame_hwnd: HWND, cmd: Command) {
    unsafe {
        SendMessageW(
            frame_hwnd,
            WM_COMMAND,
            Some(WPARAM(cmd as usize)),
            Some(LPARAM(0)),
        );
    }
}

fn file_and_status_checks(frame_hwnd: HWND, view: HWND, c: &mut Checks) {
    let dir = std::env::temp_dir().join(format!("lw-selftest-4c-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);

    // 1. Round-trip save & reload across every encoding, line ending and BOM combination.
    let mut case_idx = 0usize;
    for &enc in &ALL_ENCODINGS {
        let sample = match enc {
            TextEncoding::Windows1252 => "Hello\nCafé résumé\nLine 3",
            _ => "Hello\n日本語テスト\n3行目",
        };
        let bom_choices: &[bool] = if enc.supports_bom() { &[false, true] } else { &[false] };
        for &le in &ALL_LINE_ENDINGS {
            for &bom in bom_choices {
                case_idx += 1;
                let path = dir.join(format!("rt_{case_idx}.txt"));
                let opts = SaveOptions::new(enc, bom, le);
                let expected = view::with_view(view, |v| {
                    v.command(Command::SelectAll);
                    v.insert_text(sample, EditKind::Other);
                    encode_to_vec(v.model.table(), &opts).0
                })
                .unwrap_or_default();

                let label = format!("{}/{}/bom={}", enc.display_name(), le.display_name(), bom);
                let saved = file::save_view_to_path(view, &path, opts);
                c.check(&format!("save {label}"), saved.is_ok());
                let disk = fs::read(&path).unwrap_or_default();
                c.eq(&format!("bytes match {label}"), disk, expected);
                c.check(&format!("clean after save {label}"), !view::is_dirty(view));

                let reloaded = file::load_view_sync(view, &path, Some(enc));
                c.check(&format!("reload {label}"), reloaded.is_ok());
                view::with_view(view, |v| {
                    c.eq(&format!("text match {label}"), text(v), sample.to_string());
                    c.eq(&format!("enc match {label}"), v.doc.encoding, enc);
                    c.eq(&format!("bom match {label}"), v.doc.has_bom, bom);
                    c.eq(&format!("eol match {label}"), v.doc.line_ending, le);
                    c.check(&format!("clean after reload {label}"), !v.is_dirty());
                });
            }
        }
    }

    // 2. Revert to saved restores original content and clears dirty state.
    let revert_path = dir.join("revert.txt");
    view::with_view(view, |v| {
        v.command(Command::SelectAll);
        v.insert_text("original\nline2", EditKind::Other);
    });
    let _ = file::save_view_to_path(
        view,
        &revert_path,
        SaveOptions::new(TextEncoding::Utf8, false, LineEnding::Crlf),
    );
    view::with_view(view, |v| {
        v.insert_text("edited", EditKind::Typing);
        c.check("dirty before revert", v.is_dirty());
    });
    c.check("revert succeeds", file::revert_view_sync(view).is_ok());
    view::with_view(view, |v| {
        c.eq("reverted text", text(v), "original\nline2".to_string());
        c.check("clean after revert", !v.is_dirty());
    });

    // 3. Unencodable character detection and refusal unless allow_lossy.
    let unenc_path = dir.join("unencodable.txt");
    view::with_view(view, |v| {
        v.command(Command::SelectAll);
        v.insert_text("日本語😀", EditKind::Other);
        let bad = DocumentState::unencodable_count(v.model.table(), TextEncoding::ShiftJis);
        c.eq("unencodable count for Shift_JIS", bad, 1);
        let msg = unencodable_warning_message(TextEncoding::ShiftJis, bad);
        c.check("unencodable warning message", msg.contains("Shift_JIS") && msg.contains('1'));
    });
    let strict = file::save_view_to_path(
        view,
        &unenc_path,
        SaveOptions::new(TextEncoding::ShiftJis, false, LineEnding::Crlf),
    );
    c.check(
        "strict save rejects unencodable",
        matches!(strict, Err(SaveError::Unencodable { count: 1, encoding: TextEncoding::ShiftJis })),
    );
    c.check("rejected save writes nothing", !unenc_path.exists());
    let mut lossy_opts = SaveOptions::new(TextEncoding::ShiftJis, false, LineEnding::Crlf);
    lossy_opts.allow_lossy = true;
    c.check("lossy save succeeds", file::save_view_to_path(view, &unenc_path, lossy_opts).is_ok());

    // 4. Load warnings: invalid byte sequences, mixed line endings, large file (> 64 MiB).
    let invalid_path = dir.join("invalid_utf8.txt");
    let _ = fs::write(&invalid_path, b"hello \xFF\xFE world\n");
    let warn_invalid = file::load_view_sync(view, &invalid_path, Some(TextEncoding::Utf8));
    c.check("load invalid utf-8 succeeds with warning", warn_invalid.as_ref().is_ok_and(|w| w.is_some()));
    view::with_view(view, |v| {
        c.check("invalid_sequences > 0", v.doc.invalid_sequences > 0);
        c.check(
            "load_warning is InvalidSequences",
            matches!(v.doc.load_warning(64), Some(LoadWarning::InvalidSequences { .. })),
        );
    });

    let mixed_path = dir.join("mixed_eol.txt");
    let _ = fs::write(&mixed_path, b"a\r\nb\nc\r\n");
    let warn_mixed = file::load_view_sync(view, &mixed_path, None);
    c.check("load mixed EOL succeeds with warning", warn_mixed.as_ref().is_ok_and(|w| w.is_some()));
    view::with_view(view, |v| {
        c.check("mixed_line_endings set", v.doc.mixed_line_endings);
        c.eq("majority line ending CRLF", v.doc.line_ending, LineEnding::Crlf);
        c.check(
            "load_warning is MixedLineEndings",
            matches!(v.doc.load_warning(64), Some(LoadWarning::MixedLineEndings { .. })),
        );
    });

    let mut wrap_settings = AppSettings::default_for(Platform::Windows);
    wrap_settings.wrap_lines = true;
    let mut large_doc = DocumentState::new(&wrap_settings);
    large_doc.file_size = (wrap_settings.large_file_threshold_mb << 20) + 1;
    c.check("large file disables initial wrap", !large_doc.initial_wrap_enabled(&wrap_settings));
    c.eq(
        "large file load warning",
        large_doc.load_warning(wrap_settings.large_file_threshold_mb),
        Some(LoadWarning::LargeFile),
    );

    // 5. Populated duplicate stays dirty until its first save; empty duplicate starts clean.
    if let Some((dup_table, dup_doc)) = view::snapshot_for_duplicate(view) {
        if let Ok(dup_frame) = frame::open_duplicated(dup_table, dup_doc) {
            if let Some(dup_view) = frame::view_of(dup_frame) {
                view::with_view(dup_view, |v| {
                    c.check("duplicate has no path", v.path.is_none());
                    c.check("populated duplicate is dirty until saved", v.is_dirty());
                    c.eq("duplicate text", text(v), "a\nb\nc\n".to_string());
                    c.eq("duplicate line ending", v.doc.line_ending, LineEnding::Crlf);
                    // Editing and undoing still keeps the populated duplicate dirty until saved.
                    v.insert_text("x", EditKind::Typing);
                    v.command(Command::Undo);
                    c.check("populated duplicate stays dirty after undo", v.is_dirty());
                });
                let dup_save_path = dir.join("dup_saved.txt");
                let dup_saved = file::save_view_to_path(
                    dup_view,
                    &dup_save_path,
                    SaveOptions::new(TextEncoding::Utf8, false, LineEnding::Crlf),
                );
                c.check("populated duplicate saves cleanly", dup_saved.is_ok());
                c.check("populated duplicate is clean after first save", !view::is_dirty(dup_view));
            }
            frame::force_close(dup_frame);
        } else {
            c.check("open_duplicated succeeds", false);
        }
    }
    if let Ok(empty_src_frame) = frame::open(None) {
        if let Some(empty_src_view) = frame::view_of(empty_src_frame) {
            if let Some((dup_table, dup_doc)) = view::snapshot_for_duplicate(empty_src_view) {
                if let Ok(dup_empty_frame) = frame::open_duplicated(dup_table, dup_doc) {
                    if let Some(dup_empty_view) = frame::view_of(dup_empty_frame) {
                        c.check("empty duplicate starts clean", !view::is_dirty(dup_empty_view));
                    }
                    frame::force_close(dup_empty_frame);
                }
            }
        }
        frame::force_close(empty_src_frame);
    }

    // 6. Status bar formatting and Direct2D rendering.
    if let Some((info, _loading)) = view::status_info(view) {
        c.eq("status bar position", info.position, "行 1, 桁 1".to_string());
        c.eq("status bar encoding", info.encoding, "UTF-8".to_string());
        c.eq("status bar mixed EOL", info.line_ending, "混在→CRLF".to_string());
    } else {
        c.check("status_info available", false);
    }
    if let Some(sb) = frame::statusbar_of(frame_hwnd) {
        c.check("statusbar render", statusbar::render_now(sb));
    } else {
        c.check("statusbar exists", false);
    }

    let _ = fs::remove_dir_all(&dir);
}

fn make_test_loaded(content: &str) -> LoadedDocument {
    LoadedDocument {
        table: PieceTable::from_string(content),
        encoding: TextEncoding::Utf8,
        has_bom: false,
        line_ending: LineEnding::Lf,
        mixed_line_endings: false,
        invalid_sequences: 0,
        file_size: content.len(),
        language_name: None,
    }
}

fn encode_raw_utf16_record(units: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + units.len() * 2);
    out.extend_from_slice(&((units.len() * 2) as u32).to_le_bytes());
    for &u in units {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// Checks for the 4c review fixes (items 1-5, 7-12).
fn file_review_fix_checks(_frame_hwnd: HWND, view: HWND, c: &mut Checks) {
    let dir = std::env::temp_dir().join(format!("lw-selftest-4cfix-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);

    // Item 1: Pending load path stays separate from committed path; Save and Save As are blocked.
    let protected_path = dir.join("protected.txt");
    let _ = fs::write(&protected_path, "do-not-overwrite");
    if let Ok(f1) = frame::open(None) {
        if let Some(v1) = frame::view_of(f1) {
            let began = view::begin_load(v1, protected_path.clone());
            c.check("item1: begin_load succeeds", began.is_some());
            c.check("item1: loading flag set", view::is_loading(v1));
            c.check("item1: committed path stays None while loading", view::path_of(v1).is_none());
            c.eq(
                "item1: pending path recorded separately",
                view::pending_load_path(v1),
                Some(protected_path.clone()),
            );
            c.check("item1: save_target blocked while loading", view::save_target(v1).is_none());
            c.check("item1: save() blocked while loading", !file::save(f1));
            c.check("item1: save_as() blocked while loading", !file::save_as(f1));
            let direct = file::save_view_to_path(
                v1,
                &protected_path,
                SaveOptions::new(TextEncoding::Utf8, false, LineEnding::Crlf),
            );
            c.check("item1: save_view_to_path blocked while loading", direct.is_err());
            c.eq(
                "item1: file on disk untouched",
                fs::read_to_string(&protected_path).unwrap_or_default(),
                "do-not-overwrite".to_string(),
            );
            view::cancel_load(v1);
            c.check("item1: cancel clears loading", !view::is_loading(v1));
            c.check("item1: cancel clears pending path", view::pending_load_path(v1).is_none());
            c.check("item1: committed path still None", view::path_of(v1).is_none());
        }
        frame::force_close(f1);
    } else {
        c.check("item1: open frame", false);
    }

    // Item 2: Edits made after a load request cause the completed load result to be discarded.
    let doc_a = dir.join("doc_a.txt");
    let doc_b = dir.join("doc_b.txt");
    let _ = fs::write(&doc_a, "initial");
    let _ = fs::write(&doc_b, "from-disk");
    if let Ok(f2) = frame::open(None) {
        if let Some(v2) = frame::view_of(f2) {
            c.check("item2: load doc_a", file::load_view_sync(v2, &doc_a, None).is_ok());
            if let Some((doc_id, req_id, base_state_id, _alive)) = view::begin_load(v2, doc_b.clone())
            {
                view::with_view(v2, |v| {
                    v.insert_text(" user-edit", EditKind::Typing);
                });
                let queued = file::enqueue_load_result_for_test(
                    doc_id,
                    req_id,
                    base_state_id,
                    doc_b.clone(),
                    Ok(make_test_loaded("from-disk")),
                );
                c.check("item2: enqueue load result", queued);
                pump_messages_once();
                view::with_view(v2, |v| {
                    c.eq("item2: user edit preserved", text(v), " user-editinitial".to_string());
                    c.check("item2: document remains dirty", v.is_dirty());
                    c.check("item2: loading cleared", !v.loading);
                    c.check("item2: pending path cleared", v.pending_load_path.is_none());
                });
                c.eq(
                    "item2: committed path kept as doc_a",
                    view::path_of(v2),
                    Some(file::resolve_absolute_path(&doc_a)),
                );
            } else {
                c.check("item2: begin_load", false);
            }
        }
        frame::force_close(f2);
    }

    // Item 3: Opening an already-open file (committed or pending load, via normalized path)
    // brings the existing window to front without creating a duplicate window.
    if let Ok(f3a) = frame::open(None) {
        if let Some(v3a) = frame::view_of(f3a) {
            c.check("item3: load doc_a", file::load_view_sync(v3a, &doc_a, None).is_ok());
            let frames_before = app::open_frames().len();
            let alt_case_a = PathBuf::from(
                doc_a.to_string_lossy().replace('\\', "/").to_uppercase(),
            );
            let reopened_a = file::open_path_in_app(None, alt_case_a);
            c.eq("item3: committed path reuses existing frame", reopened_a.ok(), Some(f3a));
            c.eq("item3: no extra frame for committed path", app::open_frames().len(), frames_before);
            c.check("save as: the window's own file is not elsewhere", !file::open_elsewhere(f3a, &doc_a));

            // Also test a window that is still loading doc_b (pending_load_path only).
            if let Ok(f3b) = frame::open(None) {
                if let Some(v3b) = frame::view_of(f3b) {
                    let _ = view::begin_load(v3b, doc_b.clone());
                    let frames_with_b = app::open_frames().len();
                    let verbatim_b =
                        PathBuf::from(format!(r"\\?\{}", file::resolve_absolute_path(&doc_b).display()));
                    let reopened_b = file::open_path_in_app(None, verbatim_b);
                    c.eq("item3: pending load reuses existing frame", reopened_b.ok(), Some(f3b));
                    c.eq(
                        "item3: no extra frame for pending load",
                        app::open_frames().len(),
                        frames_with_b,
                    );
                    c.check("save as: a file open in another window is refused", file::open_elsewhere(f3b, &doc_a));
                    c.check("save as: a file loading in another window is refused", file::open_elsewhere(f3a, &doc_b));
                    view::cancel_load(v3b);
                }
                frame::force_close(f3b);
            }
        }
        frame::force_close(f3a);
    }

    // Saving over a file changed on disk since it was read or written asks first.
    let stamped = dir.join("stamped.txt");
    let _ = fs::write(&stamped, "one");
    c.check("disk: load", file::load_view_sync(view, &stamped, None).is_ok());
    c.check("disk: unchanged after loading", !file::changed_on_disk(view, &stamped));
    let _ = fs::write(&stamped, "changed elsewhere");
    c.check("disk: changed elsewhere", file::changed_on_disk(view, &stamped));
    c.check(
        "disk: save",
        file::save_view_to_path(view, &stamped, SaveOptions::new(TextEncoding::Utf8, false, LineEnding::Lf)).is_ok(),
    );
    c.check("disk: unchanged after saving", !file::changed_on_disk(view, &stamped));
    let _ = fs::remove_file(&stamped);
    c.check("disk: a file that is gone is not changed", !file::changed_on_disk(view, &stamped));

    // Item 5: Revert uses the last confirmed on-disk encoding (and BOM), not autodetection.
    // "日本" in UTF-16LE without BOM is E5 65 2C 67 (no NULs -> autodetect misdetects as Shift_JIS).
    let utf16_nobom = dir.join("utf16le_nobom.txt");
    view::with_view(view, |v| {
        set_text(v, "日本");
    });
    let saved_u16 = file::save_view_to_path(
        view,
        &utf16_nobom,
        SaveOptions::new(TextEncoding::Utf16Le, false, LineEnding::Crlf),
    );
    c.check("item5: save UTF-16LE no-BOM", saved_u16.is_ok());
    c.eq("item5: raw UTF-16LE bytes", fs::read(&utf16_nobom).unwrap_or_default(), vec![0xE5, 0x65, 0x2C, 0x67]);
    view::with_view(view, |v| {
        v.insert_text("編集", EditKind::Typing);
        let _ = v.doc.set_encoding(TextEncoding::Utf8);
        let _ = v.doc.set_bom(true);
        c.eq("item5: disk_encoding stays UTF-16LE", v.doc.disk_encoding(), Some(TextEncoding::Utf16Le));
    });
    c.check("item5: revert UTF-16LE no-BOM succeeds", file::revert_view_sync(view).is_ok());
    view::with_view(view, |v| {
        c.eq("item5: reverted UTF-16LE text exact", text(v), "日本".to_string());
        c.eq("item5: reverted encoding UTF-16LE", v.doc.encoding, TextEncoding::Utf16Le);
        c.check("item5: reverted BOM false", !v.doc.has_bom);
        c.check("item5: clean after revert", !v.is_dirty());
    });

    // Also verify BOM restoration when BOM was toggled off before Revert.
    let utf8_bom = dir.join("utf8_bom.txt");
    view::with_view(view, |v| set_text(v, "hello bom"));
    let _ = file::save_view_to_path(
        view,
        &utf8_bom,
        SaveOptions::new(TextEncoding::Utf8, true, LineEnding::Lf),
    );
    view::with_view(view, |v| {
        let _ = v.doc.set_bom(false);
        c.check("item5: toggling BOM marks dirty", v.is_dirty());
    });
    c.check("item5: revert UTF-8 BOM succeeds", file::revert_view_sync(view).is_ok());
    view::with_view(view, |v| {
        c.eq("item5: reverted UTF-8 text", text(v), "hello bom".to_string());
        c.check("item5: reverted BOM restored", v.doc.has_bom);
        c.check("item5: clean after BOM revert", !v.is_dirty());
    });

    // Item 7: Single-instance mutex ownership (contention, release, and WAIT_ABANDONED takeover).
    let mutex_name_str = format!("Local\\LightWriteSelftestMutex-{}", std::process::id());
    let mutex_name_w = wide(&mutex_name_str);
    let first = file::try_acquire_named_mutex(PCWSTR(mutex_name_w.as_ptr()));
    let mut guard1 = match first {
        MutexAcquire::Acquired(g) => {
            c.check("item7: initial mutex acquired and owned", g.is_owned());
            Some(g)
        }
        MutexAcquire::HeldByOther(h) => {
            unsafe {
                let _ = CloseHandle(h);
            }
            c.check("item7: initial mutex acquired", false);
            None
        }
        MutexAcquire::Failed(_) => {
            c.check("item7: initial mutex acquired", false);
            None
        }
    };
    // Another thread must NOT steal ownership while guard1 holds the mutex.
    let name_for_t1 = mutex_name_str.clone();
    let contended = std::thread::spawn(move || {
        let w = wide(&name_for_t1);
        match file::try_acquire_named_mutex(PCWSTR(w.as_ptr())) {
            MutexAcquire::HeldByOther(h) => {
                unsafe {
                    let _ = CloseHandle(h);
                }
                true
            }
            _ => false,
        }
    })
    .join()
    .unwrap_or(false);
    c.check("item7: second thread sees mutex held by owner", contended);

    // Dropping guard1 releases ownership so another thread can acquire it cleanly.
    if let Some(ref mut g) = guard1 {
        g.release();
    }
    let name_for_t2 = mutex_name_str.clone();
    let acquired_after_release = std::thread::spawn(move || {
        let w = wide(&name_for_t2);
        match file::try_acquire_named_mutex(PCWSTR(w.as_ptr())) {
            MutexAcquire::Acquired(g) => g.is_owned(),
            MutexAcquire::HeldByOther(h) => {
                unsafe {
                    let _ = CloseHandle(h);
                }
                false
            }
            MutexAcquire::Failed(_) => false,
        }
    })
    .join()
    .unwrap_or(false);
    c.check("item7: mutex acquired after owner releases", acquired_after_release);

    // Abandoned mutex (owner thread exits without ReleaseMutex): next acquirer takes ownership.
    let abandon_name = format!("Local\\LightWriteSelftestAbandon-{}", std::process::id());
    let abandon_for_t = abandon_name.clone();
    let _ = std::thread::spawn(move || {
        let w = wide(&abandon_for_t);
        if let MutexAcquire::Acquired(g) = file::try_acquire_named_mutex(PCWSTR(w.as_ptr())) {
            std::mem::forget(g);
        }
    })
    .join();
    let abandon_w = wide(&abandon_name);
    let took_abandoned = match file::try_acquire_named_mutex(PCWSTR(abandon_w.as_ptr())) {
        MutexAcquire::Acquired(g) => g.is_owned(),
        MutexAcquire::HeldByOther(h) => {
            unsafe {
                let _ = CloseHandle(h);
            }
            false
        }
        MutexAcquire::Failed(_) => false,
    };
    c.check("item7: abandoned mutex ownership taken over", took_abandoned);

    // Item 8 (part 1): Process-lifetime HWND_MESSAGE exists & PostMessageW failure rolls back queue.
    let msg_hwnd = file::message_window();
    c.check("item8: message-only window created", !msg_hwnd.is_invalid());
    if let Ok(dummy_frame) = frame::open(None) {
        frame::force_close(dummy_frame); // dummy_frame is now a destroyed (invalid) HWND.
        let valid_payload = file::encode_paths_payload(std::slice::from_ref(&doc_a)).unwrap_or_default();
        let cds = COPYDATASTRUCT {
            dwData: COPYDATA_OPEN_FILES,
            cbData: valid_payload.len() as u32,
            lpData: valid_payload.as_ptr() as *mut c_void,
        };
        let accepted = file::receive_copydata(dummy_frame, LPARAM(&cds as *const _ as isize));
        c.check("item8: PostMessageW failure rejects copydata", !accepted);
        c.check("item8: PostMessageW failure rolls back queue", !file::has_pending_open_requests());
    }

    // Item 9: Verbatim `\\?\` preservation, display-only stripping, lossless Recent, and strict
    // WM_COPYDATA payload validation.
    c.eq(
        "item9: display strips verbatim drive prefix",
        file::display_path(Path::new(r"\\?\C:\dir\file.txt")),
        r"C:\dir\file.txt".to_string(),
    );
    c.eq(
        "item9: display formats verbatim UNC",
        file::display_path(Path::new(r"\\?\UNC\server\share\file.txt")),
        r"\\server\share\file.txt".to_string(),
    );
    let vol_path = PathBuf::from(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\dir\file.txt");
    c.eq(
        "item9: display preserves verbatim Volume GUID path",
        file::display_path(&vol_path),
        vol_path.to_string_lossy().into_owned(),
    );
    let verbatim_drive = PathBuf::from(r"\\?\C:\dir\long_path.txt");
    let unpaired_units: Vec<u16> = [b'C' as u16, b':' as u16, b'\\' as u16, 0xD800, b'.' as u16, b't' as u16].to_vec();
    let unpaired_path = PathBuf::from(OsString::from_wide(&unpaired_units));

    // Lossless Recent persistence round-trip (inside selftest's temporary %APPDATA%).
    file::clear_recent();
    file::record_recent(&verbatim_drive);
    file::record_recent(&vol_path);
    file::record_recent(&unpaired_path);
    file::init_recent();
    let stored_recent = file::recent_paths();
    c.eq("item9: recent count after reload", stored_recent.len(), 3);
    if stored_recent.len() == 3 {
        let got_unpaired: Vec<u16> = stored_recent[0].as_os_str().encode_wide().collect();
        c.eq("item9: recent preserves unpaired UTF-16", got_unpaired, unpaired_units.clone());
        c.eq("item9: recent preserves Volume GUID verbatim path", stored_recent[1].clone(), vol_path.clone());
        c.eq("item9: recent preserves verbatim drive prefix", stored_recent[2].clone(), verbatim_drive.clone());
    }
    let display_recent = file::recent_display_entries();
    if display_recent.len() == 3 {
        c.eq("item9: recent menu keeps Volume GUID", display_recent[1].clone(), vol_path.to_string_lossy().into_owned());
        c.eq("item9: recent menu strips verbatim drive only", display_recent[2].clone(), r"C:\dir\long_path.txt".to_string());
    }
    file::clear_recent();

    // WM_COPYDATA payload round-trip and malformed input rejection.
    let roundtrip_inputs = vec![verbatim_drive.clone(), vol_path.clone(), unpaired_path.clone()];
    let encoded = file::encode_paths_payload(&roundtrip_inputs);
    c.check("item9: encode lossless payload", encoded.is_some());
    if let Some(buf) = encoded {
        let decoded = file::decode_paths_payload(buf.len() as u32, buf.as_ptr() as *const c_void);
        c.check("item9: decode lossless payload", decoded.is_some());
        if let Some(got) = decoded {
            c.eq("item9: decoded count", got.len(), 3);
            if got.len() == 3 {
                c.eq("item9: copydata preserves verbatim drive", got[0].clone(), verbatim_drive.clone());
                c.eq("item9: copydata preserves Volume GUID", got[1].clone(), vol_path.clone());
                let got_u: Vec<u16> = got[2].as_os_str().encode_wide().collect();
                c.eq("item9: copydata preserves unpaired UTF-16", got_u, unpaired_units.clone());
            }
        }
    }
    c.eq("item9: empty copydata valid", file::decode_paths_payload(0, std::ptr::null()), Some(Vec::new()));
    c.check("item9: reject nonzero len with null buffer", file::decode_paths_payload(8, std::ptr::null()).is_none());
    let odd_buf = [1u8, 2, 3];
    c.check(
        "item9: reject odd byte length",
        file::decode_paths_payload(odd_buf.len() as u32, odd_buf.as_ptr() as *const c_void).is_none(),
    );
    let rel_buf = encode_raw_utf16_record(&units("notes.txt"));
    c.check(
        "item9: reject relative path",
        file::decode_paths_payload(rel_buf.len() as u32, rel_buf.as_ptr() as *const c_void).is_none(),
    );
    let rooted_rel_buf = encode_raw_utf16_record(&units(r"\notes.txt"));
    c.check(
        "item9: reject drive-relative rooted path",
        file::decode_paths_payload(rooted_rel_buf.len() as u32, rooted_rel_buf.as_ptr() as *const c_void).is_none(),
    );
    let drive_rel_buf = encode_raw_utf16_record(&units("C:notes.txt"));
    c.check(
        "item9: reject drive-relative path",
        file::decode_paths_payload(drive_rel_buf.len() as u32, drive_rel_buf.as_ptr() as *const c_void).is_none(),
    );
    let nul_units = [b'C' as u16, b':' as u16, b'\\' as u16, b'a' as u16, 0, b'b' as u16];
    let nul_buf = encode_raw_utf16_record(&nul_units);
    c.check(
        "item9: reject interior NUL in path",
        file::decode_paths_payload(nul_buf.len() as u32, nul_buf.as_ptr() as *const c_void).is_none(),
    );
    // Also verify message_wndproc returns 0 for malformed WM_COPYDATA.
    let bad_cds = COPYDATASTRUCT {
        dwData: COPYDATA_OPEN_FILES,
        cbData: rel_buf.len() as u32,
        lpData: rel_buf.as_ptr() as *mut c_void,
    };
    let bad_res = unsafe {
        SendMessageW(
            msg_hwnd,
            WM_COPYDATA,
            Some(WPARAM(0)),
            Some(LPARAM(&bad_cds as *const _ as isize)),
        )
    };
    c.eq("item9: HWND_MESSAGE rejects malformed WM_COPYDATA", bad_res.0, 0);

    // Item 10: CLI relative paths are resolved against the process working directory.
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from(r"C:\"));
    let resolved = file::resolve_cli_paths([
        "notes.txt",
        r"sub\file.rs",
        r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\dir\v.txt",
    ]);
    c.eq("item10: resolved CLI count", resolved.len(), 3);
    if resolved.len() == 3 {
        c.check("item10: relative arg becomes absolute", resolved[0].is_absolute());
        c.eq("item10: relative arg matches cwd", resolved[0].clone(), cwd.join("notes.txt"));
        c.eq("item10: nested relative arg matches cwd", resolved[1].clone(), cwd.join("sub").join("file.rs"));
        c.eq(
            "item10: verbatim CLI path kept intact",
            resolved[2].clone(),
            PathBuf::from(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\dir\v.txt"),
        );
    }

    // Item 11: Failed reload preserves committed path and metadata even for a saved empty file.
    let empty_saved = dir.join("empty_saved.txt");
    view::with_view(view, |v| set_text(v, ""));
    let saved_empty = file::save_view_to_path(
        view,
        &empty_saved,
        SaveOptions::new(TextEncoding::Utf8, true, LineEnding::Lf),
    );
    c.check("item11: save empty file", saved_empty.is_ok());
    let abs_empty = file::resolve_absolute_path(&empty_saved);
    let _ = fs::remove_file(&empty_saved);
    if let Some((doc_id, req_id, base_state_id, _alive)) = view::begin_load(view, abs_empty.clone()) {
        let _ = file::enqueue_load_result_for_test(
            doc_id,
            req_id,
            base_state_id,
            abs_empty.clone(),
            Err("simulated disconnect".to_string()),
        );
        pump_messages_once();
        c.check("item11: loading cleared after failed reload", !view::is_loading(view));
        c.check("item11: pending path cleared", view::pending_load_path(view).is_none());
        c.eq("item11: committed path preserved on empty doc", view::path_of(view), Some(abs_empty));
        view::with_view(view, |v| {
            c.check("item11: BOM metadata preserved", v.doc.has_bom);
            c.eq("item11: line ending preserved", v.doc.line_ending, LineEnding::Lf);
            c.check("item11: empty doc remains clean", !v.is_dirty());
        });
    } else {
        c.check("item11: begin_load", false);
    }

    // Item 12: Closing a loading window still drains its load buffer immediately via HWND_MESSAGE.
    if let Ok(f_close) = frame::open(None) {
        if let Some(v_close) = frame::view_of(f_close) {
            if let Some((doc_id, req_id, base_state_id, _alive)) =
                view::begin_load(v_close, doc_a.clone())
            {
                frame::force_close(f_close);
                // Simulate a worker that passed `alive` right before the frame closed.
                let queued = file::enqueue_load_result_for_test(
                    doc_id,
                    req_id,
                    base_state_id,
                    doc_a.clone(),
                    Ok(make_test_loaded("large-buffer-payload")),
                );
                c.check("item12: late load result posted to HWND_MESSAGE", queued);
                c.check("item12: result queued before pump", file::queued_load_results() >= 1);
                pump_messages_once();
                c.eq("item12: HWND_MESSAGE drained closed window buffer", file::queued_load_results(), 0);
            } else {
                frame::force_close(f_close);
                c.check("item12: begin_load", false);
            }
        } else {
            frame::force_close(f_close);
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

fn workspace_checks(c: &mut Checks) {
    use crate::workspace;
    let dir = settings::app_data_dir().unwrap();
    let path = dir.join("workspace-test.log");
    let original = "first\n東京\nlast\n";
    fs::create_dir_all(&dir).unwrap();
    fs::write(&path, original).unwrap();
    let hwnd = frame::open(None).unwrap();
    let view = frame::view_of(hwnd).unwrap();
    c.check("workspace: load", file::load_view_sync(view, &path, None).is_ok());
    view::with_view(view, |v| v.set_selections(vec![Selection::new(6, 12)]));
    frame::command(hwnd, Command::ToggleBookmark);
    frame::command(hwnd, Command::MarkBlue);
    view::with_view(view, |v| {
        c.check("workspace: selection byte count", v.status_bar_info().selection.contains("6 B"));
        c.check("workspace: bookmark", v.extra.bookmarks.contains(&1));
        c.check("workspace: marker", v.extra.markers.iter().any(|(term, _)| term == "東京"));
        c.check("workspace: render marker", v.render().is_ok());
        v.set_caret(0, false);
    });
    frame::command(hwnd, Command::NextBookmark);
    c.eq("workspace: next bookmark", view::with_view(view, |v| v.head()), Some(6));

    frame::command(hwnd, Command::Split);
    let reference = frame::reference_of(hwnd);
    c.check("workspace: split", reference.is_some_and(view::is_read_only));
    view::with_view(view, |v| {
        v.set_caret(0, false);
        v.insert_text("new\n", EditKind::Other);
        c.check("workspace: bookmark follows edit", v.extra.bookmarks.contains(&2));
    });
    if let Some(other) = reference {
        view::with_view(other, |v| {
            v.insert_text("not accepted", EditKind::Other);
            c.eq("workspace: split mirrors text", text(v), format!("new\n{original}"));
        });
    }
    frame::command(hwnd, Command::Split);
    c.check("workspace: unsplit", frame::reference_of(hwnd).is_none());
    frame::command(hwnd, Command::Undo);
    frame::command(hwnd, Command::ReadOnly);
    c.check("workspace: read only", view::is_read_only(view));
    view::with_view(view, |v| {
        v.insert_text("ignored", EditKind::Other);
        v.composition(Some(units("追加")), CompUpdate::End);
        c.check("workspace: drop blocked", !v.insert_drop("blocked", 15, 10));
        c.eq("workspace: read only unchanged", text(v), original.to_owned());
    });

    let query = "東(.)";
    let opt = SearchOptions { regex: true, ..Default::default() };
    findbar::set_shared_state(query, "$1", opt, false);
    findbar::remember();
    findbar::set_shared_state("other", "", SearchOptions::default(), false);
    c.check("workspace: recall history", findbar::choose_history(hwnd, 1500));
    c.eq("workspace: history query", findbar::shared_query(), query.to_string());
    c.check("workspace: history replace and flags", findbar::shared_state().replacement == "$1" && findbar::shared_state().options.regex);
    c.check("workspace: replace disabled", !findbar::replace_all_for_frame(hwnd));
    findbar::hide_for_frame(hwnd);
    frame::command(hwnd, Command::ReadOnly);
    for (cmd, expected) in [
        (Command::Extract, "京\n"),
        (Command::FilterNumbered, "2\t東京\n"),
        (Command::Exclude, "first\nlast\n"),
    ] {
        let before = app::open_frames();
        frame::command(hwnd, cmd);
        let deadline = Instant::now() + Duration::from_secs(5);
        while before.len() == app::open_frames().len() && Instant::now() < deadline {
            workspace::finish_processing(hwnd, view);
            pump_messages_once();
            std::thread::sleep(Duration::from_millis(5));
        }
        let new: Vec<_> = app::open_frames().into_iter().filter(|f| !before.contains(f)).collect();
        c.eq("workspace: extraction opens new document", new.len(), 1);
        for f in new {
            if let Some(v) = frame::view_of(f) {
                c.eq("workspace: extracted text", view::with_view(v, |v| text(v)), Some(expected.into()));
                c.check("workspace: results are unsaved", view::is_dirty(v) && view::path_of(v).is_none());
            }
            close(f);
        }
    }
    c.eq("workspace: source preserved", view::with_view(view, |v| text(v)), Some(original.into()));
    frame::command(hwnd, Command::Follow);
    c.check("workspace: follow is read-only", view::is_read_only(view));
    let first = format!("{original}new log line\n");
    let poll_for = |want: &str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            workspace::poll(hwnd);
            if view::with_view(view, |v| text(v) == want) == Some(true) { return true; }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    };
    fs::write(&path, &first).unwrap();
    c.check("workspace: follow changed log", poll_for(&first));
    c.eq("workspace: caret at end", view::with_view(view, |v| v.head()), Some(first.len()));
    frame::command(hwnd, Command::PauseFollow);
    let second = format!("{first}additional log line\n");
    fs::write(&path, &second).unwrap();
    c.check("workspace: tail updates during pause", poll_for(&second));
    c.eq("workspace: caret paused", view::with_view(view, |v| v.head()), Some(first.len()));
    c.eq("workspace: unread lines", view::with_view(view, |v| v.extra.unread), Some(1));
    frame::command(hwnd, Command::PauseFollow);
    c.eq("workspace: follow resumed", view::with_view(view, |v| v.head()), Some(second.len()));
    fs::write(&path, "replaced log\n").unwrap();
    c.check("workspace: follow truncated log", poll_for("replaced log\n"));
    frame::command(hwnd, Command::Follow);
    c.check("workspace: follow off", !view::is_read_only(view));
    let _ = wait_view_loaded(view, Duration::from_secs(5));
    view::with_view(view, |v| v.set_caret(3, false));
    workspace::remember_closed(hwnd);
    close(hwnd);
    c.check("workspace: remembered closed file", workspace::can_reopen());
    let old = app::open_frames();
    if let Some(owner) = old.first() {
        frame::command(*owner, Command::ReopenClosed);
    }
    let restored = app::open_frames().into_iter().find(|f| !old.contains(f));
    c.check("workspace: closed file reopened", restored.is_some());
    if let Some(f) = restored {
        if let Some(v) = frame::view_of(f) {
            c.check("workspace: reopened loaded", wait_view_loaded(v, Duration::from_secs(5)));
            c.eq("workspace: reopened caret", view::with_view(v, |v| v.head()), Some(3));
            view::with_view(v, |v| v.insert_text("編集", EditKind::Other));
            fs::write(&path, "changed externally\n").unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while view::with_view(v, |v| v.extra.external) != Some(true) && Instant::now() < deadline {
                workspace::poll(f);
                std::thread::sleep(Duration::from_millis(10));
            }
            c.check("workspace: external changes detected", view::with_view(v, |v| v.extra.external) == Some(true));
            c.eq("workspace: local edits preserved", view::with_view(v, |v| text(v)), Some("rep編集laced log\n".into()));
            frame::command(f, Command::Undo);
            if !view::is_dirty(v) {
                view::with_view(v, |v| v.set_caret(3, false));
                frame::command(f, Command::Revert);
                c.check("workspace: reloaded", wait_view_loaded(v, Duration::from_secs(5)));
                c.eq("workspace: reload keeps caret", view::with_view(v, |v| v.head()), Some(3));
                c.eq("workspace: reload takes new data", view::with_view(v, |v| text(v)), Some("changed externally\n".into()));
            }
        }
        close(f);
    }
    let session_path = dir.join("session.json");
    let draft = lightwrite_editor::session::SessionDocument {
        path: Some(path.clone()),
        caret: 3,
        first_row: 0,
        encoding: TextEncoding::Utf8.display_name().to_owned(),
        line_ending: LineEnding::Crlf.display_name().to_owned(),
        bom: true,
        draft: Some("未保存の作業\n".into()),
    };
    lightwrite_editor::session::save(&session_path, &[draft]).unwrap();
    let before = app::open_frames();
    frame::command(before[0], Command::RestoreSession);
    let restored = app::open_frames().into_iter().find(|f| !before.contains(f));
    c.check("workspace: restored draft", restored.is_some());
    if let Some(f) = restored {
        if let Some(v) = frame::view_of(f) {
            c.check("workspace: draft cannot overwrite original", view::is_dirty(v) && view::path_of(v).is_none());
            view::with_view(v, |v| {
                c.eq("workspace: draft text", text(v), "未保存の作業\n".into());
                c.eq("workspace: draft position", v.head(), 3);
                c.check("workspace: draft metadata", v.doc.has_bom && v.doc.line_ending == LineEnding::Crlf);
            });
        }
        close(f);
    }
    let _ = fs::remove_file(&session_path);
    let _ = fs::remove_file(&path);
}

/// Item 8 (part 2): A `WM_COPYDATA` open request accepted right before the last window closes
/// must NOT be lost — closing the last window defers quit and processes the request instead.
fn last_window_copydata_check(last_frame: HWND, c: &mut Checks) -> Option<HWND> {
    let dir = std::env::temp_dir().join(format!("lw-selftest-4c-lastwin-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);
    let target_file = file::resolve_absolute_path(&dir.join("copydata_after_close.txt"));
    let _ = fs::write(&target_file, "opened-after-last-close");

    let msg_hwnd = file::message_window();
    let payload = file::encode_paths_payload(std::slice::from_ref(&target_file)).unwrap_or_default();
    let cds = COPYDATASTRUCT {
        dwData: COPYDATA_OPEN_FILES,
        cbData: payload.len() as u32,
        lpData: payload.as_ptr() as *mut c_void,
    };
    let ack = unsafe {
        SendMessageW(
            msg_hwnd,
            WM_COPYDATA,
            Some(WPARAM(0)),
            Some(LPARAM(&cds as *const _ as isize)),
        )
    };
    c.eq("item8: WM_COPYDATA acknowledged on HWND_MESSAGE", ack.0, 1);
    c.check("item8: open request queued", file::has_pending_open_requests());

    // Close the last open window BEFORE pumping `WM_APP_OPEN_PATHS`.
    frame::force_close(last_frame);
    c.check("item8: all previous frames closed", app::open_frames().is_empty());
    c.check("item8: shutdown deferred while open request pending", !app::is_shutting_down());

    // Pump messages so `HWND_MESSAGE` processes `WM_APP_OPEN_PATHS` and opens the new frame.
    pump_messages_once();
    let new_frames = app::open_frames();
    c.eq("item8: new frame opened for queued copydata", new_frames.len(), 1);
    let opened = new_frames.first().copied();
    if let Some(nf) = opened {
        if let Some(nv) = frame::view_of(nf) {
            c.check("item8: queued copydata file finishes loading", wait_view_loaded(nv, Duration::from_secs(10)));
            c.eq("item8: queued copydata file path matches", view::path_of(nv), Some(target_file.clone()));
            view::with_view(nv, |v| {
                c.eq("item8: queued copydata file text matches", text(v), "opened-after-last-close".to_string());
            });
        }
    }

    let _ = fs::remove_dir_all(&dir);
    opened
}

fn pump_messages_once() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn wait_findbar_done(fb_hwnd: HWND, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while findbar::is_busy(fb_hwnd) && Instant::now() < deadline {
        pump_messages_once();
        findbar::drain_events(fb_hwnd);
        if findbar::is_busy(fb_hwnd) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    findbar::drain_events(fb_hwnd);
    !findbar::is_busy(fb_hwnd)
}

fn findbar_checks(frame_hwnd: HWND, view: HWND, c: &mut Checks) {
    let Some(fb) = frame::findbar_of(frame_hwnd) else {
        c.check("findbar exists on frame", false);
        return;
    };

    // 1. Visibility, replace mode expansion, layout height, and hiding.
    c.check("findbar hidden initially", !findbar::is_visible(fb));
    c.eq("hidden findbar height is 0", findbar::height_px(fb), 0);

    view::with_view(view, |v| {
        set_text(v, "Foo foo foobar FOO\nfoo\n");
        v.set_caret(0, false);
    });
    findbar::set_shared_state("", "", SearchOptions::default(), false);
    findbar::show_for_frame(frame_hwnd, false);
    c.check("findbar visible after show(false)", findbar::is_visible(fb));
    c.check("replace row hidden in find mode", !findbar::shows_replace(fb));
    let find_h = findbar::height_px(fb);
    c.check("findbar height > 0 when visible", find_h > 0);
    findbar::show_for_frame(frame_hwnd, true);
    c.check("replace row visible after show(true)", findbar::shows_replace(fb));
    let replace_h = findbar::height_px(fb);
    c.check("replace bar taller than find bar", replace_h > find_h);

    // 2. Literal search (case-insensitive), count, next/prev, and wrap-around.
    findbar::set_shared_state("foo", "", SearchOptions::default(), false);
    findbar::sync_from_shared_and_recompute(fb, false);
    c.check("find_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    c.eq("case-insensitive count", findbar::status_text(fb), "5 件".to_string());
    view::with_view(view, |v| {
        c.eq("find_matches collected", v.find_matches.len(), 5);
        c.check("render with find highlights", v.render().is_ok());
    });

    c.check("find next 1", findbar::find_next_for_frame(frame_hwnd, false));
    view::with_view(view, |v| c.eq("match 1 range", sel(v), vec![(0, 3)]));
    c.eq("count after match 1", findbar::status_text(fb), "1 / 5".to_string());

    c.check("find next 2", findbar::find_next_for_frame(frame_hwnd, false));
    view::with_view(view, |v| c.eq("match 2 range", sel(v), vec![(4, 7)]));
    c.eq("count after match 2", findbar::status_text(fb), "2 / 5".to_string());

    c.check("find next 3", findbar::find_next_for_frame(frame_hwnd, false));
    view::with_view(view, |v| c.eq("match 3 range", sel(v), vec![(8, 11)]));
    c.check("find next 4", findbar::find_next_for_frame(frame_hwnd, false));
    view::with_view(view, |v| c.eq("match 4 range", sel(v), vec![(15, 18)]));
    c.check("find next 5", findbar::find_next_for_frame(frame_hwnd, false));
    view::with_view(view, |v| c.eq("match 5 range", sel(v), vec![(19, 22)]));
    c.eq("count after match 5", findbar::status_text(fb), "5 / 5".to_string());

    // Forward wrap-around back to first match.
    c.check("find next wraps around", findbar::find_next_for_frame(frame_hwnd, false));
    view::with_view(view, |v| c.eq("wrapped forward range", sel(v), vec![(0, 3)]));
    c.eq("count after forward wrap", findbar::status_text(fb), "1 / 5".to_string());

    // Backward wrap-around to last match, then step back to 4th.
    c.check("find prev wraps around", findbar::find_next_for_frame(frame_hwnd, true));
    view::with_view(view, |v| c.eq("wrapped backward range", sel(v), vec![(19, 22)]));
    c.eq("count after backward wrap", findbar::status_text(fb), "5 / 5".to_string());
    c.check("find prev to 4th", findbar::find_next_for_frame(frame_hwnd, true));
    view::with_view(view, |v| c.eq("prev 4th range", sel(v), vec![(15, 18)]));
    c.eq("count after prev 4th", findbar::status_text(fb), "4 / 5".to_string());

    // 3. Case-sensitive and whole-word options.
    let opts_case = SearchOptions { regex: false, case_sensitive: true, whole_word: false };
    findbar::set_shared_state("foo", "", opts_case, false);
    findbar::sync_from_shared_and_recompute(fb, false);
    c.check("case-sensitive find_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    c.eq("case-sensitive count", findbar::status_text(fb), "3 件".to_string());

    let opts_word = SearchOptions { regex: false, case_sensitive: false, whole_word: true };
    findbar::set_shared_state("foo", "", opts_word, false);
    findbar::sync_from_shared_and_recompute(fb, false);
    c.check("whole-word find_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    // Selection is still on "FOO" (15..18), which is match 3 of the 4 whole-word matches.
    c.eq("whole-word count (skips foobar)", findbar::status_text(fb), "3 / 4".to_string());
    view::with_view(view, |v| c.eq("whole-word matches count", v.find_matches.len(), 4));

    let opts_both = SearchOptions { regex: false, case_sensitive: true, whole_word: true };
    findbar::set_shared_state("foo", "", opts_both, false);
    findbar::sync_from_shared_and_recompute(fb, false);
    c.check("case+word find_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    c.eq("case+word count", findbar::status_text(fb), "2 件".to_string());

    // 4. Not found status.
    findbar::set_shared_state("no_such_token", "", SearchOptions::default(), false);
    findbar::sync_from_shared_and_recompute(fb, false);
    c.check("not-found find_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    c.eq("not-found status", findbar::status_text(fb), "見つかりません".to_string());
    c.check("find_next returns false when not found", !findbar::find_next_for_frame(frame_hwnd, false));

    // 5. Regex error display.
    let opts_regex = SearchOptions { regex: true, case_sensitive: false, whole_word: false };
    findbar::set_shared_state("[unclosed", "", opts_regex, false);
    findbar::sync_from_shared_and_recompute(fb, false);
    c.check("regex error flagged", findbar::status_is_error(fb));
    c.check("regex error starts with warning", findbar::status_text(fb).starts_with("⚠︎ "));
    view::with_view(view, |v| c.check("regex error clears highlights", v.find_matches.is_empty()));

    // 6. Single replace and undo.
    view::with_view(view, |v| {
        set_text(v, "cat dog cat");
        v.set_caret(0, false);
    });
    findbar::set_shared_state("cat", "fox", SearchOptions::default(), false);
    findbar::sync_from_shared_and_recompute(fb, false);
    c.check("cat find_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    c.check("select first cat", findbar::find_next_for_frame(frame_hwnd, false));
    c.check("replace one cat", findbar::replace_one_for_frame(frame_hwnd));
    view::with_view(view, |v| {
        c.eq("text after replace one", text(v), "fox dog cat".to_string());
        c.eq("replace one advances to next match", sel(v), vec![(8, 11)]);
        v.command(Command::Undo);
        c.eq("undo replace one", text(v), "cat dog cat".to_string());
    });

    // 7. Replace All with regex backreferences (numbered + named) and single-step undo.
    view::with_view(view, |v| {
        set_text(v, "2024-01-15 foo 2025-12-31 foo");
        v.set_caret(0, false);
    });
    findbar::set_shared_state(r"(?<y>\d{4})-(\d{2})-(\d{2})", "$3/$2/${y}", opts_regex, false);
    c.check("start regex replace_all", findbar::replace_all_for_frame(frame_hwnd));
    c.check("regex replace_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    c.eq("regex replace_all status", findbar::status_text(fb), "2 件置換しました".to_string());
    view::with_view(view, |v| {
        c.eq("regex replace_all text", text(v), "15/01/2024 foo 31/12/2025 foo".to_string());
        v.command(Command::Undo);
        c.eq("undo regex replace_all in one step", text(v), "2024-01-15 foo 2025-12-31 foo".to_string());
    });

    // 8. Escape sequences in regex replacement template (\t, \n, \$, \\).
    view::with_view(view, |v| {
        set_text(v, "a,b");
        v.set_caret(0, false);
    });
    findbar::set_shared_state(",", r"\t\n\$\\", opts_regex, false);
    c.check("start escape replace_all", findbar::replace_all_for_frame(frame_hwnd));
    c.check("escape replace_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    view::with_view(view, |v| {
        c.eq("escape replace_all text", text(v), "a\t\n$\\b".to_string());
    });

    // 9. Replace All within selection only.
    view::with_view(view, |v| {
        set_text(v, "aaa bbb aaa bbb aaa");
        v.model.set_selections(vec![Selection::new(4, 15)]);
    });
    findbar::set_shared_state("aaa", "XXX", SearchOptions::default(), true);
    c.check("start in-selection replace_all", findbar::replace_all_for_frame(frame_hwnd));
    c.check("in-selection replace_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    c.eq("in-selection replace_all status", findbar::status_text(fb), "1 件置換しました".to_string());
    view::with_view(view, |v| {
        c.eq("in-selection replace_all text", text(v), "aaa bbb XXX bbb aaa".to_string());
        v.command(Command::Undo);
        c.eq("undo in-selection replace_all", text(v), "aaa bbb aaa bbb aaa".to_string());
    });

    // 10. Use Selection for Find (Ctrl+E), including regex escaping.
    view::with_view(view, |v| {
        set_text(v, "a+b(1) tail");
        v.model.set_selections(vec![Selection::new(0, 6)]);
    });
    findbar::set_shared_state("", "", opts_regex, false);
    findbar::use_selection_for_frame(frame_hwnd);
    c.eq("use_selection escapes regex", findbar::shared_state().query, r"a\+b\(1\)".to_string());
    findbar::set_shared_state("", "", SearchOptions::default(), false);
    findbar::use_selection_for_frame(frame_hwnd);
    c.eq("use_selection literal", findbar::shared_state().query, "a+b(1)".to_string());

    // 11. Scrolling to an off-screen match.
    view::with_view(view, |v| {
        let mut doc = "line\n".repeat(180);
        doc.push_str("NEEDLE_HERE\n");
        doc.push_str(&"line\n".repeat(20));
        set_text(v, &doc);
        v.set_caret(0, false);
        v.scroll_row = 0;
        v.scroll_sub = 0.0;
    });
    findbar::set_shared_state("NEEDLE_HERE", "", SearchOptions::default(), false);
    findbar::sync_from_shared_and_recompute(fb, false);
    c.check("scroll find_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    c.check("find off-screen match", findbar::find_next_for_frame(frame_hwnd, false));
    view::with_view(view, |v| {
        c.check("scrolled down to off-screen match", v.scroll_row > 50);
        c.eq("selected off-screen match", v.selected_text(), "NEEDLE_HERE".to_string());
    });

    // 12. SharedFindState across two open windows.
    if let Ok(frame2) = frame::open(None) {
        if let (Some(view2), Some(fb2)) = (frame::view_of(frame2), frame::findbar_of(frame2)) {
            view::with_view(view2, |v| {
                set_text(v, "hello shared world");
                v.set_caret(0, false);
            });
            findbar::set_find_edit_text(fb, "shared");
            c.eq("edit box updates shared query", findbar::shared_state().query, "shared".to_string());
            findbar::show_for_frame(frame2, false);
            c.eq("second window syncs shared query", findbar::edit_texts(fb2).0, "shared".to_string());
            c.check("second window find_next uses shared query", findbar::find_next_for_frame(frame2, false));
            view::with_view(view2, |v| {
                c.eq("second window selected shared match", sel(v), vec![(6, 12)]);
            });
            let _ = wait_findbar_done(fb2, Duration::from_secs(5));
        } else {
            c.check("second window has view and findbar", false);
        }
        frame::force_close(frame2);
    } else {
        c.check("open second frame for shared find check", false);
    }

    // Hide bar and confirm highlights are cleared and height returns to 0.
    findbar::hide_for_frame(frame_hwnd);
    c.check("findbar hidden after hide", !findbar::is_visible(fb));
    c.eq("findbar height 0 after hide", findbar::height_px(fb), 0);
    view::with_view(view, |v| c.check("hide clears find_matches", v.find_matches.is_empty()));

    // 13. Go To Line (line, line:column with multibyte UTF-16 column, out-of-range, and dialog).
    view::with_view(view, |v| {
        // Line 1: "first" (0..5, LF at 5)
        // Line 2: "あいうえお" (6..21, 3 bytes each, LF at 21)
        // Line 3: "third line" (22..32, LF at 32)
        // Line 4: "" (33..33)
        set_text(v, "first\nあいうえお\nthird line\n");
        v.set_caret(0, false);
    });
    c.check("goto 2:3", findbar::go_to_line_input(view, "2:3"));
    view::with_view(view, |v| c.eq("goto 2:3 offset", v.head(), 12));

    c.check("goto 3", findbar::go_to_line_input(view, "3"));
    view::with_view(view, |v| c.eq("goto 3 offset", v.head(), 22));

    c.check("goto out-of-range high clamps to end", findbar::go_to_line_input(view, "999"));
    view::with_view(view, |v| c.eq("goto 999 offset", v.head(), 33));

    c.check("goto out-of-range 0 clamps to start", findbar::go_to_line_input(view, "0"));
    view::with_view(view, |v| c.eq("goto 0 offset", v.head(), 0));

    c.check("goto negative clamps to start", findbar::go_to_line_input(view, "-5"));
    view::with_view(view, |v| c.eq("goto -5 offset", v.head(), 0));

    c.check("goto column past line end clamps", findbar::go_to_line_input(view, "1:999"));
    view::with_view(view, |v| c.eq("goto 1:999 offset", v.head(), 5));

    c.check("goto invalid input rejected", !findbar::go_to_line_input(view, "not-a-number"));
    view::with_view(view, |v| c.eq("caret unchanged after invalid goto", v.head(), 5));

    // Open Go To dialog via status bar Position item and submit "3:4".
    statusbar::choose(frame_hwnd, statusbar::Item::Position, 0);
    c.check("statusbar Position opens goto dialog", findbar::goto_hwnd().is_some());
    c.eq("goto dialog buttons fit inside client rect", findbar::goto_buttons_fit_client(), Some(true));
    c.check("goto dialog submits 3:4", findbar::submit_goto_text("3:4"));
    c.check("goto dialog closed after submit", findbar::goto_hwnd().is_none());
    view::with_view(view, |v| c.eq("goto dialog 3:4 offset", v.head(), 25));

    // 14. Replace All into multibyte emoji keeps caret on a valid UTF-8 char boundary (High fix).
    view::with_view(view, |v| {
        set_text(v, "a!");
        v.set_caret(1, false);
    });
    findbar::show_for_frame(frame_hwnd, true);
    findbar::set_shared_state("a", "😀", SearchOptions::default(), false);
    c.check("start emoji replace_all", findbar::replace_all_for_frame(frame_hwnd));
    c.check("emoji replace_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    findbar::hide_for_frame(frame_hwnd);
    view::with_view(view, |v| {
        c.eq("emoji replace_all text", text(v), "😀!".to_string());
        c.eq("caret snapped to valid UTF-8 boundary", v.head(), 0);
        // Typing right after Replace All must not panic on a mid-character byte offset.
        v.insert_text("x", EditKind::Typing);
        c.eq("typing after emoji replace_all succeeds", text(v), "x😀!".to_string());
    });

    // 15. Changing query within 120ms debounce does not jump to stale cached matches, and stale
    // background find_all results are discarded.
    view::with_view(view, |v| {
        set_text(v, "cat dog cat");
        v.set_caret(0, false);
    });
    findbar::show_for_frame(frame_hwnd, false);
    findbar::set_shared_state("cat", "", SearchOptions::default(), false);
    findbar::sync_from_shared_and_recompute(fb, false);
    c.check("cat cache populated", wait_findbar_done(fb, Duration::from_secs(5)));
    findbar::set_find_edit_text(fb, "dog");
    // Immediately press F3 before the 120ms debounce timer fires.
    c.check("find_next immediately after edit finds new query", findbar::find_next_for_frame(frame_hwnd, false));
    view::with_view(view, |v| c.eq("selected dog not stale cat", sel(v), vec![(4, 7)]));
    c.check("recompute for new query completes", wait_findbar_done(fb, Duration::from_secs(5)));
    view::with_view(view, |v| c.eq("cached matches updated to dog", v.find_matches.len(), 1));
    c.eq("count updated to 1 / 1", findbar::status_text(fb), "1 / 1".to_string());

    // Stale background find_all for "cat" discarded if shared query changes before drain.
    findbar::set_shared_state("cat", "", SearchOptions::default(), false);
    findbar::sync_from_shared_and_recompute(fb, false);
    findbar::set_shared_state("dog", "", SearchOptions::default(), false);
    c.check("stale background find_all drains cleanly", wait_findbar_done(fb, Duration::from_secs(5)));
    view::with_view(view, |v| c.check("stale cat matches were not committed", v.find_matches.is_empty()));

    // 16. New query typed while Replace All is in flight is re-searched against the new text.
    view::with_view(view, |v| {
        set_text(v, "aaa bbb aaa");
        v.set_caret(0, false);
    });
    findbar::show_for_frame(frame_hwnd, true);
    findbar::set_shared_state("aaa", "ccc", SearchOptions::default(), false);
    c.check("start replace_all with concurrent query change", findbar::replace_all_for_frame(frame_hwnd));
    // Change the find box before pumping/draining the replace_all completion.
    findbar::set_find_edit_text(fb, "ccc");
    c.check("replace_all + recompute completes", wait_findbar_done(fb, Duration::from_secs(5)));
    view::with_view(view, |v| {
        c.eq("replace_all applied text", text(v), "ccc bbb ccc".to_string());
        c.eq("new query matches highlighted after replace_all", v.find_matches.len(), 2);
    });
    c.eq("new query count shown after replace_all", findbar::status_text(fb), "2 件".to_string());

    // 17. Single replace on a non-empty match shadowed by a zero-width alternative (`(?=a)|a`).
    view::with_view(view, |v| {
        set_text(v, "a");
        v.set_caret(0, false);
    });
    findbar::set_shared_state("(?=a)|(a)", "[$1]", opts_regex, false);
    findbar::sync_from_shared_and_recompute(fb, false);
    c.check("zero-width+normal find_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    view::with_view(view, |v| c.eq("zero-width + normal gives 2 matches", v.find_matches.len(), 2));
    c.check("step 1 selects zero-width 0..0", findbar::find_next_for_frame(frame_hwnd, false));
    view::with_view(view, |v| c.eq("step 1 range", sel(v), vec![(0, 0)]));
    c.check("step 2 selects non-empty 0..1", findbar::find_next_for_frame(frame_hwnd, false));
    view::with_view(view, |v| c.eq("step 2 range", sel(v), vec![(0, 1)]));
    c.check("replace_one replaces non-empty 0..1", findbar::replace_one_for_frame(frame_hwnd));
    view::with_view(view, |v| c.eq("text after zero-width shadowed replace_one", text(v), "[a]".to_string()));

    // 18. Large document (> 256 KiB, multi-piece): find_next and find_previous run asynchronously.
    findbar::hide_for_frame(frame_hwnd);
    let large_needle_pos = view::with_view(view, |v| {
        let mut s = "x".repeat(300_000);
        s.push_str("LARGE_TARGET");
        set_text(v, &s);
        // Make the PieceTable multi-piece by inserting at the start.
        v.set_caret(0, false);
        v.insert_text("HEAD_", EditKind::Other);
        v.set_caret(0, false);
        300_005usize
    })
    .unwrap_or(0);
    findbar::set_shared_state("LARGE_TARGET", "", SearchOptions::default(), false);
    c.check("large doc async find_next starts", findbar::find_next_for_frame(frame_hwnd, false));
    c.check("large doc find_next runs asynchronously", findbar::is_step_busy(fb));
    c.check("large doc async find_next completes", wait_findbar_done(fb, Duration::from_secs(5)));
    view::with_view(view, |v| {
        c.eq(
            "large doc async find_next selected target",
            sel(v),
            vec![(large_needle_pos, large_needle_pos + "LARGE_TARGET".len())],
        );
    });
    findbar::set_shared_state("HEAD_", "", SearchOptions::default(), false);
    c.check("large doc async find_prev starts", findbar::find_next_for_frame(frame_hwnd, true));
    c.check("large doc async find_prev completes", wait_findbar_done(fb, Duration::from_secs(5)));
    view::with_view(view, |v| {
        c.eq("large doc async find_prev selected HEAD_", sel(v), vec![(0, 5)]);
    });

    // 19. Long wrapped line with many matches renders cleanly and quickly.
    view::with_view(view, |v| {
        set_text(v, &"ab".repeat(50_000));
        v.set_caret(0, false);
        v.set_wrap(true);
    });
    findbar::show_for_frame(frame_hwnd, false);
    findbar::set_shared_state("a", "", SearchOptions::default(), false);
    findbar::sync_from_shared_and_recompute(fb, false);
    c.check("dense single-line find_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    view::with_view(view, |v| {
        c.eq("dense line match count", v.find_matches.len(), 50_000);
        let t0 = Instant::now();
        let ok = v.render().is_ok();
        let elapsed_ms = t0.elapsed().as_millis();
        c.check("render dense wrapped line succeeds", ok);
        c.check(&format!("render dense wrapped line fast ({elapsed_ms} ms)"), elapsed_ms < 500);
        v.set_wrap(false);
    });

    // 20. Narrow window (320 DIP) find/replace bar layout has no overlapping or out-of-bounds controls.
    findbar::show_for_frame(frame_hwnd, true);
    if let Some((cw, row1, row2)) = findbar::inspect_layout_at_dip(fb, 320) {
        c.check("narrow bar row1 has visible controls", row1.len() >= 4);
        c.check("narrow bar row2 has visible controls", row2.len() >= 2);
        let r1_ok = row1.iter().all(|r| r.left >= 0 && r.right > r.left && r.right <= cw)
            && row1.windows(2).all(|p| p[0].right <= p[1].left);
        let r2_ok = row2.iter().all(|r| r.left >= 0 && r.right > r.left && r.right <= cw)
            && row2.windows(2).all(|p| p[0].right <= p[1].left);
        c.check("narrow bar row1 no overlap or overflow at 320 DIP", r1_ok);
        c.check("narrow bar row2 no overlap or overflow at 320 DIP", r2_ok);
    } else {
        c.check("inspect_layout_at_dip returned layout", false);
    }
    frame::relayout(frame_hwnd);

    // 21. No-op Replace All (`(?=a)` -> `""`) does not mark document dirty or add an undo entry.
    view::with_view(view, |v| {
        let change = v.model.reset(PieceTable::from_string("a"));
        v.after_change(Some(change));
        let sid = v.model.state_id();
        v.doc.mark_saved(sid);
        v.set_caret(0, false);
    });
    findbar::set_shared_state("(?=a)", "", opts_regex, false);
    c.check("start no-op replace_all", findbar::replace_all_for_frame(frame_hwnd));
    c.check("no-op replace_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    view::with_view(view, |v| {
        c.eq("no-op replace_all preserves text", text(v), "a".to_string());
        c.check("no-op replace_all stays clean (not dirty)", !v.is_dirty());
        c.check("no-op replace_all adds no undo step", !v.model.can_undo());
    });

    // 22. Shift+Enter in replace field replaces one match (matching Mac FindBar.swift).
    view::with_view(view, |v| {
        set_text(v, "cat dog cat");
        v.set_caret(0, false);
    });
    findbar::set_shared_state("cat", "fox", SearchOptions::default(), false);
    findbar::sync_from_shared_and_recompute(fb, false);
    c.check("shift-enter find_all completes", wait_findbar_done(fb, Duration::from_secs(5)));
    c.check("select first cat for shift-enter", findbar::find_next_for_frame(frame_hwnd, false));
    c.check("shift-enter in replace box handled", findbar::press_return_in_replace_edit(fb, true));
    view::with_view(view, |v| {
        c.eq("shift-enter in replace box replaced match", text(v), "fox dog cat".to_string());
        c.eq("shift-enter advanced to next match", sel(v), vec![(8, 11)]);
    });

    // 23. Search menu Command::ReplaceAll works even when the find bar is hidden.
    findbar::hide_for_frame(frame_hwnd);
    c.eq(
        "Command::ReplaceAll registered in command table",
        Command::from_id(Command::ReplaceAll as u16),
        Some(Command::ReplaceAll),
    );
    view::with_view(view, |v| {
        set_text(v, "red blue red");
        v.set_caret(0, false);
    });
    findbar::set_shared_state("red", "green", SearchOptions::default(), false);
    unsafe {
        let _ = SendMessageW(
            frame_hwnd,
            WM_COMMAND,
            Some(WPARAM(Command::ReplaceAll as usize)),
            Some(LPARAM(0)),
        );
    }
    c.check("menu ReplaceAll completes", wait_findbar_done(fb, Duration::from_secs(5)));
    view::with_view(view, |v| {
        c.eq("menu ReplaceAll updated text", text(v), "green blue green".to_string());
    });

    // Reset shared state cleanly.
    findbar::set_shared_state("", "", SearchOptions::default(), false);
}

fn wait_grep_done(grep_hwnd: HWND, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while grep::is_searching(grep_hwnd) && Instant::now() < deadline {
        pump_messages_once();
        grep::drain_events(grep_hwnd);
        if grep::is_searching(grep_hwnd) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    grep::drain_events(grep_hwnd);
    !grep::is_searching(grep_hwnd)
}

fn wait_view_loaded(view_hwnd: HWND, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while view::is_loading(view_hwnd) && Instant::now() < deadline {
        pump_messages_once();
        file::drain_load_results();
        if view::is_loading(view_hwnd) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    file::drain_load_results();
    !view::is_loading(view_hwnd)
}

fn grep_checks(frame_hwnd: HWND, view: HWND, c: &mut Checks) {
    let dir = std::env::temp_dir().join(format!("lw-selftest-4f-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let work = dir.join("work");
    let sub = work.join("sub");
    let hidden_dir = work.join(".hidden_dir");
    let node_mods = work.join("node_modules");
    let _ = fs::create_dir_all(&sub);
    let _ = fs::create_dir_all(&hidden_dir);
    let _ = fs::create_dir_all(&node_mods);

    let a_path = work.join("a.txt");
    let b_path = sub.join("b.rs");
    let skip_path = sub.join("skip.log");
    let hidden_path = hidden_dir.join("secret.txt");
    let excluded_path = node_mods.join("pkg.txt");

    // Multi-byte Japanese + non-BMP emoji (😀 = 4 UTF-8 bytes, 2 UTF-16 units) before target.
    let a_content = "先頭行\nあ😀い目標語う\n  \t目標語 2回目\n";
    let b_content = "fn main() {\n    let s = \"絵文字🚀と目標語\";\n}\n";
    let _ = fs::write(&a_path, a_content);
    let _ = fs::write(&b_path, b_content);
    let _ = fs::write(&skip_path, "目標語 ignored by file pattern\n");
    let _ = fs::write(&hidden_path, "目標語 hidden\n");
    let _ = fs::write(&excluded_path, "目標語 excluded\n");

    let prefs_path = dir.join("grep.json");
    grep::set_prefs_path_override(Some(prefs_path.clone()));

    // 1. Seed handoff from current document: folder + single-line selection, singleton reuse.
    c.check("grep load a.txt", file::load_view_sync(view, &a_path, None).is_ok());
    view::with_view(view, |v| {
        // Select "目標語" on line 2: "先頭行\n" (10 bytes) + "あ😀い" (10 bytes) = 20..29.
        v.model.set_selections(vec![Selection::new(20, 29)]);
    });
    grep::open_for_frame(frame_hwnd);
    let grep_hwnd = match grep::open_window(None, None) {
        Ok(h) => h,
        Err(_) => {
            c.check("grep window opens", false);
            grep::set_prefs_path_override(None);
            let _ = fs::remove_dir_all(&dir);
            return;
        }
    };
    if let Some(vals) = grep::get_form_values(grep_hwnd) {
        c.eq("grep seeded pattern", vals.pattern, "目標語".to_string());
        c.check("grep seeded folder", vals.folder.eq_ignore_ascii_case(&work.to_string_lossy()));
        c.eq("grep default files", vals.files, "*".to_string());
        c.check("grep default recursive", vals.recursive);
        c.check("grep default hidden off", !vals.hidden);
    } else {
        c.check("grep form values readable", false);
    }

    // The Search button's label is readable on every theme's accent (the better of black and white).
    for theme in settings::themes() {
        let colors = settings::ThemeColors::from_theme(&theme);
        let k = crate::chrome::primary_contrast(&crate::chrome::Palette::from_theme(&colors));
        c.check(&format!("primary button contrast on {} ({k:.2})", theme.name), k >= 4.0);
    }

    // The layout (stage 5d): flat fields inside drawn frames, options as wide as their text.
    let problems = grep::layout_problems(grep_hwnd);
    c.check(&format!("grep layout: {problems:?}"), problems.is_empty());
    c.check("grep empty list says how to start", grep::empty_hint().contains("Enter"));
    let mut wr = RECT::default();
    unsafe {
        let _ = GetWindowRect(grep_hwnd, &mut wr);
        // The narrowest the window goes: the options wrap instead of running off.
        let _ = SetWindowPos(grep_hwnd, None, 0, 0, 100, wr.bottom - wr.top, SWP_NOMOVE | SWP_NOZORDER);
    }
    let problems = grep::layout_problems(grep_hwnd);
    c.check(&format!("grep narrow layout: {problems:?}"), problems.is_empty());
    unsafe {
        let _ = SetWindowPos(grep_hwnd, None, 0, 0, wr.right - wr.left, wr.bottom - wr.top, SWP_NOMOVE | SWP_NOZORDER);
    }

    // Second invocation reuses singleton window and ignores multi-line selection.
    view::with_view(view, |v| {
        v.model.set_selections(vec![Selection::new(0, 15)]);
    });
    grep::open_for_frame(frame_hwnd);
    if let Some(vals) = grep::get_form_values(grep_hwnd) {
        c.eq("grep keeps pattern on multi-line selection", vals.pattern, "目標語".to_string());
    }

    // 2. Search execution, file pattern & exclude filtering, and virtual ListView rows.
    let mut search_vals = grep::get_form_values(grep_hwnd).unwrap();
    search_vals.files = "*.txt; *.rs".to_string();
    search_vals.recursive = true;
    search_vals.hidden = false;
    grep::set_form_values(grep_hwnd, &search_vals);

    c.check("grep search starts", grep::start_search(grep_hwnd));
    c.check("grep search finishes", wait_grep_done(grep_hwnd, Duration::from_secs(10)));

    let rows = grep::snapshot_rows(grep_hwnd);
    c.eq("grep virtual list item count matches rows", grep::list_item_count(grep_hwnd), rows.len());
    c.eq("grep row count (2 headers + 3 hits)", rows.len(), 5);
    // Folding a file above moves the selected row: the selection stays on its result.
    grep::select_row_for_test(grep_hwnd, 4);
    c.check("grep fold the first file", grep::toggle_row_for_test(grep_hwnd, 0));
    c.eq("grep selection follows its row when folding", grep::selected_row_for_test(grep_hwnd), Some(2));
    c.check("grep unfold the first file", grep::toggle_row_for_test(grep_hwnd, 0));
    c.eq("grep selection follows its row when unfolding", grep::selected_row_for_test(grep_hwnd), Some(4));

    // Dark / light theme switching on the open Grep window (controls, ListView, custom draw).
    {
        use lightwrite_editor::settings::AppearanceMode;
        let prev_appearance = settings::current().appearance;
        settings::update(|s| s.appearance = AppearanceMode::Dark);
        grep::apply_theme();
        unsafe {
            let _ = UpdateWindow(grep_hwnd);
        }
        pump_messages_once();
        c.check("grep dark appearance active", settings::is_dark());
        c.eq(
            "grep darkmode::active matches support",
            darkmode::active(),
            darkmode::supported() && !darkmode::high_contrast(),
        );
        settings::update(|s| s.appearance = AppearanceMode::Light);
        grep::apply_theme();
        unsafe {
            let _ = UpdateWindow(grep_hwnd);
        }
        pump_messages_once();
        c.check("grep light appearance active", !settings::is_dark());
        c.check("grep darkmode inactive in light", !darkmode::active());
        settings::update(|s| s.appearance = prev_appearance);
    }
    if rows.len() == 5 {
        c.eq(
            "grep row 0 header a.txt",
            rows[0].clone(),
            TestResultRow::Header { relative_path: "a.txt".to_string(), hit_count: 2 },
        );
        c.eq(
            "grep row 1 hit a.txt line 2",
            rows[1].clone(),
            TestResultRow::Hit {
                relative_path: "a.txt".to_string(),
                line: 2,
                column: 5, // 'あ'(1) + '😀'(2) + 'い'(1) -> 1-based UTF-16 col 5
                text: "あ😀い目標語う".to_string(),
                matches: std::iter::once(4..7).collect(),
            },
        );
        match &rows[2] {
            TestResultRow::Hit { relative_path, line, text, .. } => {
                c.eq("grep row 2 path", relative_path.as_str(), "a.txt");
                c.eq("grep row 2 line", *line, 3);
                c.check("grep row 2 text", text.contains("目標語 2回目"));
            }
            _ => c.check("grep row 2 is hit", false),
        }
        c.eq(
            "grep row 3 header sub\\b.rs",
            rows[3].clone(),
            TestResultRow::Header { relative_path: r"sub\b.rs".to_string(), hit_count: 1 },
        );
        match &rows[4] {
            TestResultRow::Hit { relative_path, line, column, .. } => {
                c.eq("grep row 4 path", relative_path.as_str(), r"sub\b.rs");
                c.eq("grep row 4 line", *line, 2);
                // "    let s = \"" (13) + "絵文字"(3) + "🚀"(2) + "と"(1) = 19 -> 1-based col 20
                c.eq("grep row 4 utf16 column", *column, 20);
            }
            _ => c.check("grep row 4 is hit", false),
        }
    }
    if let Some(summary) = grep::last_summary(grep_hwnd) {
        c.eq("grep summary hits", summary.hits, 3);
        c.eq("grep summary files_matched", summary.files_matched, 2);
        c.check("grep summary not cancelled", !summary.cancelled);
    } else {
        c.check("grep summary available", false);
    }

    // 3. Opening a hit in an already-open document selects the exact UTF-8 match range.
    view::with_view(view, |v| v.set_caret(0, false));
    let jumped_existing = grep::activate_row(grep_hwnd, 1);
    c.eq("grep activate hit reuses open frame", jumped_existing, Some(frame_hwnd));
    view::with_view(view, |v| {
        let sels = v.model.selections();
        c.eq("grep existing single selection", sels.len(), 1);
        let sel = sels[0];
        c.eq("grep existing utf8 byte range", (sel.anchor, sel.head), (20, 29));
        let full = text(v);
        c.check(
            "grep existing selection on utf8 char boundaries",
            full.is_char_boundary(sel.anchor) && full.is_char_boundary(sel.head),
        );
        c.eq("grep existing selected text", v.selected_text(), "目標語".to_string());
    });

    // 4. Opening a hit in an unopened file opens a new frame asynchronously and jumps after load.
    let opened_frame = grep::activate_row(grep_hwnd, 4);
    c.check("grep activate unopened hit opens new frame", opened_frame.is_some_and(|h| h != frame_hwnd));
    if let Some(new_frame) = opened_frame {
        if let Some(new_view) = frame::view_of(new_frame) {
            c.check("grep new frame async load finishes", wait_view_loaded(new_view, Duration::from_secs(10)));
            view::with_view(new_view, |v| {
                let sels = v.model.selections();
                c.eq("grep new frame single selection", sels.len(), 1);
                let sel = sels[0];
                let full = text(v);
                c.check(
                    "grep new frame utf8 char boundaries",
                    full.is_char_boundary(sel.anchor) && full.is_char_boundary(sel.head),
                );
                c.eq("grep new frame selected text", v.selected_text(), "目標語".to_string());
                c.eq("grep new frame line index", v.model.table().line_at(sel.anchor), 1);
            });

            // 5. Activating a file header opens/focuses the file without altering its selection.
            view::with_view(new_view, |v| v.set_caret(0, false));
            let header_target = grep::activate_row(grep_hwnd, 3);
            c.eq("grep activate header focuses open frame", header_target, Some(new_frame));
            view::with_view(new_view, |v| {
                c.eq("grep activate header keeps caret", v.head(), 0);
            });
        } else {
            c.check("grep new frame has view", false);
        }
        frame::force_close(new_frame);
    }

    // Replace: inspect actual virtual-list text, discard stale previews and apply only checked
    // files. a.txt remains open in the editor and must be skipped even when checked.
    let held = work.join("held.txt");
    let _ = fs::write(&held, "目標語");
    let mut replace_vals = search_vals.clone();
    replace_vals.pattern = "(目標)語".to_string();
    replace_vals.replacement = "$1文字".to_string();
    replace_vals.regex = true;
    grep::set_form_values(grep_hwnd, &replace_vals);
    c.check("grep apply disabled without preview", !grep::apply_enabled(grep_hwnd));
    c.check("grep preview starts", grep::start_preview(grep_hwnd));
    c.check("grep preview finishes", wait_grep_done(grep_hwnd, Duration::from_secs(10)));
    let preview = grep::displayed_rows(grep_hwnd);
    c.check("grep preview has before", preview.iter().any(|s| s.contains("変更前") && s.contains("目標語")));
    c.check("grep preview has after", preview.iter().any(|s| s.contains("変更後") && s.contains("目標文字")));
    c.check("grep preview enables apply", grep::apply_enabled(grep_hwnd));
    c.check("grep confirmation cancelled", !grep::apply_preview(grep_hwnd, |_, _| false));
    c.check("grep preview writes nothing", fs::read_to_string(&b_path).as_deref().ok() == Some(b_content));
    replace_vals.replacement.clear();
    grep::set_form_values(grep_hwnd, &replace_vals);
    c.check("grep edit invalidates preview", !grep::apply_enabled(grep_hwnd) && grep::list_item_count(grep_hwnd) == 0);
    c.check("grep stale apply blocked", !grep::apply_preview(grep_hwnd, |_, _| true));
    c.check("grep cancel preview starts", grep::start_preview(grep_hwnd));
    grep::stop_search(grep_hwnd);
    c.check("grep cancelled preview finishes", wait_grep_done(grep_hwnd, Duration::from_secs(10)));
    c.check("grep cancelled preview blocks apply", !grep::apply_enabled(grep_hwnd));
    c.check("grep deletion preview starts", grep::start_preview(grep_hwnd));
    c.check("grep deletion preview finishes", wait_grep_done(grep_hwnd, Duration::from_secs(10)));
    let preview = grep::displayed_rows(grep_hwnd);
    if let Some(row) = preview.iter().position(|s| s.contains("held.txt")) {
        grep::activate_row(grep_hwnd, row);
        c.check("grep unchecked file visible", grep::displayed_rows(grep_hwnd)[row].contains('☐'));
    } else {
        c.check("grep preview header present", false);
    }
    c.check("grep apply starts", grep::apply_preview(grep_hwnd, |q, detail| {
        q.contains("2 ファイル") && detail.contains("削除") && detail.contains(".lightwrite.bak")
    }));
    c.check("grep apply finishes", wait_grep_done(grep_hwnd, Duration::from_secs(10)));
    c.check("grep open file skipped", fs::read_to_string(&a_path).as_deref().ok() == Some(a_content));
    c.check("grep unchecked file skipped", fs::read_to_string(&held).as_deref().ok() == Some("目標語"));
    c.eq("grep applied deletion", fs::read_to_string(&b_path).unwrap_or_default(), b_content.replace("目標語", ""));
    c.check("grep apply reports open file", grep::displayed_rows(grep_hwnd).iter().any(|s| s.contains("a.txt")));
    c.check("grep apply cannot repeat", !grep::apply_enabled(grep_hwnd) && !grep::apply_preview(grep_hwnd, |_, _| true));

    // 6. Persistence: grep.json saved on search start and restored on reopen.
    c.check("grep.json written", prefs_path.is_file());
    let custom_vals = GrepForm {
        replacement: String::new(),
        pattern: "目標語".to_string(),
        folder: work.to_string_lossy().into_owned(),
        files: "*.rs".to_string(),
        exclude: ".git; custom_skip".to_string(),
        encoding: None,
        regex: true,
        case_sensitive: true,
        whole_word: true,
        recursive: false,
        hidden: true,
    };
    grep::set_form_values(grep_hwnd, &custom_vals);
    c.check("grep custom search starts", grep::start_search(grep_hwnd));
    c.check("grep custom search finishes", wait_grep_done(grep_hwnd, Duration::from_secs(10)));
    grep::shutdown();

    // Reopen without folder/pattern args: all persisted conditions must be restored.
    if let Ok(reopened) = grep::open_window(None, None) {
        if let Some(restored) = grep::get_form_values(reopened) {
            c.check("grep restored folder", restored.folder.eq_ignore_ascii_case(&custom_vals.folder));
            c.eq("grep restored files", restored.files.as_str(), custom_vals.files.as_str());
            c.eq("grep restored exclude", restored.exclude.as_str(), custom_vals.exclude.as_str());
            c.eq("grep restored regex", restored.regex, true);
            c.eq("grep restored case", restored.case_sensitive, true);
            c.eq("grep restored word", restored.whole_word, true);
            c.eq("grep restored recursive", restored.recursive, false);
            c.eq("grep restored hidden", restored.hidden, true);
        } else {
            c.check("grep restored form values", false);
        }

        // 7. Invalid regex reports error without starting search.
        let mut bad_regex = custom_vals.clone();
        bad_regex.pattern = "[unclosed".to_string();
        bad_regex.regex = true;
        grep::set_form_values(reopened, &bad_regex);
        c.check("grep invalid regex rejected", !grep::start_search(reopened));
        c.check("grep invalid regex status has warning", grep::last_status(reopened).starts_with("⚠︎"));

        // 8. Cancel search test: many files so cancelling stops the search and marks cancelled.
        let cancel_dir = dir.join("cancel_work");
        let _ = fs::create_dir_all(&cancel_dir);
        let payload = "alpha beta gamma delta\n".repeat(4096);
        for i in 0..80 {
            let _ = fs::write(cancel_dir.join(format!("f_{i:03}.txt")), &payload);
        }
        let cancel_vals = GrepForm {
            replacement: String::new(),
            pattern: "delta".to_string(),
            folder: cancel_dir.to_string_lossy().into_owned(),
            files: "*.txt".to_string(),
            exclude: String::new(),
            encoding: None,
            regex: false,
            case_sensitive: false,
            whole_word: false,
            recursive: true,
            hidden: false,
        };
        grep::set_form_values(reopened, &cancel_vals);
        c.check("grep cancel search starts", grep::start_search(reopened));
        grep::stop_search(reopened);
        c.check("grep cancel search finishes", wait_grep_done(reopened, Duration::from_secs(10)));
        if let Some(summary) = grep::last_summary(reopened) {
            c.check("grep cancelled flag set", summary.cancelled);
            c.check("grep status mentions cancel", grep::last_status(reopened).contains("中止"));
        } else {
            c.check("grep cancel summary available", false);
        }
    } else {
        c.check("grep window reopens", false);
    }

    grep::shutdown();
    grep::set_prefs_path_override(None);
    let _ = fs::remove_dir_all(&dir);
}

thread_local! {
    static BENCH: std::cell::RefCell<Option<(HWND, PathBuf, Instant)>> = const { std::cell::RefCell::new(None) };
}

/// Opens the file, then measures once the message loop runs (drawing before it is not representative).
pub fn start_bench(path: PathBuf) -> Result<()> {
    let t0 = Instant::now();
    let hwnd = frame::open(Some(path.clone()))?;
    BENCH.with(|b| *b.borrow_mut() = Some((hwnd, path, t0)));
    unsafe { SetTimer(None, 0, 100, Some(bench_timer)) };
    Ok(())
}

extern "system" fn bench_timer(_: HWND, _: u32, id: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, id);
    }
    let Some((hwnd, path, t0)) = BENCH.with(|b| b.borrow_mut().take()) else { return };
    let Some(view) = frame::view_of(hwnd) else { return };
    if view::is_loading(view) {
        BENCH.with(|b| *b.borrow_mut() = Some((hwnd, path, t0)));
        unsafe { SetTimer(None, 0, 50, Some(bench_timer)) };
        return;
    }
    let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let wrap = crate::util::env_flag("LIGHTWRITE_BENCH_WRAP");

    view::with_view(view, |v| {
        let lines = v.model.table().line_count();
        log(&format!("bench {}: {} bytes, {lines} lines, open {open_ms:.1} ms", path.display(), v.model.table().len()));
        if wrap {
            let t = Instant::now();
            v.set_wrap(true);
            finish_measuring(v);
            log(&format!("bench wrap measure {:.1} ms, {} rows", t.elapsed().as_secs_f64() * 1000.0, v.total_rows()));
        }

        let mut times = Vec::new();
        v.build_ms.clear();
        for i in 0..200 {
            // A new page each frame, then single rows.
            let t = Instant::now();
            v.scroll_by_rows(if i < 100 { 40.0 } else { 1.0 });
            let _ = v.render();
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        log(&format!("bench page scroll+draw {}", summary(&mut times[..100])));
        log(&format!("bench row scroll+draw {}", summary(&mut times[100..])));
        log(&format!("bench   before EndDraw {}", summary(&mut std::mem::take(&mut v.build_ms))));

        let mut times = Vec::new();
        let mid = v.model.table().line_start(v.model.table().line_count() / 2);
        v.set_caret(mid, false);
        for i in 0..200 {
            let t = Instant::now();
            v.char_input(b'a' as u16 + (i % 26) as u16);
            let _ = v.render();
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        log(&format!("bench type+draw {}", summary(&mut times)));
        log(&format!("bench   before EndDraw {}", summary(&mut std::mem::take(&mut v.build_ms))));
    });
    close(hwnd);
}

fn summary(times: &mut [f64]) -> String {
    times.sort_by(f64::total_cmp);
    let n = times.len();
    let avg = times.iter().sum::<f64>() / n as f64;
    format!("avg {avg:.2} ms, p50 {:.2}, p95 {:.2}, max {:.2}", times[n / 2], times[n * 95 / 100], times[n - 1])
}

/// `--register` / `--unregister` against a scratch key instead of the real file classes.
fn shell_checks(c: &mut Checks) {
    use crate::shell;
    let root = format!(r"Software\LightWriteSelfTest{}", std::process::id());
    let exe = std::path::PathBuf::from(r"\\?\C:\Tools\Light Write\lightwrite.exe");
    c.check("parse --register", matches!(shell::parse_cli(&["--register".into()]), Some(shell::Cli::Register { quiet: false })));
    c.check(
        "parse --unregister --quiet",
        matches!(shell::parse_cli(&["--unregister".into(), "--quiet".into()]), Some(shell::Cli::Unregister { quiet: true })),
    );
    c.check("parse --grep", matches!(shell::parse_cli(&["--grep".into(), r"C:\x".into()]), Some(shell::Cli::Grep(p)) if p == std::path::Path::new(r"C:\x")));
    c.check("parse a file", shell::parse_cli(&[r"C:\a.txt".into()]).is_none());

    c.check("register", shell::register(&root, &exe).is_ok());
    let open = r#""C:\Tools\Light Write\lightwrite.exe" "%1""#;
    c.eq("open with command", shell::read(&format!(r"{root}\Applications\lightwrite.exe\shell\open\command"), None), Some(open.to_string()));
    c.eq("open with name", shell::read(&format!(r"{root}\Applications\lightwrite.exe"), Some("FriendlyAppName")), Some("LightWrite".to_string()));
    c.check("open with list", shell::exists(&format!(r"{root}\*\OpenWithList\lightwrite.exe")));
    c.eq("open verb", shell::read(&format!(r"{root}\*\shell\LightWrite.Open"), Some("MUIVerb")), Some("LightWriteで開く".to_string()));
    c.eq("open verb command", shell::read(&format!(r"{root}\*\shell\LightWrite.Open\command"), None), Some(open.to_string()));
    c.eq(
        "grep verb command",
        shell::read(&format!(r"{root}\Directory\shell\LightWrite.Grep\command"), None),
        Some(r#""C:\Tools\Light Write\lightwrite.exe" --grep "%1""#.to_string()),
    );
    c.eq(
        "grep background command",
        shell::read(&format!(r"{root}\Directory\Background\shell\LightWrite.Grep\command"), None),
        Some(r#""C:\Tools\Light Write\lightwrite.exe" --grep "%V""#.to_string()),
    );
    // A key that is not ours survives unregistering.
    let _ = shell::register(&format!(r"{root}\Other"), &exe);
    c.check("unregister", shell::unregister(&root, &exe).is_ok());
    c.check("unregister twice", shell::unregister(&root, &exe).is_ok());
    c.check("registered key removed when empty", !shell::exists(&format!(r"{root}\Software\LightWrite")));
    // Something else kept beside the registered name stays.
    c.check("register again", shell::register(&root, &exe).is_ok());
    shell::set_for_test(&format!(r"{root}\Software\LightWrite"), Some("Other"), "kept");
    c.check("unregister beside another value", shell::unregister(&root, &exe).is_ok());
    c.eq("other value kept", shell::read(&format!(r"{root}\Software\LightWrite"), Some("Other")), Some("kept".to_string()));
    c.eq("registered name removed", shell::read(&format!(r"{root}\Software\LightWrite"), Some("RegisteredExe")), None);
    for key in [r"Applications\lightwrite.exe", r"*\OpenWithList\lightwrite.exe", r"*\shell\LightWrite.Open", r"Directory\shell\LightWrite.Grep", r"Directory\Background\shell\LightWrite.Grep"] {
        c.check(&format!("unregistered {key}"), !shell::exists(&format!(r"{root}\{key}")));
    }
    c.check("other keys kept", shell::exists(&format!(r"{root}\Other\Applications\lightwrite.exe")));
    // Renamed executable: the earlier name's entry goes; another program's entry stays.
    let renamed = std::path::PathBuf::from(r"C:\Tools\lw2.exe");
    c.check("register", shell::register(&root, &exe).is_ok());
    c.check("register renamed", shell::register(&root, &renamed).is_ok());
    c.check("earlier name removed", !shell::exists(&format!(r"{root}\Applications\lightwrite.exe")));
    c.check("unregister another name", shell::unregister(&root, &std::path::PathBuf::from(r"C:\Tools\lw3.exe")).is_ok());
    c.check("registered name removed", !shell::exists(&format!(r"{root}\Applications\lw2.exe")));
    let foreign = format!(r"{root}\Applications\editor.exe");
    // An entry that is not LightWrite's.
    shell::set_for_test(&foreign, Some("FriendlyAppName"), "Other");
    c.check("foreign entry kept by register", shell::register(&root, &std::path::PathBuf::from(r"C:\x\editor.exe")).is_err());
    let _ = shell::unregister(&root, &std::path::PathBuf::from(r"C:\x\editor.exe"));
    c.eq("foreign entry kept by unregister", shell::read(&foreign, Some("FriendlyAppName")), Some("Other".to_string()));
    c.check(
        "grep at a drive root",
        matches!(shell::parse_cli(&["--grep".into(), "C:\"".into()]), Some(shell::Cli::Grep(p)) if p == std::path::Path::new(r"C:\")),
    );
    shell::remove(&root);
    c.check("scratch root removed", !shell::exists(&root));
}

/// The embedded manifest is in effect: common controls 6 come from the side-by-side store.
fn manifest_checks(c: &mut Checks) {
    use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    let path = unsafe {
        let mut buf = [0u16; 520];
        match GetModuleHandleW(w!("comctl32.dll")) {
            Ok(module) => {
                let n = GetModuleFileNameW(Some(module), &mut buf) as usize;
                String::from_utf16_lossy(&buf[..n])
            }
            Err(_) => String::new(),
        }
    };
    c.check(&format!("common controls 6 ({path})"), path.to_ascii_lowercase().contains("winsxs"));
    c.check("app icon", !crate::util::app_icon().is_invalid());
}

/// Text drag and drop: the editor's side directly, and a drop through the OLE drop target.
fn dnd_checks(view: HWND, c: &mut Checks) {
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE};
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;

    // A click on the selection without dragging puts the caret there.
    let pt = view::with_view(view, |v| {
        set_text(v, "alpha beta\ngamma");
        v.scroll_row = 0;
        v.scroll_x = 0.0;
        v.set_selections(vec![Selection::new(6, 10)]);
        point_of(v, 7)
    })
    .unwrap();
    send_mouse(view, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, pt);
    send_mouse(view, WM_LBUTTONUP, 0, pt);
    view::with_view(view, |v| c.eq("click on the selection", sel(v), vec![(7, 7)]));

    view::with_view(view, |v| {
        // Moving within the document is one edit, and the moved text stays selected.
        set_text(v, "alpha beta\ngamma");
        let end = point_of(v, 16);
        c.check("move the text", v.move_ranges(std::slice::from_ref(&(0..6)), v.model.generation(), "alpha ", end.0 + 50, end.1));
        c.eq("moved text", text(v), "beta\ngammaalpha ".to_string());
        c.eq("moved text selected", sel(v), vec![(10, 16)]);
        v.command(Command::Undo);
        c.eq("undo the move", text(v), "alpha beta\ngamma".to_string());
        // Backwards, from two selections.
        let start = point_of(v, 0);
        c.check("move two ranges back", v.move_ranges(&[6..10, 11..16], v.model.generation(), "beta\ngamma", start.0 - 5, start.1));
        c.eq("moved back", text(v), "beta\ngammaalpha \n".to_string());
        c.eq("moved back selected", sel(v), vec![(0, 10)]);
        // Onto itself: nothing happens.
        set_text(v, "alpha beta");
        let inside = point_of(v, 2);
        c.check("drop on itself", !v.move_ranges(std::slice::from_ref(&(0..5)), v.model.generation(), "alpha", inside.0, inside.1));
        c.eq("drop on itself keeps the text", text(v), "alpha beta".to_string());
        // The document changed since the drag began: the old ranges are not used.
        let stale = v.model.generation().wrapping_sub(1);
        let end = point_of(v, 10);
        c.check("stale move refused", !v.move_ranges(std::slice::from_ref(&(0..5)), stale, "alpha", end.0 + 50, end.1));
        // What a move to another place leaves behind.
        v.delete_ranges(&[6..10, 0..1]);
        c.eq("moved away", text(v), "lpha ".to_string());
    });

    // Through OLE: text from another program goes in where it is dropped, with LF line breaks.
    let mut pt = view::with_view(view, |v| {
        set_text(v, "one two");
        let p = point_of(v, 4);
        POINT { x: p.0, y: p.1 }
    })
    .unwrap();
    unsafe {
        let _ = ClientToScreen(view, &mut pt);
    }
    let pt = POINTL { x: pt.x, y: pt.y };
    let data = crate::dnd::data_object("x\ny ");
    c.check("drag data", data.is_some());
    if let Some(data) = data {
        let target = crate::dnd::target(view);
        let mut effect: DROPEFFECT = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        unsafe {
            let _ = target.DragEnter(&data, MODIFIERKEYS_FLAGS(0), pt, &mut effect);
        }
        c.eq("drag enter moves", effect, DROPEFFECT_MOVE);
        view::with_view(view, |v| c.eq("drop caret", v.drop_caret, Some(4)));
        let mut effect: DROPEFFECT = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        unsafe {
            let _ = target.Drop(&data, MODIFIERKEYS_FLAGS(MK_CONTROL.0), pt, &mut effect);
        }
        c.eq("ctrl+drop copies", effect, DROPEFFECT_COPY);
        view::with_view(view, |v| {
            c.eq("dropped text", text(v), "one x\ny two".to_string());
            c.eq("dropped text selected", sel(v), vec![(4, 8)]);
            c.eq("no drop caret after the drop", v.drop_caret, None);
        });
    }
}

/// `--grep <folder>` handed over by a second instance opens the Grep window on that folder.
fn grep_request_checks(c: &mut Checks) {
    let send = |paths: &[PathBuf]| {
        let payload = file::encode_paths_payload(paths).unwrap_or_default();
        let cds = COPYDATASTRUCT { dwData: COPYDATA_GREP_FOLDER, cbData: payload.len() as u32, lpData: payload.as_ptr() as *mut c_void };
        unsafe { SendMessageW(file::message_window(), WM_COPYDATA, Some(WPARAM(0)), Some(LPARAM(&cds as *const _ as isize))).0 }
    };
    let dir = file::resolve_absolute_path(&std::env::temp_dir().join(format!("lw-selftest-grepreq-{}", std::process::id())));
    let _ = fs::create_dir_all(&dir);
    c.eq("grep request with two folders refused", send(&[dir.clone(), dir.clone()]), 0);
    c.eq("grep request acknowledged", send(std::slice::from_ref(&dir)), 1);
    pump_messages_once();
    c.check("grep request opens the Grep window", grep::is_open());
    if let Ok(hwnd) = grep::open_window(None, None) {
        let folder = grep::get_form_values(hwnd).map(|v| v.folder).unwrap_or_default();
        c.eq("grep request folder", PathBuf::from(&folder), PathBuf::from(file::display_path(&dir)));
    }
    grep::shutdown();
    c.check("grep window closed", !grep::is_open());
    let _ = fs::remove_dir_all(&dir);
}

/// A Grep hit whose text moved (the file changed since the search) is found again on its line.
fn grep_jump_checks(view: HWND, c: &mut Checks) {
    use crate::grep::PendingJump;
    let jump = |column| PendingJump { line: 1, column, utf16_len: 6, expected: Some("needle".to_string()), partial: false, req_id: 0 };
    view::with_view(view, |v| {
        set_text(v, "xx needle\nyy");
        c.check("grep jump", v.go_to_grep_hit(&jump(4)));
        c.eq("grep jump selects the match", sel(v), vec![(3, 9)]);
        set_text(v, "ab xx needle needle\nyy");
        c.check("grep jump to moved text", v.go_to_grep_hit(&jump(4)));
        c.eq("grep jump to the nearest match", sel(v), vec![(6, 12)]);
        set_text(v, "no match here\nyy");
        c.check("grep jump to vanished text", !v.go_to_grep_hit(&jump(4)));
        c.eq("grep jump to vanished text: line start", sel(v), vec![(0, 0)]);
        // A match longer than the preview: only its place and length are known.
        set_text(v, "xx needle");
        let unknown = PendingJump { expected: None, ..jump(4) };
        c.check("grep jump without the text", v.go_to_grep_hit(&unknown));
        c.eq("grep jump without the text selects by length", sel(v), vec![(3, 9)]);
        // Only the start of a long match is known: checked, not looked for elsewhere.
        let partial = PendingJump { expected: Some("nee".to_string()), partial: true, ..jump(4) };
        c.check("grep jump to a long match", v.go_to_grep_hit(&partial));
        set_text(v, "xx xxxxxx");
        c.check("grep jump to a replaced long match", !v.go_to_grep_hit(&partial));
        // Overlapping occurrences count: "aa" wanted at column 3 of "aaa" is the one at column 2.
        let overlap = PendingJump { line: 1, column: 3, utf16_len: 2, expected: Some("aa".to_string()), partial: false, req_id: 0 };
        set_text(v, "aaa");
        c.check("grep jump to an overlapping match", v.go_to_grep_hit(&overlap));
        c.eq("grep jump picks the overlapping occurrence", sel(v), vec![(1, 3)]);
    });
}

/// Settings dialog, external settings.json watcher, user themes/syntaxes, and language overrides (4h).
fn prefs_checks(frame_hwnd: HWND, view: HWND, c: &mut Checks) {
    use lightwrite_core::syntax::TokenType;
    use lightwrite_editor::settings::{AppearanceMode, LanguageOverride};
    use lightwrite_editor::theme::{Rgba, Theme};

    // 1. Open singleton settings window via File -> Settings command.
    frame_command(frame_hwnd, Command::Settings);
    let Some(dlg) = prefs::window_hwnd() else {
        c.check("prefs window opens from menu command", false);
        return;
    };
    c.check("prefs window opens from menu command", true);
    let reopened = prefs::open_window().ok();
    c.eq("prefs window is singleton", reopened, Some(dlg));

    // Switch through all 4 pages via the navigation list box and verify page visibility.
    c.eq("prefs nav item count", prefs::nav_item_count(dlg), 4);
    c.check("prefs initial page 0 visible", prefs::is_page_visible(dlg, 0));
    c.check("prefs initial page 1 hidden", !prefs::is_page_visible(dlg, 1));
    for page in [1, 2, 3, 0] {
        c.check(&format!("prefs nav select page {page}"), prefs::select_nav_item(dlg, page));
        c.eq(&format!("prefs nav active page {page}"), prefs::active_tab(dlg), page);
        let vis_ok = (0..4).all(|i| prefs::is_page_visible(dlg, i) == (i == page));
        c.check(&format!("prefs nav visibility page {page}"), vis_ok);
    }
    // Direct page switch helper still works (used by Ctrl+Tab).
    for tab in [1, 2, 3, 0] {
        prefs::select_tab(dlg, tab);
        c.eq(&format!("prefs tab {tab}"), prefs::active_tab(dlg), tab);
    }

    // Start from known Windows defaults.
    c.check("prefs click reset defaults", prefs::click_control(dlg, prefs::ID_RESET_DEFAULTS));
    c.eq(
        "prefs reset matches Windows defaults",
        settings::current(),
        AppSettings::default_for(Platform::Windows),
    );

    // 2. Exercise dialog controls and verify immediate write to settings.json and reflection in View.
    c.check("prefs appearance dark", prefs::select_combo_by_index(dlg, prefs::ID_APPEARANCE, 2));
    c.eq("prefs appearance is Dark", settings::current().appearance, AppearanceMode::Dark);
    c.check("prefs dark mode active", settings::is_dark());
    c.eq(
        "prefs darkmode::active in Dark",
        darkmode::active(),
        darkmode::supported() && !darkmode::high_contrast(),
    );
    view::with_view(view, |v| c.check("view uses dark theme", v.colors.is_dark));
    prefs::apply_theme();
    for page in [0, 1, 2, 3, 0] {
        prefs::select_nav_item(dlg, page);
        unsafe {
            let _ = UpdateWindow(dlg);
        }
        pump_messages_once();
    }

    c.check("prefs appearance light", prefs::select_combo_by_index(dlg, prefs::ID_APPEARANCE, 1));
    c.eq("prefs appearance is Light", settings::current().appearance, AppearanceMode::Light);
    c.check("prefs darkmode inactive in Light", !darkmode::active());
    view::with_view(view, |v| c.check("view uses light theme", !v.colors.is_dark));
    prefs::apply_theme();
    for page in [0, 1, 2, 3, 0] {
        prefs::select_nav_item(dlg, page);
        unsafe {
            let _ = UpdateWindow(dlg);
        }
        pump_messages_once();
    }

    let mono_items = prefs::combo_items(dlg, prefs::ID_FONT_NAME);
    c.check("prefs monospace font list populated", mono_items.len() >= 2);
    let jp_items = prefs::combo_items(dlg, prefs::ID_JAPANESE_FONT);
    c.check("prefs japanese font list populated", jp_items.len() >= 2);
    c.eq("font filter defaults to on", prefs::control_checked(dlg, prefs::ID_MONOSPACED_ONLY), Some(true));
    c.check("turn off font filter", prefs::click_control(dlg, prefs::ID_MONOSPACED_ONLY));
    let all = prefs::combo_items(dlg, prefs::ID_FONT_NAME);
    let all_jp = prefs::combo_items(dlg, prefs::ID_JAPANESE_FONT);
    c.check("both pickers show all families", all.len() > mono_items.len() && all[1..] == all_jp[1..]);
    c.check("all families include filtered list", mono_items.iter().all(|name| all.contains(name)));
    let saved = settings::settings_path().and_then(|p| fs::read(p).ok());
    c.check("font filter saved", saved.and_then(|b| AppSettings::decode_merging(&b)).is_some_and(|s| !s.show_monospaced_fonts_only));
    let proportional = all.iter().find(|name| name.as_str() == "Arial" && !mono_items.contains(name))
        .or_else(|| all.iter().skip(1).find(|name| !mono_items.contains(name)));
    if let Some(name) = proportional {
        c.check("select proportional family", prefs::select_combo_by_text(dlg, prefs::ID_FONT_NAME, name));
        c.check("select unfiltered fallback", prefs::select_combo_by_text(dlg, prefs::ID_JAPANESE_FONT, name));
        view::with_view(view, |v| {
            c.eq("editor uses chosen font", v.font_family.clone(), name.clone());
            if name == "Arial" {
                let original = text(v);
                let sample = "WWWiii 0123456789";
                set_text(v, sample);
                c.check("proportional layout active", v.m().proportional && v.layout.params().proportional);
                c.check("narrow i and wide W", v.widths.cells('i' as u32) < v.widths.cells('W' as u32));
                let entry = v.entry(0);
                let run = crate::render::RowText::new(
                    sample.as_bytes(), v.layout.params(), &v.widths, lightwrite_core::Mark::new(0, 0), sample.len(),
                );
                let actual = entry.layout.total_cells() as f32 * v.m().cell;
                let mut metrics = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                let measured = unsafe {
                    app::shared().dw.CreateTextLayout(&run.units, &v.fonts.format, 1000.0, 1000.0)
                        .and_then(|line| line.GetMetrics(&mut metrics))
                };
                log(&format!("Arial advance: {actual:.3} DIPs (DirectWrite {:.3})", metrics.widthIncludingTrailingWhitespace));
                c.check("natural advances match DirectWrite", measured.is_ok() && (actual - metrics.widthIncludingTrailingWhitespace).abs() < 0.05);
                c.check("all proportional caret and mouse positions", run.unit_cell.iter().enumerate().all(|(i, &x)| {
                    v.visual_of(i) == (0, x as f64) && v.offset_at(0, x as f64) == i
                }));
                c.eq("proportional status column", v.status_bar_info().position, format!("行 1, 桁 {}", sample.len() + 1));
                c.check("proportional row renders", v.render().is_ok());
                set_text(v, "i\tW");
                c.eq("proportional tab stop", v.visual_of(2), (0, (v.m().cells_per_space * v.tab_width) as f64));
                set_text(v, &original);
            }
        });
    }
    c.check("restore font filter", prefs::click_control(dlg, prefs::ID_MONOSPACED_ONLY));
    if let Some(name) = proportional {
        c.eq("filter preserves primary font", settings::current().font_name, name.clone());
        c.eq("filter preserves fallback", settings::current().japanese_font_name, name.clone());
        c.eq("filtered selection remains visible", prefs::control_text(dlg, prefs::ID_FONT_NAME), Some(format!("{name}（使用中）")));
    }
    prefs::select_combo_by_index(dlg, prefs::ID_FONT_NAME, 0);
    prefs::select_combo_by_index(dlg, prefs::ID_JAPANESE_FONT, 0);
    view::with_view(view, |v| c.check("fixed grid restored", !v.m().proportional && v.layout.params().ascii_width == CELLS_PER_HALF));
    c.eq("no extra primary entries", prefs::combo_items(dlg, prefs::ID_FONT_NAME), mono_items);
    c.eq("no extra fallback entries", prefs::combo_items(dlg, prefs::ID_JAPANESE_FONT), jp_items.clone());
    if jp_items.len() >= 2 {
        let chosen_jp = jp_items[1].clone();
        c.check("prefs select japanese font", prefs::select_combo_by_index(dlg, prefs::ID_JAPANESE_FONT, 1));
        c.eq("prefs japanese font saved", settings::current().japanese_font_name, chosen_jp.clone());
        view::with_view(view, |v| {
            c.check("view cjk fallback starts with chosen japanese font", v.fonts.cjk_families.starts_with(&chosen_jp));
        });
    }

    // Font size edit + clamping (8..=48).
    c.check("prefs set font size 18", prefs::set_edit_value(dlg, prefs::ID_FONT_SIZE_EDIT, "18"));
    c.eq("prefs font size 18", settings::current().font_size, 18.0);
    view::with_view(view, |v| c.eq("view font size 18", v.font_size, 18.0));
    c.check("prefs clamp font size high", prefs::set_edit_value(dlg, prefs::ID_FONT_SIZE_EDIT, "99"));
    c.eq("prefs font size clamped to 48", settings::current().font_size, 48.0);
    c.check("prefs clamp font size low", prefs::set_edit_value(dlg, prefs::ID_FONT_SIZE_EDIT, "2"));
    c.eq("prefs font size clamped to 8", settings::current().font_size, 8.0);
    c.check("prefs restore font size 13", prefs::set_edit_value(dlg, prefs::ID_FONT_SIZE_EDIT, "13"));

    // Line spacing, ligatures, full-width grid.
    c.check("prefs line spacing 1.50", prefs::select_combo_by_text(dlg, prefs::ID_LINE_SPACING, "1.50"));
    c.eq("prefs line spacing saved", settings::current().line_spacing, 1.5);
    c.check("prefs toggle ligatures", prefs::click_control(dlg, prefs::ID_LIGATURES));
    c.check("prefs ligatures enabled", settings::current().use_ligatures);
    c.check("prefs toggle full width grid", prefs::click_control(dlg, prefs::ID_FULL_WIDTH_GRID));
    c.check("prefs full width grid enabled", settings::current().full_width_grid);
    view::with_view(view, |v| c.check("view widths full width grid", v.widths.full_width_grid()));

    // Editor tab controls.
    view::with_view(view, |v| v.set_language(None));
    c.check("prefs tab width 2", prefs::set_edit_value(dlg, prefs::ID_TAB_WIDTH_EDIT, "2"));
    c.eq("prefs tab width saved", settings::current().tab_width, 2);
    view::with_view(view, |v| c.eq("view tab width updated", v.tab_width, 2));
    c.check("prefs toggle soft tabs", prefs::click_control(dlg, prefs::ID_SOFT_TABS));
    c.check("prefs soft tabs saved", settings::current().soft_tabs);
    view::with_view(view, |v| c.check("view soft tabs updated", v.soft_tabs));
    c.check("prefs toggle auto indent", prefs::click_control(dlg, prefs::ID_AUTO_INDENT));
    c.check("prefs auto indent toggled off", !settings::current().auto_indent);

    // Pairs while typing, and tidying before a save; both are off at first.
    view::with_view(view, |v| {
        set_text(v, "");
        v.type_text("(");
        c.eq("no pairs by default", text(v), "(".to_string());
        set_text(v, "a  ");
        v.tidy_for_save();
        c.eq("no tidying by default", text(v), "a  ".to_string());
    });
    for (id, name) in [(prefs::ID_AUTO_PAIRS, "pairs"), (prefs::ID_TRIM_ON_SAVE, "trim"), (prefs::ID_FINAL_NEWLINE, "final newline")] {
        c.check(&format!("prefs toggle {name}"), prefs::click_control(dlg, id));
    }
    view::with_view(view, |v| {
        set_text(v, "");
        v.type_text("(");
        c.eq("types a pair", (text(v), v.head()), ("()".to_string(), 1));
        v.type_text(")");
        c.eq("steps over the closing bracket", (text(v), v.head()), ("()".to_string(), 2));
        v.set_caret(1, false);
        v.key(VK_BACK, false, false);
        c.eq("backspace removes the pair", text(v), String::new());
        set_text(v, "a  ");
        v.tidy_for_save();
        c.eq("tidies for saving", text(v), "a\n".to_string());
    });
    for (id, name) in [(prefs::ID_AUTO_PAIRS, "pairs"), (prefs::ID_TRIM_ON_SAVE, "trim"), (prefs::ID_FINAL_NEWLINE, "final newline")] {
        c.check(&format!("prefs toggle {name} back"), prefs::click_control(dlg, id));
    }
    for (id, name) in [(prefs::ID_BRACKETS, "bracket marks"), (prefs::ID_SAME_WORD, "same word marks")] {
        c.check(&format!("prefs toggle {name}"), prefs::click_control(dlg, id));
    }
    c.check("prefs marks off", !settings::current().highlight_brackets && !settings::current().highlight_same_word);

    c.check("prefs toggle wrap lines", prefs::click_control(dlg, prefs::ID_WRAP_LINES));
    c.check("prefs wrap lines saved", settings::current().wrap_lines);
    view::with_view(view, |v| c.check("view wrap updated", v.is_wrapping()));

    c.check("prefs page guide edit initially disabled", prefs::control_enabled(dlg, prefs::ID_PAGE_GUIDE_EDIT) == Some(false));
    c.check("prefs toggle page guide", prefs::click_control(dlg, prefs::ID_PAGE_GUIDE));
    c.check("prefs page guide edit enabled", prefs::control_enabled(dlg, prefs::ID_PAGE_GUIDE_EDIT) == Some(true));
    c.check("prefs set page guide col 100", prefs::set_edit_value(dlg, prefs::ID_PAGE_GUIDE_EDIT, "100"));
    view::with_view(view, |v| c.eq("view page guide col 100", v.display.page_guide, Some(100)));

    c.check("prefs toggle scroll past end", prefs::click_control(dlg, prefs::ID_SCROLL_PAST_END));
    c.check("prefs scroll past end off", !settings::current().scroll_past_end);
    c.check("prefs toggle caret blink", prefs::click_control(dlg, prefs::ID_CARET_BLINK));
    c.check("prefs caret blink off", !settings::current().caret_blink);
    c.check("prefs caret width thick", prefs::select_combo_by_index(dlg, prefs::ID_CARET_WIDTH, 2));
    view::with_view(view, |v| c.eq("view caret width 3", v.display.caret_width, 3.0));

    // Invisibles checkboxes.
    c.check("prefs toggle inv spaces", prefs::click_control(dlg, prefs::ID_INV_SPACES));
    c.check("prefs toggle inv eof", prefs::click_control(dlg, prefs::ID_INV_EOF));
    c.check("prefs invisibles saved", settings::current().invisibles.spaces && settings::current().invisibles.end_of_file);

    // Files tab controls.
    c.check("prefs default encoding Shift_JIS", prefs::select_combo_by_text(dlg, prefs::ID_DEFAULT_ENCODING, "Shift_JIS"));
    c.eq("prefs encoding saved", settings::current().default_encoding, TextEncoding::ShiftJis);
    c.check("prefs default eol LF", prefs::select_combo_by_text(dlg, prefs::ID_DEFAULT_EOL, "LF"));
    c.eq("prefs eol saved", settings::current().default_line_ending, LineEnding::Lf);
    c.check("prefs toggle status bar", prefs::click_control(dlg, prefs::ID_SHOW_STATUS_BAR));
    c.check("prefs status bar off", !settings::current().show_status_bar);
    c.check("prefs large file threshold 128", prefs::set_edit_value(dlg, prefs::ID_LARGE_FILE_EDIT, "128"));
    c.eq("prefs large file threshold saved", settings::current().large_file_threshold_mb, 128);

    // Verify settings.json on disk matches current settings.
    if let Some(path) = settings::settings_path() {
        let on_disk = fs::read(&path)
            .ok()
            .and_then(|b| AppSettings::decode_merging_with_defaults(&b, &AppSettings::default_for(Platform::Windows)));
        c.eq("settings.json on disk matches dialog edits", on_disk, Some(settings::current()));
    } else {
        c.check("settings_path available", false);
    }

    // Reset defaults button restores all fields and syncs dialog controls.
    c.check("prefs reset defaults", prefs::click_control(dlg, prefs::ID_RESET_DEFAULTS));
    c.eq("prefs appearance combo reset to System", prefs::combo_selected_index(dlg, prefs::ID_APPEARANCE), Some(0));
    c.eq("prefs tab width text restored", prefs::control_text(dlg, prefs::ID_TAB_WIDTH_EDIT), Some("4".to_string()));
    c.eq("prefs page guide unchecked", prefs::control_checked(dlg, prefs::ID_PAGE_GUIDE), Some(false));

    // 3. External settings.json modification detected by background directory watcher.
    if let Some(path) = settings::settings_path() {
        let mut ext = AppSettings::default_for(Platform::Windows);
        ext.font_size = 20.0;
        ext.tab_width = 6;
        ext.show_page_guide = true;
        ext.page_guide_column = 120;
        ext.wrap_lines = true;
        let json = ext.to_json_pretty().unwrap();
        let wrote = fs::write(&path, json.as_bytes()).is_ok();
        c.check("external settings.json written", wrote);

        let deadline = Instant::now() + Duration::from_secs(3);
        while settings::current().tab_width != 6 && Instant::now() < deadline {
            pump_messages_once();
            if settings::current().tab_width != 6 {
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        c.eq("watcher reloaded tab_width", settings::current().tab_width, 6);
        c.eq("watcher reloaded font_size", settings::current().font_size, 20.0);
        c.eq("watcher synced dialog tab width", prefs::control_text(dlg, prefs::ID_TAB_WIDTH_EDIT), Some("6".to_string()));
        c.eq("watcher synced dialog page guide", prefs::control_checked(dlg, prefs::ID_PAGE_GUIDE), Some(true));
        view::with_view(view, |v| {
            c.eq("watcher updated view font size", v.font_size, 20.0);
            c.eq("watcher updated view tab width", v.tab_width, 6);
            c.eq("watcher updated view page guide", v.display.page_guide, Some(120));
            c.check("watcher updated view wrap", v.is_wrapping());
        });

        // Broken JSON written externally must keep current settings untouched.
        let before_broken = settings::current();
        c.check("broken settings.json written", fs::write(&path, b"{ broken json").is_ok());
        let settle = Instant::now() + Duration::from_millis(250);
        while Instant::now() < settle {
            pump_messages_once();
            std::thread::sleep(Duration::from_millis(15));
        }
        c.eq("reload_from_disk rejects broken json", settings::reload_from_disk(), settings::ReloadResult::InvalidOrUnreadable);
        c.eq("broken json keeps current settings", settings::current(), before_broken);
        view::with_view(view, |v| {
            c.eq("broken json keeps view tab width", v.tab_width, 6);
            c.eq("broken json keeps view font size", v.font_size, 20.0);
        });

        // A change saved outside that the watcher has not delivered yet survives a change made
        // here, and keys this version does not know are kept.
        let mut outside = settings::current();
        outside.tab_width = 7;
        let json = outside.to_json_pretty().unwrap().replacen('{', "{\n  \"futureKey\": true,", 1);
        let _ = fs::write(&path, json);
        settings::update(|s| s.show_line_numbers = !s.show_line_numbers);
        c.eq("outside change taken before saving", settings::current().tab_width, 7);
        let on_disk = fs::read_to_string(&path).unwrap_or_default();
        c.check("outside change kept on disk", on_disk.contains("\"tabWidth\": 7"));
        c.check("unknown key kept on disk", on_disk.contains("futureKey"));
        settings::update(|s| s.unknown.clear());

        // A fractional font size is kept when the box only commits the size it shows.
        settings::update(|s| s.font_size = 12.5);
        c.check("prefs font size box commits 13", prefs::set_edit_value(dlg, prefs::ID_FONT_SIZE_EDIT, "13"));
        c.eq("fractional font size kept", settings::current().font_size, 12.5);
        settings::update(|s| s.font_size = 13.0);

        // A tab width out of range in the file is held to 1-16.
        settings::update(|s| {
            s.language_overrides.insert("Rust".into(), LanguageOverride { tab_width: Some(usize::MAX), soft_tabs: Some(true), wrap_lines: None });
        });
        view::with_view(view, |v| {
            v.set_language(Some("Rust".into()));
            c.eq("huge tab width held to 16", v.tab_width, 16);
            v.set_language(None);
        });
        settings::update(|s| {
            s.language_overrides.remove("Rust");
        });
    }

    // A theme saved into the themes folder is picked up by the watcher.
    if let Some(tdir) = settings::themes_dir() {
        let mut watched = Theme::default_light().clone();
        watched.name = "Watched Theme".to_string();
        let _ = fs::write(tdir.join("Watched.json"), watched.to_json_pretty().unwrap());
        let deadline = Instant::now() + Duration::from_secs(3);
        let found = || settings::themes().iter().any(|t| t.name == "Watched Theme");
        while !found() && Instant::now() < deadline {
            pump_messages_once();
            std::thread::sleep(Duration::from_millis(15));
        }
        c.check("watcher loads a new theme", found());
        let _ = fs::remove_file(tdir.join("Watched.json"));
        let deadline = Instant::now() + Duration::from_secs(3);
        while found() && Instant::now() < deadline {
            pump_messages_once();
            std::thread::sleep(Duration::from_millis(15));
        }
        c.check("watcher drops a removed theme", !found());
    }

    // 4. User themes: sample theme, custom theme, same-name override, broken JSON ignored.
    let sample_res = prefs::create_sample_theme(false);
    c.check("sample theme created", sample_res.as_ref().is_ok_and(|p| p.is_file()));
    if let Ok(ref sample_path) = sample_res {
        let parsed = fs::read(sample_path).ok().and_then(|b| Theme::from_json_bytes(&b).ok());
        c.eq("sample theme matches Theme::sample()", parsed, Some(Theme::sample()));
    }
    c.check("My Theme in settings::themes", settings::themes().iter().any(|t| t.name == "My Theme"));
    c.check("My Theme in dark theme combo", prefs::combo_items(dlg, prefs::ID_DARK_THEME).iter().any(|n| n == "My Theme"));

    if let Some(tdir) = settings::themes_dir() {
        let mut custom_paper = Theme::default_light().clone();
        custom_paper.background = "#112233".to_string();
        let mut custom_light = Theme::default_light().clone();
        custom_light.name = "Custom Light".to_string();
        let _ = fs::write(tdir.join("PaperOverride.json"), custom_paper.to_json_pretty().unwrap());
        let _ = fs::write(tdir.join("CustomLight.json"), custom_light.to_json_pretty().unwrap());
        let _ = fs::write(tdir.join("Broken.json"), b"{ invalid");

        c.check("prefs reload themes button", prefs::click_control(dlg, prefs::ID_RELOAD_THEMES));
        c.check("Custom Light loaded", settings::themes().iter().any(|t| t.name == "Custom Light"));
        c.check(
            "Custom Light in theme menu",
            crate::commands::theme_list().iter().any(|(n, dark)| n == "Custom Light" && !dark),
        );
        c.check(
            "Custom Light in light theme combo",
            prefs::combo_items(dlg, prefs::ID_LIGHT_THEME).iter().any(|n| n == "Custom Light"),
        );
        settings::update(|s| {
            s.appearance = AppearanceMode::Light;
            s.light_theme = "Paper".to_string();
        });
        let want_bg = Rgba::parse_hex("#112233").unwrap().to_f32_rgba();
        view::with_view(view, |v| {
            c.check(
                "overridden Paper background applied to view",
                (v.colors.bg.r - want_bg[0]).abs() < 0.01
                    && (v.colors.bg.g - want_bg[1]).abs() < 0.01
                    && (v.colors.bg.b - want_bg[2]).abs() < 0.01,
            );
        });

        let _ = fs::remove_file(tdir.join("PaperOverride.json"));
        let _ = fs::remove_file(tdir.join("CustomLight.json"));
        let _ = fs::remove_file(tdir.join("Broken.json"));
        if let Ok(ref p) = sample_res {
            let _ = fs::remove_file(p);
        }
        c.check("prefs reload themes after cleanup", prefs::click_control(dlg, prefs::ID_RELOAD_THEMES));
        c.eq(
            "Paper background restored after removal",
            settings::active_theme().background,
            Theme::default_light().background.clone(),
        );
    }

    // 5. User syntaxes: custom language, detection, tokenization, reload after removal.
    if let Some(sdir) = settings::syntaxes_dir() {
        let _ = fs::create_dir_all(&sdir);
        let custom_lang = r##"{
            "name": "CustomToyLang",
            "extensions": ["toy"],
            "spans": [{"begin": "#%", "end": "", "token": "comment"}],
            "keywords": ["toykw"],
            "commentPrefix": "#%"
        }"##;
        let _ = fs::write(sdir.join("CustomToyLang.json"), custom_lang);
        let _ = fs::write(sdir.join("BrokenSyntax.json"), b"{ not json");

        c.check("prefs reload syntaxes button", prefs::click_control(dlg, prefs::ID_RELOAD_SYNTAXES));
        c.check(
            "CustomToyLang in language menu",
            crate::commands::language_names().iter().any(|n| n == "CustomToyLang"),
        );
        c.eq(
            "CustomToyLang detected by extension",
            file::language_registry().detect("hello.toy", "").map(|l| l.name().to_string()),
            Some("CustomToyLang".to_string()),
        );
        view::with_view(view, |v| {
            set_text(v, "toykw #% note\n");
            v.set_language(Some("CustomToyLang".to_string()));
            c.eq("user syntax comment prefix", v.comment_prefix.clone(), Some("#%".to_string()));
            let (toks, _) = v.tokens_for(&[(0, b"toykw #% note")]);
            let kinds: Vec<TokenType> = toks[0].iter().map(|t| t.token_type).collect();
            c.check("user syntax keyword token", kinds.contains(&TokenType::Keyword));
            c.check("user syntax comment token", kinds.contains(&TokenType::Comment));
        });

        let _ = fs::remove_file(sdir.join("CustomToyLang.json"));
        let _ = fs::remove_file(sdir.join("BrokenSyntax.json"));
        c.check("prefs reload syntaxes after cleanup", prefs::click_control(dlg, prefs::ID_RELOAD_SYNTAXES));
        c.check(
            "CustomToyLang removed after reload",
            !crate::commands::language_names().iter().any(|n| n == "CustomToyLang"),
        );
        view::with_view(view, |v| {
            c.check("removed language drops highlighter", v.highlighter.is_none());
            v.set_language(None);
        });
    }

    // 6. Language overrides (`languageOverrides`): built-in defaults + custom override in settings.
    c.check("prefs reset before override test", prefs::click_control(dlg, prefs::ID_RESET_DEFAULTS));
    view::with_view(view, |v| {
        v.set_language(Some("Makefile".to_string()));
        c.check("Makefile override tab=8 hard tabs", v.tab_width == 8 && !v.soft_tabs);
        v.set_language(Some("YAML".to_string()));
        c.check("YAML override tab=2 soft tabs", v.tab_width == 2 && v.soft_tabs);
        v.set_language(Some("Python".to_string()));
        c.check("Python override tab=4 soft tabs", v.tab_width == 4 && v.soft_tabs);
        v.set_language(Some("Rust".to_string()));
        c.check("Rust default uses global tab=4 hard tabs", v.tab_width == 4 && !v.soft_tabs && !v.is_wrapping());
    });
    settings::update(|s| {
        s.language_overrides.insert(
            "Rust".to_string(),
            LanguageOverride {
                tab_width: Some(2),
                soft_tabs: Some(true),
                wrap_lines: Some(true),
            },
        );
    });
    view::with_view(view, |v| {
        c.eq("Rust custom override tab_width", v.tab_width, 2);
        c.check("Rust custom override soft_tabs", v.soft_tabs);
        c.check("Rust custom override wrap_lines", v.is_wrapping());
        set_text(v, "x");
        v.set_caret(0, false);
        v.key(VK_TAB, false, false);
        c.eq("Rust override tab inserts 2 spaces", text(v), "  x".to_string());
        v.set_language(None);
        c.eq("Plain text uses global tab_width", v.tab_width, 4);
        c.check("Plain text uses global soft_tabs", !v.soft_tabs);
        v.set_wrap(false);
    });

    // Clean up for subsequent selftest sections, and verify Esc closes the settings window.
    prefs::click_control(dlg, prefs::ID_RESET_DEFAULTS);
    let esc_msg = MSG {
        hwnd: dlg,
        message: WM_KEYDOWN,
        wParam: WPARAM(VK_ESCAPE.0 as usize),
        ..Default::default()
    };
    c.check("prefs Esc handled by dialog message", prefs::handle_dialog_message(&esc_msg));
    pump_messages_once();
    c.check("prefs window closed by Esc", prefs::window_hwnd().is_none());
}

/// The editor's own scroll bars (stage 5e): lanes, thumb travel, track paging and thumb drags.
fn scroll_bar_checks(c: &mut Checks, v: &mut View) {
    use crate::scrollbar::{Axis, LANE};
    let saved = (v.display.always_scroll_bars, v.scroll_row, v.scroll_sub);
    let near = |a: f32, b: f32| (a - b).abs() < 0.5;
    let (ww, wh) = v.window_size();
    v.display.always_scroll_bars = true;
    let (cw, ch) = v.client_size();
    c.check("scroll bars: a lane at the right", near(cw, ww - LANE));
    c.check("scroll bars: a lane at the bottom unless wrapping", near(ch, if v.wrap { wh } else { wh - LANE }));
    c.check("scroll bars: text ends before the lane", v.text_right() <= ww - LANE + 0.01);
    c.check("scroll bars: vertical bar needed", v.max_top_row() > 0 && v.scroll_bar(Axis::Vertical).is_some());
    v.scroll_row = v.max_top_row();
    v.scroll_sub = 0.0;
    if let Some(b) = v.scroll_bar(Axis::Vertical) {
        c.check("scroll bars: thumb ends at the track's end at the last top row", near(b.thumb.bottom, b.track.bottom));
        c.check("scroll bars: vertical bar in the right lane", b.track.left >= ww - LANE - 0.01 && b.track.right <= ww + 0.01);
    }
    v.scroll_row = 0;
    if let Some(b) = v.scroll_bar(Axis::Vertical) {
        c.check("scroll bars: thumb at the track's start at the top", near(b.thumb.top, b.track.top));
        c.check("scroll bars: thumb shorter than the track", b.thumb.bottom - b.thumb.top < b.track.bottom - b.track.top);
        let s = v.scale();
        let mid_x = (b.thumb.left + b.thumb.right) / 2.0;
        let on_thumb = v.scroll_bar_at(mid_x, (b.thumb.top + b.thumb.bottom) / 2.0);
        c.check("scroll bars: hit on the thumb", on_thumb == Some((Axis::Vertical, true)));
        let below = (b.thumb.bottom + b.track.bottom) / 2.0;
        c.check("scroll bars: hit on the track", v.scroll_bar_at(mid_x, below) == Some((Axis::Vertical, false)));
        c.check("scroll bars: text is not a bar", v.scroll_bar_at(v.gutter_width() + 20.0, below).is_none());
        // A press on the track below the thumb pages down.
        let pressed = v.scroll_bar_press((mid_x * s) as i32, (below * s) as i32, 0, false);
        c.check("scroll bars: track press pages down", pressed && v.scroll_row > 0 && v.scroll_row <= v.visible_rows());
        // Dragging the thumb past the track's end reaches the last top row.
        v.scroll_row = 0;
        v.scroll_sub = 0.0;
        let grab = (b.thumb.top + 2.0) * s;
        c.check("scroll bars: thumb press starts a drag", v.scroll_bar_press((mid_x * s) as i32, grab as i32, 0, false));
        v.scroll_bar_drag((mid_x * s) as i32, ((b.track.bottom + 50.0) * s) as i32);
        c.eq("scroll bars: drag to the end reaches the last top row", v.scroll_row, v.max_top_row());
        v.scroll_bar_drag((mid_x * s) as i32, grab as i32);
        c.check("scroll bars: drag back returns to the top", v.scroll_row == 0 && v.scroll_sub < 0.01);
        c.check("scroll bars: release ends the drag", v.scroll_bar_release() && !v.scroll_bar_release());
        // The lane above the track (beside the ruler) is not text: a press there does nothing.
        c.check("scroll bars: the right lane is a lane", v.on_scroll_lane(((ww - 2.0) * s) as i32, s as i32));
        c.check("scroll bars: text is not a lane", !v.on_scroll_lane(((v.gutter_width() + 20.0) * s) as i32, (below * s) as i32));
        if v.ruler_height() > 2.0 {
            v.scroll_row = 3;
            let took = v.scroll_bar_press(((ww - 2.0) * s) as i32, s as i32, 0, false);
            c.check("scroll bars: a press on the lane beside the ruler is taken and does nothing", took && v.scroll_row == 3);
        }
    }
    c.check("render with scroll bar lanes", v.render().is_ok());
    // Over the text: no lanes, and the bars hide until scrolling shows them.
    v.display.always_scroll_bars = false;
    let (cw, ch) = v.client_size();
    c.check("overlay scroll bars: no lanes", near(cw, ww) && near(ch, wh));
    v.note_scroll_position();
    v.scroll_row = 1;
    c.check("overlay scroll bars: scrolling shows them", v.note_scroll_position() && v.bars_visible());
    c.check("render with overlay scroll bars", v.render().is_ok());
    if let Some(b) = v.scroll_bar(Axis::Vertical) {
        let s = v.scale();
        let (px, py) = ((((b.track.left + b.track.right) / 2.0) * s) as i32, ((b.track.bottom - 2.0) * s) as i32);
        v.bars.shown_until = None;
        v.bars.hover = None;
        c.check("overlay scroll bars: a hidden bar lets the press through", !v.scroll_bar_press(px, py, 0, false));
        v.scroll_bar_hover(px, py);
        c.check("overlay scroll bars: the pointer near the edge lights the bar", v.bars.hover == Some(Axis::Vertical) && v.bars_visible());
        c.check("overlay scroll bars: no fade timer while lit", !v.scroll_bars_tick());
        let shift = windows::Win32::System::SystemServices::MK_SHIFT.0 as usize;
        c.check("overlay scroll bars: Shift+press selects text", !v.scroll_bar_press(px, py, shift, false));
        c.check("overlay scroll bars: Alt+press selects text", !v.scroll_bar_press(px, py, 0, true));
        let row = v.scroll_row;
        c.check("overlay scroll bars: a plain press on a lit bar pages", v.scroll_bar_press(px, py, 0, false) && v.scroll_row != row);
        v.scroll_bar_leave();
        c.check("overlay scroll bars: leaving puts the bar out and fades it", v.bars.hover.is_none() && v.scroll_bars_tick());
    }
    v.display.always_scroll_bars = saved.0;
    v.scroll_row = saved.1;
    v.scroll_sub = saved.2;
}
