//! Brackets: the partner of a bracket, the pair around a selection, and typing in pairs.
//!
//! Matching counts brackets of one kind only and does not look at the syntax, so it works in any
//! text; callers bound the distance to search.

use std::ops::Range;

use crate::model::{PlannedEdits, Selection, TextEdit};
use crate::piece::PieceTable;

const PAIRS: [(&str, &str); 11] = [
    ("(", ")"),
    ("[", "]"),
    ("{", "}"),
    ("「", "」"),
    ("『", "』"),
    ("（", "）"),
    ("【", "】"),
    ("［", "］"),
    ("｛", "｝"),
    ("〈", "〉"),
    ("《", "》"),
];
/// Bytes of the longest bracket.
const MAX_LEN: usize = 3;
const CHUNK: usize = 16 * 1024;

/// Byte ranges of an opening bracket and the one closing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BracketPair {
    pub open: Range<usize>,
    pub close: Range<usize>,
}

/// The bracket `p` starts with: its kind and whether it opens.
#[inline]
fn bracket(p: &[u8]) -> Option<(usize, bool)> {
    match p.first()? {
        b'(' => Some((0, true)),
        b')' => Some((0, false)),
        b'[' => Some((1, true)),
        b']' => Some((1, false)),
        b'{' => Some((2, true)),
        b'}' => Some((2, false)),
        // The others start with E3 80 (「…》) or EF BC / EF BD (full-width forms).
        0xE3 if p.get(1) == Some(&0x80) => wide_bracket(p),
        0xEF if matches!(p.get(1), Some(0xBC | 0xBD)) => wide_bracket(p),
        _ => None,
    }
}

fn wide_bracket(p: &[u8]) -> Option<(usize, bool)> {
    PAIRS.iter().enumerate().skip(3).find_map(|(kind, (open, close))| {
        if p.starts_with(open.as_bytes()) {
            Some((kind, true))
        } else {
            p.starts_with(close.as_bytes()).then_some((kind, false))
        }
    })
}

/// Calls `body` with each bracket starting in `r`, in order, until it returns false.
fn brackets_forward(t: &PieceTable, r: Range<usize>, mut body: impl FnMut(usize, usize, bool) -> bool) {
    let mut at = r.start;
    while at < r.end {
        let end = r.end.min(at + CHUNK);
        let bytes = t.bytes_in(at..t.len().min(end + MAX_LEN - 1));
        for i in 0..end - at {
            if let Some((kind, open)) = bracket(&bytes[i..]) {
                if !body(at + i, kind, open) {
                    return;
                }
            }
        }
        at = end;
    }
}

/// Like [`brackets_forward`], from the end of `r` to its start.
fn brackets_backward(t: &PieceTable, r: Range<usize>, mut body: impl FnMut(usize, usize, bool) -> bool) {
    let mut end = r.end;
    while end > r.start {
        let at = r.start.max(end.saturating_sub(CHUNK));
        let bytes = t.bytes_in(at..t.len().min(end + MAX_LEN - 1));
        for i in (0..end - at).rev() {
            if let Some((kind, open)) = bracket(&bytes[i..]) {
                if !body(at + i, kind, open) {
                    return;
                }
            }
        }
        end = at;
    }
}

/// Start of the bracket closing one of `kind` that opened before `from`.
fn closing(t: &PieceTable, from: usize, kind: usize, limit: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut found = None;
    brackets_forward(t, from..t.len().min(from.saturating_add(limit)), |at, k, open| {
        if k == kind {
            depth = if open { depth + 1 } else { depth - 1 };
            found = (depth == 0).then_some(at);
        }
        depth > 0
    });
    found
}

fn opening(t: &PieceTable, to: usize, kind: usize, limit: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut found = None;
    brackets_backward(t, to.saturating_sub(limit)..to, |at, k, open| {
        if k == kind {
            depth = if open { depth - 1 } else { depth + 1 };
            found = (depth == 0).then_some(at);
        }
        depth > 0
    });
    found
}

/// The pair one of whose brackets touches `caret`: the bracket after it, or else the one before.
/// The partner is searched up to `limit` bytes away.
pub fn matching(t: &PieceTable, caret: usize, limit: usize) -> Option<BracketPair> {
    let caret = caret.min(t.len());
    let after = t.bytes_in(caret..t.len().min(caret + MAX_LEN));
    let before = t.bytes_in(caret.saturating_sub(MAX_LEN)..caret);
    let (at, kind, open) = bracket(&after).map(|(k, o)| (caret, k, o)).or_else(|| {
        (0..before.len()).rev().find_map(|i| {
            let (k, o) = bracket(&before[i..])?;
            (i + PAIRS[k].0.len() == before.len()).then_some((caret - PAIRS[k].0.len(), k, o))
        })
    })?;
    let n = PAIRS[kind].0.len();
    let (a, b) = if open { (at, closing(t, at + n, kind, limit)?) } else { (opening(t, at, kind, limit)?, at) };
    Some(BracketPair { open: a..a + n, close: b..b + n })
}

/// The innermost pair with `range` between its brackets, searched up to `limit` bytes each way.
pub fn enclosing(t: &PieceTable, range: Range<usize>, limit: usize) -> Option<BracketPair> {
    let mut depth = [0usize; PAIRS.len()];
    // Shared by all candidates, so many unclosed brackets do not each cost a full search.
    let mut budget = limit;
    let mut found = None;
    let start = range.start.min(t.len());
    brackets_backward(t, start.saturating_sub(limit)..start, |at, kind, open| {
        let n = PAIRS[kind].0.len();
        if !open {
            depth[kind] += 1;
            return true;
        }
        if depth[kind] > 0 {
            depth[kind] -= 1;
            return true;
        }
        if at + n > start {
            return true;
        }
        match closing(t, at + n, kind, (start - at).saturating_add(budget)) {
            Some(close) if close >= range.end => {
                found = Some(BracketPair { open: at..at + n, close: close..close + n });
                false
            }
            Some(close) => {
                budget = budget.saturating_sub(close.saturating_sub(start));
                budget > 0
            }
            None => false,
        }
    });
    found
}

/// What typing `text` does with automatic pairs: an opening bracket or a quote also inserts its
/// partner, or goes around a selection, and typing the partner that is already there steps over
/// it. `None` if nothing of that applies and the text is typed as usual.
pub fn type_text(t: &PieceTable, selections: &[Selection], text: &str) -> Option<PlannedEdits> {
    let quote = matches!(text, "\"" | "'" | "`");
    let partner = if quote { Some(text) } else { PAIRS[..3].iter().find(|p| p.0 == text).map(|p| p.1) };
    let closes = quote || PAIRS[..3].iter().any(|p| p.1 == text);
    if partner.is_none() && !closes {
        return None;
    }
    let mut special = false;
    let mut edits = Vec::with_capacity(selections.len());
    let mut after = vec![Selection::caret(0); selections.len()];
    let mut order: Vec<usize> = (0..selections.len()).collect();
    order.sort_by_key(|&i| selections[i].range().start);
    let mut added = 0usize;
    let mut removed = 0usize;
    for i in order {
        let s = selections[i];
        let r = s.range();
        let moved = |off: usize| off + added - removed;
        if let (Some(close), false) = (partner, r.is_empty()) {
            special = true;
            after[i] = Selection::new(moved(s.anchor) + text.len(), moved(s.head) + text.len());
            edits.push(TextEdit::new(r.start..r.start, text));
            edits.push(TextEdit::new(r.end..r.end, close));
            added += text.len() + close.len();
            continue;
        }
        let next = if r.is_empty() { t.bytes_in(r.end..t.len().min(r.end + 1)).first().copied() } else { None };
        if closes && r.is_empty() && next == Some(text.as_bytes()[0]) {
            special = true;
            after[i] = Selection::caret(moved(r.start) + text.len());
            continue;
        }
        let mut insert = text.to_string();
        if let Some(close) = partner {
            let room = next.is_none_or(|b| b.is_ascii_whitespace() || b")]},;:.".contains(&b));
            // An apostrophe, or the end of a longer run of quotes.
            let word = quote && {
                let before = t.bytes_in(r.start.saturating_sub(1)..r.start);
                before.first().is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'\\' || b >= 0x80 || b == text.as_bytes()[0])
            };
            if room && !word {
                special = true;
                insert.push_str(close);
            }
        }
        after[i] = Selection::caret(moved(r.start) + text.len());
        added += insert.len();
        removed += r.len();
        edits.push(TextEdit::new(r, insert));
    }
    special.then_some(PlannedEdits { edits, selections: after })
}

/// Backspace between the two halves of empty pairs removes both. `None` unless every selection is
/// a caret in such a pair.
pub fn delete_backward(t: &PieceTable, selections: &[Selection]) -> Option<PlannedEdits> {
    let mut edits = Vec::with_capacity(selections.len());
    for s in selections {
        let c = s.head;
        if !s.is_empty() || c == 0 || c >= t.len() {
            return None;
        }
        let around = t.bytes_in(c - 1..c + 1);
        if !matches!(&around[..], b"()" | b"[]" | b"{}" | b"\"\"" | b"''" | b"``") {
            return None;
        }
        edits.push(TextEdit::new(c - 1..c + 1, ""));
    }
    let mut starts: Vec<usize> = edits.iter().map(|e| e.range.start).collect();
    starts.sort_unstable();
    let selections = edits.iter().map(|e| Selection::caret(e.range.start - 2 * starts.partition_point(|&s| s < e.range.start))).collect();
    Some(PlannedEdits { edits, selections })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EditKind, TextModel};

    fn table(s: &str) -> PieceTable {
        PieceTable::from_string(s)
    }

    fn pair(t: &PieceTable, p: Option<BracketPair>) -> Option<(String, usize, usize)> {
        p.map(|p| (t.string_in(p.open.clone()) + &t.string_in(p.close.clone()), p.open.start, p.close.start))
    }

    #[test]
    fn partners_of_brackets() {
        let t = table("f(a[1], (b)) 「あ『い』」");
        assert_eq!(pair(&t, matching(&t, 1, 1000)), Some(("()".into(), 1, 11)));
        assert_eq!(pair(&t, matching(&t, 12, 1000)), Some(("()".into(), 1, 11)), "before the caret");
        assert_eq!(pair(&t, matching(&t, 9, 1000)), Some(("()".into(), 8, 10)), "just inside");
        assert_eq!(pair(&t, matching(&t, 13, 1000)), Some(("「」".into(), 13, 28)));
        assert_eq!(pair(&t, matching(&t, t.len(), 1000)), Some(("「」".into(), 13, 28)));
        assert_eq!(matching(&t, 1, 5), None, "past the limit");
        assert_eq!(matching(&t, 5, 1000).map(|p| p.open.start), Some(3), "a[1] at ]");
        assert_eq!(matching(&table("(()"), 0, 1000), None);
        assert_eq!(matching(&table(""), 0, 1000), None);
        // Brackets across chunk boundaries, in pieces.
        let filler = "x「y」".repeat(CHUNK / 5);
        let mut m = TextModel::new(table(&format!("{filler}」")));
        m.apply(&[TextEdit::new(0..0, "「")], EditKind::Other);
        let t = m.table();
        assert_eq!(matching(t, 0, usize::MAX).unwrap().close.end, t.len());
        assert_eq!(matching(t, t.len(), usize::MAX).unwrap().open.start, 0);
    }

    #[test]
    fn pairs_around_a_selection() {
        let t = table("a { b (c) [d } e");
        assert_eq!(pair(&t, enclosing(&t, 7..8, 1000)), Some(("()".into(), 6, 8)));
        assert_eq!(pair(&t, enclosing(&t, 6..9, 1000)), Some(("{}".into(), 2, 13)), "from outside the inner pair");
        assert_eq!(enclosing(&t, 11..12, 1000), None, "the nearest bracket is never closed");
        assert_eq!(enclosing(&t, 0..0, 1000), None);
        assert_eq!(enclosing(&t, 15..15, 1000), None);
        let t = table("(a) ((b) c)");
        assert_eq!(pair(&t, enclosing(&t, 9..9, 1000)), Some(("()".into(), 4, 10)));
    }

    fn typed(s: &str, sels: &[Selection], text: &str) -> Option<(String, Vec<(usize, usize)>)> {
        let mut m = TextModel::new(table(s));
        let plan = type_text(m.table(), sels, text)?;
        let after = plan.selections.clone();
        m.apply_with_selections(&plan.edits, EditKind::Typing, |_| after);
        Some((m.table().string_in(0..m.table().len()), plan.selections.iter().map(|s| (s.anchor, s.head)).collect()))
    }

    #[test]
    fn typing_in_pairs() {
        let c = Selection::caret;
        assert_eq!(typed("", &[c(0)], "("), Some(("()".into(), vec![(1, 1)])));
        assert_eq!(typed("a b", &[c(0)], "("), None, "before a word");
        assert_eq!(typed("()", &[c(1)], ")"), Some(("()".into(), vec![(2, 2)])), "steps over");
        assert_eq!(typed("(", &[c(1)], ")"), None);
        assert_eq!(typed("don", &[c(3)], "'"), None, "apostrophe");
        assert_eq!(typed("x = ", &[c(4)], "\""), Some(("x = \"\"".into(), vec![(5, 5)])));
        assert_eq!(typed("\"\"", &[c(1)], "\""), Some(("\"\"".into(), vec![(2, 2)])));
        assert_eq!(typed("ab cd", &[Selection::new(0, 2), Selection::new(5, 3)], "["), Some(("[ab] [cd]".into(), vec![(1, 3), (8, 6)])));
        // Carets in any order, each with its own case.
        assert_eq!(typed("()\n\nab", &[c(5), c(3), c(1)], "("), Some(("(())\n()\na(b".into(), vec![(10, 10), (6, 6), (2, 2)])));
        assert_eq!(typed("a", &[c(0)], "x"), None);
    }

    #[test]
    fn deleting_empty_pairs() {
        let c = Selection::caret;
        let t = table("() [] \"\"");
        let p = delete_backward(&t, &[c(7), c(1), c(4)]).unwrap();
        assert_eq!(p.selections, [c(2), c(0), c(1)]);
        let mut m = TextModel::new(t.clone());
        m.apply(&p.edits, EditKind::DeleteBackward);
        assert_eq!(m.table().string_in(0..2), "  ");
        assert_eq!(delete_backward(&t, &[c(1), c(2)]), None);
        assert_eq!(delete_backward(&t, &[c(0)]), None);
    }
}
