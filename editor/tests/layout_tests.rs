use std::time::Duration;

use lightwrite_core::layout::LayoutParams;
use lightwrite_core::model::{EditKind, TextEdit, TextModel};
use lightwrite_core::PieceTable;
use lightwrite_editor::layout::{EditorLayout, Overlay, Widths};

const HALF: usize = 6;

fn model(text: &str) -> TextModel {
    let mut m = TextModel::new(PieceTable::new());
    m.apply(&[TextEdit::new(0..0, text)], EditKind::Other);
    m
}

fn wrap(cols: usize) -> LayoutParams {
    LayoutParams::new(4, Some(cols * HALF), HALF)
}

fn text() -> String {
    format!("{}\nbb\n{}", "a".repeat(100), "あ".repeat(30))
}

#[test]
fn unwrapped_rows_are_lines() {
    let m = model(&text());
    let w = Widths::new(false, None);
    let l = EditorLayout::new(LayoutParams::new(4, None, HALF), m.table(), &w);
    assert!(!l.is_wrapping());
    assert_eq!(l.total_rows(m.table()), 3);
    assert_eq!(l.first_row(2), 2);
    let p = l.position(99, m.table());
    assert_eq!((p.line, p.sub), (2, 0));
}

#[test]
fn wrapping_splits_long_lines() {
    let m = model(&text());
    let w = Widths::new(false, None);
    // 40 half-width columns: 100 "a" take 3 rows, 30 full-width "あ" take 2.
    let l = EditorLayout::new(wrap(40), m.table(), &w);
    assert!(!l.is_measuring_wrap(m.table()));
    assert_eq!(l.row_count(0), 3);
    assert_eq!(l.row_count(1), 1);
    assert_eq!(l.row_count(2), 2);
    assert_eq!(l.total_rows(m.table()), 6);
    assert_eq!(l.first_row(2), 4);
    let p = l.position(5, m.table());
    assert_eq!((p.line, p.sub), (2, 1));
}

#[test]
fn geometry_of_a_wrapped_line() {
    let m = model(&text());
    let w = Widths::new(false, None);
    let mut l = EditorLayout::new(wrap(40), m.table(), &w);
    let e = l.entry(0, m.table(), &w);
    assert_eq!(l.cell_and_row(&e, 45, &w), (45 * HALF, 1));
    // Cells count from the line start; a cell on another row lands at that row's nearest end.
    assert_eq!(l.byte_at(&e, 1, (45 * HALF) as f64, &w), 45);
    assert_eq!(l.byte_at(&e, 1, (5 * HALF) as f64, &w), 40);
    assert_eq!(EditorLayout::row_start(&e, 2).byte, 80);
    let e = l.entry(2, m.table(), &w);
    // The 21st "あ" starts the second row.
    assert_eq!(l.cell_and_row(&e, 20 * 3, &w).1, 1);
}

#[test]
fn edits_update_rows_and_cached_lines() {
    let mut m = model(&text());
    let w = Widths::new(false, None);
    let mut l = EditorLayout::new(wrap(40), m.table(), &w);
    let _ = l.entry(2, m.table(), &w);
    // Two new lines at the top: the cached line 2 moves to 4, and the rows follow.
    let r = m.apply(&[TextEdit::new(0..0, "x\ny\n")], EditKind::Other);
    l.apply(r.change.unwrap(), m.table(), &w);
    assert_eq!(l.total_rows(m.table()), 8);
    assert_eq!(l.row_count(4), 2);
    let e = l.entry(4, m.table(), &w);
    assert_eq!(e.bytes, "あ".repeat(30).into_bytes());
    // Joining the long line with "bb" keeps it at 3 rows (102 columns).
    let start = m.table().len() - "あ".repeat(30).len() - "bb\n".len() - 1;
    let r = m.apply(&[TextEdit::new(start..start + 1, "")], EditKind::Other);
    l.apply(r.change.unwrap(), m.table(), &w);
    assert_eq!(l.row_count(2), 3);
    assert_eq!(l.total_rows(m.table()), 7);
}

#[test]
fn overlay_is_drawn_in_its_line_only() {
    let m = model(&text());
    let w = Widths::new(false, None);
    let mut l = EditorLayout::new(LayoutParams::new(4, None, HALF), m.table(), &w);
    l.set_overlay(Some(Overlay { line: 1, at: 1, bytes: "かな".as_bytes().to_vec() }), m.table(), &w);
    assert_eq!(l.entry(1, m.table(), &w).bytes, "bかなb".as_bytes());
    l.set_overlay(None, m.table(), &w);
    assert_eq!(l.entry(1, m.table(), &w).bytes, b"bb");
}

#[test]
fn wrapped_rows_count_the_overlay() {
    let m = model(&text());
    let w = Widths::new(false, None);
    let mut l = EditorLayout::new(wrap(40), m.table(), &w);
    assert_eq!(l.total_rows(m.table()), 6);
    // 39 columns of "b" push "bb" over the wrap width: line 1 takes 2 rows while it is shown.
    l.set_overlay(Some(Overlay { line: 1, at: 1, bytes: vec![b'x'; 39] }), m.table(), &w);
    assert_eq!(l.row_count(1), 2);
    assert_eq!(l.total_rows(m.table()), 7);
    assert_eq!(l.first_row(2), 5);
    // Moving to another line gives the rows back.
    l.set_overlay(Some(Overlay { line: 0, at: 0, bytes: vec![b'x'; 20] }), m.table(), &w);
    assert_eq!(l.row_count(1), 1);
    assert_eq!(l.row_count(0), 3);
    l.set_overlay(None, m.table(), &w);
    assert_eq!(l.total_rows(m.table()), 6);
}

#[test]
fn large_documents_are_measured_in_steps() {
    let line = format!("{}\n", "z".repeat(99));
    let m = model(&line.repeat(50_000)); // 5 MB, above the at-once limit
    let w = Widths::new(false, None);
    let mut l = EditorLayout::new(wrap(40), m.table(), &w);
    assert!(l.is_measuring_wrap(m.table()));
    let mut steps = 0;
    while l.measure_step(m.table(), &w, Duration::from_millis(2)) {
        steps += 1;
        assert!(steps < 100_000);
    }
    assert!(!l.is_measuring_wrap(m.table()));
    assert_eq!(l.total_rows(m.table()), 50_000 * 3 + 1);
}

#[test]
fn measured_widths_are_registered_once() {
    use std::cell::Cell;
    use std::rc::Rc;
    let calls = Rc::new(Cell::new(0));
    let c = Rc::clone(&calls);
    // U+E000 (private use) has no known width: it is measured, then remembered.
    let w = Widths::new(
        false,
        Some(Box::new(move |_| {
            c.set(c.get() + 1);
            2 * HALF
        })),
    );
    assert_eq!(w.cells(0xE000), 2 * HALF);
    assert_eq!(w.cells(0xE000), 2 * HALF);
    assert_eq!(calls.get(), 1);
    assert_eq!(w.cells(b'a' as u32), HALF);
}
