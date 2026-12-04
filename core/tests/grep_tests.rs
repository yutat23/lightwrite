use std::fs;
use std::path::Path;
use std::sync::Mutex;

use lightwrite_core::encoding::encode_all;
use lightwrite_core::grep::{glob, GrepHit, GrepOptions, GrepSearch, GrepSummary};
use lightwrite_core::search::CancelToken;
use lightwrite_core::TextEncoding;

fn run(options: GrepOptions, pattern: &str) -> (Vec<GrepHit>, GrepSummary) {
    let g = GrepSearch::new(options, pattern).unwrap();
    let hits = Mutex::new(Vec::new());
    let summary = g.run(&CancelToken::new(), |_| {}, |h| hits.lock().unwrap().extend(h));
    let mut hits = hits.into_inner().unwrap();
    hits.sort_by_key(|h| (name(&h.path), h.line));
    (hits, summary)
}

fn name(p: &Path) -> String {
    p.file_name().unwrap().to_string_lossy().into_owned()
}

fn labels(hits: &[GrepHit]) -> Vec<String> {
    hits.iter().map(|h| format!("{}:{}", name(&h.path), h.line)).collect()
}

#[test]
fn grep_across_files() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    fs::create_dir_all(d.join("sub")).unwrap();
    fs::create_dir_all(d.join("node_modules")).unwrap();
    fs::create_dir_all(d.join(".hidden")).unwrap();
    fs::write(d.join("a.txt"), "alpha\nbeta needle\ngamma\n").unwrap();
    fs::write(d.join("sub/b.swift"), "needle at start\nnone\nneedle needle\n").unwrap();
    fs::write(d.join("node_modules/c.txt"), "needle\n").unwrap();
    fs::write(d.join(".hidden/d.txt"), "needle\n").unwrap();
    fs::write(d.join(".e.txt"), "needle\n").unwrap();
    fs::write(d.join("sub/sjis.txt"), encode_all(TextEncoding::ShiftJis, "日本語の針needle\r\n").0).unwrap();
    fs::write(d.join("bin.dat"), [0, 1, 2, b'n', b'e', b'e', b'd', b'l', b'e']).unwrap();

    let (hits, summary) = run(GrepOptions::new(d), "needle");
    assert_eq!(labels(&hits), ["a.txt:2", "b.swift:1", "b.swift:3", "sjis.txt:1"]);
    assert_eq!(hits[2].matches, vec![0..6, 7..13]);
    let last = hits.last().unwrap();
    assert_eq!(last.text, "日本語の針needle", "CR is trimmed");
    assert_eq!(last.column, 6);
    assert_eq!(summary.skipped_binary, 1);
    assert_eq!(summary.files_searched, 4);
    assert_eq!(summary.files_matched, 3);
    assert_eq!(summary.hits, 4);
    assert!(!summary.truncated && !summary.cancelled);

    let mut swift_only = GrepOptions::new(d);
    swift_only.file_patterns = vec!["*.swift".into()];
    assert_eq!(run(swift_only, "needle").0.len(), 2);

    let mut hidden = GrepOptions::new(d);
    hidden.include_hidden = true;
    assert_eq!(run(hidden, "needle").0.len(), 6);

    let mut flat = GrepOptions::new(d);
    flat.recursive = false;
    assert_eq!(labels(&run(flat, "needle").0), ["a.txt:2"]);

    let mut limited = GrepOptions::new(d);
    limited.max_hits = 2;
    let (hits, summary) = run(limited, "needle");
    assert_eq!((hits.len(), summary.hits, summary.truncated), (2, 2, true));
}

#[test]
fn utf16_columns_and_long_lines() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    // 😀 is two UTF-16 units.
    fs::write(d.join("emoji.txt"), "😀x needle 😀needle\n").unwrap();
    let long = format!("{}needle\nshort needle\n", "a".repeat(3000));
    fs::write(d.join("long.txt"), &long).unwrap();
    let mut bom16 = vec![0xFF, 0xFE];
    bom16.extend("a\nb needle\n".encode_utf16().flat_map(|u| u.to_le_bytes()));
    fs::write(d.join("u16.txt"), bom16).unwrap();

    let (hits, _) = run(GrepOptions::new(d), "needle");
    assert_eq!(labels(&hits), ["emoji.txt:1", "long.txt:1", "long.txt:2", "u16.txt:2"]);
    assert_eq!(hits[0].column, 5);
    assert_eq!(hits[0].matches, vec![4..10, 13..19]);
    // A match past the 2,000-byte cut keeps its column; its highlight is clipped to the preview.
    assert_eq!(hits[1].text.len(), 2000);
    assert_eq!(hits[1].column, 3001);
    assert_eq!(hits[1].matches, vec![2000..2000]);
    // The first match's own length is kept for selecting it.
    assert_eq!((hits[0].match_len, hits[1].match_len), (6, 6));
    assert_eq!((hits[0].match_text.as_str(), hits[1].match_text.as_str()), ("needle", "needle"));
    assert_eq!(hits[3].text, "b needle");
}

#[test]
fn lines_across_read_chunks() {
    // Files over 8 MiB are read in several chunks; line numbers carry over.
    let dir = tempfile::tempdir().unwrap();
    let mut text = "x\n".repeat(5 << 20);
    text.push_str("needle\n");
    text.push_str(&"y".repeat(9 << 20));
    text.push_str("needle");
    fs::write(dir.path().join("big.txt"), &text).unwrap();
    let (hits, _) = run(GrepOptions::new(dir.path()), "needle");
    assert_eq!(labels(&hits), [format!("big.txt:{}", (5 << 20) + 1), format!("big.txt:{}", (5 << 20) + 2)]);
}

#[test]
fn cancel_stops_the_walk() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..600 {
        fs::write(dir.path().join(format!("{i}.txt")), "needle\n").unwrap();
    }
    let g = GrepSearch::new(GrepOptions::new(dir.path()), "needle").unwrap();
    let cancel = CancelToken::new();
    let summary = g.run(&cancel, |_| cancel.cancel(), |_| {});
    assert!(summary.cancelled);
    assert!(summary.files_searched < 600);
}

#[test]
fn glob_patterns() {
    assert!(glob("*.TXT", "a.txt"));
    assert!(glob("node_modules", "Node_Modules"));
    assert!(!glob("*.txt", "a.txt.bak"));
    assert!(glob("a?c", "abc") && !glob("a?c", "ac"));
    assert!(glob("[abc]*", "beta") && !glob("[!abc]*", "beta"));
    assert!(glob("file[0-9].rs", "file7.rs") && !glob("file[0-9].rs", "filex.rs"));
    assert!(glob("*a*b*c", "xxaybzc"));
    assert!(glob("\\*", "*") && !glob("\\*", "x"));
    assert!(!glob("[", "[") && glob("[]]", "]"), "an unclosed bracket never matches");
    assert!(glob("日本*", "日本語.txt"));
    assert_eq!(GrepOptions::parse_patterns("*.rs; *.txt,*.md  *"), ["*.rs", "*.txt", "*.md"]);
}

#[cfg(target_os = "macos")]
#[test]
fn glob_matches_fnmatch() {
    use std::ffi::CString;
    const FNM_CASEFOLD: libc::c_int = 0x10;
    let patterns = [
        "*", "*.txt", "a*", "*a", "a?", "?", "[ab]", "[!ab]", "[^ab]", "[a-c]x", "[]a]", "[!]a]", "[a-]", "[", "a[",
        "\\a", "a\\", "\\*", "*\\?", "[\\]]", "**", "*.[ch]", "x*y*z", "[A-Z]*", "[z-a]", "ab[", "[[]", "[a\\-z]",
        "[[:digit:]]", "[[:alpha:]]*", "[![:alpha:]]", "[[:upper:]]", "[[:lower:]]", "[[:punct:]]", "[[:bogus:]]", "[[:digit:]",
        "[[:alpha:][:digit:]]", "[a[:digit:]]", "[[:", "?.txt",
    ];
    let names = ["", "a", "a[", "[x", "[]", "7", "7.txt", "Z", "z", ".", "\u{130}.txt", "\u{e9}", "b", "c", "-", "]", "[", "*", "?", "\\", "ab", "A.TXT", "x.txt", "ba", "xaybz", "xyz", "Q", "a.h", "aa"];
    let mut bad = Vec::new();
    for p in patterns {
        // C-locale fnmatch works on bytes; non-ASCII names are checked below instead.
        for n in names.iter().copied().filter(|n| n.is_ascii()) {
            let (cp, cn) = (CString::new(p).unwrap(), CString::new(n).unwrap());
            // SAFETY: both arguments are valid NUL-terminated strings.
            let expected = unsafe { libc::fnmatch(cp.as_ptr(), cn.as_ptr(), FNM_CASEFOLD) } == 0;
            if glob(p, n) != expected {
                bad.push(format!("{p:?} {n:?} fnmatch={expected}"));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
    // `?` is one character; only ASCII letters fold.
    assert!(glob("?.txt", "\u{130}.txt") && glob("??", "日本") && !glob("?", "日本"));
    assert!(!glob("\u{e9}", "\u{c9}") && glob("*.TXT", "\u{e9}.txt"));
}

#[test]
fn dense_matches_on_one_long_line() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("dense.txt"), format!("{}\r\nnext", "ab".repeat(500_000))).unwrap();
    let start = std::time::Instant::now();
    let (hits, _) = run(GrepOptions::new(dir.path()), "b");
    assert!(start.elapsed().as_secs() < 5, "linear in the line length");
    assert_eq!(hits.len(), 1);
    let m = &hits[0].matches;
    assert_eq!(m.len(), 500_000);
    assert_eq!((m[0].clone(), m[999].clone()), (1..2, 1999..2000));
    assert_eq!(m[1000], 2000..2000, "clipped to the 2,000-byte preview");
    // A match ending in the CR is highlighted only up to the preview.
    let mut o = GrepOptions::new(dir.path());
    o.search.regex = true;
    let (hits, _) = run(o, "next|b\\r");
    assert_eq!(labels(&hits), ["dense.txt:1", "dense.txt:2"]);
    assert_eq!(hits[0].matches, vec![2000..2000]);
    assert_eq!(hits[1].matches, vec![0..4]);
}
