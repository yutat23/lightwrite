//! OS-independent helpers for the find/replace bar (matching Mac `FindBar.swift`).

use std::ops::Range;

use lightwrite_core::model::Selection;
use lightwrite_core::search::SearchOptions;
use lightwrite_core::PieceTable;

/// Maximum selection length (in bytes) seeded automatically into the find query when opening
/// the find bar (matching `FindBar.swift`: `s.range.count < 1000`).
pub const MAX_SEED_QUERY_BYTES: usize = 999;

/// Maximum match ranges kept in memory for highlighting and index lookup (`FindBar.swift`).
pub const FIND_ALL_LIMIT: usize = 500_000;

/// Document size threshold (in bytes) above which `find_next` / `find_previous` falls back to a
/// background worker instead of materializing a snapshot and scanning on the UI thread.
pub const SYNC_FIND_THRESHOLD: usize = 256 * 1024;

/// Search criteria (query + options) associated with cached match ranges or an in-flight search.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindKey {
    pub query: String,
    pub options: SearchOptions,
}

impl FindKey {
    pub fn new(query: impl Into<String>, options: SearchOptions) -> Self {
        Self { query: query.into(), options }
    }
}

/// Clamps `offset` to `0..=table.len()` and backs up over any UTF-8 continuation bytes
/// (`0x80..=0xBF`) so the returned offset always lies on a valid character boundary.
pub fn clamp_to_char_boundary(table: &PieceTable, offset: usize) -> usize {
    let mut pos = offset.min(table.len());
    while pos > 0 && pos < table.len() && (table.byte_at(pos) & 0xC0) == 0x80 {
        pos -= 1;
    }
    pos
}

/// Returns the subslice of sorted, non-overlapping `matches` that can intersect the byte window
/// `window_start..=window_end` in `O(log n)` time, including zero-width matches at either
/// boundary and matches starting at `window_end` (such as a newline match at line end).
pub fn matches_in_range(
    matches: &[Range<usize>],
    window_start: usize,
    window_end: usize,
) -> &[Range<usize>] {
    if matches.is_empty() || window_start > window_end {
        return &[];
    }
    let start_idx = matches.partition_point(|m| {
        m.end < window_start || (m.end == window_start && !m.is_empty())
    });
    let end_idx = matches.partition_point(|m| m.start <= window_end);
    if start_idx >= end_idx {
        return &[];
    }
    &matches[start_idx..end_idx]
}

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
        // If a zero-width match precedes a non-empty selection at the same start offset
        // (e.g. `(?=a)|a` producing `0..0` then `0..1`), step back to it first.
        if !sel.is_empty() {
            if let Some(r) = ranges.get(idx) {
                if r.start == sr.start && r.end < sr.end {
                    return Some(r.clone());
                }
            }
        }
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

/// Find bar row heights in DIPs.
pub const FIND_ROW_H_DIP: i32 = 34;
pub const REPLACE_ROW_H_DIP: i32 = 32;

/// Client-coordinate rectangle of a find-bar control in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CtrlRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl CtrlRect {
    #[inline]
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
}

/// Computed pixel rectangles for every control in the find/replace bar (`None` = hidden).
///
/// Guarantees that visible controls on each row never overlap and always stay within `0..=width`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FindBarLayout {
    pub mode: Option<CtrlRect>,
    pub find_edit: Option<CtrlRect>,
    pub case_btn: Option<CtrlRect>,
    pub word_btn: Option<CtrlRect>,
    pub regex_btn: Option<CtrlRect>,
    pub count_label: Option<CtrlRect>,
    pub prev_btn: Option<CtrlRect>,
    pub next_btn: Option<CtrlRect>,
    pub close_btn: Option<CtrlRect>,
    pub replace_edit: Option<CtrlRect>,
    pub replace_btn: Option<CtrlRect>,
    pub replace_all_btn: Option<CtrlRect>,
    pub in_selection: Option<CtrlRect>,
}

fn scale_dip(dip: i32, dpi: u32) -> i32 {
    ((dip as f32) * (dpi.max(96) as f32) / 96.0).round() as i32
}

/// Computes non-overlapping, in-bounds placements for the find/replace bar controls at `width_px`.
pub fn compute_findbar_layout(width_px: i32, dpi: u32, shows_replace: bool) -> FindBarLayout {
    let mut out = FindBarLayout::default();
    let w = width_px.max(0);
    if w == 0 {
        return out;
    }
    let s = |dip: i32| scale_dip(dip, dpi);
    let r = |x: i32, y: i32, cw: i32, ch: i32| CtrlRect { x, y, w: cw, h: ch };

    let row_y1 = s(4);
    let ctrl_h = s(26);
    let row_y2 = s(FIND_ROW_H_DIP + 2);

    let pad_n = s(8);
    let gap_n = s(5);
    let mode_n = s(24);
    let case_n = s(30);
    let word_n = s(30);
    let regex_n = s(30);
    // Icon buttons (chevrons and the close cross).
    let prev_n = s(28);
    let next_n = s(28);
    let close_n = s(28);
    let toggles_n = case_n + gap_n + word_n + gap_n + regex_n;
    let right_n = prev_n + gap_n + next_n + gap_n + close_n;

    // Normal row 1 fixed width (with count_label slot).
    let fixed_with_count = pad_n + mode_n + gap_n + gap_n + toggles_n + gap_n * 2 + right_n + pad_n;
    // Normal row 1 fixed width (without count_label).
    let fixed_no_count = pad_n + mode_n + gap_n + gap_n + toggles_n + gap_n + right_n + pad_n;

    // Tier 1: roomy window with count label and normal button sizes.
    if w >= fixed_with_count + s(120) {
        let flex = w - fixed_with_count;
        let edit_w = if flex >= s(200) {
            ((flex * 62) / 100).clamp(s(160), s(380)).min((flex - s(60)).max(s(80)))
        } else {
            ((flex * 62) / 100).clamp(s(80), s(380)).min(flex - s(40))
        };
        let x_mode = pad_n;
        let x_edit = x_mode + mode_n + gap_n;
        let x_case = x_edit + edit_w + gap_n;
        let x_word = x_case + case_n + gap_n;
        let x_regex = x_word + word_n + gap_n;
        let x_count = x_regex + regex_n + gap_n * 2;
        let x_close = w - pad_n - close_n;
        let x_next = x_close - gap_n - next_n;
        let x_prev = x_next - gap_n - prev_n;
        let count_w = (x_prev - gap_n - x_count).max(0);

        out.mode = Some(r(x_mode, row_y1, mode_n, ctrl_h));
        out.find_edit = Some(r(x_edit, row_y1, edit_w, ctrl_h));
        out.case_btn = Some(r(x_case, row_y1, case_n, ctrl_h));
        out.word_btn = Some(r(x_word, row_y1, word_n, ctrl_h));
        out.regex_btn = Some(r(x_regex, row_y1, regex_n, ctrl_h));
        if count_w > 0 {
            out.count_label = Some(r(x_count, row_y1, count_w, ctrl_h));
        }
        out.prev_btn = Some(r(x_prev, row_y1, prev_n, ctrl_h));
        out.next_btn = Some(r(x_next, row_y1, next_n, ctrl_h));
        out.close_btn = Some(r(x_close, row_y1, close_n, ctrl_h));
    } else if w >= fixed_no_count + s(80) {
        // Tier 2: hide count_label, keep normal buttons and shrink edit.
        let edit_w = w - fixed_no_count;
        let x_mode = pad_n;
        let x_edit = x_mode + mode_n + gap_n;
        let x_case = x_edit + edit_w + gap_n;
        let x_word = x_case + case_n + gap_n;
        let x_regex = x_word + word_n + gap_n;
        let x_prev = x_regex + regex_n + gap_n;
        let x_next = x_prev + prev_n + gap_n;
        let x_close = x_next + next_n + gap_n;

        out.mode = Some(r(x_mode, row_y1, mode_n, ctrl_h));
        out.find_edit = Some(r(x_edit, row_y1, edit_w, ctrl_h));
        out.case_btn = Some(r(x_case, row_y1, case_n, ctrl_h));
        out.word_btn = Some(r(x_word, row_y1, word_n, ctrl_h));
        out.regex_btn = Some(r(x_regex, row_y1, regex_n, ctrl_h));
        out.prev_btn = Some(r(x_prev, row_y1, prev_n, ctrl_h));
        out.next_btn = Some(r(x_next, row_y1, next_n, ctrl_h));
        out.close_btn = Some(r(x_close, row_y1, close_n, ctrl_h));
    } else {
        // Tier 3+: narrow window — compact padding/gaps/buttons, then hide lower-priority buttons.
        let pad = s(4);
        let gap = s(2);
        let mode_c = s(22);
        let case_c = s(26);
        let word_c = s(26);
        let regex_c = s(26);
        let prev_c = s(24);
        let next_c = s(24);
        let close_c = s(24);
        let toggles_c = case_c + gap + word_c + gap + regex_c;
        let right_c = prev_c + gap + next_c + gap + close_c;

        let fixed_all_c = pad + mode_c + gap + gap + toggles_c + gap + right_c + pad;
        let fixed_no_toggles = pad + mode_c + gap + gap + right_c + pad;
        let fixed_no_nav = pad + mode_c + gap + gap + close_c + pad;
        let fixed_edit_close = pad + gap + close_c + pad;

        if w >= fixed_all_c + s(56) {
            let edit_w = w - fixed_all_c;
            let mut x = pad;
            out.mode = Some(r(x, row_y1, mode_c, ctrl_h));
            x += mode_c + gap;
            out.find_edit = Some(r(x, row_y1, edit_w, ctrl_h));
            x += edit_w + gap;
            out.case_btn = Some(r(x, row_y1, case_c, ctrl_h));
            x += case_c + gap;
            out.word_btn = Some(r(x, row_y1, word_c, ctrl_h));
            x += word_c + gap;
            out.regex_btn = Some(r(x, row_y1, regex_c, ctrl_h));
            x += regex_c + gap;
            out.prev_btn = Some(r(x, row_y1, prev_c, ctrl_h));
            x += prev_c + gap;
            out.next_btn = Some(r(x, row_y1, next_c, ctrl_h));
            x += next_c + gap;
            out.close_btn = Some(r(x, row_y1, close_c, ctrl_h));
        } else if w >= fixed_no_toggles + s(56) {
            let edit_w = w - fixed_no_toggles;
            let mut x = pad;
            out.mode = Some(r(x, row_y1, mode_c, ctrl_h));
            x += mode_c + gap;
            out.find_edit = Some(r(x, row_y1, edit_w, ctrl_h));
            x += edit_w + gap;
            out.prev_btn = Some(r(x, row_y1, prev_c, ctrl_h));
            x += prev_c + gap;
            out.next_btn = Some(r(x, row_y1, next_c, ctrl_h));
            x += next_c + gap;
            out.close_btn = Some(r(x, row_y1, close_c, ctrl_h));
        } else if w >= fixed_no_nav + s(48) {
            let edit_w = w - fixed_no_nav;
            let mut x = pad;
            out.mode = Some(r(x, row_y1, mode_c, ctrl_h));
            x += mode_c + gap;
            out.find_edit = Some(r(x, row_y1, edit_w, ctrl_h));
            x += edit_w + gap;
            out.close_btn = Some(r(x, row_y1, close_c, ctrl_h));
        } else if w >= fixed_edit_close + s(24) {
            let edit_w = w - fixed_edit_close;
            let x = pad;
            out.find_edit = Some(r(x, row_y1, edit_w, ctrl_h));
            out.close_btn = Some(r(x + edit_w + gap, row_y1, close_c, ctrl_h));
        } else if w >= pad * 2 + s(16) {
            let cw = (w - pad * 2).min(close_c);
            out.close_btn = Some(r(w - pad - cw, row_y1, cw, ctrl_h));
        }
    }

    if !shows_replace {
        return out;
    }

    // Row 2 (replace row): align left edge with find_edit when visible, and drop lower-priority
    // controls when narrow so nothing overlaps or overflows `w`.
    let rep_n = s(52);
    let rep_all_n = s(84);
    let sel_chk_n = s(92);
    let x_edit_aligned = out.find_edit.map_or(pad_n, |e| e.x);
    let pref_edit_w = out.find_edit.map_or((w - pad_n * 2).max(0), |e| e.w);

    let after_all_n = gap_n + rep_n + gap_n + rep_all_n + gap_n * 2 + sel_chk_n + pad_n;
    if x_edit_aligned + s(80) + after_all_n <= w {
        let avail = w - x_edit_aligned - after_all_n;
        let edit_w = pref_edit_w.min(avail).max(s(80));
        let x_rep = x_edit_aligned + edit_w + gap_n;
        let x_rep_all = x_rep + rep_n + gap_n;
        let x_sel = x_rep_all + rep_all_n + gap_n * 2;
        out.replace_edit = Some(r(x_edit_aligned, row_y2, edit_w, ctrl_h));
        out.replace_btn = Some(r(x_rep, row_y2, rep_n, ctrl_h));
        out.replace_all_btn = Some(r(x_rep_all, row_y2, rep_all_n, ctrl_h));
        out.in_selection = Some(r(x_sel, row_y2, sel_chk_n, ctrl_h));
        return out;
    }

    let pad = s(4);
    let gap = s(2);
    let x_edit_c = out.find_edit.map_or(pad, |e| e.x);
    let rep_c = s(44);
    let rep_all_c = s(76);

    // Drop in_selection first.
    let after_two = gap + rep_c + gap + rep_all_c + pad;
    if x_edit_c + s(56) + after_two <= w {
        let avail = w - x_edit_c - after_two;
        let edit_w = pref_edit_w.min(avail).max(s(56));
        let x_rep = x_edit_c + edit_w + gap;
        let x_rep_all = x_rep + rep_c + gap;
        out.replace_edit = Some(r(x_edit_c, row_y2, edit_w, ctrl_h));
        out.replace_btn = Some(r(x_rep, row_y2, rep_c, ctrl_h));
        out.replace_all_btn = Some(r(x_rep_all, row_y2, rep_all_c, ctrl_h));
        return out;
    }

    // Drop replace_all_btn next.
    let after_one = gap + rep_c + pad;
    if x_edit_c + s(40) + after_one <= w {
        let avail = w - x_edit_c - after_one;
        let edit_w = pref_edit_w.min(avail).max(s(40));
        let x_rep = x_edit_c + edit_w + gap;
        out.replace_edit = Some(r(x_edit_c, row_y2, edit_w, ctrl_h));
        out.replace_btn = Some(r(x_rep, row_y2, rep_c, ctrl_h));
        return out;
    }

    // Last resort: just replace_edit.
    if w >= pad * 2 + s(24) {
        out.replace_edit = Some(r(pad, row_y2, w - pad * 2, ctrl_h));
    }
    out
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

    #[test]
    fn clamp_to_char_boundary_handles_multibyte_and_emoji() {
        let table = PieceTable::from_string("😀!あ");
        // 😀: 0..4, !: 4..5, あ: 5..8
        assert_eq!(clamp_to_char_boundary(&table, 0), 0);
        assert_eq!(clamp_to_char_boundary(&table, 1), 0);
        assert_eq!(clamp_to_char_boundary(&table, 2), 0);
        assert_eq!(clamp_to_char_boundary(&table, 3), 0);
        assert_eq!(clamp_to_char_boundary(&table, 4), 4);
        assert_eq!(clamp_to_char_boundary(&table, 5), 5);
        assert_eq!(clamp_to_char_boundary(&table, 6), 5);
        assert_eq!(clamp_to_char_boundary(&table, 7), 5);
        assert_eq!(clamp_to_char_boundary(&table, 8), 8);
        assert_eq!(clamp_to_char_boundary(&table, 999), 8);

        let empty = PieceTable::new();
        assert_eq!(clamp_to_char_boundary(&empty, 0), 0);
        assert_eq!(clamp_to_char_boundary(&empty, 5), 0);
    }

    #[test]
    fn matches_in_range_slices_dense_line_in_log_time() {
        // 500,000 single-byte matches on one long line.
        let ranges: Vec<Range<usize>> = (0..500_000).map(|i| i..i + 1).collect();
        let slice = matches_in_range(&ranges, 100_000, 100_080);
        assert_eq!(slice.len(), 81); // 100_000..100_001 through 100_080..100_081
        assert_eq!(slice.first(), Some(&(100_000..100_001)));
        assert_eq!(slice.last(), Some(&(100_080..100_081)));

        // Match ending exactly at window_start is excluded, spanning match is included,
        // and zero-width matches at either boundary are included.
        let mixed = vec![0..5, 5..5, 5..10, 10..12, 12..12, 15..20];
        assert_eq!(matches_in_range(&mixed, 5, 12), &[5..5, 5..10, 10..12, 12..12]);
        assert_eq!(matches_in_range(&mixed, 13, 14), &[]);
    }

    #[test]
    fn find_next_in_ranges_steps_across_zero_width_and_non_empty_at_same_offset() {
        let ranges = vec![0..0, 0..1];
        assert_eq!(find_next_in_ranges(&ranges, Selection::caret(0), None, false), Some(0..0));
        assert_eq!(find_next_in_ranges(&ranges, Selection::caret(0), Some(&(0..0)), false), Some(0..1));
        assert_eq!(find_next_in_ranges(&ranges, Selection::new(0, 1), Some(&(0..1)), false), Some(0..0));
        assert_eq!(find_next_in_ranges(&ranges, Selection::new(0, 1), Some(&(0..1)), true), Some(0..0));
        assert_eq!(find_next_in_ranges(&ranges, Selection::caret(0), Some(&(0..0)), true), Some(0..1));
    }

    #[test]
    fn findbar_layout_never_overlaps_or_overflows_across_widths_and_dpis() {
        for dpi in [96u32, 120, 144, 192] {
            for shows_replace in [false, true] {
                for width_dip in (0..=900).step_by(10).chain([320, 321, 250, 180, 100, 40]) {
                    let w = scale_dip(width_dip, dpi);
                    let layout = compute_findbar_layout(w, dpi, shows_replace);
                    let row1: Vec<CtrlRect> = [
                        layout.mode,
                        layout.find_edit,
                        layout.case_btn,
                        layout.word_btn,
                        layout.regex_btn,
                        layout.count_label,
                        layout.prev_btn,
                        layout.next_btn,
                        layout.close_btn,
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    for rect in &row1 {
                        assert!(rect.x >= 0 && rect.w > 0 && rect.right() <= w,
                            "row1 out of bounds at dip={width_dip} dpi={dpi}: {rect:?} vs w={w}");
                    }
                    for pair in row1.windows(2) {
                        assert!(pair[0].right() <= pair[1].x,
                            "row1 overlap at dip={width_dip} dpi={dpi}: {:?} vs {:?}", pair[0], pair[1]);
                    }

                    let row2: Vec<CtrlRect> = [
                        layout.replace_edit,
                        layout.replace_btn,
                        layout.replace_all_btn,
                        layout.in_selection,
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    if !shows_replace {
                        assert!(row2.is_empty());
                    } else {
                        for rect in &row2 {
                            assert!(rect.x >= 0 && rect.w > 0 && rect.right() <= w,
                                "row2 out of bounds at dip={width_dip} dpi={dpi}: {rect:?} vs w={w}");
                        }
                        for pair in row2.windows(2) {
                            assert!(pair[0].right() <= pair[1].x,
                                "row2 overlap at dip={width_dip} dpi={dpi}: {:?} vs {:?}", pair[0], pair[1]);
                        }
                    }
                }
            }
        }

        // Specifically verify 320 DIP (the review repro width): all primary controls fit.
        let l320 = compute_findbar_layout(320, 96, true);
        assert!(l320.find_edit.is_some());
        assert!(l320.prev_btn.is_some());
        assert!(l320.next_btn.is_some());
        assert!(l320.close_btn.is_some());
        assert!(l320.prev_btn.unwrap().right() <= l320.next_btn.unwrap().x);
        assert!(l320.next_btn.unwrap().right() <= l320.close_btn.unwrap().x);
        assert!(l320.close_btn.unwrap().right() <= 320);
        assert!(l320.replace_edit.is_some());
        assert!(l320.replace_btn.is_some());
        assert!(l320.replace_all_btn.is_some());
        assert!(l320.replace_all_btn.unwrap().right() <= 320);
    }
}
