//! Rectangular (box / column) selection and editing (Swift `RectSelection` in
//! `EditorView.swift` and `EditorView+Commands.swift`).
//!
//! All cell positions are computed via [`lightwrite_core::LineLayout`] and
//! [`lightwrite_core::CellWalker`], accepting a character-width closure `Fn(u32) -> usize`
//! (e.g. `|v| table.cells(v)` for a [`lightwrite_core::CellWidthTable`]).

use std::ops::RangeInclusive;

use lightwrite_core::layout::{CellWalker, LayoutParams, LineLayout, Mark};
use lightwrite_core::{ApplyResult, EditKind, PieceTable, Selection, TextEdit, TextModel};

use crate::commands::{normalize_paste_newlines, ClipboardKind, ClipboardPayload};

/// Rectangular (box) selection in logical-line and layout-cell coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectSelection {
    pub anchor_line: usize,
    pub anchor_cell: f64,
    pub head_line: usize,
    pub head_cell: f64,
}

impl RectSelection {
    pub const fn new(anchor_line: usize, anchor_cell: f64, head_line: usize, head_cell: f64) -> Self {
        Self {
            anchor_line,
            anchor_cell,
            head_line,
            head_cell,
        }
    }

    /// Inclusive 0-based range of logical lines covered by this box.
    #[inline]
    pub fn lines(&self) -> RangeInclusive<usize> {
        self.anchor_line.min(self.head_line)..=self.anchor_line.max(self.head_line)
    }

    /// Number of lines covered by this box.
    #[inline]
    pub fn line_count(&self) -> usize {
        self.lines().end() - self.lines().start() + 1
    }

    /// Rounded `[start_cell, end_cell)` cell bounds (`start <= end`).
    #[inline]
    pub fn cells(&self) -> (usize, usize) {
        let lo = self.anchor_cell.min(self.head_cell).max(0.0).round() as usize;
        let hi = self.anchor_cell.max(self.head_cell).max(0.0).round() as usize;
        (lo, hi)
    }

    /// Width of the box in half-width columns (rounded up, matching `StatusBar.swift`).
    #[inline]
    pub fn column_width(&self, ascii_width: usize) -> usize {
        let (c0, c1) = self.cells();
        let unit = ascii_width.max(1);
        (c1 - c0).div_ceil(unit)
    }
}

/// Outcome of extending a rectangular selection via Alt+Shift+Arrow.
#[derive(Debug, Clone, PartialEq)]
pub struct RectExtendResult {
    pub rect: RectSelection,
    pub selections: Vec<Selection>,
    /// Byte offset on the head line to scroll into view.
    pub scroll_offset: usize,
}

/// Outcome of a rectangular edit (`rect_replace`, `rect_delete`, `rect_insert_tab`).
#[derive(Debug, Clone, PartialEq)]
pub struct RectEditResult {
    pub rect: RectSelection,
    pub apply: ApplyResult,
    /// Byte offset of the rectangular caret to scroll into view.
    pub caret_offset: usize,
}

#[inline]
fn unwrapped_params(params: LayoutParams) -> LayoutParams {
    let p = params.normalized();
    LayoutParams::new(p.tab_width, None, p.ascii_width)
}

#[inline]
fn spaces_for_cells(cells: usize, ascii_width: usize) -> usize {
    let unit = ascii_width.max(1);
    cells.div_ceil(unit)
}

fn line_layout<F>(
    table: &PieceTable,
    line: usize,
    params: LayoutParams,
    width: &F,
) -> (Vec<u8>, LineLayout)
where
    F: Fn(u32) -> usize,
{
    let bytes = table.line_bytes(line);
    let layout = LineLayout::new(&bytes, params, width);
    (bytes, layout)
}

/// Width of `s` in cells laid out from cell 0 (matching Swift `textCells(_:)`).
pub fn text_cells<F>(s: &str, params: LayoutParams, width: F) -> usize
where
    F: Fn(u32) -> usize,
{
    let p = unwrapped_params(params);
    let bytes = s.as_bytes();
    CellWalker::with_params(bytes, p, width).cell_at_byte(bytes.len(), Mark::new(0, 0))
}

/// Computes the cell position of `offset` on its logical line (`(line, cell)`).
pub fn line_and_cell_at_offset<F>(
    table: &PieceTable,
    offset: usize,
    params: LayoutParams,
    width: F,
) -> (usize, usize)
where
    F: Fn(u32) -> usize,
{
    let offset = offset.min(table.len());
    let line = table.line_at(offset);
    let ls = table.line_start(line);
    let rel = offset - ls;
    let p = unwrapped_params(params);
    let bytes = table.bytes_in(ls..offset);
    let cell = CellWalker::with_params(&bytes, p, width).cell_at_byte(rel, Mark::new(0, 0));
    (line, cell)
}

/// Converts a [`RectSelection`] into per-line byte [`Selection`]s, with `head_line`'s selection
/// placed last as the primary selection (matching Swift `rectSelections(_:)`).
pub fn rect_selections<F>(
    table: &PieceTable,
    rect: RectSelection,
    params: LayoutParams,
    width: F,
) -> Vec<Selection>
where
    F: Fn(u32) -> usize,
{
    let p = unwrapped_params(params);
    let (c0, c1) = rect.cells();
    let max_line = table.line_feeds();
    let start_line = (*rect.lines().start()).min(max_line);
    let end_line = (*rect.lines().end()).min(max_line);
    let head_line = rect.head_line.min(max_line);

    let mut out = Vec::with_capacity(end_line - start_line + 1);
    let mut primary = None;
    for line in start_line..=end_line {
        let (bytes, layout) = line_layout(table, line, p, &width);
        let (br, _, _) = layout.byte_range_for_cells(&bytes, p, &width, c0, c1);
        let ls = table.line_start(line);
        let sel = Selection::new(ls + br.start, ls + br.end);
        if line == head_line {
            primary = Some(sel);
        } else {
            out.push(sel);
        }
    }
    if let Some(p_sel) = primary {
        out.push(p_sel);
    }
    out
}

/// Byte offset of the primary rectangular caret on `rect.head_line` at `rect.cells().0`.
pub fn rect_caret_offset<F>(
    table: &PieceTable,
    rect: RectSelection,
    params: LayoutParams,
    width: F,
) -> usize
where
    F: Fn(u32) -> usize,
{
    let p = unwrapped_params(params);
    let line = rect.head_line.min(table.line_feeds());
    let (c0, _) = rect.cells();
    let (bytes, layout) = line_layout(table, line, p, &width);
    let (br, _, _) = layout.byte_range_for_cells(&bytes, p, &width, c0, c0);
    table.line_start(line) + br.start
}

/// Copies the text covered by `rect` in ascending line order, joined by `\n`.
pub fn rect_copy<F>(
    table: &PieceTable,
    rect: RectSelection,
    params: LayoutParams,
    width: F,
) -> ClipboardPayload
where
    F: Fn(u32) -> usize,
{
    let p = unwrapped_params(params);
    let (c0, c1) = rect.cells();
    let max_line = table.line_feeds();
    let start_line = (*rect.lines().start()).min(max_line);
    let end_line = (*rect.lines().end()).min(max_line);

    let mut parts = Vec::with_capacity(end_line - start_line + 1);
    for line in start_line..=end_line {
        let (bytes, layout) = line_layout(table, line, p, &width);
        let (br, _, _) = layout.byte_range_for_cells(&bytes, p, &width, c0, c1);
        let ls = table.line_start(line);
        parts.push(table.string_in((ls + br.start)..(ls + br.end)));
    }
    ClipboardPayload {
        text: parts.join("\n"),
        kind: ClipboardKind::Rectangular,
    }
}

/// Extends (or starts) a rectangular selection by `(d_line, d_cell)` half-width columns
/// (Alt+Shift+Arrow, matching Swift `extendRect(dLine:dCell:)`).
pub fn extend_rect<F>(
    table: &PieceTable,
    current_rect: Option<RectSelection>,
    primary_selection: Selection,
    d_line: isize,
    d_cell: isize,
    params: LayoutParams,
    width: F,
) -> RectExtendResult
where
    F: Fn(u32) -> usize,
{
    let p = unwrapped_params(params);
    let mut r = match current_rect {
        Some(existing) => existing,
        None => {
            let (line, cell) = line_and_cell_at_offset(table, primary_selection.head, p, &width);
            RectSelection::new(line, cell as f64, line, cell as f64)
        }
    };
    let max_line = table.line_feeds() as isize;
    r.head_line = (r.head_line as isize + d_line).clamp(0, max_line) as usize;
    r.head_cell = (r.head_cell.round() + (d_cell * p.ascii_width as isize) as f64).max(0.0);

    let selections = rect_selections(table, r, p, &width);
    let (bytes, layout) = line_layout(table, r.head_line, p, &width);
    let hc = r.head_cell.max(0.0) as usize;
    let (br, _, _) = layout.byte_range_for_cells(&bytes, p, &width, hc, hc);
    let scroll_offset = table.line_start(r.head_line) + br.start;

    RectExtendResult {
        rect: r,
        selections,
        scroll_offset,
    }
}

/// Applies [`extend_rect`] to `model`, updating its selections and breaking undo coalescing.
pub fn apply_extend_rect<F>(
    model: &mut TextModel,
    current_rect: Option<RectSelection>,
    d_line: isize,
    d_cell: isize,
    params: LayoutParams,
    width: F,
) -> RectExtendResult
where
    F: Fn(u32) -> usize,
{
    let primary = model.selections().last().copied().unwrap_or(Selection::caret(0));
    let res = extend_rect(model.table(), current_rect, primary, d_line, d_cell, params, width);
    model.set_selections(res.selections.clone());
    model.break_undo_coalescing();
    res
}

/// Plans replacing the contents of `rect` on each line with `text` (distributing lines when the
/// newline-split count matches the box line count, and padding shorter lines with virtual spaces).
pub fn plan_rect_replace<F>(
    table: &PieceTable,
    rect: RectSelection,
    text: &str,
    params: LayoutParams,
    width: F,
) -> (Vec<TextEdit>, RectSelection)
where
    F: Fn(u32) -> usize,
{
    let p = unwrapped_params(params);
    let (c0, c1) = rect.cells();
    let max_line = table.line_feeds();
    let start_line = (*rect.lines().start()).min(max_line);
    let end_line = (*rect.lines().end()).min(max_line);
    let line_count = end_line - start_line + 1;

    let parts: Vec<&str> = text.split('\n').collect();
    let per_line = if parts.len() == line_count {
        Some(parts.as_slice())
    } else {
        None
    };

    let mut edits = Vec::new();
    for (k, line) in (start_line..=end_line).enumerate() {
        let piece = per_line.map(|ps| ps[k]).unwrap_or(text);
        let (bytes, layout) = line_layout(table, line, p, &width);
        let ls = table.line_start(line);
        if layout.total_cells() < c0 {
            if piece.is_empty() {
                continue;
            }
            let end = table.line_end(line);
            let pad = " ".repeat(spaces_for_cells(c0 - layout.total_cells(), p.ascii_width));
            edits.push(TextEdit::new(end..end, format!("{pad}{piece}")));
        } else {
            let (br, _, _) = layout.byte_range_for_cells(&bytes, p, &width, c0, c1);
            edits.push(TextEdit::new((ls + br.start)..(ls + br.end), piece));
        }
    }

    let last_piece = per_line.and_then(|ps| ps.last().copied()).unwrap_or(text);
    let new_cell = (c0 + text_cells(last_piece, p, &width)) as f64;
    let new_rect = RectSelection::new(rect.anchor_line, new_cell, rect.head_line, new_cell);
    (edits, new_rect)
}

/// Replaces the contents of `rect` on `model` with `text` and collapses `rect` to a column caret
/// after the inserted text (matching Swift `rectReplace(_:)`).
pub fn rect_replace<F>(
    model: &mut TextModel,
    rect: RectSelection,
    text: &str,
    params: LayoutParams,
    width: F,
) -> RectEditResult
where
    F: Fn(u32) -> usize,
{
    let p = unwrapped_params(params);
    let (edits, new_rect) = plan_rect_replace(model.table(), rect, text, p, &width);
    let apply = model.apply(&edits, EditKind::Typing);
    let sels = rect_selections(model.table(), new_rect, p, &width);
    model.set_selections(sels);
    model.break_undo_coalescing();
    let caret_offset = rect_caret_offset(model.table(), new_rect, p, &width);
    RectEditResult {
        rect: new_rect,
        apply,
        caret_offset,
    }
}

/// Cuts the contents of `rect`, returning the clipboard payload and the updated rectangular state.
pub fn rect_cut<F>(
    model: &mut TextModel,
    rect: RectSelection,
    params: LayoutParams,
    width: F,
) -> (ClipboardPayload, RectEditResult)
where
    F: Fn(u32) -> usize,
{
    let payload = rect_copy(model.table(), rect, params, &width);
    let res = rect_replace(model, rect, "", params, &width);
    (payload, res)
}

/// Deletes backward or forward inside `rect` (matching Swift `rectDelete(backward:)`).
///
/// Returns `None` if `backward` is requested at column 0 (caller should beep).
pub fn rect_delete<F>(
    model: &mut TextModel,
    rect: RectSelection,
    backward: bool,
    params: LayoutParams,
    width: F,
) -> Option<RectEditResult>
where
    F: Fn(u32) -> usize,
{
    let p = unwrapped_params(params);
    let (c0, c1) = rect.cells();
    if c0 != c1 {
        return Some(rect_replace(model, rect, "", p, width));
    }
    if backward && c0 == 0 {
        return None;
    }

    let max_line = model.table().line_feeds();
    let start_line = (*rect.lines().start()).min(max_line);
    let end_line = (*rect.lines().end()).min(max_line);
    let head_line = rect.head_line.min(max_line);

    let mut edits = Vec::new();
    let mut new_cell = c0;
    for line in start_line..=end_line {
        let (bytes, layout) = line_layout(model.table(), line, p, &width);
        let needed = if backward { c0 } else { c0 + 1 };
        if layout.total_cells() < needed {
            continue;
        }
        let (br, sc, _) = if backward {
            layout.byte_range_for_cells(&bytes, p, &width, c0 - 1, c0)
        } else {
            layout.byte_range_for_cells(&bytes, p, &width, c0, c0 + 1)
        };
        if br.is_empty() {
            continue;
        }
        let ls = model.table().line_start(line);
        edits.push(TextEdit::new((ls + br.start)..(ls + br.end), ""));
        if backward && line == head_line {
            new_cell = sc;
        }
    }
    if backward && new_cell == c0 {
        new_cell = c0.saturating_sub(p.ascii_width);
    }
    let new_rect = RectSelection::new(
        rect.anchor_line,
        new_cell as f64,
        rect.head_line,
        new_cell as f64,
    );

    if edits.is_empty() {
        let final_rect = if backward { new_rect } else { rect };
        if backward {
            let sels = rect_selections(model.table(), final_rect, p, &width);
            model.set_selections(sels);
            model.break_undo_coalescing();
        }
        let caret_offset = rect_caret_offset(model.table(), final_rect, p, &width);
        return Some(RectEditResult {
            rect: final_rect,
            apply: ApplyResult {
                inserted: Vec::new(),
                change: None,
            },
            caret_offset,
        });
    }

    let kind = if backward {
        EditKind::DeleteBackward
    } else {
        EditKind::DeleteForward
    };
    let apply = model.apply(&edits, kind);
    let sels = rect_selections(model.table(), new_rect, p, &width);
    model.set_selections(sels);
    model.break_undo_coalescing();
    let caret_offset = rect_caret_offset(model.table(), new_rect, p, &width);
    Some(RectEditResult {
        rect: new_rect,
        apply,
        caret_offset,
    })
}

/// Inserts a tab (or soft-tab spaces up to the next tab stop) into `rect`
/// (matching Swift `insertTab` when `rect != nil`).
pub fn rect_insert_tab<F>(
    model: &mut TextModel,
    rect: RectSelection,
    soft_tabs: bool,
    params: LayoutParams,
    width: F,
) -> RectEditResult
where
    F: Fn(u32) -> usize,
{
    let p = unwrapped_params(params);
    if soft_tabs {
        let tab = p.tab_width;
        let spaces = tab - (rect.cells().0 / p.ascii_width) % tab;
        rect_replace(model, rect, &" ".repeat(spaces), p, width)
    } else {
        rect_replace(model, rect, "\t", p, width)
    }
}

/// Pastes rectangular text: one line per row starting at the caret column, padding shorter lines
/// and appending new lines past EOF if needed (matching Swift `rectPaste(_:)`).
///
/// Clears rectangular mode afterward and leaves a single caret at the end of the first pasted
/// piece.
pub fn rect_paste<F>(
    model: &mut TextModel,
    mut rect: Option<RectSelection>,
    raw_text: &str,
    params: LayoutParams,
    width: F,
) -> ApplyResult
where
    F: Fn(u32) -> usize,
{
    let p = unwrapped_params(params);
    if let Some(r) = rect {
        let (c0, c1) = r.cells();
        if c0 != c1 {
            let cleared = rect_replace(model, r, "", p, &width);
            rect = Some(cleared.rect);
        }
    }

    let text = normalize_paste_newlines(raw_text);
    let mut parts: Vec<&str> = text.split('\n').collect();
    if parts.len() > 1 && parts.last() == Some(&"") {
        parts.pop();
    }

    let (start_line, col, fallback_head) = match rect {
        Some(r) => {
            let top = (*r.lines().start()).min(model.table().line_feeds());
            let (c0, _) = r.cells();
            let (bytes, layout) = line_layout(model.table(), top, p, &width);
            let (br, _, _) = layout.byte_range_for_cells(&bytes, p, &width, c0, c0);
            let at = model.table().line_start(top) + br.start;
            (top, c0, at)
        }
        None => {
            let head = model.selections().last().map(|s| s.head).unwrap_or(0);
            let (line, cell) = line_and_cell_at_offset(model.table(), head, p, &width);
            (line, cell, head)
        }
    };

    let mut edits = Vec::new();
    let mut appended = String::new();
    for (k, piece) in parts.into_iter().enumerate() {
        let line = start_line + k;
        if line > model.table().line_feeds() {
            appended.push('\n');
            appended.push_str(&" ".repeat(spaces_for_cells(col, p.ascii_width)));
            appended.push_str(piece);
            continue;
        }
        let (bytes, layout) = line_layout(model.table(), line, p, &width);
        if layout.total_cells() < col {
            let end = model.table().line_end(line);
            let pad = " ".repeat(spaces_for_cells(col - layout.total_cells(), p.ascii_width));
            edits.push(TextEdit::new(end..end, format!("{pad}{piece}")));
        } else {
            let (br, _, _) = layout.byte_range_for_cells(&bytes, p, &width, col, col);
            let at = model.table().line_start(line) + br.start;
            edits.push(TextEdit::new(at..at, piece));
        }
    }
    if !appended.is_empty() {
        let len = model.table().len();
        edits.push(TextEdit::new(len..len, appended));
    }

    model.apply_with_selections(&edits, EditKind::Other, move |ranges| {
        vec![Selection::caret(
            ranges.first().map(|r| r.end).unwrap_or(fallback_head),
        )]
    })
}
