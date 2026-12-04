//! In-app checks (`LIGHTWRITE_SELFTEST=1`) and the benchmark (`LIGHTWRITE_BENCH_FILE=path`).
//! Both run in a real window on the UI thread, log to `LIGHTWRITE_LOG`, close their windows and
//! leave the result in the process exit code.

use std::path::PathBuf;
use std::time::Instant;

use lightwrite_core::load::{LineEnding, TextEncoding};
use lightwrite_core::model::{EditKind, Selection};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::Ime::{ATTR_INPUT, ATTR_TARGET_CONVERTED};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::commands::Command;
use crate::util::log;
use crate::ime::CompUpdate;
use crate::text::CELLS_PER_HALF;
use crate::view::View;
use crate::{app, clipboard, frame, view};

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
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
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

pub fn start() -> Result<()> {
    let hwnd = frame::open(None)?;
    let view = frame::view_of(hwnd).ok_or_else(|| Error::new(E_FAIL, "no view"))?;
    let mut c = Checks { failed: 0, run: 0 };

    view::with_view(view, |v| {
        // A new document saves with Windows line endings.
        c.eq("new document line ending", v.file.line_ending, LineEnding::Crlf);
        c.check("new document is UTF-8", v.file.encoding == TextEncoding::Utf8 && !v.file.has_bom);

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

    log(&format!("selftest: {} checks, {} failed", c.run, c.failed));
    app::set_exit_code(if c.failed == 0 { 0 } else { 1 });
    close(hwnd);
    Ok(())
}

thread_local! {
    static BENCH: std::cell::RefCell<Option<(HWND, PathBuf, f64)>> = const { std::cell::RefCell::new(None) };
}

/// Opens the file, then measures once the message loop runs (drawing before it is not representative).
pub fn start_bench(path: PathBuf) -> Result<()> {
    let t0 = Instant::now();
    let hwnd = frame::open(Some(path.clone()))?;
    let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
    BENCH.with(|b| *b.borrow_mut() = Some((hwnd, path, open_ms)));
    unsafe { SetTimer(None, 0, 500, Some(bench_timer)) };
    Ok(())
}

extern "system" fn bench_timer(_: HWND, _: u32, id: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, id);
    }
    let Some((hwnd, path, open_ms)) = BENCH.with(|b| b.borrow_mut().take()) else { return };
    let Some(view) = frame::view_of(hwnd) else { return };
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
