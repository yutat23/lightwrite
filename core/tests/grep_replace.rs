use lightwrite_core::grep::{GrepOptions, GrepSearch};
use lightwrite_core::search::CancelToken;
use lightwrite_core::{save::*, LineEnding, PieceTable, TextEncoding};
use std::fs;

#[test]
fn preview_and_selected_files_are_separate_from_disk_changes() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    let c = dir.path().join("c.txt");
    let d = dir.path().join("d.txt");
    let data = b"\xef\xbb\xbfid=11 id=12\r\nid=22\r\n";
    for p in [&a, &b, &c, &d] {
        fs::write(p, data).unwrap();
    }
    fs::write(dir.path().join("a.txt.lightwrite.bak"), b"keep").unwrap();
    let mut o = GrepOptions::new(dir.path());
    o.search.regex = true;
    let s = GrepSearch::new(o, r"id=(\d+)").unwrap();
    let t = CancelToken::new();
    let plan = s.preview_replace("new-$1", &t);
    assert_eq!(plan.summary.hits, 12);
    assert_eq!(plan.files()[0].changes[2].line, 2);
    assert!(plan.files()[0].changes[1].after.contains("new-12"));
    assert_eq!(fs::read(&a).unwrap(), data);
    fs::write(&b, b"\xef\xbb\xbfid=13 id=12\r\nid=22\r\n").unwrap();
    let result = plan.apply(&[0, 0, 1, 2], std::slice::from_ref(&c), &t);
    assert_eq!(result.hits, 3, "{:?}", result.errors);
    assert_eq!(result.errors.len(), 2);
    assert_eq!(fs::read(a).unwrap(), b"\xef\xbb\xbfnew-11 new-12\r\nnew-22\r\n");
    assert_eq!(fs::read(b).unwrap(), b"\xef\xbb\xbfid=13 id=12\r\nid=22\r\n");
    assert_eq!(fs::read(c).unwrap(), data);
    assert_eq!(fs::read(d).unwrap(), data);
    assert_eq!(fs::read(dir.path().join("a.txt.lightwrite.bak")).unwrap(), b"keep");
    assert_eq!(fs::read(dir.path().join("a.txt.1.lightwrite.bak")).unwrap(), data);
}

#[test]
fn encoding_limits_and_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("sample.txt");
    let opt = SaveOptions::new(TextEncoding::ShiftJis, false, LineEnding::Crlf);
    let encode = |s| encode_to_vec(&PieceTable::from_string(s), &opt).0;
    let original = encode("日本語\n日本語\n");
    fs::write(&p, &original).unwrap();
    let search = |limit| {
        let mut o = GrepOptions::new(dir.path());
        o.encoding = Some(opt.encoding);
        o.max_hits = limit;
        GrepSearch::new(o, "日本").unwrap()
    };
    let token = CancelToken::new();
    let truncated = search(1).preview_replace("英", &token);
    assert!(truncated.summary.truncated);
    assert_eq!(truncated.apply(&[0], &[], &token).hits, 0);
    let bad = search(5).preview_replace("🚗", &token);
    assert_eq!(bad.apply(&[0], &[], &token).hits, 0);
    let plan = search(5).preview_replace("英", &token);
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(plan.apply(&[0], &[], &cancelled).cancelled);
    assert_eq!(fs::read(&p).unwrap(), original);
    assert_eq!(plan.apply(&[0], &[], &token).hits, 2);
    assert_eq!(fs::read(&p).unwrap(), encode("英語\n英語\n"));
}

#[test]
fn mixed_binary_and_symlinks_are_not_rewritten() {
    let d = tempfile::tempdir().unwrap();
    fs::write(d.path().join("a"), b"abc\nabc\r\n").unwrap();
    fs::write(d.path().join("b"), b"abc\0def").unwrap();
    fs::write(d.path().join("c"), b"abc").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(d.path().join("c"), d.path().join("link")).unwrap();
    let mut o = GrepOptions::new(d.path());
    o.encoding = Some(TextEncoding::Utf8);
    let s = GrepSearch::new(o, "abc").unwrap();
    let plan = s.preview_replace("", &CancelToken::new());
    assert_eq!(plan.summary.skipped_binary, 1);
    assert_eq!(plan.summary.errors.len(), 1);
    assert_eq!(plan.files().len(), 1);
    assert_eq!(plan.apply(&[0], &[], &CancelToken::new()).hits, 1);
    assert_eq!(fs::read(d.path().join("c")).unwrap(), b"");
}

#[test]
fn preview_clips_utf8_context_and_replacement_at_character_boundaries() {
    let d = tempfile::tempdir().unwrap();
    // Neither the 40-byte context on each side nor the 192-byte change fits whole scalars.
    let old = format!("x{}", "語".repeat(80));
    let new = format!("y{}", "😀".repeat(80));
    let text = format!("{}{}{}", "前".repeat(18), old, "後".repeat(18));
    fs::write(d.path().join("sample.txt"), text).unwrap();
    let mut options = GrepOptions::new(d.path());
    options.encoding = Some(TextEncoding::Utf8);
    let search = GrepSearch::new(options, &old).unwrap();
    let plan = search.preview_replace(&new, &CancelToken::new());
    let change = &plan.files()[0].changes[0];
    let expected = |text: &str| format!("{}【{}…】{}", "前".repeat(13), text, "後".repeat(13));
    assert_eq!(change.before, expected(&format!("x{}", "語".repeat(63))));
    assert_eq!(change.after, expected(&format!("y{}", "😀".repeat(47))));
}

#[test]
fn hard_links_are_skipped_even_when_created_after_preview() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("a.txt");
    let b = d.path().join("b.txt");
    fs::write(&a, "original").unwrap();
    let preview = || {
        GrepSearch::new(GrepOptions::new(d.path()), "original")
            .unwrap()
            .preview_replace("new", &CancelToken::new())
    };
    let plan = preview();
    assert_eq!(plan.files().len(), 1);
    fs::hard_link(&a, &b).unwrap();
    let skipped = preview();
    assert!(skipped.files().is_empty());
    assert_eq!(skipped.summary.errors.len(), 2);
    let result = plan.apply(&[0], &[], &CancelToken::new());
    assert_eq!(result.hits, 0);
    assert_eq!(result.errors.len(), 1);
    assert_eq!(fs::read(&a).unwrap(), b"original");
    assert_eq!(fs::read(&b).unwrap(), b"original");
    assert!(!d.path().join("a.txt.lightwrite.bak").exists());
}
