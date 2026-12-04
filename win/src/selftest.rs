//! In-app checks (`LIGHTWRITE_SELFTEST=1`) and the benchmark (`LIGHTWRITE_BENCH_FILE=path`).
//! Both run in a real window on the UI thread, log to `LIGHTWRITE_LOG`, close their windows and
//! leave the result in the process exit code.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use lightwrite_core::load::{LineEnding, TextEncoding};
use lightwrite_core::model::{EditKind, Selection};
use lightwrite_editor::commands::ClipboardKind;
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_LBUTTON, MK_SHIFT};
use lightwrite_core::save::{encode_to_vec, SaveError, SaveOptions};
use lightwrite_editor::document::{
    unencodable_warning_message, DocumentState, LoadWarning, ALL_ENCODINGS, ALL_LINE_ENDINGS,
};
use lightwrite_editor::settings::{AppSettings, Platform};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::Ime::{ATTR_INPUT, ATTR_TARGET_CONVERTED};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::commands::Command;
use crate::grep::{TestFormValues, TestResultRow};
use crate::ime::CompUpdate;
use crate::text::CELLS_PER_HALF;
use crate::util::log;
use crate::view::View;
use crate::{app, clipboard, file, frame, grep, statusbar, view};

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
    let hwnd = frame::open(None)?;
    let view = frame::view_of(hwnd).ok_or_else(|| Error::new(E_FAIL, "no view"))?;
    let mut c = Checks { failed: 0, run: 0 };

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
    display_checks(hwnd, view, &mut c);
    grep_checks(hwnd, view, &mut c);
    dnd_checks(view, &mut c);
    shell_checks(&mut c);
    manifest_checks(&mut c);

    log(&format!("selftest: {} checks, {} failed", c.run, c.failed));
    app::set_exit_code(if c.failed == 0 { 0 } else { 1 });
    close(hwnd);
    Ok(())
}

/// Syntax highlighting, toggle comment through the language, and the display settings (4g).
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
        .position(|(n, dark)| !dark && *n != with_settings(|s| s.light_theme.clone()))
    {
        let name = list[i].0;
        crate::settings::update(|s| s.light_theme = name.to_string());
        c.eq(
            "light theme chosen",
            with_settings(|s| s.light_theme.clone()),
            name.to_string(),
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

    // 5. Duplicate creates a clean untitled window with copied text and metadata.
    if let Some((dup_table, dup_doc)) = view::snapshot_for_duplicate(view) {
        if let Ok(dup_frame) = frame::open_duplicated(dup_table, dup_doc) {
            if let Some(dup_view) = frame::view_of(dup_frame) {
                view::with_view(dup_view, |v| {
                    c.check("duplicate has no path", v.path.is_none());
                    c.check("duplicate is clean", !v.is_dirty());
                    c.eq("duplicate text", text(v), "a\nb\nc\n".to_string());
                    c.eq("duplicate line ending", v.doc.line_ending, LineEnding::Crlf);
                });
            }
            frame::force_close(dup_frame);
        } else {
            c.check("open_duplicated succeeds", false);
        }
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

fn pump_messages_once() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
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

    // 6. Persistence: grep.json saved on search start and restored on reopen.
    c.check("grep.json written", prefs_path.is_file());
    let custom_vals = TestFormValues {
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
        let cancel_vals = TestFormValues {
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
    for key in [r"Applications\lightwrite.exe", r"*\OpenWithList\lightwrite.exe", r"*\shell\LightWrite.Open", r"Directory\shell\LightWrite.Grep", r"Directory\Background\shell\LightWrite.Grep"] {
        c.check(&format!("unregistered {key}"), !shell::exists(&format!(r"{root}\{key}")));
    }
    c.check("other keys kept", shell::exists(&format!(r"{root}\Other\Applications\lightwrite.exe")));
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
        c.check("move the text", v.move_ranges(std::slice::from_ref(&(0..6)), "alpha ", end.0 + 50, end.1));
        c.eq("moved text", text(v), "beta\ngammaalpha ".to_string());
        c.eq("moved text selected", sel(v), vec![(10, 16)]);
        v.command(Command::Undo);
        c.eq("undo the move", text(v), "alpha beta\ngamma".to_string());
        // Backwards, from two selections.
        let start = point_of(v, 0);
        c.check("move two ranges back", v.move_ranges(&[6..10, 11..16], "beta\ngamma", start.0 - 5, start.1));
        c.eq("moved back", text(v), "beta\ngammaalpha \n".to_string());
        c.eq("moved back selected", sel(v), vec![(0, 10)]);
        // Onto itself: nothing happens.
        set_text(v, "alpha beta");
        let inside = point_of(v, 2);
        c.check("drop on itself", !v.move_ranges(std::slice::from_ref(&(0..5)), "alpha", inside.0, inside.1));
        c.eq("drop on itself keeps the text", text(v), "alpha beta".to_string());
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
