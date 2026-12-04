//! OS-independent helpers for the find/replace bar (matching Mac `FindBar.swift`).

use std::ops::Range;

use lightwrite_core::model::Selection;

/// Maximum selection length (in bytes) seeded automatically into the find query when opening
/// the find bar (matching `FindBar.swift`: `s.range.count < 1000`).
pub const MAX_SEED_QUERY_BYTES: usize = 999;

/// Maximum match ranges kept in memory for highlighting and index lookup (`FindBar.swift`).
pub const FIND_ALL_LIMIT: usize = 500_000;

/// Escapes PCRE2 metacharacters so `s` matches literally when regex mode is enabled
/// (matching `NSRegularExpression.escapedPattern(for:)` in `FindBar.swift`).
pub fn escape_regex_pattern(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        if matches!(
            ch,
            '\\' | '^' | '$' | '.' | '|' | '?' | '*' | '+' | '(' | ')' | '[' | ']' | '{' | '}'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Returns a query seeded from a selection when opening the find bar: non-empty, single-line,
/// and shorter than 1000 bytes. Escapes regex metacharacters when `regex` is enabled.
pub fn seed_query_from_selection(text: &str, regex: bool) -> Option<String> {
    if text.is_empty()
        || text.len() > MAX_SEED_QUERY_BYTES
        || text.contains('\n')
        || text.contains('\r')
    {
        return None;
    }
    Some(if regex { escape_regex_pattern(text) } else { text.to_string() })
}

/// Formats a query for "Use Selection for Find" (Ctrl+E / Cmd+E). Accepts multi-line text,
/// returning `None` only when the selection is empty.
pub fn query_from_use_selection(text: &str, regex: bool) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    Some(if regex { escape_regex_pattern(text) } else { text.to_string() })
}

/// Formats the match counter shown in the find bar (`"3 / 12"`, `"12 件"`, or `"見つかりません"`).
pub fn format_find_count(current_index: Option<usize>, total: usize) -> String {
    if total == 0 {
        return "見つかりません".to_string();
    }
    match current_index {
        Some(i) if i < total => format!("{} / {}", i + 1, total),
        _ => format!("{total} 件"),
    }
}

/// Formats the completion status after Replace All.
pub fn format_replace_count(count: usize) -> String {
    format!("{count} 件置換しました")
}

/// Formats a regex or search error message for the find bar status label.
pub fn format_find_error(message: &str) -> String {
    format!("⚠︎ {message}")
}

/// Finds the index of `target` in sorted match `ranges` in `O(log n)` time.
pub fn match_index_in_ranges(ranges: &[Range<usize>], target: &Range<usize>) -> Option<usize> {
    let start_idx = ranges.partition_point(|r| r.start < target.start);
    let mut i = start_idx;
    while i < ranges.len() && ranges[i].start == target.start {
        if &ranges[i] == target {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Picks the next or previous match from precomputed `ranges` (with wrap-around), matching
/// `FindController.findNext(backwards:)` in `FindBar.swift` while also advancing across
/// consecutive empty matches.
pub fn find_next_in_ranges(
    ranges: &[Range<usize>],
    sel: Selection,
    current_match: Option<&Range<usize>>,
    backwards: bool,
) -> Option<Range<usize>> {
    if ranges.is_empty() {
        return None;
    }
    let sr = sel.range();
    if backwards {
        let idx = ranges.partition_point(|r| r.start < sr.start);
        if idx > 0 {
            return Some(ranges[idx - 1].clone());
        }
        return ranges.last().cloned();
    }
    let idx = ranges.partition_point(|r| r.start < sr.start);
    for r in &ranges[idx..] {
        if r.start > sr.start {
            return Some(r.clone());
        }
        if r.start == sr.start && sel.is_empty() && current_match != Some(r) {
            return Some(r.clone());
        }
    }
    ranges.first().cloned()
}

/// Computes the starting byte offset for a forward `core::search::find_next` call when searching
/// directly on a snapshot (matching `FindBar.swift`, plus empty-match advancement).
pub fn forward_search_start(
    bytes: &[u8],
    sel: Selection,
    current_match: Option<&Range<usize>>,
) -> usize {
    let sr = sel.range();
    let should_advance = !sel.is_empty() || current_match == Some(&sr);
    if !should_advance {
        return sel.head.min(bytes.len());
    }
    if sr.start >= bytes.len() {
        return 0;
    }
    let mut from = sr.start + 1;
    while from < bytes.len() && (bytes[from] & 0xC0) == 0x80 {
        from += 1;
    }
    from
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_regex_escapes_pcre2_metacharacters() {
        assert_eq!(escape_regex_pattern("plain text 123"), "plain text 123");
        assert_eq!(
            escape_regex_pattern(r"a.b+c*d?e^f$g(h)[i]{j}|k\l"),
            r"a\.b\+c\*d\?e\^f\$g\(h\)\[i\]\{j\}\|k\\l"
        );
        assert_eq!(escape_regex_pattern("日本語(1)"), r"日本語\(1\)");
    }

    #[test]
    fn seed_query_enforces_single_line_and_length_limit() {
        assert_eq!(seed_query_from_selection("", false), None);
        assert_eq!(seed_query_from_selection("hello", false), Some("hello".into()));
        assert_eq!(seed_query_from_selection("a.b", true), Some(r"a\.b".into()));
        assert_eq!(seed_query_from_selection("a\nb", false), None);
        assert_eq!(seed_query_from_selection("a\rb", false), None);
        let ok = "a".repeat(MAX_SEED_QUERY_BYTES);
        assert_eq!(seed_query_from_selection(&ok, false), Some(ok));
        let too_long = "a".repeat(MAX_SEED_QUERY_BYTES + 1);
        assert_eq!(seed_query_from_selection(&too_long, false), None);
    }

    #[test]
    fn use_selection_allows_multiline_and_escapes_regex() {
        assert_eq!(query_from_use_selection("", false), None);
        assert_eq!(query_from_use_selection("a\nb", false), Some("a\nb".into()));
        assert_eq!(query_from_use_selection("a+b", true), Some(r"a\+b".into()));
    }

    #[test]
    fn count_and_error_formatting() {
        assert_eq!(format_find_count(None, 0), "見つかりません");
        assert_eq!(format_find_count(Some(0), 0), "見つかりません");
        assert_eq!(format_find_count(None, 12), "12 件");
        assert_eq!(format_find_count(Some(2), 12), "3 / 12");
        assert_eq!(format_find_count(Some(12), 12), "12 件");
        assert_eq!(format_replace_count(5), "5 件置換しました");
        assert_eq!(format_find_error("bad"), "⚠︎ bad");
    }

    #[test]
    fn match_index_and_navigation_with_wrap_and_empty_matches() {
        let ranges = vec![0..3, 6..9, 12..15];
        assert_eq!(match_index_in_ranges(&ranges, &(6..9)), Some(1));
        assert_eq!(match_index_in_ranges(&ranges, &(7..9)), None);

        // Caret at 0 picks 0..3; selection 0..3 advances to 6..9; 12..15 wraps to 0..3.
        assert_eq!(find_next_in_ranges(&ranges, Selection::caret(0), None, false), Some(0..3));
        assert_eq!(find_next_in_ranges(&ranges, Selection::new(0, 3), Some(&(0..3)), false), Some(6..9));
        assert_eq!(find_next_in_ranges(&ranges, Selection::new(12, 15), Some(&(12..15)), false), Some(0..3));

        // Backwards from 0..3 wraps to 12..15; from 12..15 goes to 6..9.
        assert_eq!(find_next_in_ranges(&ranges, Selection::new(0, 3), Some(&(0..3)), true), Some(12..15));
        assert_eq!(find_next_in_ranges(&ranges, Selection::new(12, 15), Some(&(12..15)), true), Some(6..9));

        // Empty matches (e.g. `^`): advancing when already on an empty match moves to the next one.
        let empty = vec![0..0, 4..4, 8..8];
        assert_eq!(find_next_in_ranges(&empty, Selection::caret(0), None, false), Some(0..0));
        assert_eq!(find_next_in_ranges(&empty, Selection::caret(0), Some(&(0..0)), false), Some(4..4));
        assert_eq!(find_next_in_ranges(&empty, Selection::caret(8), Some(&(8..8)), false), Some(0..0));
    }

    #[test]
    fn forward_search_start_respects_utf8_boundaries() {
        let s = "あいう"; // 3 bytes per char: 0..3, 3..6, 6..9
        let b = s.as_bytes();
        assert_eq!(forward_search_start(b, Selection::caret(0), None), 0);
        assert_eq!(forward_search_start(b, Selection::new(0, 3), None), 3);
        assert_eq!(forward_search_start(b, Selection::caret(0), Some(&(0..0))), 3);
        assert_eq!(forward_search_start(b, Selection::caret(9), Some(&(9..9))), 0);
    }
}
