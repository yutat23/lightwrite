use std::fs;

use lightwrite_core::layout::{CellWidthTable, LayoutParams, CELLS_PER_HALF};
use lightwrite_core::syntax::{LanguageRegistry, TokenType};
use lightwrite_core::{load_bytes, LineEnding, PieceTable, Selection, TextEncoding, TextModel};
use lightwrite_editor::document::{
    format_status_bar, line_ending_menu_label, reopen_dirty_warning_message,
    unencodable_warning_message, DocumentState, LoadWarning,
};
use lightwrite_editor::goto::{apply_go_to, go_to_line_prompt, parse_line_column, resolve_go_to, GoToTarget};
use lightwrite_editor::rect::RectSelection;
use lightwrite_editor::settings::{
    encoding_from_json_str, encoding_to_json_str, line_ending_from_json_str,
    line_ending_to_json_str, AppSettings, AppearanceMode, InvisibleSettings, LanguageOverride,
    Platform,
};
use lightwrite_editor::theme::{load_themes_from_dir, merge_user_themes, select_theme, Rgba, Theme};

#[test]
fn settings_defaults_json_and_decode_merging() {
    let mac = AppSettings::default_for(Platform::MacOs);
    let win = AppSettings::default_for(Platform::Windows);
    assert_eq!(mac.default_line_ending, LineEnding::Lf);
    assert_eq!(win.default_line_ending, LineEnding::Crlf);
    assert!(mac.show_monospaced_fonts_only && win.show_monospaced_fonts_only);
    assert_eq!(mac.large_file_threshold_mb, 64);
    assert_eq!(mac.tab_width_for(Some("Makefile")), 8);
    assert!(!mac.soft_tabs_for(Some("Makefile")));
    assert_eq!(mac.tab_width_for(Some("YAML")), 2);
    assert!(mac.soft_tabs_for(Some("YAML")));
    assert!(mac.wrap_lines_for(Some("Markdown")));
    assert_eq!(mac.tab_width_for(Some("Rust")), 4);
    assert_eq!(mac.tab_width_for(None), 4);

    // JSON schema matches Swift's JSONEncoder output.
    let json = mac.to_json_pretty().unwrap();
    assert!(json.contains("\"largeFileThresholdMB\": 64"));
    assert!(json.contains("\"showMonospacedFontsOnly\": true"));
    assert!(json.contains("\"defaultEncoding\": \"utf8\""));
    assert!(json.contains("\"defaultLineEnding\": \"lf\""));
    assert!(json.contains("\"fullwidthSpaces\": true"));
    let round_trip = AppSettings::decode_merging_with_defaults(json.as_bytes(), &mac).unwrap();
    assert_eq!(round_trip, mac);

    // All encoding and line-ending JSON strings round-trip.
    for enc in [
        TextEncoding::Utf8,
        TextEncoding::Utf16Le,
        TextEncoding::Utf16Be,
        TextEncoding::ShiftJis,
        TextEncoding::EucJp,
        TextEncoding::Iso2022Jp,
        TextEncoding::Windows1252,
    ] {
        assert_eq!(encoding_from_json_str(encoding_to_json_str(enc)), Some(enc));
    }
    for le in [LineEnding::Lf, LineEnding::Crlf, LineEnding::Cr] {
        assert_eq!(line_ending_from_json_str(line_ending_to_json_str(le)), Some(le));
    }

    // Missing keys fall back to defaults; nested `invisibles` merges key-by-key.
    let partial = r#"{
        "fontSize": 15,
        "japaneseFontName": "MS Gothic",
        "appearance": "dark",
        "invisibles": { "spaces": true },
        "unknownFutureKey": 123
    }"#;
    let decoded = AppSettings::decode_merging_with_defaults(partial.as_bytes(), &win).unwrap();
    assert!(decoded.show_monospaced_fonts_only);
    let all = AppSettings::decode_merging_str(r#"{"fontName":"Niji Type","showMonospacedFontsOnly":false}"#).unwrap();
    assert!(!all.show_monospaced_fonts_only);
    assert_eq!(AppSettings::decode_merging_str(&all.to_json_pretty().unwrap()), Some(all));
    assert_eq!(decoded.font_size, 15.0);
    assert_eq!(decoded.japanese_font_name, "MS Gothic");
    assert_eq!(decoded.appearance, AppearanceMode::Dark);
    assert_eq!(decoded.default_line_ending, LineEnding::Crlf);
    assert_eq!(
        decoded.invisibles,
        InvisibleSettings {
            tabs: true,
            spaces: true,
            fullwidth_spaces: true,
            newlines: true,
            end_of_file: false,
        }
    );
    // Default languageOverrides kept when absent.
    assert!(decoded.language_overrides.contains_key("Python"));

    // When `languageOverrides` IS provided, it replaces the default map wholesale (matching Swift).
    let custom_overrides = r#"{ "languageOverrides": { "Rust": { "tabWidth": 2 } } }"#;
    let decoded =
        AppSettings::decode_merging_with_defaults(custom_overrides.as_bytes(), &mac).unwrap();
    assert_eq!(decoded.language_overrides.len(), 1);
    assert_eq!(
        decoded.language_overrides.get("Rust"),
        Some(&LanguageOverride {
            tab_width: Some(2),
            soft_tabs: None,
            wrap_lines: None,
        })
    );

    // Invalid JSON or non-object returns None.
    assert!(AppSettings::decode_merging_str("not json").is_none());
    assert!(AppSettings::decode_merging_str("[1, 2]").is_none());
    assert!(AppSettings::decode_merging_str(r#"{"tabWidth": "four"}"#).is_none());

    // Toggle invisibles matches Swift.
    let mut s = mac;
    assert!(s.invisibles.any_primary_enabled());
    s.toggle_invisibles();
    assert_eq!(s.invisibles, InvisibleSettings::all_off());
    s.toggle_invisibles();
    assert_eq!(s.invisibles, InvisibleSettings::all_on());
}

#[test]
fn themes_builtin_parsing_and_user_loading() {
    let builtins = Theme::builtins();
    assert_eq!(builtins.len(), 19);
    assert_eq!(builtins[0].name, "Paper");
    assert!(!builtins[0].is_dark);
    assert_eq!(builtins[1].name, "Midnight");
    assert!(builtins[1].is_dark);

    // Every color across all 19 built-in themes parses cleanly and every syntax token is present.
    for theme in builtins {
        for hex in [
            &theme.background,
            &theme.foreground,
            &theme.selection,
            &theme.inactive_selection,
            &theme.current_line,
            &theme.caret,
            &theme.gutter_background,
            &theme.gutter_foreground,
            &theme.gutter_current,
            &theme.gutter_border,
            &theme.invisible,
            &theme.find_match,
            &theme.find_current,
            &theme.page_guide,
        ] {
            assert!(
                Rgba::parse_hex(hex).is_some(),
                "invalid hex {hex:?} in theme {}",
                theme.name
            );
        }
        for token in TokenType::ALL {
            if token == TokenType::Plain {
                continue;
            }
            assert!(
                theme.token_color(token).is_some(),
                "missing token {token:?} in theme {}",
                theme.name
            );
        }
    }

    // Hex parsing edge cases.
    assert_eq!(Rgba::parse_hex("#1F6FEB"), Some(Rgba::new(0x1F, 0x6F, 0xEB, 0xFF)));
    assert_eq!(Rgba::parse_hex("  #FFE58A99 "), Some(Rgba::new(0xFF, 0xE5, 0x8A, 0x99)));
    assert_eq!(Rgba::parse_hex("00ff80"), Some(Rgba::new(0x00, 0xFF, 0x80, 0xFF)));
    assert_eq!(Rgba::parse_hex("#123"), None);
    assert_eq!(Rgba::parse_hex("+12345"), None);
    assert_eq!(Rgba::parse_hex("#GGGGGG"), None);

    // User themes override built-ins with the same name and load from a directory.
    let mut custom_paper = Theme::default_light().clone();
    custom_paper.background = "#FFFFFF".to_string();
    let sample = Theme::sample();
    assert_eq!(sample.name, "My Theme");

    let merged = merge_user_themes([custom_paper.clone(), sample.clone()]);
    assert_eq!(merged.len(), 20);
    assert_eq!(select_theme(&merged, "Paper", "Midnight", false).background, "#FFFFFF");
    assert_eq!(select_theme(&merged, "Missing", "Missing", false).name, "Paper");
    assert_eq!(select_theme(&merged, "Missing", "Missing", true).name, "Midnight");

    let dir = std::env::temp_dir().join(format!("lw-theme-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let mut upper = Theme::default_light().clone();
    upper.name = "Upper Case Ext".to_string();
    fs::write(dir.join("MyTheme.json"), sample.to_json_pretty().unwrap()).unwrap();
    fs::write(dir.join("Upper.JSON"), upper.to_json_pretty().unwrap()).unwrap();
    fs::write(dir.join("broken.json"), "{ invalid").unwrap();
    fs::write(dir.join("readme.txt"), "ignored").unwrap();

    let loaded = load_themes_from_dir(&dir);
    assert_eq!(loaded.len(), 21);
    assert!(loaded.iter().any(|t| t.name == "My Theme"));
    assert!(loaded.iter().any(|t| t.name == "Upper Case Ext"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn document_state_warnings_large_file_and_status_bar() {
    let settings = AppSettings::default_for(Platform::MacOs);
    let mut doc = DocumentState::new(&settings);
    let mut model = TextModel::empty();
    assert!(!doc.is_dirty(&model));

    // Editing makes document dirty; undoing back to saved_state_id clears it.
    model.apply(&[lightwrite_core::TextEdit::new(0..0, "hi")], lightwrite_core::EditKind::Typing);
    assert!(doc.is_dirty(&model));
    model.undo();
    assert!(!doc.is_dirty(&model));

    // Encoding/EOL/BOM changes mark metadata dirty; non-BOM encoding clears BOM.
    assert!(doc.set_bom(true));
    assert!(doc.has_bom);
    assert!(doc.is_dirty(&model));
    assert!(doc.set_encoding(TextEncoding::ShiftJis));
    assert!(!doc.has_bom);
    assert!(!doc.set_bom(true)); // Shift_JIS does not support BOM
    doc.mark_saved(model.state_id());
    assert!(!doc.is_dirty(&model));

    // Large file threshold (> 64 MiB strictly).
    doc.file_size = 64 << 20;
    doc.language_name = Some("Markdown".to_string());
    assert!(!doc.is_large(64));
    assert!(doc.should_enable_highlighting(64));
    assert!(doc.initial_wrap_enabled(&settings));

    doc.file_size = (64 << 20) + 1;
    assert!(doc.is_large(64));
    assert!(!doc.should_enable_highlighting(64));
    assert!(!doc.initial_wrap_enabled(&settings));
    assert_eq!(doc.load_warning(64), Some(LoadWarning::LargeFile));
    assert_eq!(
        doc.load_warning_message(64).as_deref(),
        Some("大きなファイルのため、シンタックスハイライトと折り返しを無効にしました")
    );

    // Warning priority: invalid_sequences > mixed_line_endings > large file.
    doc.mixed_line_endings = true;
    doc.line_ending = LineEnding::Crlf;
    assert_eq!(
        doc.load_warning_message(64).as_deref(),
        Some("改行コードが混在しています。保存時に CRLF に統一されます")
    );

    doc.invalid_sequences = 3;
    doc.encoding = TextEncoding::Utf8;
    assert_eq!(
        doc.load_warning_message(64).as_deref(),
        Some("⚠︎ UTF-8 として解釈できないバイトが 3 箇所あります")
    );

    // Loading real bytes with mixed line endings (2 CRLF + 1 LF -> majority CRLF) and language detection.
    let loaded = load_bytes(b"#!/usr/bin/env python3\r\nprint(1)\r\nprint(2)\n", None).unwrap();
    doc.apply_loaded(&loaded, 43, None, 1);
    let table = PieceTable::from(loaded.buffer);
    let reg = LanguageRegistry::new();
    let lang = DocumentState::detect_language(&table, "script", &reg);
    assert_eq!(lang.as_deref(), Some("Python"));
    doc.language_name = lang;
    assert!(doc.mixed_line_endings);
    assert_eq!(doc.line_ending, LineEnding::Crlf);

    // Status bar formatting.
    let widths = CellWidthTable::new(true);
    let params = LayoutParams::new(4, None, CELLS_PER_HALF);
    let w = |v: u32| widths.cells(v);

    // Emoji grapheme cluster counts as 1 character (matching Swift String.count).
    let t = PieceTable::from_string("a👨‍👩‍👧\nb");
    let info = format_status_bar(
        &t,
        &[Selection::new(0, t.len())],
        None,
        &doc,
        4,
        true,
        params,
        w,
    );
    assert_eq!(info.selection, "4 文字選択（2 行）"); // 'a', '👨‍👩‍👧', '\n', 'b'
    assert_eq!(info.language, "Python");
    assert_eq!(info.indent, "スペース: 4");
    assert_eq!(info.encoding, "UTF-8");
    assert_eq!(info.line_ending, "混在→CRLF");

    // Multi-cursor and rectangular selection status bar labels.
    let info_multi = format_status_bar(
        &t,
        &[Selection::caret(0), Selection::caret(1)],
        None,
        &doc,
        4,
        false,
        params,
        w,
    );
    assert_eq!(info_multi.selection, "2 個のカーソル");
    assert_eq!(info_multi.indent, "タブ: 4");

    let rect = RectSelection::new(0, 0.0, 1, 2.0 * CELLS_PER_HALF as f64);
    let info_rect = format_status_bar(&t, &[Selection::caret(0)], Some(rect), &doc, 4, false, params, w);
    assert_eq!(info_rect.selection, "矩形 2 行 × 2 桁");
    assert_eq!(info_rect.position, "行 1, 桁 1");

    // Helper strings.
    assert_eq!(line_ending_menu_label(LineEnding::Lf), "LF (macOS / Unix)");
    assert_eq!(line_ending_menu_label(LineEnding::Crlf), "CRLF (Windows)");
    assert_eq!(line_ending_menu_label(LineEnding::Cr), "CR (Classic Mac)");
    assert_eq!(
        unencodable_warning_message(TextEncoding::ShiftJis, 2),
        "Shift_JIS で表せない文字が 2 個あります。"
    );
    assert_eq!(
        reopen_dirty_warning_message(TextEncoding::EucJp),
        "変更を破棄して EUC-JP で開き直しますか？"
    );

    // Populated duplicates stay dirty (even across edit + undo) until first save; empty ones start clean.
    let mut dup_populated = doc.duplicated(0, true);
    let mut dup_model = TextModel::new(PieceTable::from_string("copied"));
    assert!(dup_populated.is_dirty(&dup_model));
    assert_eq!(dup_populated.disk_encoding(), None);
    dup_model.apply(&[lightwrite_core::TextEdit::new(6..6, "!")], lightwrite_core::EditKind::Typing);
    assert!(dup_populated.is_dirty(&dup_model));
    dup_model.undo();
    assert!(dup_populated.is_dirty(&dup_model));
    dup_populated.apply_saved(TextEncoding::Utf16Le, false, LineEnding::Crlf, dup_model.state_id());
    assert!(!dup_populated.is_dirty(&dup_model));
    assert_eq!(dup_populated.disk_encoding(), Some(TextEncoding::Utf16Le));
    assert!(!dup_populated.disk_has_bom());

    let dup_empty = doc.duplicated(0, false);
    let empty_model = TextModel::empty();
    assert!(!dup_empty.is_dirty(&empty_model));

    // Unsaved format changes do not overwrite the last confirmed on-disk encoding/BOM used by Revert.
    assert!(dup_populated.set_encoding(TextEncoding::Utf8));
    assert!(dup_populated.set_bom(true));
    assert_eq!(dup_populated.disk_encoding(), Some(TextEncoding::Utf16Le));
    assert!(!dup_populated.disk_has_bom());
}

#[test]
fn goto_line_column_parsing_and_resolution() {
    assert_eq!(parse_line_column("42"), Some(GoToTarget { line: 42, column: None }));
    assert_eq!(parse_line_column("42:10"), Some(GoToTarget { line: 42, column: Some(10) }));
    assert_eq!(parse_line_column(" 42 : 10 "), Some(GoToTarget { line: 42, column: Some(10) }));
    assert_eq!(parse_line_column("42:"), Some(GoToTarget { line: 42, column: None }));
    assert_eq!(parse_line_column(":10"), Some(GoToTarget { line: 10, column: None }));
    assert_eq!(parse_line_column("0:-2"), Some(GoToTarget { line: 0, column: Some(-2) }));
    assert_eq!(parse_line_column(""), None);
    assert_eq!(parse_line_column("abc"), None);

    // UTF-16 column resolution with surrogate pair (😀 = 4 UTF-8 bytes, 2 UTF-16 units).
    let mut m = TextModel::new(PieceTable::from_string("abc\na😀z\nend"));
    // Line 2, col 1 -> 'a' at byte 4
    assert_eq!(resolve_go_to(m.table(), 2, Some(1), 0), Selection::caret(4));
    // Line 2, col 2 -> '😀' at byte 5
    assert_eq!(resolve_go_to(m.table(), 2, Some(2), 0), Selection::caret(5));
    // Line 2, col 4 -> 'z' at byte 9 (after 2 UTF-16 units of '😀')
    assert_eq!(resolve_go_to(m.table(), 2, Some(4), 0), Selection::caret(9));
    // Past end of line clamps to line_end (byte 10).
    assert_eq!(resolve_go_to(m.table(), 2, Some(99), 0), Selection::caret(10));
    // Highlight length in UTF-16 units (e.g. Grep hit on "😀z" = 3 UTF-16 units).
    let sel = apply_go_to(&mut m, GoToTarget { line: 2, column: Some(2) }, 3);
    assert_eq!(sel, Selection::new(5, 10));
    assert_eq!(m.selections(), &[Selection::new(5, 10)]);
    // Out-of-range lines clamp to first / last line.
    assert_eq!(resolve_go_to(m.table(), 0, None, 0), Selection::caret(0));
    assert_eq!(resolve_go_to(m.table(), 999, None, 0), Selection::caret(11));
    assert_eq!(
        go_to_line_prompt(3),
        "行番号（1〜3）を入力してください。「行:桁」の形式も使えます。"
    );
}

#[test]
fn recent_files_dedup_cap_and_json_round_trip() {
    use lightwrite_editor::recent::{RecentFiles, MAX_RECENT_FILES};

    let mut r = RecentFiles::new();
    assert!(r.is_empty());
    r.add("", true);
    assert!(r.is_empty());

    for i in 0..12 {
        r.add(&format!(r"C:\docs\file_{i}.txt"), true);
    }
    assert_eq!(r.entries().len(), MAX_RECENT_FILES);
    assert_eq!(r.entries()[0], r"C:\docs\file_11.txt");
    assert_eq!(r.entries()[9], r"C:\docs\file_2.txt");

    // Case-insensitive dedup moves existing entry to front with latest casing.
    r.add(r"c:\DOCS\FILE_5.txt", true);
    assert_eq!(r.entries().len(), MAX_RECENT_FILES);
    assert_eq!(r.entries()[0], r"c:\DOCS\FILE_5.txt");
    assert_eq!(
        r.entries()
            .iter()
            .filter(|p| p.eq_ignore_ascii_case(r"C:\docs\file_5.txt"))
            .count(),
        1
    );

    // JSON persistence round-trip.
    let dir = std::env::temp_dir().join(format!("lw-recent-test-{}", std::process::id()));
    let path = dir.join("recent.json");
    let _ = fs::remove_dir_all(&dir);
    r.save_to_file(&path).unwrap();
    let loaded = RecentFiles::load_from_file(&path, true);
    assert_eq!(loaded, r);

    // Invalid JSON falls back to empty.
    assert!(RecentFiles::from_json_bytes(b"not json", true).is_empty());
    r.clear();
    assert!(r.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn settings_clamp_tab_width_and_keep_unknown_keys() {
    let json = r#"{"tabWidth": 18446744073709551615, "futureKey": {"a": 1},
        "languageOverrides": {"Rust": {"tabWidth": 0}}}"#;
    let s = AppSettings::decode_merging_str(json).expect("decodes");
    assert_eq!(s.tab_width_for(None), 16);
    assert_eq!(s.tab_width_for(Some("Rust")), 1);
    assert_eq!(s.unknown.get("futureKey"), Some(&serde_json::json!({"a": 1})));
    let out = s.to_json_pretty().unwrap();
    let again = AppSettings::decode_merging_str(&out).expect("round trip");
    assert_eq!(again, s);
    assert!(out.contains("futureKey"));
}
