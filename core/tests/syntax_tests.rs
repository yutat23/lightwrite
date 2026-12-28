//! The Rust tokenizer against the former Swift one: `core/tests/fixtures/syntax.json` holds the
//! Swift core's states and tokens for `syntax-corpus.txt` under every built-in language. The
//! generator went with the Swift core (stage 3g); after a deliberate change of the highlighting,
//! update the fixture from this test's output.

use std::sync::Arc;
use std::time::Duration;

use lightwrite_core::model::{EditKind, TextChange, TextEdit, TextModel};
use lightwrite_core::syntax::{LanguageDefinition, LanguageRegistry, SyntaxHighlighter, TokenType};
use lightwrite_core::PieceTable;
use serde_json::Value;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/syntax.json")).unwrap()
}

const CORPUS: &str = include_str!("fixtures/syntax-corpus.txt");

#[test]
fn token_types_are_in_swift_order() {
    let f = fixture();
    let names: Vec<String> = f["tokenTypes"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    let ours: Vec<String> =
        TokenType::ALL.iter().map(|t| serde_json::to_value(t).unwrap().as_str().unwrap().to_string()).collect();
    assert_eq!(ours, names);
}

#[test]
fn every_language_tokenizes_like_swift() {
    let f = fixture();
    let registry = LanguageRegistry::new();
    let table = PieceTable::from_string(CORPUS);
    let langs = f["languages"].as_object().unwrap();
    assert_eq!(langs.len(), registry.definitions().len());
    let mut bad = Vec::new();
    for (name, expected) in langs {
        let language = registry.language(name).unwrap_or_else(|| panic!("{name} missing"));
        let mut h = SyntaxHighlighter::new(Arc::clone(&language));
        assert!(h.advance(&table, usize::MAX, Duration::from_secs(60)));
        let states = expected["states"].as_array().unwrap();
        let tokens = expected["tokens"].as_array().unwrap();
        assert_eq!(states.len(), table.line_count(), "{name}");
        for line in 0..table.line_count() {
            let want_state = states[line].as_u64().unwrap() as u8;
            if h.state_at_line(line) != Some(want_state) {
                bad.push(format!("{name} line {line}: state {:?} vs Swift {want_state}", h.state_at_line(line)));
            }
            let bytes = table.bytes_in(table.line_start(line)..table.line_end(line));
            let want_end = expected["ends"][line].as_u64().unwrap() as u8;
            let got_end = language.tokenizer().tokens(&bytes, want_state).1;
            if got_end != want_end {
                bad.push(format!("{name} line {line}: end state {got_end} vs Swift {want_end}"));
            }
            let got: Vec<u64> = h
                .tokens(&bytes, line)
                .iter()
                .flat_map(|t| {
                    let ti = TokenType::ALL.iter().position(|x| *x == t.token_type).unwrap();
                    [t.range.start as u64, t.range.end as u64, ti as u64]
                })
                .collect();
            let want: Vec<u64> = tokens[line].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
            if got != want {
                bad.push(format!("{name} line {line} {:?}: {got:?} vs Swift {want:?}", String::from_utf8_lossy(&bytes)));
            }
        }
    }
    let total: usize = langs.values().flat_map(|l| l["tokens"].as_array().unwrap()).map(|t| t.as_array().unwrap().len() / 3).sum();
    assert!(total > 2000, "the fixture exercises the tokenizer ({total} tokens)");
    assert!(bad.is_empty(), "{} differences:\n{}", bad.len(), bad[..bad.len().min(20)].join("\n"));
}

#[test]
fn detection_like_swift() {
    let f = fixture();
    let registry = LanguageRegistry::new();
    for case in f["detect"].as_array().unwrap() {
        let (name, first) = (case[0].as_str().unwrap(), case[1].as_str().unwrap());
        let want = case[2].as_str();
        let got = registry.detect(name, first);
        assert_eq!(got.as_ref().map(|l| l.name()), want, "{name:?} / {first:?}");
    }
}

#[test]
fn definitions_round_trip_and_user_overrides() {
    let builtin = LanguageDefinition::builtin();
    let json = serde_json::to_string(builtin).unwrap();
    let back: Vec<LanguageDefinition> = serde_json::from_str(&json).unwrap();
    assert_eq!(back.as_slice(), builtin);

    let mut registry = LanguageRegistry::new();
    let user = LanguageDefinition::from_json(
        r#"{"name": "Swift", "extensions": ["swift", "swiftx"], "spans": [{"begin": "--", "end": "", "token": "comment"}],
            "keywords": ["blorp"], "patterns": [{"pattern": "(", "token": "function"}]}"#,
    )
    .unwrap();
    let before = registry.language("Swift").unwrap();
    registry.register([user]);
    let swift = registry.language("Swift").unwrap();
    assert!(!Arc::ptr_eq(&before, &swift), "recompiled after register");
    assert_eq!(registry.detect("a.swiftx", "").unwrap().name(), "Swift");
    let (tokens, _) = swift.tokenizer().tokens(b"blorp -- note", 0);
    assert_eq!(tokens.iter().map(|t| (t.range.clone(), t.token_type)).collect::<Vec<_>>(), [
        (0..5, TokenType::Keyword),
        (6..13, TokenType::Comment)
    ]);
}

#[test]
fn highlighter_invalidates_from_the_changed_line() {
    let registry = LanguageRegistry::new();
    let lang = registry.language("C").unwrap();
    let mut table = PieceTable::from_string("a\n/* open\nstill\n*/ b\nc");
    let mut h = SyntaxHighlighter::new(lang);
    assert!(h.advance(&table, 10, Duration::from_secs(1)));
    assert_eq!((0..5).map(|l| h.state_at_line(l).unwrap()).collect::<Vec<_>>(), [0, 0, 1, 1, 0]);
    // Remove the comment opener on line 1.
    let mut store = lightwrite_core::AddStore::new();
    table.replace(2..4, "", &mut store);
    h.apply(&TextChange { first_line: 1, old_last_line: 1, new_last_line: 1 });
    assert_eq!(h.valid_lines(), 2);
    assert!(h.advance(&table, 10, Duration::from_secs(1)));
    assert_eq!((0..5).map(|l| h.state_at_line(l).unwrap()).collect::<Vec<_>>(), [0, 0, 0, 0, 0]);
    // Lines over 256 KiB close any open span.
    let big = format!("/* {}\nx", "y".repeat(300_000));
    let t = PieceTable::from_string(&big);
    let mut h = SyntaxHighlighter::new(registry.language("C").unwrap());
    assert!(h.advance(&t, 1, Duration::from_secs(1)));
    assert_eq!(h.state_at_line(1), Some(0));
    assert!(h.tokens(big.as_bytes(), 0).is_empty(), "no tokens past 64 KiB");
}

#[test]
fn states_kept_across_edits_match_a_fresh_highlighter() {
    let lang = LanguageRegistry::new().language("C").unwrap();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let bits = ["a", "\n", "/*", "*/", "x\ny\n", "// c", "\"s\"", "\n\n\n"];
    for _ in 0..60 {
        let text: String = (0..random(200)).map(|_| bits[random(bits.len())]).collect();
        let mut model = TextModel::new(PieceTable::from_string(&text));
        let mut h = SyntaxHighlighter::new(Arc::clone(&lang));
        for _ in 0..80 {
            let change = match random(6) {
                0 => model.undo(),
                1 => model.redo(),
                _ => {
                    let len = model.table().len();
                    let mut edits = Vec::new();
                    let mut at = random(len + 1);
                    for _ in 0..1 + random(3) {
                        let end = (at + random(6)).min(len);
                        edits.push(TextEdit::new(at..end, bits[random(bits.len())]));
                        at = end + 1 + random(20);
                        if at > len {
                            break;
                        }
                    }
                    model.apply(&edits, EditKind::Other).change
                }
            };
            if let Some(c) = change {
                h.apply(&c);
            }
            // Several edits may come before the states are looked at again.
            if random(3) == 0 {
                h.advance(model.table(), random(model.table().line_feeds() + 2), Duration::from_secs(5));
            }
            let mut fresh = SyntaxHighlighter::new(Arc::clone(&lang));
            fresh.advance(model.table(), usize::MAX, Duration::from_secs(5));
            assert!(h.valid_lines() <= fresh.valid_lines());
            for l in 0..h.valid_lines() {
                assert_eq!(h.state_at_line(l), fresh.state_at_line(l), "line {l}");
            }
        }
    }
}

#[test]
fn a_harmless_edit_keeps_the_states_below() {
    let lang = LanguageRegistry::new().language("C").unwrap();
    let mut model = TextModel::new(PieceTable::from_string(&"int a; /* b\n c */\n".repeat(5000)));
    let mut h = SyntaxHighlighter::new(lang);
    assert!(h.advance(model.table(), usize::MAX, Duration::from_secs(5)));
    h.apply(&model.apply(&[TextEdit::new(4..4, "x\ny")], EditKind::Other).change.unwrap());
    assert_eq!(h.valid_lines(), 1);
    h.advance(model.table(), 2, Duration::from_secs(5));
    assert_eq!(h.valid_lines(), 10_002);
}

#[test]
fn bad_states_and_many_spans_do_not_panic() {
    let registry = LanguageRegistry::new();
    // Log has no spans: any state is treated as none.
    let log = registry.language("Log").unwrap();
    assert_eq!(log.line_state(b"", 7), 0);
    assert_eq!(log.line_state(b"x", 200), 0);
    // 300 multiline spans: those past the 255th close at the end of the line.
    let spans: Vec<String> =
        (0..300).map(|i| format!(r#"{{"begin": "<{i}>", "end": "</{i}>", "token": "string", "multiline": true}}"#)).collect();
    let json = format!(r#"{{"name": "Many", "extensions": [], "spans": [{}]}}"#, spans.join(","));
    let lang = lightwrite_core::syntax::Language::new(LanguageDefinition::from_json(&json).unwrap());
    assert_eq!(lang.line_state(b"<254> open", 0), 255);
    assert_eq!(lang.line_state(b"<255> open", 0), 0);
    assert_eq!(lang.line_state(b"<299> open", 0), 0);
}

#[test]
fn reload_user_definitions_from_dir_overrides_and_reverts() {
    let dir = std::env::temp_dir().join(format!("lw-syntax-dir-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Shared immutable reference (as held by a global OnceLock).
    let registry = LanguageRegistry::new();
    let builtin_count = registry.all_definitions().len();

    let custom = r##"{
        "name": "MyLang",
        "extensions": ["myl"],
        "spans": [{"begin": "#", "end": "", "token": "comment"}],
        "keywords": ["mykw"],
        "commentPrefix": "#"
    }"##;
    let override_ini = r#"{
        "name": "INI",
        "extensions": ["ini", "inix"],
        "spans": [{"begin": "//", "end": "", "token": "comment"}],
        "commentPrefix": "//"
    }"#;
    std::fs::write(dir.join("MyLang.json"), custom).unwrap();
    std::fs::write(dir.join("Override.JSON"), override_ini).unwrap();
    std::fs::write(dir.join("broken.json"), "{ invalid").unwrap();
    std::fs::write(dir.join("ignored.txt"), custom).unwrap();

    registry.reload_user_definitions_from_dir(&dir);
    assert_eq!(registry.all_definitions().len(), builtin_count + 1);
    let mylang = registry.detect("foo.myl", "").expect("custom extension detected");
    assert_eq!(mylang.name(), "MyLang");
    assert_eq!(mylang.definition().comment_prefix.as_deref(), Some("#"));
    let (toks, _) = mylang.tokenizer().tokens(b"mykw # hi", 0);
    assert_eq!(
        toks.iter().map(|t| (t.range.clone(), t.token_type)).collect::<Vec<_>>(),
        [(0..4, TokenType::Keyword), (5..9, TokenType::Comment)]
    );

    // Same-name built-in override takes effect.
    let ini = registry.detect("cfg.inix", "").expect("overridden extension detected");
    assert_eq!(ini.name(), "INI");
    assert_eq!(ini.definition().comment_prefix.as_deref(), Some("//"));

    // Deleting user files and reloading removes custom language and restores built-in.
    std::fs::remove_file(dir.join("MyLang.json")).unwrap();
    std::fs::remove_file(dir.join("Override.JSON")).unwrap();
    registry.reload_user_definitions_from_dir(&dir);
    assert_eq!(registry.all_definitions().len(), builtin_count);
    assert!(registry.language("MyLang").is_none());
    assert!(registry.detect("foo.myl", "").is_none());
    assert!(registry.detect("cfg.inix", "").is_none());
    assert_ne!(registry.language("INI").unwrap().definition().comment_prefix.as_deref(), Some("//"));

    let _ = std::fs::remove_dir_all(&dir);
}
