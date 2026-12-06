#![allow(clippy::single_range_in_vec_init)]

use std::path::{Path, PathBuf};

use lightwrite_core::grep::{GrepHit, GrepOptions, GrepSummary};
use lightwrite_editor::grep::{
    format_hit_display, format_status_finished, format_status_searching, relative_display_path,
    strip_verbatim_prefix, GrepPrefs, GrepResults, ResultRow, RowKey,
};

#[test]
fn grep_prefs_defaults_and_json_round_trip() {
    let def = GrepPrefs::default();
    assert_eq!(def.files, "*");
    assert_eq!(def.exclude, GrepOptions::DEFAULT_EXCLUDES.join("; "));
    assert!(!def.regex);
    assert!(!def.case_sensitive);
    assert!(!def.whole_word);
    assert!(def.recursive);
    assert!(!def.hidden);
    assert_eq!(def.folder, "");

    let custom = GrepPrefs {
        files: "*.rs; *.toml".to_string(),
        exclude: ".git; target".to_string(),
        regex: true,
        case_sensitive: true,
        whole_word: true,
        recursive: false,
        hidden: true,
        folder: r"C:\Users\dev\proj".to_string(),
    };
    let json = custom.to_json_pretty().expect("serialize");
    assert!(json.contains("\"case\": true"));
    assert!(json.contains("\"word\": true"));
    let decoded = GrepPrefs::from_json_bytes(json.as_bytes());
    assert_eq!(decoded, custom);

    // Partial JSON fills missing fields with defaults (including recursive = true).
    let partial = GrepPrefs::from_json_bytes(br#"{"folder":"C:\\work","regex":true}"#);
    assert_eq!(partial.folder, r"C:\work");
    assert!(partial.regex);
    assert!(partial.recursive);
    assert_eq!(partial.files, "*");
    assert_eq!(partial.exclude, GrepOptions::DEFAULT_EXCLUDES.join("; "));

    // Invalid JSON falls back to defaults.
    assert_eq!(GrepPrefs::from_json_bytes(b"{not valid"), GrepPrefs::default());

    // File persistence round-trip.
    let dir = std::env::temp_dir().join(format!("lw-editor-grep-prefs-{}", std::process::id()));
    let path = dir.join("nested").join("grep.json");
    custom.save_to_file(&path).expect("save");
    let loaded = GrepPrefs::load_from_file(&path);
    assert_eq!(loaded, custom);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn grep_results_grouping_sorting_and_folding() {
    let root = PathBuf::from("/workspace/proj");
    let mut results = GrepResults::new();
    results.clear(Some(root.clone()));

    results.push_hits(vec![
        GrepHit {
            path: root.join("src/z.rs"),
            line: 20,
            column: 5,
            text: "    let foo = 2;".into(),
            matches: Vec::from([8..11]),
            match_len: 3,
            match_text: String::new(),
        },
        GrepHit {
            path: root.join("src/z.rs"),
            line: 3,
            column: 1,
            text: "foo()".into(),
            matches: Vec::from([0..3]),
            match_len: 3,
            match_text: String::new(),
        },
    ]);
    results.push_hits(vec![GrepHit {
        path: root.join("a.txt"),
        line: 1,
        column: 1,
        text: "foo".into(),
        matches: Vec::from([0..3]),
        match_len: 3,
        match_text: String::new(),
    }]);

    assert_eq!(results.file_count(), 2);
    assert_eq!(results.total_hits(), 3);
    assert_eq!(results.row_count(), 5);

    // The z.rs line 3 row, before sorting: row 2. Its key finds it after the sort moves it.
    let key = results.row_key(2).unwrap();
    assert_eq!(key, RowKey::Hit(root.join("src/z.rs"), 3));
    results.finish_and_sort();
    assert_eq!(results.find_row(&key), Some(3));
    assert_eq!(results.file(0).unwrap().relative_path, "a.txt");
    assert_eq!(results.file(1).unwrap().relative_path, "src/z.rs");
    assert_eq!(results.hit(1, 0).unwrap().line, 3);
    assert_eq!(results.hit(1, 1).unwrap().line, 20);

    // Row 0: a.txt header, Row 1: a.txt hit, Row 2: src/z.rs header, Row 3 & 4: src/z.rs hits.
    assert_eq!(results.row(0), Some(ResultRow::FileHeader { file_idx: 0 }));
    assert_eq!(results.row(1), Some(ResultRow::Hit { file_idx: 0, hit_idx: 0 }));
    assert_eq!(results.row(2), Some(ResultRow::FileHeader { file_idx: 1 }));

    // Collapsing a.txt removes its hit row.
    assert!(results.toggle_header(0));
    assert_eq!(results.row_count(), 4);
    assert_eq!(results.find_row(&key), Some(2));
    assert_eq!(results.find_row(&RowKey::Hit(root.join("a.txt"), 1)), Some(0));
    assert_eq!(results.find_row(&RowKey::Header(root.join("missing"))), None);
    assert_eq!(results.row(1), Some(ResultRow::FileHeader { file_idx: 1 }));
    assert!(results.plain_row_text(0).starts_with("▸ a.txt"));

    // Expanding restores it.
    assert!(results.set_header_expanded(0, true));
    assert_eq!(results.row_count(), 5);
    assert!(results.plain_row_text(0).starts_with("▾ a.txt"));
}

#[test]
fn hit_display_trims_leading_whitespace_preserves_utf16_matches_and_truncates() {
    // Non-BMP emoji (😀 = 2 UTF-16 code units) and Japanese before match.
    let hit = GrepHit {
        path: PathBuf::from("test.txt"),
        line: 42,
        column: 7, // 2 spaces + 'あ'(1) + '😀'(2) + 'x'(1) -> 0-based UTF-16 = 6, 1-based = 7
        text: " \tあ😀xtarget\tend".into(),
        matches: Vec::from([6..12]), // "target"
        match_len: 6,
        match_text: String::new(),
    };
    let disp = format_hit_display(&hit, 300);
    assert_eq!(disp.line_prefix, "    42  ");
    assert_eq!(disp.text, "あ😀xtarget end");
    assert!(!disp.truncated);
    assert_eq!(disp.matches_utf16, Vec::from([4..10]));

    let units: Vec<u16> = disp.text.encode_utf16().collect();
    let matched = String::from_utf16(&units[disp.matches_utf16[0].clone()]).unwrap();
    assert_eq!(matched, "target");

    // Long line truncation never splits surrogate pairs and clips highlights cleanly.
    let long_hit = GrepHit {
        path: PathBuf::from("long.txt"),
        line: 1,
        column: 1,
        text: "あ😀".repeat(20), // 60 UTF-16 units
        matches: vec![3..9, 40..50],
        match_len: 3,
        match_text: String::new(),
    };
    let cut = format_hit_display(&long_hit, 10);
    assert!(cut.truncated);
    assert!(cut.text.ends_with('…'));
    let cut_u16: Vec<u16> = cut.text.encode_utf16().collect();
    // 3 repetitions of "あ😀" = 9 UTF-16 units + "あ" = 10 UTF-16 units + '…' = 11 UTF-16 units.
    assert_eq!(cut_u16.len(), 11);
    assert_eq!(cut.matches_utf16, Vec::from([3..9]));
}

#[test]
fn relative_path_and_status_formatting() {
    assert_eq!(strip_verbatim_prefix(Path::new(r"\\?\C:\work\a.txt")), r"C:\work\a.txt");
    assert_eq!(strip_verbatim_prefix(Path::new(r"\\?\UNC\srv\share\a.txt")), r"\\srv\share\a.txt");
    assert_eq!(strip_verbatim_prefix(Path::new(r"\\?\Volume{1234}\logs")), r"\\?\Volume{1234}\logs");
    assert_eq!(
        relative_display_path(Path::new(r"\\?\C:\Work\Sub\file.rs"), Some(Path::new(r"c:\work"))),
        r"Sub\file.rs"
    );
    // A root whose length falls inside a character of the path: no slicing there.
    assert_eq!(relative_display_path(Path::new("C:\\a😀\\x.txt"), Some(Path::new("C:\\😀"))), "C:\\a😀\\x.txt");

    assert_eq!(format_status_searching(12, 5), "検索中… 12 件（5 ファイル）");
    let summary = GrepSummary {
        files_searched: 10,
        files_matched: 3,
        hits: 7,
        skipped_binary: 2,
        errors: vec!["denied".into()],
        truncated: true,
        cancelled: true,
    };
    let text = format_status_finished(&summary, 1.25);
    assert!(text.contains("7 件（3 / 10 ファイル） 1.25 秒"));
    assert!(text.contains("上限に達しました"));
    assert!(text.contains("中止しました"));
    assert!(text.contains("バイナリ 2 件をスキップ"));
    assert!(text.contains("エラー 1 件"));
}
