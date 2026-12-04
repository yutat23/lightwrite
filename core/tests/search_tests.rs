use std::collections::HashMap;
use std::sync::Arc;

use lightwrite_core::search::{
    find_all, find_next, find_previous, replace_all, CancelToken, Match, Regex, ReplacementTemplate,
    SearchOptions,
};
use lightwrite_core::{PieceTable, TextSnapshot};

fn snap(s: &str) -> TextSnapshot {
    TextSnapshot::new(&PieceTable::from_string(s)).expect("snapshot")
}

fn re(pattern: &str, options: SearchOptions) -> Arc<Regex> {
    Arc::new(Regex::new(pattern, options).expect("pattern compiles"))
}

fn rx(pattern: &str) -> Arc<Regex> {
    re(pattern, SearchOptions { regex: true, ..Default::default() })
}

fn all(r: &Arc<Regex>, s: &TextSnapshot) -> Vec<std::ops::Range<usize>> {
    find_all(r, s, None, usize::MAX, None).ranges
}

fn replaced(r: &Arc<Regex>, template: &str, regex: bool, s: &TextSnapshot) -> Option<String> {
    let t = ReplacementTemplate::new(template, regex);
    replace_all(r, &t, s, None, None, |_| {})
        .expect("replace")
        .map(|res| String::from_utf8(res.buffer.as_bytes().to_vec()).unwrap())
}

#[test]
fn regex_search_basics() {
    let s = snap("foo bar\nFoo baz\nfoobar\n");
    let r = re("foo", SearchOptions::default());
    assert_eq!(all(&r, &s), vec![0..3, 8..11, 16..19]);
    let word = re("foo", SearchOptions { whole_word: true, ..Default::default() });
    assert_eq!(find_all(&word, &s, None, usize::MAX, None).total, 2);
    let cs = re("foo", SearchOptions { case_sensitive: true, ..Default::default() });
    assert_eq!(find_all(&cs, &s, None, usize::MAX, None).total, 2);
    assert_eq!(all(&rx("^\\w+$"), &s), vec![16..22]);
    let lit = re("a.r", SearchOptions::default());
    assert_eq!(find_all(&lit, &s, None, usize::MAX, None).total, 0, "literal mode escapes metacharacters");

    let mut m = r.matcher();
    assert_eq!(find_next(&mut m, &s, 1, false), Some(8..11));
    assert_eq!(find_next(&mut m, &s, 17, true), Some(0..3));
    assert_eq!(find_next(&mut m, &s, 17, false), None);
    assert_eq!(find_previous(&mut m, &s, 8, false), Some(0..3));
    assert_eq!(find_previous(&mut m, &s, 0, true), Some(16..19));
    assert_eq!(find_previous(&mut m, &s, 0, false), None);
}

#[test]
fn regex_japanese_and_multiline() {
    let text = "日本語テキスト\nBEGIN\n内容\nEND\n全角　スペース";
    let s = snap(text);
    let found = all(&rx("(?s)BEGIN.*?END"), &s);
    assert_eq!(found.len(), 1);
    assert_eq!(&text[found[0].clone()], "BEGIN\n内容\nEND");
    assert_eq!(all(&rx("\\w+"), &s).first(), Some(&(0..21)), "\\w matches Japanese with UCP");
    assert_eq!(find_all(&rx("^"), &s, None, usize::MAX, None).total, 5, "empty matches advance");
}

#[test]
fn replace_all_with_templates() {
    let s = snap("2024-01-15 and 2025-12-31");
    let r = rx("(\\d+)-(\\d+)-(?<day>\\d+)");
    let t = ReplacementTemplate::new("${day}/$2/\\1", true);
    let res = replace_all(&r, &t, &s, None, None, |_| {}).unwrap().unwrap();
    assert_eq!(res.count, 2);
    assert_eq!(res.buffer.as_bytes(), b"15/01/2024 and 31/12/2025");
    let and = re("and", SearchOptions::default());
    assert_eq!(replaced(&and, "$1\\n", false, &s).as_deref(), Some("2024-01-15 $1\\n 2025-12-31"));
    assert_eq!(replaced(&rx(" and "), "\\n", true, &s).as_deref(), Some("2024-01-15\n2025-12-31"));
    assert!(Regex::new("(", SearchOptions { regex: true, ..Default::default() }).is_err(), "invalid regex fails");
    assert_eq!(replaced(&rx("xyz"), "a", true, &s), None, "no match gives no buffer");
}

#[test]
fn empty_matches_and_unicode_boundaries() {
    let s = snap("aé日\n");
    // Empty matches land on every character boundary, never inside a UTF-8 sequence.
    assert_eq!(all(&rx(""), &s), vec![0..0, 1..1, 3..3, 6..6, 7..7]);
    assert_eq!(all(&rx("x*"), &s).len(), 5);
    // Like Perl, an empty match may follow a non-empty one at the position where it ended.
    assert_eq!(all(&rx("a|"), &s), vec![0..1, 1..1, 3..3, 6..6, 7..7]);
    assert_eq!(replaced(&rx(""), "-", true, &s).as_deref(), Some("-a-é-日-\n-"));
}

#[test]
fn find_all_range_and_limit() {
    let s = snap("ab ab ab ab");
    let r = rx("ab");
    let res = find_all(&r, &s, Some(3..9), usize::MAX, None);
    assert_eq!(res.ranges, vec![3..5, 6..8], "matches must end inside the range");
    let limited = find_all(&r, &s, None, 2, None);
    assert_eq!(limited.ranges.len(), 2);
    assert_eq!(limited.total, 4, "counts past the limit");
    // Lookbehind sees text before the range.
    assert_eq!(find_all(&rx("(?<=b )ab"), &s, Some(3..11), usize::MAX, None).total, 3);
    let t = ReplacementTemplate::new("X", false);
    let res = replace_all(&r, &t, &s, Some(3..8), None, |_| {}).unwrap().unwrap();
    assert_eq!(res.buffer.as_bytes(), b"ab X X ab");
}

#[test]
fn cancel_stops_search_and_replace() {
    let s = snap(&"a".repeat(100));
    let r = rx("a");
    let token = CancelToken::new();
    token.cancel();
    assert_eq!(find_all(&r, &s, None, usize::MAX, Some(&token)).total, 0);
    let t = ReplacementTemplate::new("b", false);
    assert!(replace_all(&r, &t, &s, None, Some(&token), |_| {}).unwrap().is_none());
}

#[test]
fn matches_across_search_windows() {
    // A match straddling the 4 MiB window boundary is found once, and a match starting
    // after the first window is found too.
    let mut text = "x".repeat((4 << 20) - 2);
    text.push_str("needle");
    text.push_str(&"y".repeat(1 << 20));
    text.push_str("needle");
    let s = snap(&text);
    let r = rx("needle");
    let start = (4 << 20) - 2;
    let second = start + 6 + (1 << 20);
    assert_eq!(all(&r, &s), vec![start..start + 6, second..second + 6]);
    let mut m = r.matcher();
    assert_eq!(find_next(&mut m, &s, 10, false), Some(start..start + 6));
    assert_eq!(find_previous(&mut m, &s, text.len(), false), Some(second..second + 6));
    assert_eq!(find_previous(&mut m, &s, second, false), Some(start..start + 6), "grows the backward window");
    assert_eq!(find_previous(&mut m, &s, start, true), Some(second..second + 6));
    // Windows never split a multi-byte character.
    let mut jp = "あ".repeat((4 << 20) / 3 + 1);
    jp.push('い');
    let s = snap(&jp);
    assert_eq!(find_all(&rx("."), &s, None, 0, None).total, (4 << 20) / 3 + 2);
    assert_eq!(all(&rx("い"), &s), vec![jp.len() - 3..jp.len()]);
}

#[test]
fn replace_all_spills_large_output() {
    // Output above 32 MiB goes through a temporary file.
    let text = "ab\n".repeat(12 << 20);
    let s = snap(&text);
    let t = ReplacementTemplate::new("abcd", false);
    let mut reports = 0;
    let res = replace_all(&rx("ab"), &t, &s, None, None, |_| reports += 1).unwrap().unwrap();
    assert_eq!(res.count, 12 << 20);
    assert_eq!(res.buffer.len(), 5 * (12 << 20));
    assert!(res.buffer.as_bytes().chunks(5).all(|c| c == b"abcd\n"));
    assert!(reports > 0, "progress is reported");
}

fn expand(template: &str, regex: bool, pattern: &str, subject: &str) -> String {
    let r = rx(pattern);
    let mut m = r.matcher();
    let found: Match = m.find_at(subject.as_bytes(), 0, None, false).expect("match");
    let t = ReplacementTemplate::new(template, regex);
    String::from_utf8(t.expand(&found, subject.as_bytes(), r.group_names())).unwrap()
}

#[test]
fn template_edge_cases() {
    let p = "(a)(b)?(?<n>c)";
    assert_eq!(expand("$0|$&|$1|$3", true, p, "ac"), "ac|ac|a|c");
    assert_eq!(expand("[$2]", true, p, "ac"), "[]", "an unset group expands to nothing");
    assert_eq!(expand("$9|${n}|${3}", true, p, "ac"), "|c|c", "missing groups are empty");
    assert_eq!(expand("${nope}|${-1}", true, p, "ac"), "|");
    assert_eq!(expand("$10", true, "(a)", "a"), "", "two-digit group 10 does not exist");
    assert_eq!(expand("\\$1\\\\\\t\\r\\q", true, p, "ac"), "$1\\\t\r\\q");
    assert_eq!(expand("$", true, p, "ac"), "$");
    assert_eq!(expand("${n", true, p, "ac"), "${n");
    assert_eq!(expand("$1\\1", false, p, "ac"), "$1\\1");
    assert!(ReplacementTemplate::new("plain", true).is_literal());
    assert!(!ReplacementTemplate::new("$1", true).is_literal());
    let r = rx(p);
    let names: &HashMap<String, usize> = r.group_names();
    assert_eq!(names.get("n"), Some(&3));
    assert_eq!(r.capture_count(), 3);
}

#[test]
fn regex_is_shareable_across_threads() {
    let r = rx("\\d+");
    let s = Arc::new(snap(&"12 345 6789 ".repeat(1000)));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let (r, s) = (r.clone(), s.clone());
            std::thread::spawn(move || find_all(&r, &s, None, 0, None).total)
        })
        .collect();
    for h in handles {
        assert_eq!(h.join().unwrap(), 3000);
    }
}

#[test]
fn out_of_range_offsets_are_safe() {
    let s = snap("abc");
    for pattern in ["", "(*NO_JIT)b"] {
        let r = rx(pattern);
        let mut m = r.matcher();
        assert!(m.find_at(b"x", usize::MAX, None, false).is_none());
        assert!(m.last_error().is_some(), "a bad offset is reported");
        let mut m = r.matcher();
        assert!(m.find_at(b"xbx", 0, Some(usize::MAX), false).is_some());
    }
    let mut m = rx("").matcher();
    assert_eq!(find_previous(&mut m, &s, 1 << 20, false), Some(3..3), "the match at the end is kept");
    assert_eq!(find_next(&mut m, &s, 1 << 20, false), None);
}

#[test]
fn errors_do_not_stick_and_wrap_reaches_the_end() {
    let s = snap("abc");
    let r = rx("$");
    let mut m = r.matcher();
    assert!(m.find_at(b"x", 5, None, false).is_none());
    assert_eq!(find_previous(&mut m, &s, 3, false), None, "the end is not before 3");
    assert!(m.last_error().is_none(), "a later search clears the old error");
    assert_eq!(find_previous(&mut m, &s, 0, true), Some(3..3), "wrapping backwards includes the end");
}

/// `\C` could match half a character; it is refused at compile time.
#[test]
fn backslash_c_is_rejected() {
    use lightwrite_core::search::{Regex, SearchOptions};
    let options = SearchOptions { regex: true, ..SearchOptions::default() };
    assert!(Regex::new("\\C", options).is_err());
    assert!(Regex::new("a\\Cb", options).is_err());
    assert!(Regex::new("\\\\C", options).is_ok(), "an escaped backslash followed by C is fine");
}
