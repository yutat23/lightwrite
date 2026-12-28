//! Edits of whole lines shared by both apps.

use crate::layout::CharWidth;
use crate::model::{OffsetMap, PlannedEdits, Selection, TextEdit};
use crate::piece::PieceTable;

/// Joins the lines of each selection, or a caret's line with the next one. The line break and the
/// blanks around it become one space, or nothing next to a blank line or between two full-width
/// characters (Japanese text has no spaces). `None` if there is no line break to remove.
pub fn join(t: &PieceTable, selections: &[Selection]) -> Option<PlannedEdits> {
    let last_line = t.line_feeds();
    let mut blocks: Vec<(usize, usize)> = selections
        .iter()
        .map(|s| {
            let r = s.range();
            let first = t.line_at(r.start);
            let mut last = t.line_at(r.end);
            if last > first && r.end == t.line_start(last) {
                last -= 1;
            }
            (first, if last == first { last_line.min(first + 1) } else { last })
        })
        .collect();
    blocks.sort_unstable();
    // Blocks sharing a line are joined as one.
    blocks.dedup_by(|b, a| b.0 <= a.1 && { a.1 = a.1.max(b.1); true });
    let mut edits: Vec<TextEdit> = Vec::new();
    for (first, last) in blocks {
        let mut line = first;
        while line < last {
            // Join up to the next line that is not blank.
            let left = t.string_in(t.line_range(line));
            let left = left.trim_end_matches(is_blank);
            let mut next = line + 1;
            let mut right = t.string_in(t.line_range(next));
            while next < last && right.trim_matches(is_blank).is_empty() {
                next += 1;
                right = t.string_in(t.line_range(next));
            }
            let text = right.trim_start_matches(is_blank);
            let glue = match (left.chars().next_back(), text.chars().next()) {
                (Some(a), Some(b)) if !(CharWidth::is_wide(a as u32) && CharWidth::is_wide(b as u32)) => " ",
                _ => "",
            };
            edits.push(TextEdit::new(t.line_start(line) + left.len()..t.line_start(next) + right.len() - text.len(), glue));
            line = next;
        }
    }
    if edits.is_empty() {
        return None;
    }
    Some(PlannedEdits { selections: moved(selections, &edits), edits })
}

/// [`tidy`] with the selections moved along, or `None` if nothing changes.
pub fn tidy_plan(t: &PieceTable, selections: &[Selection], trim: bool, final_newline: bool) -> Option<PlannedEdits> {
    let edits = tidy(t, trim, final_newline);
    if edits.is_empty() {
        return None;
    }
    Some(PlannedEdits { selections: moved(selections, &edits), edits })
}

fn moved(selections: &[Selection], edits: &[TextEdit]) -> Vec<Selection> {
    let map = OffsetMap::new(edits);
    selections.iter().map(|s| Selection::new(map.map(s.anchor), map.map(s.head))).collect()
}

/// Edits for a tidy file: no blanks at the ends of lines (`trim`), and a line break at the end of a
/// text that is not empty (`final_newline`).
pub fn tidy(t: &PieceTable, trim: bool, final_newline: bool) -> Vec<TextEdit> {
    let mut edits = Vec::new();
    let len = t.len();
    if trim {
        let mut end_of_line = |end: usize, last: Option<u8>| {
            // Few lines end in a blank: look closer only at those (U+3000 ends in 0x80).
            if !matches!(last, Some(b' ' | b'\t' | 0x80)) {
                return;
            }
            let line_start = t.line_start(t.line_at(end));
            let mut start = end;
            loop {
                let from = line_start.max(start.saturating_sub(96));
                let bytes = t.bytes_in(from..start);
                let mut n = bytes.len();
                while n > 0 {
                    if matches!(bytes[n - 1], b' ' | b'\t') {
                        n -= 1;
                    } else if bytes[..n].ends_with("\u{3000}".as_bytes()) {
                        n -= 3;
                    } else {
                        break;
                    }
                }
                let kept = from + n;
                // Up to two bytes may belong to a full-width space cut in half: look again from there.
                let more = kept < start && n < 3 && from > line_start;
                start = kept;
                if !more {
                    break;
                }
            }
            if start < end {
                edits.push(TextEdit::new(start..end, ""));
            }
        };
        let mut pos = 0;
        let mut last = None;
        t.for_each_span(0..len, |span| {
            for i in memchr::memchr_iter(b'\n', span) {
                end_of_line(pos + i, if i > 0 { Some(span[i - 1]) } else { last });
            }
            pos += span.len();
            last = span.last().copied().or(last);
            true
        });
        end_of_line(len, last);
    }
    if final_newline && len > 0 {
        // The text left after trimming decides: it may be empty, or end in a line break.
        let cut = edits.last().filter(|e| e.range.end == len).map_or(len, |e| e.range.start);
        if cut > 0 && t.bytes_in(cut - 1..cut) != b"\n" {
            match edits.last_mut() {
                Some(e) if e.range.end == len => e.text = "\n".into(),
                _ => edits.push(TextEdit::new(len..len, "\n")),
            }
        }
    }
    edits
}

fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\u{3000}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EditKind, TextModel};

    fn joined(text: &str, sels: &[Selection]) -> Option<(String, Vec<Selection>)> {
        let mut m = TextModel::new(PieceTable::from_string(text));
        let plan = join(m.table(), sels)?;
        m.apply(&plan.edits, EditKind::Other);
        Some((m.table().string_in(0..m.table().len()), plan.selections))
    }

    #[test]
    fn tidies_the_text() {
        let tidied = |s: &str, trim, newline| {
            let mut m = TextModel::new(PieceTable::from_string(""));
            // In pieces, so spans end anywhere.
            for (i, c) in s.char_indices() {
                m.apply(&[TextEdit::new(i..i, c)], EditKind::Other);
            }
            let edits = tidy(m.table(), trim, newline);
            m.apply(&edits, EditKind::Other);
            m.table().string_in(0..m.table().len())
        };
        assert_eq!(tidied("a \nb\t\u{3000} \n  \nc", true, true), "a\nb\n\nc\n");
        assert_eq!(tidied("a \nb", false, true), "a \nb\n");
        assert_eq!(tidied("a\nb  ", true, true), "a\nb\n");
        assert_eq!(tidied("a\n  ", true, true), "a\n");
        assert_eq!(tidied("  ", true, true), "");
        assert_eq!(tidied("", true, true), "");
        assert_eq!(tidied("a\u{3040}\n", true, true), "a\u{3040}\n", "0x80 alone is no blank");
        for n in [94, 95, 96, 97, 191, 192, 193, 400] {
            assert_eq!(tidied(&format!("x{}\ny", "\u{3000}".repeat(n)), true, false), "x\ny");
            assert_eq!(tidied(&format!("x{}\u{3000}\ny", " ".repeat(n)), true, false), "x\ny");
        }
        assert!(tidy(&PieceTable::from_string("a\nb\n"), true, true).is_empty());
    }

    #[test]
    fn joins_lines() {
        let caret = Selection::caret;
        assert_eq!(joined("ab \n  cd\nef", &[caret(1)]), Some(("ab cd\nef".into(), vec![caret(1)])));
        assert_eq!(joined("日本\n語\nab\n語", &[Selection::new(0, 15)]).unwrap().0, "日本語 ab 語");
        assert_eq!(joined("a\n\n \n\tb\nc", &[Selection::new(0, 7)]).unwrap().0, "a b\nc");
        assert_eq!(joined("  \nx", &[caret(0)]).unwrap().0, "x");
        assert_eq!(joined("x\n  ", &[caret(0)]).unwrap().0, "x");
        assert_eq!(joined("last", &[caret(0)]), None);
        assert_eq!(joined("a\nb", &[caret(3)]), None);
        // Neighbouring carets do not join a line twice; a selection ending at a line start excludes it.
        assert_eq!(joined("a\nb\nc\nd", &[caret(2), caret(0)]).unwrap().0, "a b c\nd");
        assert_eq!(joined("a\n\nb", &[caret(0), caret(2)]).unwrap().0, "a b");
        assert_eq!(joined("a\nb\nc", &[Selection::new(0, 4)]).unwrap().0, "a b\nc");
        // The end of the selection follows the text.
        assert_eq!(joined("a\n  bcd", &[Selection::new(0, 6)]), Some(("a bcd".into(), vec![Selection::new(0, 4)])));
    }
}
