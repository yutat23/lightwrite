//! OS-independent editing commands (Swift `EditorView+Commands.swift` and `EditorView+Input.swift`).
//!
//! Commands follow a plan-then-apply design: every `plan_*` function inspects a [`PieceTable`] and
//! slice of [`Selection`]s and returns an [`EditPlan`] containing the [`TextEdit`] batch,
//! [`EditKind`], and post-edit [`Selection`]s. Callers can inspect the plan or apply it to a
//! [`TextModel`] via [`EditPlan::apply`], or call the convenience command functions that mutate a
//! [`TextModel`] directly.

use std::collections::{BTreeSet, HashSet};
use std::ops::{Range, RangeInclusive};
use std::sync::Arc;

use lightwrite_core::layout::{CellWalker, LayoutParams, Mark};
use lightwrite_core::search::{find_all, find_next, Regex, SearchOptions};
use lightwrite_core::syntax::LanguageDefinition;
use lightwrite_core::{lines, pairs};
use lightwrite_core::{
    ApplyResult, EditKind, OffsetMap, PieceTable, PlannedEdits, Selection, TextEdit, CharClass, TextModel, TextNavigation,
    TextSnapshot,
};

use crate::transform::{
    capitalize, natural_cmp, to_fullwidth, to_halfwidth, to_lowercase, to_uppercase,
    trim_trailing_whitespace_line,
};

/// A planned batch of non-overlapping edits together with its undo classification and resulting
/// selections in post-edit byte coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditPlan {
    pub edits: Vec<TextEdit>,
    pub kind: EditKind,
    pub selections: Vec<Selection>,
}

impl EditPlan {
    pub fn empty(kind: EditKind, selections: Vec<Selection>) -> Self {
        Self {
            edits: Vec::new(),
            kind,
            selections,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }

    fn from_core(plan: PlannedEdits, kind: EditKind) -> Self {
        Self { edits: plan.edits, kind, selections: plan.selections }
    }

    /// Applies this plan atomically to `model`. Does nothing if `edits` is empty.
    pub fn apply(&self, model: &mut TextModel) -> ApplyResult {
        if self.edits.is_empty() {
            return ApplyResult {
                inserted: Vec::new(),
                change: None,
            };
        }
        let sels = self.selections.clone();
        model.apply_with_selections(&self.edits, self.kind, move |_| sels)
    }
}

/// Kind of payload carried on the clipboard (matching Swift pasteboard marker types).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipboardKind {
    /// Ordinary text or multi-cursor selections joined by `\n`.
    Normal,
    /// Whole-line copy performed with no selection (`com.lightwrite.fullline`).
    FullLine,
    /// Rectangular/box copy (`com.lightwrite.rectangular` / `MSDEVColumnSelect`).
    Rectangular,
}

/// Text and metadata produced by copy/cut commands for the OS clipboard layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardPayload {
    pub text: String,
    pub kind: ClipboardKind,
}

// ---------------------------------------------------------------------------
// Selection & offset helpers
// ---------------------------------------------------------------------------

/// Computes post-edit inserted ranges in the same order as `edits`, matching
/// [`TextModel::apply`].
pub fn inserted_ranges(edits: &[TextEdit]) -> Vec<Range<usize>> {
    if edits.is_empty() {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..edits.len()).collect();
    order.sort_by_key(|&i| edits[i].range.start);
    let mut inserted = vec![0..0; edits.len()];
    let mut delta: isize = 0;
    for &i in &order {
        let e = &edits[i];
        let start = (e.range.start as isize + delta) as usize;
        let n = e.text.len();
        inserted[i] = start..(start + n);
        delta += n as isize - e.range.len() as isize;
    }
    inserted
}

/// Clamps, sorts, and merges overlapping or duplicate selections while keeping the primary (last)
/// selection at the end (matching Swift `EditorView.normalized(_:)`).
pub fn normalize_selections(table: &PieceTable, selections: &[Selection]) -> Vec<Selection> {
    let len = table.len();
    let clamped: Vec<Selection> = selections
        .iter()
        .map(|s| Selection::new(s.anchor.min(len), s.head.min(len)))
        .collect();
    if clamped.is_empty() {
        return vec![Selection::caret(0)];
    }
    if clamped.len() == 1 {
        return clamped;
    }
    let primary = *clamped.last().unwrap();
    let mut sorted = clamped;
    sorted.sort_by_key(|s| s.range().start);
    let mut out: Vec<Selection> = Vec::with_capacity(sorted.len());
    for s in sorted {
        let sr = s.range();
        if let Some(last) = out.last_mut() {
            let lr = last.range();
            if sr.start < lr.end || sr == lr {
                let start = lr.start.min(sr.start);
                let end = lr.end.max(sr.end);
                *last = if last.anchor <= last.head {
                    Selection::new(start, end)
                } else {
                    Selection::new(end, start)
                };
                continue;
            }
        }
        out.push(s);
    }
    if let Some(i) = out
        .iter()
        .position(|s| s.range().contains(&primary.head) || s.range().end == primary.head)
    {
        let p = out.remove(i);
        out.push(p);
    }
    out
}

/// Merged 0-based inclusive line ranges touched by `selections`.
/// A non-empty selection ending at column 0 excludes that trailing line (matching Swift
/// `EditorView.lineBlocks()`).
pub fn line_blocks(table: &PieceTable, selections: &[Selection]) -> Vec<RangeInclusive<usize>> {
    let mut ranges: Vec<RangeInclusive<usize>> = selections
        .iter()
        .map(|s| {
            let r = s.range();
            let l0 = table.line_at(r.start);
            let mut l1 = table.line_at(r.end);
            if l1 > l0 && r.end == table.line_start(l1) {
                l1 -= 1;
            }
            l0..=l1
        })
        .collect();
    ranges.sort_by_key(|r| *r.start());
    let mut out: Vec<RangeInclusive<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = out.last_mut() {
            if *r.start() <= *last.end() + 1 {
                *last = *last.start()..=(*last.end()).max(*r.end());
                continue;
            }
        }
        out.push(r);
    }
    out
}

/// Maps byte offset `off` from pre-edit coordinates to post-edit coordinates through `edits`. For
/// many offsets, build one [`OffsetMap`].
pub fn map_offset(off: usize, edits: &[TextEdit]) -> usize {
    OffsetMap::new(edits).map(off)
}

/// Builds an [`EditPlan`] that maps `selections` through `edits` (matching Swift `applyMapping`).
pub fn plan_mapping(selections: &[Selection], edits: Vec<TextEdit>) -> EditPlan {
    if edits.is_empty() {
        return EditPlan::empty(EditKind::Other, selections.to_vec());
    }
    let map = OffsetMap::new(&edits);
    let mapped = selections
        .iter()
        .map(|s| Selection::new(map.map(s.anchor), map.map(s.head)))
        .collect();
    EditPlan {
        edits,
        kind: EditKind::Other,
        selections: mapped,
    }
}

fn plan_carets_at_ends(edits: Vec<TextEdit>, kind: EditKind) -> EditPlan {
    let selections = inserted_ranges(&edits)
        .into_iter()
        .map(|r| Selection::caret(r.end))
        .collect();
    EditPlan {
        edits,
        kind,
        selections,
    }
}

// ---------------------------------------------------------------------------
// Clipboard: copy, cut, paste
// ---------------------------------------------------------------------------

/// Normalizes `\r\n` and `\r` to `\n` for pasting into the internal LF-only model.
pub fn normalize_paste_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Computes the clipboard payload for copying normal/multi-cursor selections (or whole lines when
/// all selections are empty).
pub fn copy_selections(table: &PieceTable, selections: &[Selection]) -> ClipboardPayload {
    if selections.iter().all(|s| s.is_empty()) {
        let mut joined = String::new();
        for b in line_blocks(table, selections) {
            let start = table.line_start(*b.start());
            let end = table.len().min(table.line_end(*b.end()) + 1);
            joined.push_str(&table.string_in(start..end));
        }
        if !joined.ends_with('\n') {
            joined.push('\n');
        }
        return ClipboardPayload {
            text: joined,
            kind: ClipboardKind::FullLine,
        };
    }
    let mut sorted = selections.to_vec();
    sorted.sort_by_key(|s| s.range().start);
    let parts: Vec<String> = sorted.into_iter().map(|s| table.string_in(s.range())).collect();
    ClipboardPayload {
        text: parts.join("\n"),
        kind: ClipboardKind::Normal,
    }
}

/// Plans cutting normal/multi-cursor selections (or whole lines when all selections are empty),
/// returning both the clipboard payload and the deletion [`EditPlan`].
pub fn plan_cut(table: &PieceTable, selections: &[Selection]) -> (ClipboardPayload, EditPlan) {
    let payload = copy_selections(table, selections);
    let plan = if selections.iter().all(|s| s.is_empty()) {
        plan_delete_line(table, selections)
    } else {
        let ranges: Vec<Range<usize>> = selections.iter().map(|s| s.range()).collect();
        plan_delete_ranges(&ranges, EditKind::Other)
    };
    (payload, plan)
}

/// Plans pasting clipboard text for normal or multi-cursor selections (not rectangular paste; use
/// [`crate::rect::rect_paste`] for [`ClipboardKind::Rectangular`]).
///
/// - When `kind == ClipboardKind::FullLine` and all selections are empty, inserts above each
///   caret's line and shifts carets down by the inserted bytes.
/// - When there are multiple cursors and the line count of `raw_text` equals `selections.len()`,
///   distributes one line per cursor in document order.
/// - Otherwise replaces every selection with the full normalized text.
pub fn plan_paste(
    table: &PieceTable,
    selections: &[Selection],
    raw_text: &str,
    kind: ClipboardKind,
) -> EditPlan {
    let text = normalize_paste_newlines(raw_text);
    if kind == ClipboardKind::FullLine && selections.iter().all(|s| s.is_empty()) {
        let starts: BTreeSet<usize> = selections
            .iter()
            .map(|s| table.line_start(table.line_at(s.head)))
            .collect();
        let edits: Vec<TextEdit> = starts
            .iter()
            .map(|&st| TextEdit::new(st..st, text.clone()))
            .collect();
        let map = OffsetMap::new(&edits);
        let new_sels = selections.iter().map(|s| Selection::caret(map.map_after(s.head))).collect();
        return EditPlan {
            edits,
            kind: EditKind::Other,
            selections: new_sels,
        };
    }

    let lines: Vec<&str> = text.split('\n').collect();
    if selections.len() > 1 && lines.len() == selections.len() {
        let mut ordered: Vec<usize> = (0..selections.len()).collect();
        ordered.sort_by_key(|&i| selections[i].range().start);
        let mut edits = vec![TextEdit::new(0..0, ""); selections.len()];
        for (k, i) in ordered.into_iter().enumerate() {
            edits[i] = TextEdit::new(selections[i].range(), lines[k]);
        }
        plan_carets_at_ends(edits, EditKind::Other)
    } else {
        let edits = selections
            .iter()
            .map(|s| TextEdit::new(s.range(), text.clone()))
            .collect();
        plan_carets_at_ends(edits, EditKind::Other)
    }
}

// ---------------------------------------------------------------------------
// Line operations
// ---------------------------------------------------------------------------

/// Plans deleting every line block touched by `selections`.
pub fn plan_delete_line(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    let edits: Vec<TextEdit> = line_blocks(table, selections)
        .into_iter()
        .map(|b| {
            let a = table.line_start(*b.start());
            let end = table.line_end(*b.end());
            if end < table.len() {
                TextEdit::new(a..(end + 1), "")
            } else if a > 0 {
                TextEdit::new((a - 1)..end, "")
            } else {
                TextEdit::new(a..end, "")
            }
        })
        .collect();
    let new_sels = inserted_ranges(&edits)
        .into_iter()
        .map(|r| Selection::caret(r.start))
        .collect();
    EditPlan {
        edits,
        kind: EditKind::Other,
        selections: new_sels,
    }
}

/// Plans duplicating every line block touched by `selections`, moving the selections onto the
/// duplicated lines (matching Swift `duplicateLine`).
pub fn plan_duplicate_line(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    let blocks = line_blocks(table, selections);
    let mut edits = Vec::with_capacity(blocks.len());
    for b in &blocks {
        let a = table.line_start(*b.start());
        let end = table.line_end(*b.end());
        edits.push(TextEdit::new(a..a, format!("{}\n", table.string_in(a..end))));
    }
    let map = OffsetMap::new(&edits);
    let mapped = selections
        .iter()
        .map(|s| {
            let start = s.range().start;
            let shift = map.map_after(start) - start;
            Selection::new(s.anchor + shift, s.head + shift)
        })
        .collect();
    EditPlan {
        edits,
        kind: EditKind::Other,
        selections: mapped,
    }
}

/// Plans moving the selected line blocks up (`up == true`) or down (`up == false`) by one line.
/// Returns `None` if a block is already at the document boundary (caller should beep).
pub fn plan_move_lines(table: &PieceTable, selections: &[Selection], up: bool) -> Option<EditPlan> {
    let blocks = line_blocks(table, selections);
    if blocks.is_empty() {
        return None;
    }
    if up && *blocks[0].start() == 0 {
        return None;
    }
    if !up && *blocks.last().unwrap().end() >= table.line_feeds() {
        return None;
    }
    let mut edits = Vec::with_capacity(blocks.len());
    // End and shift of each block, in order.
    let mut shifts: Vec<(usize, isize)> = Vec::with_capacity(blocks.len());
    for b in &blocks {
        let a = table.line_start(*b.start());
        let end = table.line_end(*b.end());
        let text = table.string_in(a..end);
        if up {
            let pa = table.line_start(*b.start() - 1);
            let prev = table.string_in(pa..(a - 1));
            edits.push(TextEdit::new(pa..end, format!("{text}\n{prev}")));
            shifts.push((end, -(prev.len() as isize + 1)));
        } else {
            let ne = table.line_end(*b.end() + 1);
            let next = table.string_in((end + 1)..ne);
            edits.push(TextEdit::new(a..ne, format!("{next}\n{text}")));
            shifts.push((end, next.len() as isize + 1));
        }
    }
    let mapped = selections
        .iter()
        .map(|s| {
            let shift = shifts[shifts.partition_point(|&(end, _)| end < s.range().start)].1;
            Selection::new(
                (s.anchor as isize + shift) as usize,
                (s.head as isize + shift) as usize,
            )
        })
        .collect();
    Some(EditPlan {
        edits,
        kind: EditKind::Other,
        selections: mapped,
    })
}

/// Plans indenting all selected line blocks by one tab stop (`shiftRight`).
/// Blank lines inside a multi-line block are left untouched; carets at line start move with the
/// inserted indent.
pub fn plan_shift_right(
    table: &PieceTable,
    selections: &[Selection],
    tab_width: usize,
    soft_tabs: bool,
) -> EditPlan {
    let tab = tab_width.max(1);
    let unit = if soft_tabs {
        " ".repeat(tab)
    } else {
        "\t".to_string()
    };
    let mut edits = Vec::new();
    for b in line_blocks(table, selections) {
        let multi = b.end() > b.start();
        for l in b {
            if !(table.line_range(l).is_empty() && multi) {
                let s = table.line_start(l);
                edits.push(TextEdit::new(s..s, unit.clone()));
            }
        }
    }
    let map = OffsetMap::new(&edits);
    let mapped = selections.iter().map(|s| Selection::new(map.map_after(s.anchor), map.map_after(s.head))).collect();
    EditPlan {
        edits,
        kind: EditKind::Other,
        selections: mapped,
    }
}

/// Plans unindenting all selected line blocks by up to one tab stop (`shiftLeft`).
pub fn plan_shift_left(table: &PieceTable, selections: &[Selection], tab_width: usize) -> EditPlan {
    let tab = tab_width.max(1);
    let mut edits = Vec::new();
    for b in line_blocks(table, selections) {
        for l in b {
            let s = table.line_start(l);
            let head = table.bytes_in(s..table.line_end(l).min(s + tab));
            let n = if head.first() == Some(&b'\t') {
                1
            } else {
                head.iter().take_while(|&&b| b == b' ').count()
            };
            if n > 0 {
                edits.push(TextEdit::new(s..(s + n), ""));
            }
        }
    }
    plan_mapping(selections, edits)
}

/// Plans toggling a line-comment prefix across all non-blank lines touched by `selections`.
pub fn plan_toggle_comment(
    table: &PieceTable,
    selections: &[Selection],
    comment_prefix: &str,
) -> EditPlan {
    let p = if comment_prefix.ends_with(' ') {
        comment_prefix.to_string()
    } else {
        format!("{comment_prefix} ")
    };
    let bare = comment_prefix.trim();
    if bare.is_empty() {
        return EditPlan::empty(EditKind::Other, selections.to_vec());
    }
    let mut lines: Vec<(usize, usize, String)> = Vec::new();
    for b in line_blocks(table, selections) {
        for l in b {
            let r = table.line_range(l);
            let sample_end = r.end.min(r.start + 4096);
            let text = table.string_in(r.start..sample_end);
            let indent = text.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
            if indent == text.len() {
                continue;
            }
            lines.push((r.start, indent, text));
        }
    }
    if lines.is_empty() {
        return EditPlan::empty(EditKind::Other, selections.to_vec());
    }
    let all_commented = lines
        .iter()
        .all(|(_, indent, text)| text[*indent..].starts_with(bare));
    let mut edits = Vec::with_capacity(lines.len());
    for (start, indent, text) in &lines {
        let at = start + indent;
        if all_commented {
            let rest = &text[*indent..];
            let n = if rest.starts_with(&p) {
                p.len()
            } else {
                bare.len()
            };
            edits.push(TextEdit::new(at..(at + n), ""));
        } else {
            edits.push(TextEdit::new(at..at, p.clone()));
        }
    }
    plan_mapping(selections, edits)
}

/// Like [`plan_toggle_comment`], taking the comment prefix from a syntax [`LanguageDefinition`].
/// Returns `None` if `language` is `None` or defines no `comment_prefix` (caller should beep).
pub fn plan_toggle_comment_for_language(
    table: &PieceTable,
    selections: &[Selection],
    language: Option<&LanguageDefinition>,
) -> Option<EditPlan> {
    let prefix = language?.comment_prefix.as_deref()?;
    Some(plan_toggle_comment(table, selections, prefix))
}

// ---------------------------------------------------------------------------
// Text & line transformations
// ---------------------------------------------------------------------------

/// Plans transforming each selection (or the word around each caret when all selections are empty,
/// merging overlapping words so edits never overlap).
pub fn plan_transform_selections(
    table: &PieceTable,
    selections: &[Selection],
    f: impl Fn(&str) -> String,
) -> EditPlan {
    let sels = if selections.iter().all(|s| s.is_empty()) {
        let expanded: Vec<Selection> = selections
            .iter()
            .map(|s| Selection::from_range(TextNavigation::word_range(table, s.head)))
            .collect();
        normalize_selections(table, &expanded)
    } else {
        selections.to_vec()
    };
    let edits: Vec<TextEdit> = sels
        .iter()
        .map(|s| {
            let r = s.range();
            TextEdit::new(r.clone(), f(&table.string_in(r)))
        })
        .collect();
    let new_sels = inserted_ranges(&edits)
        .into_iter()
        .map(Selection::from_range)
        .collect();
    EditPlan {
        edits,
        kind: EditKind::Other,
        selections: new_sels,
    }
}

pub fn plan_uppercase(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    plan_transform_selections(table, selections, to_uppercase)
}

pub fn plan_lowercase(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    plan_transform_selections(table, selections, to_lowercase)
}

pub fn plan_capitalize(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    plan_transform_selections(table, selections, capitalize)
}

pub fn plan_to_halfwidth(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    plan_transform_selections(table, selections, to_halfwidth)
}

pub fn plan_to_fullwidth(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    plan_transform_selections(table, selections, to_fullwidth)
}

/// Plans transforming the selected line blocks (or the entire document when all selections are
/// empty). When applied to the whole document, places a single caret at byte 0; otherwise selects
/// each replaced block.
pub fn plan_transform_lines(
    table: &PieceTable,
    selections: &[Selection],
    f: impl Fn(Vec<String>) -> Vec<String>,
) -> EditPlan {
    let whole = selections.iter().all(|s| s.is_empty());
    let blocks = if whole {
        vec![0..=table.line_feeds()]
    } else {
        line_blocks(table, selections)
    };
    let edits: Vec<TextEdit> = blocks
        .into_iter()
        .map(|b| {
            let r = table.line_start(*b.start())..table.line_end(*b.end());
            let lines: Vec<String> = table
                .string_in(r.clone())
                .split('\n')
                .map(str::to_string)
                .collect();
            TextEdit::new(r, f(lines).join("\n"))
        })
        .collect();
    let new_sels = if whole {
        vec![Selection::caret(0)]
    } else {
        inserted_ranges(&edits)
            .into_iter()
            .map(Selection::from_range)
            .collect()
    };
    EditPlan {
        edits,
        kind: EditKind::Other,
        selections: new_sels,
    }
}

/// Plans sorting selected lines (or all lines) in natural order ([`natural_cmp`]).
pub fn plan_sort_lines(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    plan_transform_lines(table, selections, |mut lines| {
        lines.sort_by(|a, b| natural_cmp(a, b));
        lines
    })
}

/// Plans sorting selected lines (or all lines) in reverse natural order.
pub fn plan_sort_lines_descending(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    plan_transform_lines(table, selections, |mut lines| {
        lines.sort_by(|a, b| natural_cmp(b, a));
        lines
    })
}

/// Plans putting the selected lines (or all lines) in the opposite order.
pub fn plan_reverse_lines(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    plan_transform_lines(table, selections, |mut lines| {
        lines.reverse();
        lines
    })
}

/// Plans replacing the tabs that indent the selected lines (or all lines) by spaces.
pub fn plan_tabs_to_spaces(table: &PieceTable, selections: &[Selection], tab_width: usize) -> EditPlan {
    plan_transform_lines(table, selections, |lines| lines.iter().map(|l| reindent(l, tab_width, false)).collect())
}

/// Plans replacing the spaces that indent the selected lines (or all lines) by tabs.
pub fn plan_spaces_to_tabs(table: &PieceTable, selections: &[Selection], tab_width: usize) -> EditPlan {
    plan_transform_lines(table, selections, |lines| lines.iter().map(|l| reindent(l, tab_width, true)).collect())
}

/// `line` with its indent of the same width in tabs (and spaces for the rest) or in spaces only.
fn reindent(line: &str, tab_width: usize, tabs: bool) -> String {
    let tab = tab_width.max(1);
    let text = line.trim_start_matches([' ', '\t']);
    let width = line[..line.len() - text.len()].bytes().fold(0, |w, b| if b == b'\t' { (w / tab + 1) * tab } else { w + 1 });
    let (t, s) = if tabs { (width / tab, width % tab) } else { (0, width) };
    format!("{}{}{text}", "\t".repeat(t), " ".repeat(s))
}

/// Plans joining the selected lines, or each caret's line with the next (`None`: nothing to join).
pub fn plan_join_lines(table: &PieceTable, selections: &[Selection]) -> Option<EditPlan> {
    lines::join(table, selections).map(|p| EditPlan::from_core(p, EditKind::Other))
}

/// Plans what saving tidies up: blanks at line ends and the line break at the end of the text.
/// Markdown keeps the blanks: two of them at the end of a line break it.
pub fn plan_tidy(table: &PieceTable, selections: &[Selection], trim: bool, final_newline: bool, language: Option<&str>) -> Option<EditPlan> {
    lines::tidy_plan(table, selections, trim && language != Some("Markdown"), final_newline).map(|p| EditPlan::from_core(p, EditKind::Other))
}

/// Plans typing `text` with automatic pairs, or backspace for `None`; `None` for the usual edit.
/// The plan may only move carets (typing over a closing bracket).
pub fn plan_pairs(table: &PieceTable, selections: &[Selection], text: Option<&str>) -> Option<EditPlan> {
    match text {
        Some(text) => pairs::type_text(table, selections, text).map(|p| EditPlan::from_core(p, EditKind::Typing)),
        None => pairs::delete_backward(table, selections).map(|p| EditPlan::from_core(p, EditKind::DeleteBackward)),
    }
}

/// Plans removing duplicate lines while keeping the first occurrence of each line.
pub fn plan_remove_duplicate_lines(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    plan_transform_lines(table, selections, |lines| {
        let mut seen = HashSet::with_capacity(lines.len());
        lines
            .into_iter()
            .filter(|l| seen.insert(l.clone()))
            .collect()
    })
}

/// Plans trimming trailing ASCII spaces, tabs, and fullwidth spaces from selected (or all) lines.
pub fn plan_trim_trailing_whitespace(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    plan_transform_lines(table, selections, |lines| {
        lines
            .into_iter()
            .map(|l| trim_trailing_whitespace_line(&l).to_string())
            .collect()
    })
}

// ---------------------------------------------------------------------------
// Select next occurrence & selection helpers
// ---------------------------------------------------------------------------

/// Selects the word under the primary caret if empty, or adds the next case-sensitive occurrence
/// of the primary selection to the selection list (wrapping around).
/// Returns `None` if no new occurrence could be added (caller should beep when primary was
/// non-empty).
pub fn select_next_occurrence(
    table: &PieceTable,
    selections: &[Selection],
) -> Option<Vec<Selection>> {
    let primary = *selections.last()?;
    if primary.is_empty() {
        let w = TextNavigation::word_range(table, primary.head);
        if w.is_empty() {
            return None;
        }
        let mut sels = selections.to_vec();
        *sels.last_mut().unwrap() = Selection::from_range(w);
        return Some(normalize_selections(table, &sels));
    }
    let needle = table.string_in(primary.range());
    let regex = Arc::new(
        Regex::new(
            &needle,
            SearchOptions {
                regex: false,
                case_sensitive: true,
                whole_word: false,
            },
        )
        .ok()?,
    );
    let snap = TextSnapshot::new(table).ok()?;
    let mut matcher = regex.matcher();
    let mut from = primary.range().end;
    let selected: HashSet<Range<usize>> = selections.iter().map(Selection::range).collect();
    for _ in 0..=selections.len() {
        let r = find_next(&mut matcher, &snap, from, true)?;
        if !selected.contains(&r) {
            let mut next = selections.to_vec();
            next.push(Selection::from_range(r));
            return Some(normalize_selections(table, &next));
        }
        from = r.end;
    }
    None
}

/// More places than this are not all selected.
pub const MAX_OCCURRENCES: usize = 100_000;

/// Selects every case-sensitive occurrence of the primary selection, or of the word at its caret.
/// The one selected before stays the primary selection. `None` if there is no word.
pub fn select_all_occurrences(table: &PieceTable, selections: &[Selection]) -> Option<Occurrences> {
    let mut primary = selections.last()?.range();
    if primary.is_empty() {
        primary = TextNavigation::word_range(table, primary.start);
        if primary.is_empty() {
            return None;
        }
    }
    let options = SearchOptions { regex: false, case_sensitive: true, whole_word: false };
    let regex = Arc::new(Regex::new(&table.string_in(primary.clone()), options).ok()?);
    let found = find_all(&regex, &TextSnapshot::new(table).ok()?, None, MAX_OCCURRENCES, None);
    if found.total > MAX_OCCURRENCES {
        return Some(Occurrences::TooMany(found.total));
    }
    let mut sels: Vec<Selection> = found.ranges.into_iter().map(Selection::from_range).collect();
    let at = sels.partition_point(|s| s.head <= primary.start);
    if at < sels.len() {
        let p = sels.remove(at);
        sels.push(p);
    }
    Some(Occurrences::Selections(sels))
}

/// What [`select_all_occurrences`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Occurrences {
    Selections(Vec<Selection>),
    TooMany(usize),
}

/// The word to mark elsewhere on the screen: the only selection, if it is exactly one word.
pub fn selected_word(table: &PieceTable, selections: &[Selection]) -> Option<String> {
    let [s] = selections else { return None };
    let r = s.range();
    if r.is_empty() || r.len() > 200 || TextNavigation::word_range(table, r.start) != r {
        return None;
    }
    let word = table.string_in(r);
    word.chars().next().is_some_and(|c| !matches!(CharClass::of(c as u32), CharClass::Space | CharClass::Newline | CharClass::Symbol)).then_some(word)
}

/// How far the commands look for a bracket's partner.
const BRACKET_LIMIT: usize = 64 << 20;

/// Moves each caret at a bracket to its partner; others move to the end of the pair around them.
/// `None` if there is no pair for any.
pub fn go_to_bracket(table: &PieceTable, selections: &[Selection]) -> Option<Vec<Selection>> {
    let mut moved = false;
    let sels: Vec<Selection> = selections
        .iter()
        .map(|s| {
            let head = s.head;
            let to = pairs::matching(table, head, BRACKET_LIMIT)
                .map(|p| if head < p.close.start { p.close.start } else { p.open.start })
                .or_else(|| pairs::enclosing(table, head..head, BRACKET_LIMIT).map(|p| p.close.start));
            moved |= to.is_some();
            to.map_or(*s, Selection::caret)
        })
        .collect();
    moved.then(|| normalize_selections(table, &sels))
}

/// Selects the text between the brackets around each selection; if that is selected already, the
/// brackets too. `None` if there are none around any.
pub fn select_in_brackets(table: &PieceTable, selections: &[Selection]) -> Option<Vec<Selection>> {
    let mut grown = false;
    let sels: Vec<Selection> = selections
        .iter()
        .map(|s| {
            let r = s.range();
            let Some(p) = pairs::enclosing(table, r.clone(), BRACKET_LIMIT) else { return *s };
            grown = true;
            let inner = p.open.end..p.close.start;
            Selection::from_range(if inner == r { p.open.start..p.close.end } else { inner })
        })
        .collect();
    grown.then(|| normalize_selections(table, &sels))
}

/// Selects the entire document.
pub fn select_all(table: &PieceTable) -> Vec<Selection> {
    vec![Selection::new(0, table.len())]
}

/// Expands every selection to full lines (including trailing `\n` when present).
pub fn select_line(table: &PieceTable, selections: &[Selection]) -> Vec<Selection> {
    let sels: Vec<Selection> = selections
        .iter()
        .map(|s| {
            let r = s.range();
            let l0 = table.line_at(r.start);
            let l1 = table.line_at(r.end);
            Selection::new(
                table.line_start(l0),
                table.len().min(table.line_end(l1) + 1),
            )
        })
        .collect();
    normalize_selections(table, &sels)
}

/// Selects the word around each selection head.
pub fn select_word(table: &PieceTable, selections: &[Selection]) -> Vec<Selection> {
    let sels: Vec<Selection> = selections
        .iter()
        .map(|s| Selection::from_range(TextNavigation::word_range(table, s.head)))
        .collect();
    normalize_selections(table, &sels)
}

/// Smart Home target on an unwrapped line: toggles between the end of leading indentation and
/// column 0 (matching Swift `rowStart(_:smart: true)` on the first visual row).
pub fn smart_line_start(table: &PieceTable, offset: usize) -> usize {
    let line = table.line_at(offset);
    let ls = table.line_start(line);
    let bytes = table.bytes_in(ls..table.line_end(line).min(ls + 4096));
    let indent = bytes.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
    if offset == ls + indent {
        ls
    } else {
        ls + indent
    }
}

/// Collapses multiple cursors to the primary (last) selection, or returns `None` if already single.
pub fn cancel_multi_cursor(selections: &[Selection]) -> Option<Vec<Selection>> {
    if selections.len() > 1 {
        Some(vec![*selections.last().unwrap()])
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Input & deletion commands (EditorView+Input.swift)
// ---------------------------------------------------------------------------

/// Plans replacing every selection with `text`.
pub fn plan_replace_selections(selections: &[Selection], text: &str, kind: EditKind) -> EditPlan {
    let edits = selections
        .iter()
        .map(|s| TextEdit::new(s.range(), text))
        .collect();
    plan_carets_at_ends(edits, kind)
}

/// Merges overlapping or adjacent deletion `ranges` and plans removing them.
/// Returns an empty [`EditPlan`] if all ranges are empty (caller should beep).
pub fn plan_delete_ranges(ranges: &[Range<usize>], kind: EditKind) -> EditPlan {
    let mut sorted = ranges.to_vec();
    sorted.sort_by_key(|r| r.start);
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(sorted.len());
    for r in sorted {
        if let Some(last) = merged.last_mut() {
            if r.start <= last.end {
                last.end = last.end.max(r.end);
                continue;
            }
        }
        merged.push(r);
    }
    if !merged.iter().any(|r| !r.is_empty()) {
        return EditPlan::empty(kind, Vec::new());
    }
    let edits = merged.into_iter().map(|r| TextEdit::new(r, "")).collect();
    plan_carets_at_ends(edits, kind)
}

/// With soft tabs enabled, returns the leading-space range back to the previous tab stop when
/// `head` sits inside leading ASCII spaces (up to 64 bytes from line start), matching Swift
/// `softTabDeletion(_:)`.
pub fn soft_tab_deletion(table: &PieceTable, head: usize, tab_width: usize) -> Option<Range<usize>> {
    let tab = tab_width.max(1);
    let line = table.line_at(head);
    let ls = table.line_start(line);
    if head <= ls || head - ls > 64 {
        return None;
    }
    let before = table.bytes_in(ls..head);
    if !before.iter().all(|&b| b == b' ') {
        return None;
    }
    let dist = head - ls;
    let rem = dist % tab;
    let n = if rem == 0 { tab } else { rem };
    Some((head - n.min(dist))..head)
}

/// Plans backspace deletion for normal/multi-cursor selections, honoring soft-tab deletion.
pub fn plan_delete_backward(
    table: &PieceTable,
    selections: &[Selection],
    tab_width: usize,
    soft_tabs: bool,
) -> EditPlan {
    let ranges: Vec<Range<usize>> = selections
        .iter()
        .map(|s| {
            if !s.is_empty() {
                return s.range();
            }
            if soft_tabs {
                if let Some(r) = soft_tab_deletion(table, s.head, tab_width) {
                    return r;
                }
            }
            TextNavigation::previous_character(table, s.head)..s.head
        })
        .collect();
    plan_delete_ranges(&ranges, EditKind::DeleteBackward)
}

/// Plans forward delete for normal/multi-cursor selections.
pub fn plan_delete_forward(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    let ranges: Vec<Range<usize>> = selections
        .iter()
        .map(|s| {
            if s.is_empty() {
                s.head..TextNavigation::next_character(table, s.head)
            } else {
                s.range()
            }
        })
        .collect();
    plan_delete_ranges(&ranges, EditKind::DeleteForward)
}

/// Plans deleting one word backward from each empty caret (or deleting active selections).
pub fn plan_delete_word_backward(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    let ranges: Vec<Range<usize>> = selections
        .iter()
        .map(|s| {
            if s.is_empty() {
                TextNavigation::previous_word(table, s.head)..s.head
            } else {
                s.range()
            }
        })
        .collect();
    plan_delete_ranges(&ranges, EditKind::Other)
}

/// Plans deleting one word forward from each empty caret (or deleting active selections).
pub fn plan_delete_word_forward(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    let ranges: Vec<Range<usize>> = selections
        .iter()
        .map(|s| {
            if s.is_empty() {
                s.head..TextNavigation::next_word(table, s.head)
            } else {
                s.range()
            }
        })
        .collect();
    plan_delete_ranges(&ranges, EditKind::Other)
}

/// Plans deleting to the start of the logical line (or deleting active selections).
pub fn plan_delete_to_line_start(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    let ranges: Vec<Range<usize>> = selections
        .iter()
        .map(|s| {
            if s.is_empty() {
                table.line_start(table.line_at(s.head))..s.head
            } else {
                s.range()
            }
        })
        .collect();
    plan_delete_ranges(&ranges, EditKind::Other)
}

/// Plans deleting to the end of the line (or removing the trailing newline if already at line end),
/// matching Swift `deleteToEndOfLine`.
pub fn plan_delete_to_line_end(table: &PieceTable, selections: &[Selection]) -> EditPlan {
    let ranges: Vec<Range<usize>> = selections
        .iter()
        .map(|s| {
            if !s.is_empty() {
                return s.range();
            }
            let end = table.line_end(table.line_at(s.head));
            let to = if end == s.head {
                table.len().min(end + 1)
            } else {
                end
            };
            s.head..to
        })
        .collect();
    plan_delete_ranges(&ranges, EditKind::Other)
}

/// Plans inserting a newline at each selection, copying leading indentation when `auto_indent` is
/// enabled (up to 1024 bytes from line start, matching Swift `insertNewline`).
pub fn plan_insert_newline(
    table: &PieceTable,
    selections: &[Selection],
    auto_indent: bool,
) -> EditPlan {
    let edits: Vec<TextEdit> = selections
        .iter()
        .map(|s| {
            let r = s.range();
            let mut text = String::from("\n");
            if auto_indent {
                let ls = table.line_start(table.line_at(r.start));
                let bytes = table.bytes_in(ls..r.start.min(ls + 1024));
                let indent_len = bytes.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
                // Leading bytes are strictly ASCII spaces/tabs, so valid UTF-8.
                text.push_str(std::str::from_utf8(&bytes[..indent_len]).unwrap());
            }
            TextEdit::new(r, text)
        })
        .collect();
    plan_carets_at_ends(edits, EditKind::Other)
}

/// Plans inserting a tab (or indenting selected lines when any selection spans multiple lines),
/// matching Swift `insertTab`.
///
/// When `soft_tabs` is true and no selection spans multiple lines, computes the visual cell column
/// of each selection start using `params` and `width` to pad to the next tab stop.
pub fn plan_insert_tab<F>(
    table: &PieceTable,
    selections: &[Selection],
    soft_tabs: bool,
    params: LayoutParams,
    width: F,
) -> EditPlan
where
    F: Fn(u32) -> usize,
{
    let multi_line = selections.iter().any(|s| {
        let r = s.range();
        table.line_at(r.start) != table.line_at(r.end)
    });
    if multi_line {
        return plan_shift_right(table, selections, params.tab_width, soft_tabs);
    }
    if soft_tabs {
        let p = params.normalized();
        let tab = p.tab_width;
        let unit = p.ascii_width;
        let edits: Vec<TextEdit> = selections
            .iter()
            .map(|s| {
                let r = s.range();
                let line = table.line_at(r.start);
                let ls = table.line_start(line);
                let bytes = table.bytes_in(ls..r.start);
                let walker = CellWalker::with_params(&bytes, p, &width);
                let cell = walker.cell_at_byte(bytes.len(), Mark::new(0, 0));
                let spaces = tab - (cell / unit) % tab;
                TextEdit::new(r, " ".repeat(spaces))
            })
            .collect();
        plan_carets_at_ends(edits, EditKind::Typing)
    } else {
        plan_replace_selections(selections, "\t", EditKind::Typing)
    }
}

/// Plans Shift+Tab (`insertBacktab`), delegating to [`plan_shift_left`].
pub fn plan_insert_backtab(
    table: &PieceTable,
    selections: &[Selection],
    tab_width: usize,
) -> EditPlan {
    plan_shift_left(table, selections, tab_width)
}

// ---------------------------------------------------------------------------
// Direct convenience wrappers on `TextModel`
// ---------------------------------------------------------------------------

pub fn delete_line(model: &mut TextModel) -> ApplyResult {
    plan_delete_line(model.table(), model.selections()).apply(model)
}

pub fn duplicate_line(model: &mut TextModel) -> ApplyResult {
    plan_duplicate_line(model.table(), model.selections()).apply(model)
}

pub fn move_line_up(model: &mut TextModel) -> Option<ApplyResult> {
    plan_move_lines(model.table(), model.selections(), true).map(|p| p.apply(model))
}

pub fn move_line_down(model: &mut TextModel) -> Option<ApplyResult> {
    plan_move_lines(model.table(), model.selections(), false).map(|p| p.apply(model))
}

pub fn shift_right(model: &mut TextModel, tab_width: usize, soft_tabs: bool) -> ApplyResult {
    plan_shift_right(model.table(), model.selections(), tab_width, soft_tabs).apply(model)
}

pub fn shift_left(model: &mut TextModel, tab_width: usize) -> ApplyResult {
    plan_shift_left(model.table(), model.selections(), tab_width).apply(model)
}

pub fn toggle_comment(model: &mut TextModel, comment_prefix: &str) -> ApplyResult {
    plan_toggle_comment(model.table(), model.selections(), comment_prefix).apply(model)
}

pub fn uppercase(model: &mut TextModel) -> ApplyResult {
    plan_uppercase(model.table(), model.selections()).apply(model)
}

pub fn lowercase(model: &mut TextModel) -> ApplyResult {
    plan_lowercase(model.table(), model.selections()).apply(model)
}

pub fn capitalize_words(model: &mut TextModel) -> ApplyResult {
    plan_capitalize(model.table(), model.selections()).apply(model)
}

pub fn convert_to_halfwidth(model: &mut TextModel) -> ApplyResult {
    plan_to_halfwidth(model.table(), model.selections()).apply(model)
}

pub fn convert_to_fullwidth(model: &mut TextModel) -> ApplyResult {
    plan_to_fullwidth(model.table(), model.selections()).apply(model)
}

pub fn sort_lines(model: &mut TextModel) -> ApplyResult {
    plan_sort_lines(model.table(), model.selections()).apply(model)
}

pub fn remove_duplicate_lines(model: &mut TextModel) -> ApplyResult {
    plan_remove_duplicate_lines(model.table(), model.selections()).apply(model)
}

pub fn trim_trailing_whitespace(model: &mut TextModel) -> ApplyResult {
    plan_trim_trailing_whitespace(model.table(), model.selections()).apply(model)
}

pub fn cut(model: &mut TextModel) -> (ClipboardPayload, ApplyResult) {
    let (payload, plan) = plan_cut(model.table(), model.selections());
    let res = plan.apply(model);
    (payload, res)
}

pub fn paste(model: &mut TextModel, raw_text: &str, kind: ClipboardKind) -> ApplyResult {
    plan_paste(model.table(), model.selections(), raw_text, kind).apply(model)
}

pub fn insert_newline(model: &mut TextModel, auto_indent: bool) -> ApplyResult {
    plan_insert_newline(model.table(), model.selections(), auto_indent).apply(model)
}

pub fn insert_tab<F>(
    model: &mut TextModel,
    soft_tabs: bool,
    params: LayoutParams,
    width: F,
) -> ApplyResult
where
    F: Fn(u32) -> usize,
{
    plan_insert_tab(model.table(), model.selections(), soft_tabs, params, width).apply(model)
}

pub fn delete_backward(model: &mut TextModel, tab_width: usize, soft_tabs: bool) -> ApplyResult {
    plan_delete_backward(model.table(), model.selections(), tab_width, soft_tabs).apply(model)
}

pub fn delete_forward(model: &mut TextModel) -> ApplyResult {
    plan_delete_forward(model.table(), model.selections()).apply(model)
}

/// Applies [`select_next_occurrence`] to `model`, returning `true` if selections changed.
pub fn add_next_occurrence(model: &mut TextModel) -> bool {
    let Some(sels) = select_next_occurrence(model.table(), model.selections()) else {
        return false;
    };
    model.set_selections(sels);
    model.break_undo_coalescing();
    true
}
