//! Parsing and resolving `"line:column"` jump targets (Swift `EditorWindowController.goToLine`
//! and `goTo(line:column:length:)`).

use lightwrite_core::{PieceTable, Selection, TextModel};

/// Parsed 1-based line and optional 1-based UTF-16 character column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GoToTarget {
    pub line: isize,
    pub column: Option<isize>,
}

/// Parses `"line"` or `"line:column"` input (matching `EditorWindowController.goToLine`).
///
/// Splits on `':'` omitting empty parts, trims whitespace around each part, and parses signed
/// integers. Returns `None` if no valid integer part is found.
pub fn parse_line_column(input: &str) -> Option<GoToTarget> {
    let mut parts = input
        .split(':')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.trim().parse::<isize>().ok());
    let line = parts.next()?;
    let column = parts.next();
    Some(GoToTarget { line, column })
}

/// Resolves a 1-based `(line, column)` and optional UTF-16 highlight `length` into a byte-offset
/// [`Selection`] in `table` (matching `EditorWindowController.goTo(line:column:length:)`).
///
/// Out-of-range line numbers clamp to `1..=line_count`; column values `<= 1` or `None` land at
/// column 1, and columns past the end of the line clamp to `line_end`.
pub fn resolve_go_to(
    table: &PieceTable,
    line: isize,
    column: Option<isize>,
    utf16_length: usize,
) -> Selection {
    let max_line = table.line_feeds();
    let l = if line <= 1 {
        0
    } else {
        ((line - 1) as usize).min(max_line)
    };
    let line_end = table.line_end(l);
    let mut off = table.line_start(l);
    if let Some(col) = column {
        if col > 1 {
            let u = table.utf16_offset_at(off).saturating_add((col - 1) as usize);
            off = line_end.min(table.offset_at_utf16(u));
        }
    }
    let mut end = off;
    if utf16_length > 0 {
        let u = table.utf16_offset_at(off).saturating_add(utf16_length);
        end = line_end.min(table.offset_at_utf16(u));
    }
    Selection::new(off, end)
}

/// Convenience helper: resolves `target` against `model` and updates its selections (breaking undo
/// coalescing), returning the resulting [`Selection`].
pub fn apply_go_to(model: &mut TextModel, target: GoToTarget, utf16_length: usize) -> Selection {
    let sel = resolve_go_to(model.table(), target.line, target.column, utf16_length);
    model.set_selections(vec![sel]);
    model.break_undo_coalescing();
    sel
}

/// Prompt subtitle shown in the Go To Line dialog (matching `EditorWindowController.goToLine`).
pub fn go_to_line_prompt(line_count: usize) -> String {
    format!("行番号（1〜{line_count}）を入力してください。「行:桁」の形式も使えます。")
}
