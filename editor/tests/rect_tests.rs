use lightwrite_core::layout::{CellWidthTable, LayoutParams, CELLS_PER_HALF};
use lightwrite_core::{PieceTable, Selection, TextModel};
use lightwrite_editor::commands::ClipboardKind;
use lightwrite_editor::rect::{
    apply_extend_rect, extend_rect, rect_caret_offset, rect_copy, rect_cut, rect_delete,
    rect_insert_tab, rect_paste, rect_replace, rect_selections, RectSelection,
};

fn model_with(s: &str) -> TextModel {
    TextModel::new(PieceTable::from_string(s))
}

#[test]
fn proportional_rect_keeps_measured_columns_while_unwrapping() {
    let mut model = model_with("WiiiW\nWiiiW");
    let params = LayoutParams::new(4, Some(1120), 280).with_proportional(true);
    let width = |v| if v == 'i' as u32 { 264 } else { 834 };
    let rect = RectSelection::new(0, 834.0, 1, 1626.0);
    assert_eq!(rect_copy(model.table(), rect, params, width).text, "iii\niii");
    let result = rect_replace(&mut model, rect, "W", params, width);
    assert_eq!(model.table().string(), "WWW\nWWW");
    assert_eq!(result.rect.cells(), (1668, 1668));
}

#[test]
fn selftest_box_selection_scenarios() {
    // Ported directly from Sources/LightWrite/SelfTest.swift ("Box selection").
    let widths = CellWidthTable::new(true);
    let params = LayoutParams::new(4, None, CELLS_PER_HALF);
    let u = CELLS_PER_HALF as f64;
    let w = |v: u32| widths.cells(v);

    let mut m = model_with("abc\ndef\nghi");
    let r = RectSelection::new(0, 1.0 * u, 2, 2.0 * u);
    let sels = rect_selections(m.table(), r, params, w);
    assert_eq!(sels.len(), 3);

    let copied = rect_copy(m.table(), r, params, w);
    assert_eq!(copied.kind, ClipboardKind::Rectangular);
    assert_eq!(copied.text, "b\ne\nh");

    let res = rect_replace(&mut m, r, "XY", params, w);
    assert_eq!(m.table().string(), "aXYc\ndXYf\ngXYi");

    let res = rect_replace(&mut m, res.rect, "!", params, w);
    assert_eq!(m.table().string(), "aXY!c\ndXY!f\ngXY!i");

    let res = rect_delete(&mut m, res.rect, true, params, w).unwrap();
    assert_eq!(m.table().string(), "aXYc\ndXYf\ngXYi");
    assert_eq!(res.rect.cells(), (3 * CELLS_PER_HALF, 3 * CELLS_PER_HALF));

    // Virtual space padding on shorter lines.
    let mut m = model_with("ab\na\nabcd");
    let r = RectSelection::new(0, 3.0 * u, 2, 3.0 * u);
    rect_replace(&mut m, r, "|", params, w);
    assert_eq!(m.table().string(), "ab |\na  |\nabc|d");

    // Wide characters partially covered by the box are included completely.
    let m = model_with("漢字abc\nabcdef");
    let r = RectSelection::new(0, 1.0 * u, 1, 3.0 * u);
    let copied = rect_copy(m.table(), r, params, w);
    assert_eq!(copied.text, "漢字\nbc");
}

#[test]
fn extend_rect_and_upward_selection() {
    let widths = CellWidthTable::new(true);
    let params = LayoutParams::new(4, None, CELLS_PER_HALF);
    let w = |v: u32| widths.cells(v);

    let mut m = model_with("abcd\nefgh\nijkl");
    m.set_selections(vec![Selection::caret(6)]); // line 1, col 1 ('f')

    // Alt+Shift+Down starts rect from caret and moves head down 1 line.
    let r1 = apply_extend_rect(&mut m, None, 1, 0, params, w);
    assert_eq!(r1.rect.lines(), 1..=2);
    assert_eq!(r1.rect.cells(), (CELLS_PER_HALF, CELLS_PER_HALF));
    assert_eq!(m.selections().len(), 2);

    // Alt+Shift+Right widens by 1 half-width column.
    let r2 = apply_extend_rect(&mut m, Some(r1.rect), 0, 1, params, w);
    assert_eq!(r2.rect.cells(), (CELLS_PER_HALF, 2 * CELLS_PER_HALF));
    assert_eq!(rect_copy(m.table(), r2.rect, params, w).text, "f\nj");

    // Alt+Shift+Up twice moves head above anchor (line 0 < line 1).
    let r3 = extend_rect(m.table(), Some(r2.rect), Selection::caret(0), -2, 0, params, w);
    assert_eq!(r3.rect.anchor_line, 1);
    assert_eq!(r3.rect.head_line, 0);
    assert_eq!(r3.rect.lines(), 0..=1);
    // Primary selection (last) is on head_line (0), while copy stays in document line order.
    assert_eq!(r3.selections.last().unwrap().range(), 1..2);
    assert_eq!(rect_copy(m.table(), r3.rect, params, w).text, "b\nf");

    // Clamps at line 0 and column 0.
    let r4 = extend_rect(m.table(), Some(r3.rect), Selection::caret(0), -10, -10, params, w);
    assert_eq!(r4.rect.head_line, 0);
    assert_eq!(r4.rect.head_cell, 0.0);
}

#[test]
fn rect_delete_wide_virtual_space_and_forward() {
    let widths = CellWidthTable::new(true);
    let params = LayoutParams::new(4, None, CELLS_PER_HALF);
    let u = CELLS_PER_HALF as f64;
    let w = |v: u32| widths.cells(v);

    // Backward delete at column 0 returns None (beep).
    let mut m = model_with("ab\ncd");
    let r = RectSelection::new(0, 0.0, 1, 0.0);
    assert!(rect_delete(&mut m, r, true, params, w).is_none());

    // Forward delete at column 0 deletes first char on each line.
    let res = rect_delete(&mut m, r, false, params, w).unwrap();
    assert_eq!(m.table().string(), "b\nd");
    assert_eq!(res.rect.cells(), (0, 0));

    // Backward delete on wide char removes the full wide char and snaps column caret to its start.
    let mut m = model_with("漢字\nabcd");
    let r = RectSelection::new(0, 2.0 * u, 1, 2.0 * u);
    let res = rect_delete(&mut m, r, true, params, w).unwrap();
    assert_eq!(m.table().string(), "字\nacd");
    assert_eq!(res.rect.cells(), (CELLS_PER_HALF, CELLS_PER_HALF));

    // Backward delete in virtual space moves caret left without editing.
    let mut m = model_with("a\nb");
    let r = RectSelection::new(0, 4.0 * u, 1, 4.0 * u);
    let res = rect_delete(&mut m, r, true, params, w).unwrap();
    assert!(res.apply.change.is_none());
    assert_eq!(m.table().string(), "a\nb");
    assert_eq!(res.rect.cells(), (3 * CELLS_PER_HALF, 3 * CELLS_PER_HALF));
}

#[test]
fn rect_cut_tab_and_paste() {
    let widths = CellWidthTable::new(true);
    let params = LayoutParams::new(4, None, CELLS_PER_HALF);
    let u = CELLS_PER_HALF as f64;
    let w = |v: u32| widths.cells(v);

    // Cut copies and removes box.
    let mut m = model_with("1234\n5678");
    let r = RectSelection::new(0, 1.0 * u, 1, 3.0 * u);
    let (payload, res) = rect_cut(&mut m, r, params, w);
    assert_eq!(payload.text, "23\n67");
    assert_eq!(m.table().string(), "14\n58");
    assert_eq!(rect_caret_offset(m.table(), res.rect, params, w), 4); // line 1, col 1

    // Soft tab in rect pads to next tab stop.
    let mut m = model_with("a\nb");
    let r = RectSelection::new(0, 1.0 * u, 1, 1.0 * u);
    let res = rect_insert_tab(&mut m, r, true, params, w);
    assert_eq!(m.table().string(), "a   \nb   ");
    assert_eq!(res.rect.cells(), (4 * CELLS_PER_HALF, 4 * CELLS_PER_HALF));

    // Rect paste extends past EOF and pads short lines.
    let mut m = model_with("abc\nd");
    m.set_selections(vec![Selection::caret(2)]); // line 0, col 2
    rect_paste(&mut m, None, "X\r\nY\r\nZ\r\n", params, w);
    assert_eq!(m.table().string(), "abXc\nd Y\n  Z");
    assert_eq!(m.selections(), &[Selection::caret(3)]);

    // Rect paste over non-empty rect clears box first.
    let mut m = model_with("1234\n5678");
    let r = RectSelection::new(0, 1.0 * u, 1, 3.0 * u);
    rect_paste(&mut m, Some(r), "AA\nBB", params, w);
    assert_eq!(m.table().string(), "1AA4\n5BB8");
}
