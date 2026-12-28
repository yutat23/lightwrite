use super::*;
use crate::{EditKind, PieceTable, Selection, TextEdit, TextModel};

fn doc(s: &str) -> Preview {
    Preview::parse(s.as_bytes(), &CancelToken::new()).unwrap()
}

#[test]
fn source_and_native_ranges_are_distinct() {
    let s = "# はじめ\n\n🦉 **大切** と ~~旧~~ と [案内](https://example.org)  \n`x`\n";
    let p = doc(s);
    let list = p.page(0);
    assert_eq!(list.blocks.len(), 2);
    let b = &list.blocks[1];
    assert_eq!(b.start, s.find('🦉').unwrap());
    assert_eq!(b.text, "🦉 大切 と 旧 と 案内\nx");
    assert_eq!((b.spans[0].start, b.spans[0].len, b.spans[0].style), (3, 2, BOLD));
    assert_eq!(b.spans[1].style, STRIKE);
    assert_eq!(b.spans[2].link.as_deref(), Some("https://example.org"));
    assert_eq!(b.spans[3].style, CODE);
    assert_eq!(p.find("大切", 0, 0, false).unwrap().offset, 3);
}

#[test]
fn gfm_and_code() {
    let d=doc("2. A\n3. B\n   - [x] 済\n   - [ ] 次\n\n> 本文\n\n| 列 | 説明 |\n|:---|---:|\n| 🦉 | `code` |\n\n```rust\nfn main() {}\n```");
    let b = d.page(0).blocks;
    assert_eq!(
        b.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(),
        [
            "2. A",
            "3. B",
            "☑ 済",
            "☐ 次",
            "本文",
            "列\t説明",
            "🦉\tcode",
            "fn main() {}"
        ]
    );
    assert_eq!(b[2].level, 2);
    assert_eq!(b[4].kind, Kind::Quote);
    assert!(b[..5].iter().all(|b| b.columns.is_empty()));
    assert_eq!(b[5].columns, [3, 4]);
    assert_eq!(b[5].columns, b[6].columns);
    assert!(b[7].spans.iter().any(|s| s.token > 0));
    assert!(b.windows(2).all(|b| b[0].start < b[1].start));
}

#[test]
fn no_active_html_images_or_unsafe_links() {
    let malformed = doc("[empty](https://) [path](http:///file) [user](http://u@example.org/)");
    assert!(malformed.page(0).blocks[0].spans.is_empty());
    let d=doc("<script>alert(1)</script>\n\n![alt](https://example.org/a.png) ![local](../../home.png) [file](file:///private/tmp/s) [bad](javascript:alert(1))");
    assert!(d
        .page(0)
        .blocks
        .iter()
        .all(|b| b.spans.iter().all(|s| s.link.is_none())));
    let s = &d.page(0).blocks[1].text;
    assert!(s.contains("alt") && s.contains("local") && !s.contains("https:") && !s.contains("../"));
}

#[test]
fn paging_and_bidirectional_find_across_pages() {
    let s = "# 見出し\n\n".repeat(PAGE_BLOCKS * 2 + 1);
    let d = doc(&s);
    let toc = d.outline(0, 1, usize::MAX);
    assert_eq!(d.page(0).count, 3);
    assert_eq!(d.page(20).blocks.len(), 1);
    let last = toc.last().unwrap();
    assert_eq!(d.page_index(last.start), 2);
    assert_eq!(d.find("見出し", 0, 0, true).unwrap().start, last.start);
    assert_eq!(d.find("見出し", last.start, 3, false).unwrap().start, 0);
    assert!(doc("").find("見出し", 0, 0, false).is_none());
    assert!(d.find("absent", 0, 0, false).is_none());
}

#[test]
fn bounds_and_cancellation() {
    let cancel = CancelToken::new();
    assert_eq!(
        Preview::parse(&vec![b'a'; MAX_BYTES + 1], &cancel).unwrap_err(),
        TOO_LARGE
    );
    assert_eq!(Preview::parse(&vec![b'a'; 200_000], &cancel).unwrap_err(), COMPLEX);
    cancel.cancel();
    assert!(Preview::parse(b"ok", &cancel).is_err());
}

fn apply(m: &mut TextModel, cmd: &str) {
    let plan = edit::format(m.table(), m.selections(), cmd).unwrap();
    let edits = plan
        .iter()
        .map(|e| TextEdit::new(e.start..e.end, e.text.clone()))
        .collect::<Vec<_>>();
    let sels = plan.iter().map(|e| Selection::new(e.anchor, e.head)).collect();
    m.try_apply(&edits, EditKind::Other, Some(sels)).unwrap();
}

#[test]
fn multi_cursor_single_undo_and_toggle() {
    let mut m = TextModel::new(PieceTable::from("猫 犬"));
    m.set_selections(vec![Selection::new(0, 3), Selection::new(4, 7)]);
    apply(&mut m, "bold");
    assert_eq!(m.table().string(), "**猫** **犬**");
    assert_eq!(m.selections(), &[Selection::new(2, 5), Selection::new(10, 13)]);
    apply(&mut m, "bold");
    assert_eq!(m.table().string(), "猫 犬");
    m.undo();
    m.undo();
    assert_eq!(m.table().string(), "猫 犬");
    assert!(!m.can_undo());
}

fn enter(input: &str) -> String {
    let mut m = TextModel::new(PieceTable::from(input));
    m.set_selections(vec![Selection::caret(input.len())]);
    apply(&mut m, "enterIndent");
    m.table().string()
}

#[test]
fn enter_lists_and_fences() {
    assert_eq!(enter("  - [x] 完了"), "  - [x] 完了\n  - [ ] ");
    assert_eq!(enter("3. 文"), "3. 文\n4. ");
    assert_eq!(enter("12) 文"), "12) 文\n13) ");
    assert_eq!(enter("3. "), "");
    assert_eq!(enter("> - [X] 文"), "> - [X] 文\n> - [ ] ");
    assert_eq!(enter("    - indented code"), "    - indented code\n    ");
    assert_eq!(enter("- 親\n    - 子"), "- 親\n    - 子\n    - ");
    assert_eq!(enter("- [ ] "), "");
    assert_eq!(enter("```md\n- 例"), "```md\n- 例\n");
    assert_eq!(enter("~~~~\n~~~\n* 例"), "~~~~\n~~~\n* 例\n");
    assert_eq!(enter("```\n```\n- 例"), "```\n```\n- 例\n- ");
}

#[test]
fn japanese_emphasis_and_table_insert_preserve_content() {
    let mut m = TextModel::new(PieceTable::from("日本語です"));
    m.set_selections(vec![Selection::new(6, 9)]);
    apply(&mut m, "italic");
    assert_eq!(doc(&m.table().string()).page(0).blocks[0].spans[0].style, ITALIC);
    apply(&mut m, "bold");
    assert_eq!(m.table().string(), "日本***語***です");
    apply(&mut m, "italic");
    assert_eq!(m.table().string(), "日本**語**です");
    apply(&mut m, "italic");
    assert_eq!(m.table().string(), "日本***語***です");
    apply(&mut m, "table");
    assert!(m.table().string().starts_with("日本***語***です\n\n| 項目 |"));
    m.undo();
    assert_eq!(m.table().string(), "日本***語***です");
}

#[test]
fn table_widths_and_escaping() {
    let mut m = TextModel::new(PieceTable::from("A|名前\n:--|--:\n猫|a\\|b\n\n次"));
    apply(&mut m, "alignTable");
    assert_eq!(
        m.table().string(),
        "| A    | 名前 |\n| :--- | ---: |\n| 猫   | a\\|b |\n\n次"
    );
    let t = PieceTable::from("bad|table");
    assert!(edit::format(&t, &[0.into()], "alignTable").is_err());
}

#[test]
fn heading_inline_and_code_toggle() {
    for cmd in [
        "h2", "number", "task", "bullet", "quote", "fence", "code", "italic", "strike",
    ] {
        let mut m = TextModel::new(PieceTable::from("値"));
        m.set_selections(vec![Selection::new(0, 3)]);
        apply(&mut m, cmd);
        assert_ne!(m.table().string(), "値", "{cmd}");
        apply(&mut m, cmd);
        assert_eq!(m.table().string(), "値", "{cmd}");
    }
}

#[test]
fn bounded_windows_preserve_whole_blocks_and_global_offsets() {
    let body = format!(
        "{}{}",
        "段落\n\n".repeat(12100),
        "```text\n# not a heading\n\n```\n\n# 最後\n\n本文\n".repeat(1200)
    );
    let d = doc(&body);
    assert_eq!(d.heading_count(), 1200);
    assert_eq!(d.outline(0, 100, usize::MAX).len(), 12);
    assert_eq!(
        d.outline(1100, 1, 100).last().unwrap().start,
        body.rfind("# 最後").unwrap()
    );
    assert_eq!(d.pages.iter().flatten().filter(|b| b.kind == Kind::Code).count(), 1200);
    let table = format!("a | b\n---|---\n{}\n", "あ | い\n".repeat(22_000));
    let p = doc(&table);
    assert_eq!(p.pages.iter().flatten().count(), 22_001);
    assert_eq!(p.pages.last().unwrap().last().unwrap().columns.len(), 2);
}

#[test]
fn reference_across_page_boundary() {
    let d = doc(&format!(
        "[リンク][ref]\n\n{}\n[ref]: https://example.org",
        "text\n\n".repeat(20000)
    ));
    assert_eq!(
        d.page(0).blocks[0].spans[0].link.as_deref(),
        Some("https://example.org")
    );
}

#[test]
fn long_lists_tables_and_references_retain_their_contents() {
    let s=format!("2. first\n{}1. last\n\n| a | b |\n| --- | --- |\n{}| 🦉 | 幅の広い行 |\n\n# 内容\n\n[参照][KEY]\n\n[key]: https://one.example.org\n", "1. 続き\n".repeat(4800), "| a | b |\n".repeat(5200));
    let d = doc(&s);
    let all = d.pages.iter().flatten().collect::<Vec<_>>();
    assert_eq!(all.len(), 4802 + 5202 + 2);
    assert_eq!(all[4801].text, "4803. last");
    assert_eq!(all[4802].columns, [3, 10]);
    assert_eq!(all[4802].columns, all[4802 + 5201].columns);
    assert_eq!(all[4802 + 5201].start, s.find("| 🦉").unwrap());
    assert_eq!(
        all.last().unwrap().spans[0].link.as_deref(),
        Some("https://one.example.org")
    );
    assert_eq!(d.outline(0, 1, 1)[0].start, s.find("# 内容").unwrap());
    for pair in all.windows(2) {
        assert!(pair[0].start < pair[1].start);
    }
}

#[test]
fn boundary_inside_mixed_blocks_preserves_source_offsets() {
    let section =
        "# heading\n\n文章\n\n- [ ] A\n- [x] B\n\n|h|k|\n|---|---|\n|v|w|\n\n> quote\n\n```txt\nhello\n```\n\n---\n\n";
    let unit = doc(section);
    let blocks = unit.page(0).blocks;
    for padding in 0..20 {
        let s = "\n".repeat(padding) + &section.repeat(120);
        let document = doc(&s);
        let actual = document.pages.iter().flatten().collect::<Vec<_>>();
        assert_eq!(actual.len(), 120 * blocks.len(), "padding {padding}");
        for (i, got) in actual.iter().enumerate() {
            let expected = &blocks[i % blocks.len()];
            let start = padding + (i / blocks.len()) * section.len() + expected.start;
            assert_eq!(
                (got.kind, &got.text, &got.columns, got.start),
                (expected.kind, &expected.text, &expected.columns, start),
                "padding {padding}, item {i}"
            );
        }
    }
}

#[test]
fn first_definition_wins_over_a_later_window_and_code_is_inert() {
    let s = format!("[x]: https://first.example.org\n\n```\n[ignored]: https://ignored.example.org\n```\n\n{}[later][X] and [unchanged][ignored]\n\n[X]: https://second.example.org", "段落\n\n".repeat(2000));
    let d = doc(&s);
    let b = d.pages.last().unwrap().last().unwrap();
    assert_eq!(b.text, "later and [unchanged][ignored]");
    assert_eq!(b.spans[0].link.as_deref(), Some("https://first.example.org"));
}
