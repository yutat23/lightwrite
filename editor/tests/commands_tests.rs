use std::cmp::Ordering;

use lightwrite_core::layout::{CellWidthTable, LayoutParams, CELLS_PER_HALF};
use lightwrite_core::syntax::LanguageRegistry;
use lightwrite_core::{EditKind, OffsetMap, PieceTable, Selection, TextEdit, TextModel};
use lightwrite_editor::commands::{
    self, add_next_occurrence, cancel_multi_cursor, copy_selections, cut, delete_backward,
    delete_forward, delete_line, duplicate_line, insert_newline, insert_tab, move_line_down,
    move_line_up, normalize_selections, paste, plan_delete_to_line_end, plan_delete_to_line_start,
    plan_delete_word_backward, plan_delete_word_forward, plan_insert_backtab,
    plan_replace_selections, plan_toggle_comment_for_language, remove_duplicate_lines, select_all,
    select_line, select_next_occurrence, select_word, shift_left, shift_right, smart_line_start,
    soft_tab_deletion, sort_lines, toggle_comment, trim_trailing_whitespace, ClipboardKind,
    go_to_bracket, plan_join_lines, plan_reverse_lines, plan_sort_lines_descending, plan_spaces_to_tabs,
    plan_tabs_to_spaces, plan_tidy, select_all_occurrences, select_in_brackets, selected_word,
    Occurrences, MAX_OCCURRENCES,
};
use lightwrite_editor::transform::{
    capitalize, natural_cmp, to_fullwidth, to_halfwidth, to_lowercase, to_uppercase,
};

fn model_with(s: &str) -> TextModel {
    TextModel::new(PieceTable::from_string(s))
}

#[test]
fn selftest_editing_commands_and_clipboard() {
    // Ported from Sources/LightWrite/SelfTest.swift ("Editing commands" & "Clipboard").
    let mut m = model_with("    abc");
    m.set_selections(vec![Selection::caret(m.table().len())]);
    insert_newline(&mut m, true);
    assert_eq!(m.table().string(), "    abc\n    ");

    let mut m = model_with("abc\ndef\nghi");
    m.set_selections(vec![
        Selection::caret(1),
        Selection::caret(5),
        Selection::caret(9),
    ]);
    plan_replace_selections(m.selections(), "_", EditKind::Typing).apply(&mut m);
    assert_eq!(m.table().string(), "a_bc\nd_ef\ng_hi");
    delete_backward(&mut m, 4, false);
    assert_eq!(m.table().string(), "abc\ndef\nghi");

    m.set_selections(vec![Selection::caret(5)]);
    assert!(move_line_up(&mut m).is_some());
    assert_eq!(m.table().string(), "def\nabc\nghi");
    duplicate_line(&mut m);
    assert_eq!(m.table().string(), "def\ndef\nabc\nghi");
    delete_line(&mut m);
    assert_eq!(m.table().string(), "def\nabc\nghi");
    m.undo();
    m.undo();
    m.undo();
    assert_eq!(m.table().string(), "abc\ndef\nghi");

    // Whole-line copy/paste without selection.
    let mut m = model_with("one\ntwo");
    m.set_selections(vec![Selection::caret(5)]);
    let copied = copy_selections(m.table(), m.selections());
    assert_eq!(copied.kind, ClipboardKind::FullLine);
    assert_eq!(copied.text, "two\n");
    paste(&mut m, &copied.text, copied.kind);
    assert_eq!(m.table().string(), "one\ntwo\ntwo");
}

#[test]
fn line_delete_duplicate_and_move_edge_cases() {
    // Delete last line removes preceding newline.
    let mut m = model_with("one\ntwo");
    m.set_selections(vec![Selection::caret(5)]);
    delete_line(&mut m);
    assert_eq!(m.table().string(), "one");

    // Delete only line empties buffer.
    let mut m = model_with("only");
    m.set_selections(vec![Selection::caret(2)]);
    delete_line(&mut m);
    assert_eq!(m.table().string(), "");

    // Selection ending at column 0 excludes the following line.
    let mut m = model_with("aa\nbb\ncc");
    m.set_selections(vec![Selection::new(0, 3)]); // "aa\n"
    delete_line(&mut m);
    assert_eq!(m.table().string(), "bb\ncc");

    // Move at top/bottom boundaries returns None (beep).
    let mut m = model_with("a\nb\nc");
    m.set_selections(vec![Selection::caret(0)]);
    assert!(move_line_up(&mut m).is_none());
    m.set_selections(vec![Selection::caret(4)]);
    assert!(move_line_down(&mut m).is_none());

    // Move multiple disjoint blocks down.
    let mut m = model_with("0\n1\n2\n3\n4");
    m.set_selections(vec![Selection::caret(0), Selection::caret(6)]); // lines 0 and 3
    assert!(move_line_down(&mut m).is_some());
    assert_eq!(m.table().string(), "1\n0\n2\n4\n3");
    assert_eq!(m.selections(), &[Selection::caret(2), Selection::caret(8)]);

    // Duplicate multiple lines preserves selection on the duplicated copy.
    let mut m = model_with("aaa\nbbb\nccc");
    m.set_selections(vec![Selection::new(1, 5)]); // "aa\nb"
    duplicate_line(&mut m);
    assert_eq!(m.table().string(), "aaa\nbbb\naaa\nbbb\nccc");
    assert_eq!(m.selections(), &[Selection::new(9, 13)]);
}

#[test]
fn indent_unindent_and_tab_commands() {
    let widths = CellWidthTable::new(true);
    let params = LayoutParams::new(4, None, CELLS_PER_HALF);

    // Multi-line shift right skips blank lines; single blank line is indented.
    let mut m = model_with("a\n\nb");
    m.set_selections(vec![Selection::new(0, 4)]);
    shift_right(&mut m, 4, true);
    assert_eq!(m.table().string(), "    a\n\n    b");
    assert_eq!(m.selections(), &[Selection::new(4, 12)]);

    // Shift left removes up to tab_width spaces or one tab.
    let mut m = model_with("    a\n\tb\n  c\nd");
    m.set_selections(vec![Selection::new(0, m.table().len())]);
    shift_left(&mut m, 4);
    assert_eq!(m.table().string(), "a\nb\nc\nd");

    // Shift left on unindented text is a no-op (no undo record pushed).
    let gen = m.generation();
    let res = shift_left(&mut m, 4);
    assert!(res.change.is_none());
    assert_eq!(m.generation(), gen);

    // Tab on multi-line selection triggers shift_right; Shift+Tab triggers shift_left.
    let mut m = model_with("foo\nbar");
    m.set_selections(vec![Selection::new(1, 5)]);
    insert_tab(&mut m, false, params, |v| widths.cells(v));
    assert_eq!(m.table().string(), "\tfoo\n\tbar");
    plan_insert_backtab(m.table(), m.selections(), 4).apply(&mut m);
    assert_eq!(m.table().string(), "foo\nbar");

    // Single-line soft tab pads to next tab stop accounting for fullwidth chars.
    let mut m = model_with("漢a"); // width = 2 + 1 = 3 half-width cols
    m.set_selections(vec![Selection::caret(m.table().len())]);
    insert_tab(&mut m, true, params, |v| widths.cells(v));
    assert_eq!(m.table().string(), "漢a "); // 1 space to reach col 4
}

#[test]
fn toggle_comment_uses_core_language_definitions() {
    let reg = LanguageRegistry::new();
    let rust_lang = reg.language("Rust").unwrap();
    let py_lang = reg.language("Python").unwrap();
    let json_lang = reg.language("JSON").unwrap();
    assert_eq!(rust_lang.definition().comment_prefix.as_deref(), Some("//"));
    assert_eq!(py_lang.definition().comment_prefix.as_deref(), Some("#"));
    assert!(json_lang.definition().comment_prefix.is_none());

    // Language without comment prefix returns None.
    let m_json = model_with("{\"a\": 1}");
    assert!(plan_toggle_comment_for_language(
        m_json.table(),
        m_json.selections(),
        Some(json_lang.definition())
    )
    .is_none());

    // Commenting indented and blank lines, then uncommenting (both "// " and bare "//").
    let mut m = model_with("  let a = 1;\n\n  let b = 2;");
    m.set_selections(vec![Selection::new(0, m.table().len())]);
    plan_toggle_comment_for_language(m.table(), m.selections(), Some(rust_lang.definition()))
        .unwrap()
        .apply(&mut m);
    assert_eq!(m.table().string(), "  // let a = 1;\n\n  // let b = 2;");

    // Toggle off removes "// ".
    toggle_comment(&mut m, "//");
    assert_eq!(m.table().string(), "  let a = 1;\n\n  let b = 2;");

    // Mixed commented + uncommented adds comments to all non-blank lines.
    let mut m = model_with("#one\ntwo");
    m.set_selections(vec![Selection::new(0, m.table().len())]);
    toggle_comment(&mut m, "#");
    assert_eq!(m.table().string(), "# #one\n# two");

    // Bare comment without trailing space is also stripped when all lines are commented.
    let mut m = model_with("#one\n# two");
    m.set_selections(vec![Selection::new(0, m.table().len())]);
    toggle_comment(&mut m, "#");
    assert_eq!(m.table().string(), "one\ntwo");
}

#[test]
fn foundation_expected_capitalize_outputs() {
    // Verified directly against macOS Foundation `String.capitalized`.
    let cases = [
        ("hello world", "Hello World"),
        ("HELLO WORLD", "Hello World"),
        ("hELLo wORLd", "Hello World"),
        ("foo_bar_baz", "Foo_Bar_Baz"),
        ("foo-bar-baz", "Foo-Bar-Baz"),
        ("foo.bar/baz", "Foo.Bar/Baz"),
        ("don't stop", "Don't Stop"),
        ("it's a test", "It's A Test"),
        ("'hello'", "'Hello'"),
        ("can't", "Can't"),
        ("O'CLOCK", "O'clock"),
        ("rock\u{2019}n\u{2019}roll", "Rock\u{2019}n\u{2019}roll"),
        ("foo's", "Foo's"),
        ("123's", "123'S"),
        ("a''b", "A''b"),
        ("123abc 456DEF", "123Abc 456Def"),
        ("a1b2c3", "A1B2C3"),
        ("camelCaseWord", "Camelcaseword"),
        ("über straße ß", "Über Straße Ss"),
        ("日本語hello世界world", "日本語Hello世界World"),
        ("   leading\ttabs\nnew line", "   Leading\tTabs\nNew Line"),
        ("(hello) [world] \"quoted\"", "(Hello) [World] \"Quoted\""),
        ("i\u{0301}n", "I\u{0301}n"),
        ("e\u{0301}cole", "E\u{0301}cole"),
        ("a\u{0301}B", "A\u{0301}b"),
        ("ÉCOLE", "École"),
        ("ﬁle", "File"),
        ("ǅungla ǆungla", "ǅungla ǅungla"),
        ("", ""),
    ];
    for (input, expected) in cases {
        assert_eq!(capitalize(input), expected, "input = {input:?}");
    }
}

#[test]
fn foundation_expected_width_transforms() {
    // Verified directly against macOS Foundation `.applyingTransform(.fullwidthToHalfwidth, ...)`.
    assert_eq!(
        to_halfwidth("カタカナ　１２３　ＡＢＣ！￥￠￡￢￣￤￦"),
        "ｶﾀｶﾅ 123 ABC!¥¢£¬¯¦₩"
    );
    assert_eq!(
        to_fullwidth("ｶﾀｶﾅ 123 ABC!¥¢£¬¯¦₩"),
        "カタカナ　１２３　ＡＢＣ！￥￠￡￢￣￤￦"
    );

    // Voiced & semi-voiced katakana decomposition / composition.
    assert_eq!(to_halfwidth("ガギグゲゴザジズゼゾダヂヅデドバビブベボパピプペポヴヷヺ"),
               "ｶﾞｷﾞｸﾞｹﾞｺﾞｻﾞｼﾞｽﾞｾﾞｿﾞﾀﾞﾁﾞﾂﾞﾃﾞﾄﾞﾊﾞﾋﾞﾌﾞﾍﾞﾎﾞﾊﾟﾋﾟﾌﾟﾍﾟﾎﾟｳﾞﾜﾞｦﾞ");
    assert_eq!(to_fullwidth("ｶﾞｷﾞｸﾞｹﾞｺﾞｻﾞｼﾞｽﾞｾﾞｿﾞﾀﾞﾁﾞﾂﾞﾃﾞﾄﾞﾊﾞﾋﾞﾌﾞﾍﾞﾎﾞﾊﾟﾋﾟﾌﾟﾍﾟﾎﾟｳﾞﾜﾞｦﾞ"),
               "ガギグゲゴザジズゼゾダヂヅデドバビブベボパピプペポヴヷヺ");
    assert_eq!(to_fullwidth("ｼﾞｬﾊﾟﾝ"), "ジャパン");

    // Non-combining reverse edge cases verified against macOS Foundation.
    assert_eq!(to_fullwidth("ｶﾟ"), "カ\u{309A}");
    assert_eq!(to_fullwidth("ｱﾞ"), "ア\u{3099}");
    assert_eq!(to_fullwidth("ﾞ"), "\u{3099}");
    assert_eq!(to_fullwidth("ﾟ"), "\u{309A}");
    assert_eq!(to_fullwidth("ｶ\u{3099}"), "カ\u{3099}");
    assert_eq!(to_fullwidth("カﾞ"), "カ\u{3099}");
    assert_eq!(to_fullwidth("ウﾞ"), "ウ\u{3099}");
    assert_eq!(to_fullwidth("ﾊﾟﾞ"), "パ\u{3099}");

    // CJK punctuation, arrows & Hangul Jamo.
    assert_eq!(to_halfwidth("「あ、い。」・ー←↑→↓│■○"), "｢あ､い｡｣･ｰ\u{FFE9}\u{FFEA}\u{FFEB}\u{FFEC}\u{FFE8}\u{FFED}\u{FFEE}");
    assert_eq!(to_fullwidth("｢あ､い｡｣･ｰ\u{FFE9}\u{FFEA}\u{FFEB}\u{FFEC}\u{FFE8}\u{FFED}\u{FFEE}"), "「あ、い。」・ー←↑→↓│■○");
    assert_eq!(to_halfwidth("\u{1100}\u{1161}"), "\u{FFA1}\u{FFC2}");
    assert_eq!(to_fullwidth("\u{FFA1}\u{FFC2}"), "\u{1100}\u{1161}");
}

#[test]
fn foundation_expected_natural_sort() {
    // Verified directly against macOS Foundation `localizedStandardCompare`.
    let check_sort = |mut list: Vec<&str>, expected: &[&str]| {
        list.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(list, expected);
    };

    check_sort(
        vec!["file10.txt", "file2.txt", "file1.txt", "file20.txt", "file02.txt", "file002.txt"],
        &["file1.txt", "file2.txt", "file02.txt", "file002.txt", "file10.txt", "file20.txt"],
    );
    check_sort(
        vec!["a1", "a01", "a001", "a2", "a10", "a010", "a1a", "a1b"],
        &["a1", "a01", "a001", "a1a", "a1b", "a2", "a10", "a010"],
    );
    check_sort(
        vec!["b", "B", "a", "A", "ab", "Ab", "aB", "AB"],
        &["a", "A", "ab", "aB", "Ab", "AB", "b", "B"],
    );
    check_sort(
        vec!["v1.2.10", "v1.2.2", "v1.10.1", "v1.2.0", "v01.2.2"],
        &["v1.2.0", "v1.2.2", "v01.2.2", "v1.2.10", "v1.10.1"],
    );
    check_sort(
        vec![
            "99999999999999999999999",
            "99999999999999999999998",
            "100000000000000000000000",
        ],
        &[
            "99999999999999999999998",
            "99999999999999999999999",
            "100000000000000000000000",
        ],
    );
    check_sort(
        vec!["item 1", "item 2", "item 10", "item 01", "item 001", "item 1.5"],
        &["item 1", "item 01", "item 001", "item 1.5", "item 2", "item 10"],
    );

    // Pairwise tie-breakers verified against macOS Foundation.
    assert_eq!(natural_cmp("file02a", "file2b"), Ordering::Less);
    assert_eq!(natural_cmp("file2a", "file02b"), Ordering::Less);
    assert_eq!(natural_cmp("A1", "a2"), Ordering::Less);
    assert_eq!(natural_cmp("a01", "A1"), Ordering::Less);
    assert_eq!(natural_cmp("A01", "a1"), Ordering::Greater);
    assert_eq!(natural_cmp("a1", "a01"), Ordering::Less);
    assert_eq!(natural_cmp("a1b02", "a01b2"), Ordering::Less);
    assert_eq!(natural_cmp("aB", "Ab"), Ordering::Less);
    assert_eq!(natural_cmp("File2", "file10"), Ordering::Less);
}

#[test]
fn selection_and_line_transform_commands() {
    // Multiple carets inside the same word merge instead of producing overlapping edits.
    let mut m = model_with("hello world");
    m.set_selections(vec![Selection::caret(1), Selection::caret(3)]);
    commands::uppercase(&mut m);
    assert_eq!(m.table().string(), "HELLO world");
    assert_eq!(m.selections(), &[Selection::new(0, 5)]);

    commands::lowercase(&mut m);
    assert_eq!(m.table().string(), "hello world");

    m.set_selections(vec![Selection::new(0, 11)]);
    commands::capitalize_words(&mut m);
    assert_eq!(m.table().string(), "Hello World");

    // Fullwidth <-> halfwidth command.
    let mut m = model_with("ＡＢＣ123");
    m.set_selections(vec![Selection::new(0, m.table().len())]);
    commands::convert_to_halfwidth(&mut m);
    assert_eq!(m.table().string(), "ABC123");
    commands::convert_to_fullwidth(&mut m);
    assert_eq!(m.table().string(), "ＡＢＣ１２３");
    assert_eq!(to_uppercase("abc"), "ABC");
    assert_eq!(to_lowercase("ABC"), "abc");

    // Sort lines (whole document when no selection).
    let mut m = model_with("item10\nitem2\nitem1");
    sort_lines(&mut m);
    assert_eq!(m.table().string(), "item1\nitem2\nitem10");
    assert_eq!(m.selections(), &[Selection::caret(0)]);

    // Remove duplicate lines preserves first occurrence order.
    let mut m = model_with("b\na\nb\nc\na");
    remove_duplicate_lines(&mut m);
    assert_eq!(m.table().string(), "b\na\nc");

    // Trim trailing whitespace strips space, tab, and fullwidth space (U+3000).
    let mut m = model_with("a  \tb\u{3000} \n  c\t\u{3000}\nd");
    trim_trailing_whitespace(&mut m);
    assert_eq!(m.table().string(), "a  \tb\n  c\nd");
}

#[test]
fn select_next_occurrence_and_multi_cursor_paste() {
    let mut m = model_with("foo bar foo baz foo");
    m.set_selections(vec![Selection::caret(1)]); // inside first "foo"
    assert!(add_next_occurrence(&mut m));
    assert_eq!(m.selections(), &[Selection::new(0, 3)]);
    assert!(add_next_occurrence(&mut m));
    assert_eq!(m.selections(), &[Selection::new(0, 3), Selection::new(8, 11)]);
    assert!(add_next_occurrence(&mut m));
    assert_eq!(
        m.selections(),
        &[Selection::new(0, 3), Selection::new(8, 11), Selection::new(16, 19)]
    );
    // All occurrences already selected -> returns false (beep).
    assert!(!add_next_occurrence(&mut m));
    assert!(select_next_occurrence(m.table(), m.selections()).is_none());

    // Multi-cursor paste distributes one line per cursor when counts match.
    paste(&mut m, "X\r\nY\rZ", ClipboardKind::Normal);
    assert_eq!(m.table().string(), "X bar Y baz Z");

    // When line count does not match cursor count, every cursor gets full text.
    m.set_selections(vec![Selection::caret(1), Selection::caret(7)]);
    paste(&mut m, "!", ClipboardKind::Normal);
    assert_eq!(m.table().string(), "X! bar Y! baz Z");

    // Cut without selection copies whole line and deletes it.
    let mut m = model_with("alpha\nbeta\ngamma");
    m.set_selections(vec![Selection::caret(7)]); // inside "beta"
    let (payload, _) = cut(&mut m);
    assert_eq!(payload.kind, ClipboardKind::FullLine);
    assert_eq!(payload.text, "beta\n");
    assert_eq!(m.table().string(), "alpha\ngamma");

    // Whole-line paste inserts above caret line and keeps caret on original char.
    m.set_selections(vec![Selection::caret(8)]); // inside "gamma" (offset 6+2)
    paste(&mut m, &payload.text, payload.kind);
    assert_eq!(m.table().string(), "alpha\nbeta\ngamma");
    assert_eq!(m.selections(), &[Selection::caret(8 + 5)]);
}

#[test]
fn soft_tab_deletion_and_deletion_helpers() {
    let mut m = model_with("      x"); // 6 leading spaces
    assert_eq!(soft_tab_deletion(m.table(), 6, 4), Some(4..6));
    assert_eq!(soft_tab_deletion(m.table(), 4, 4), Some(0..4));
    assert_eq!(soft_tab_deletion(m.table(), 7, 4), None);

    m.set_selections(vec![Selection::caret(6)]);
    delete_backward(&mut m, 4, true);
    assert_eq!(m.table().string(), "    x");
    delete_backward(&mut m, 4, true);
    assert_eq!(m.table().string(), "x");

    // Delete forward, word backward/forward, to line start/end.
    let mut m = model_with("hello world\nsecond");
    m.set_selections(vec![Selection::caret(0)]);
    delete_forward(&mut m);
    assert_eq!(m.table().string(), "ello world\nsecond");

    m.set_selections(vec![Selection::caret(10)]);
    plan_delete_word_backward(m.table(), m.selections()).apply(&mut m);
    assert_eq!(m.table().string(), "ello \nsecond");

    m.set_selections(vec![Selection::caret(0)]);
    plan_delete_word_forward(m.table(), m.selections()).apply(&mut m);
    assert_eq!(m.table().string(), "\nsecond");

    m.set_selections(vec![Selection::caret(0)]);
    plan_delete_to_line_end(m.table(), m.selections()).apply(&mut m);
    assert_eq!(m.table().string(), "second");

    m.set_selections(vec![Selection::caret(3)]);
    plan_delete_to_line_start(m.table(), m.selections()).apply(&mut m);
    assert_eq!(m.table().string(), "ond");

    // Selection utilities.
    let t = PieceTable::from_string("  foo bar\nbaz");
    assert_eq!(smart_line_start(&t, 5), 2);
    assert_eq!(smart_line_start(&t, 2), 0);
    assert_eq!(smart_line_start(&t, 0), 2);
    assert_eq!(select_all(&t), vec![Selection::new(0, t.len())]);
    assert_eq!(select_line(&t, &[Selection::caret(3)]), vec![Selection::new(0, 10)]);
    assert_eq!(select_word(&t, &[Selection::caret(3)]), vec![Selection::new(2, 5)]);
    assert_eq!(
        normalize_selections(&t, &[Selection::new(5, 8), Selection::new(2, 6)]),
        vec![Selection::new(2, 8)]
    );
    assert_eq!(
        cancel_multi_cursor(&[Selection::caret(1), Selection::caret(5)]),
        Some(vec![Selection::caret(5)])
    );
    assert_eq!(cancel_multi_cursor(&[Selection::caret(1)]), None);
}

fn text(m: &TextModel) -> String {
    m.table().string_in(0..m.table().len())
}

#[test]
fn brackets_and_occurrences() {
    let c = Selection::caret;
    let m = model_with("f(a, [b]) f x");
    let t = m.table();
    assert_eq!(go_to_bracket(t, &[c(1)]), Some(vec![c(8)]));
    assert_eq!(go_to_bracket(t, &[c(8)]), Some(vec![c(1)]));
    assert_eq!(go_to_bracket(t, &[c(3)]), Some(vec![c(8)]), "to the end of the pair around it");
    assert_eq!(go_to_bracket(t, &[c(11)]), None);
    assert_eq!(go_to_bracket(model_with("()").table(), &[c(1)]), Some(vec![c(0)]), "between an empty pair");
    let inner = select_in_brackets(t, &[c(6)]).unwrap();
    assert_eq!(inner, [Selection::new(6, 7)]);
    let whole = select_in_brackets(t, &inner).unwrap();
    assert_eq!(whole, [Selection::new(5, 8)]);
    assert_eq!(select_in_brackets(t, &whole).unwrap(), [Selection::new(2, 8)]);
    assert_eq!(select_in_brackets(t, &[c(12)]), None);

    // Every place, the one selected before last; a caret takes the word around it.
    let all = |sels: &[Selection]| select_all_occurrences(t, sels);
    let expected = vec![Selection::new(10, 11), Selection::new(0, 1)];
    assert_eq!(all(&[c(0)]), Some(Occurrences::Selections(expected.clone())));
    assert_eq!(all(&[Selection::new(1, 0)]), Some(Occurrences::Selections(expected)));
    assert_eq!(all(&[Selection::new(10, 11)]), Some(Occurrences::Selections(vec![Selection::new(0, 1), Selection::new(10, 11)])));
    let many = model_with(&"a ".repeat(MAX_OCCURRENCES + 1));
    assert_eq!(select_all_occurrences(many.table(), &[c(0)]), Some(Occurrences::TooMany(MAX_OCCURRENCES + 1)));

    assert_eq!(selected_word(t, &[Selection::new(0, 1)]).as_deref(), Some("f"));
    assert_eq!(selected_word(t, &[Selection::new(0, 2)]), None);
    assert_eq!(selected_word(t, &[Selection::new(1, 2)]), None, "a symbol");
    assert_eq!(selected_word(t, &[c(0)]), None);
}

#[test]
fn line_order_and_indent() {
    let mut m = model_with("a10\na2\nB1");
    let sels = m.selections().to_vec();
    plan_sort_lines_descending(m.table(), &sels).apply(&mut m);
    assert_eq!(text(&m), "B1\na10\na2");
    plan_reverse_lines(m.table(), &sels).apply(&mut m);
    assert_eq!(text(&m), "a2\na10\nB1");
    let mut m = model_with("\ta\tb\n  \tc\n      d\n\t\n");
    plan_tabs_to_spaces(m.table(), &sels, 4).apply(&mut m);
    assert_eq!(text(&m), "    a\tb\n    c\n      d\n    \n");
    plan_spaces_to_tabs(m.table(), &sels, 4).apply(&mut m);
    assert_eq!(text(&m), "\ta\tb\n\tc\n\t  d\n\t\n");
    plan_join_lines(m.table(), &[Selection::caret(0)]).unwrap().apply(&mut m);
    assert_eq!(text(&m), "\ta\tb c\n\t  d\n\t\n");
    // Markdown keeps the blanks that break its lines.
    assert!(plan_tidy(m.table(), &sels, true, true, Some("Markdown")).is_none());
    plan_tidy(m.table(), &sels, true, true, None).unwrap().apply(&mut m);
    assert_eq!(text(&m), "\ta\tb c\n\t  d\n\n");
}

/// Mapping one offset at a time through all edits, as before `OffsetMap`.
fn slow_map(off: usize, edits: &[TextEdit]) -> usize {
    let mut sorted: Vec<&TextEdit> = edits.iter().collect();
    sorted.sort_by_key(|e| (e.range.start, e.range.end));
    let mut delta: isize = 0;
    for e in sorted {
        if off >= e.range.end && !(e.range.is_empty() && off == e.range.start) {
            delta += e.text.len() as isize - e.range.len() as isize;
        } else if off > e.range.start {
            return ((e.range.start as isize + delta) as usize) + (off - e.range.start).min(e.text.len());
        } else {
            break;
        }
    }
    (off as isize + delta) as usize
}

#[test]
fn offset_map_matches_the_simple_walk() {
    let mut seed = 7u64;
    let mut random = move |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    for _ in 0..500 {
        let mut edits = Vec::new();
        let mut at = random(4);
        for _ in 0..random(8) {
            let end = at + random(4);
            edits.push(TextEdit::new(at..end, "x".repeat(random(4))));
            at = end + 1 + random(4);
        }
        // Any order.
        for i in (1..edits.len()).rev() {
            edits.swap(i, random(i + 1));
        }
        let map = OffsetMap::new(&edits);
        for off in 0..at + 3 {
            assert_eq!(map.map(off), slow_map(off, &edits), "{off} {edits:?}");
            let inserted = edits.iter().find(|e| e.range == (off..off)).map_or(0, |e| e.text.len());
            assert_eq!(map.map_after(off), map.map(off) + inserted);
        }
    }
}
