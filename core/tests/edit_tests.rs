use std::sync::{mpsc, Arc};
use std::thread;

use lightwrite_core::nav::{
    next_character, next_word, previous_character, previous_word, snap_to_character, word_range,
};
use lightwrite_core::{
    AddStore, ByteBuffer, CharClass, EditKind, PieceTable, Selection, TextChange, TextEdit,
    TextModel, TextNavigation, TextSnapshot,
};

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

fn char_boundary(bytes: &[u8], i: usize) -> usize {
    let mut i = i.min(bytes.len());
    while i < bytes.len() && bytes[i] & 0xC0 == 0x80 {
        i += 1;
    }
    i
}

fn ref_line_starts(bytes: &[u8]) -> Vec<usize> {
    let mut starts = vec![0];
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    starts
}

fn ref_utf16(bytes: &[u8]) -> usize {
    std::str::from_utf8(bytes)
        .expect("valid UTF-8")
        .encode_utf16()
        .count()
}

fn verify_table(t: &PieceTable, expected: &[u8], ctx: &str) {
    assert_eq!(t.len(), expected.len(), "length {ctx}");
    assert_eq!(t.bytes_in(0..t.len()), expected, "content {ctx}");

    let starts = ref_line_starts(expected);
    assert_eq!(t.line_count(), starts.len(), "line_count {ctx}");
    assert_eq!(t.line_feeds(), starts.len() - 1, "line_feeds {ctx}");
    assert_eq!(t.utf16_len(), ref_utf16(expected), "utf16_len {ctx}");

    let mut probes = vec![0, starts.len() / 2, starts.len() - 1, 3.min(starts.len() - 1)];
    probes.sort_unstable();
    probes.dedup();
    for line in probes {
        let s = starts[line];
        let e = if line + 1 < starts.len() {
            starts[line + 1] - 1
        } else {
            expected.len()
        };
        assert_eq!(t.line_start(line), s, "line_start({line}) {ctx}");
        assert_eq!(t.line_end(line), e, "line_end({line}) {ctx}");
        assert_eq!(t.line_range(line), s..e, "line_range({line}) {ctx}");
        assert_eq!(t.line_at(s), line, "line_at({s}) {ctx}");
        assert_eq!(t.line_at(e), line, "line_at({e}) {ctx}");
    }

    // Character boundary offsets for UTF-16 round trip.
    let mut boundaries = Vec::new();
    let mut i = 0;
    while i <= expected.len() {
        boundaries.push(i);
        if i == expected.len() {
            break;
        }
        let b = expected[i];
        i += if b < 0x80 {
            1
        } else if b < 0xE0 {
            2
        } else if b < 0xF0 {
            3
        } else {
            4
        };
    }
    let step = (boundaries.len() / 7).max(1);
    for &off in boundaries
        .iter()
        .step_by(step)
        .chain(std::iter::once(&expected.len()))
    {
        let u = t.utf16_offset_at(off);
        assert_eq!(u, ref_utf16(&expected[..off]), "utf16_offset_at({off}) {ctx}");
        assert_eq!(t.offset_at_utf16(u), off, "offset_at_utf16({u}) {ctx}");
    }
}

#[test]
fn piece_table_basic_edits() {
    let mut store = AddStore::new();
    let mut t = PieceTable::from_string("hello\nworld");
    t.insert(", ", 5, &mut store);
    assert_eq!(t.string(), "hello, \nworld");
    let end = t.len();
    t.insert("!", end, &mut store);
    let end = t.len();
    t.insert("?", end, &mut store);
    assert_eq!(t.string(), "hello, \nworld!?");
    assert_eq!(t.piece_count(), 4, "typing at end extends the tail piece");
    t.delete(5..7);
    assert_eq!(t.string(), "hello\nworld!?");
    assert_eq!(t.line_count(), 2);
    assert_eq!(t.line_range(1), 6..13);
    let len = t.len();
    t.delete(0..len);
    assert_eq!(t.len(), 0);
    assert!(t.is_empty());
    assert_eq!(t.line_count(), 1);
    t.insert("x", 0, &mut store);
    assert_eq!(t.string(), "x");
}

#[test]
fn piece_table_random_edits_vs_reference() {
    let mut rng = SplitMix64::new(42);
    let alphabet = [
        "a",
        "b",
        "\n",
        "\r\n",
        "あ",
        "😀",
        "é",
        " ",
        "漢字",
        "\n\n",
        "👨‍👩‍👧",
    ];
    let mut store = AddStore::new();
    let mut t = PieceTable::from_string("start\n");
    let mut expected = b"start\n".to_vec();

    for step in 0..4_000 {
        let op = rng.next() % 6;
        if expected.is_empty() || op < 3 {
            // Insert (50%)
            let mut s = String::new();
            let count = 1 + (rng.next() % 5) as usize;
            for _ in 0..count {
                s.push_str(alphabet[(rng.next() as usize) % alphabet.len()]);
            }
            let at = char_boundary(&expected, (rng.next() as usize) % (expected.len() + 1));
            t.insert(&s, at, &mut store);
            expected.splice(at..at, s.bytes());
        } else if op < 5 {
            // Delete (33%, up to 12 bytes like Swift BufferTests)
            let a = char_boundary(&expected, (rng.next() as usize) % expected.len());
            let b = char_boundary(
                &expected,
                (a + (rng.next() as usize) % 12).min(expected.len()),
            );
            t.delete(a..b);
            expected.drain(a..b);
        } else {
            // Replace (17%)
            let a = char_boundary(&expected, (rng.next() as usize) % expected.len());
            let b = char_boundary(
                &expected,
                (a + (rng.next() as usize) % 12).min(expected.len()),
            );
            let mut s = String::new();
            let count = 1 + (rng.next() % 4) as usize;
            for _ in 0..count {
                s.push_str(alphabet[(rng.next() as usize) % alphabet.len()]);
            }
            t.replace(a..b, &s, &mut store);
            expected.splice(a..b, s.bytes());
        }
        if step % 250 == 0 {
            verify_table(&t, &expected, &format!("step {step}"));
        }
    }
    verify_table(&t, &expected, "final");
    assert!(t.leaf_count() > 1, "multiple leaves exercised");
}

#[test]
fn piece_table_snapshots_are_independent() {
    let mut store = AddStore::new();
    let mut t = PieceTable::from_string("abc");
    let snap = t.clone();
    t.insert("X", 1, &mut store);
    let end = t.len();
    t.insert("Y", end, &mut store);
    assert_eq!(snap.string(), "abc");
    assert_eq!(t.string(), "aXbcY");

    // Tail extension after cloning must not alter the earlier snapshot.
    let snap2 = t.clone();
    let end = t.len();
    t.insert("Z", end, &mut store);
    assert_eq!(snap2.string(), "aXbcY");
    assert_eq!(t.string(), "aXbcYZ");

    // Inserting at the end of an older snapshot must not overwrite newer bytes in AddStore.
    let mut older = snap2.clone();
    let older_end = older.len();
    older.insert("!", older_end, &mut store);
    assert_eq!(older.string(), "aXbcY!");
    assert_eq!(snap2.string(), "aXbcY");
    assert_eq!(t.string(), "aXbcYZ");
}

#[test]
fn indexed_large_buffer_edits() {
    let mut rng = SplitMix64::new(7);
    let parts = [
        "line ".as_bytes(),
        "テキスト".as_bytes(),
        "😀".as_bytes(),
        "\n".as_bytes(),
        "\r\n".as_bytes(),
        "abc\n".as_bytes(),
        "長い行の内容".as_bytes(),
    ];
    let mut bytes = Vec::with_capacity(620_000);
    while bytes.len() < 600_000 {
        bytes.extend_from_slice(parts[(rng.next() as usize) % parts.len()]);
    }
    let buf = Arc::new(ByteBuffer::from_slice(&bytes));
    assert!(buf.has_index(), "index built for >= 256 KiB buffer");

    let mut t = PieceTable::from_buffer(buf);
    verify_table(&t, &bytes, "large initial");

    let mut store = AddStore::new();
    let mut expected = bytes;
    for i in 0..300 {
        let at = char_boundary(&expected, (rng.next() as usize) % (expected.len() + 1));
        if i % 3 == 0 {
            let text = "挿入😀\n";
            t.insert(text, at, &mut store);
            expected.splice(at..at, text.bytes());
        } else if i % 3 == 1 {
            let b = char_boundary(
                &expected,
                (at + (rng.next() as usize) % 20_000).min(expected.len()),
            );
            t.delete(at..b);
            expected.drain(at..b);
        } else {
            let b = char_boundary(
                &expected,
                (at + (rng.next() as usize) % 8_000).min(expected.len()),
            );
            let text = "置換\r\nテスト";
            t.replace(at..b, text, &mut store);
            expected.splice(at..b, text.bytes());
        }
        if i % 60 == 0 {
            verify_table(&t, &expected, &format!("large step {i}"));
        }
    }
    verify_table(&t, &expected, "large edited");
}

#[test]
fn add_store_large_insert_and_chunk_rollover() {
    let mut store = AddStore::new();
    let mut t = PieceTable::new();
    let mut expected = Vec::new();

    // Large insertion (> CHUNK_SIZE / 4 = 256 KiB) takes dedicated ByteBuffer path.
    let large = "あいう\n".repeat(30_000); // ~300 KiB
    assert!(large.len() > AddStore::LARGE_INSERT_THRESHOLD);
    t.insert(&large, 0, &mut store);
    expected.extend_from_slice(large.as_bytes());
    verify_table(&t, &expected, "after large insert");

    // Repeated medium insertions roll over multiple 1 MiB AddChunks.
    let medium = "0123456789abcdef\n".repeat(4_000); // ~68 KiB (< 256 KiB)
    assert!(medium.len() <= AddStore::LARGE_INSERT_THRESHOLD);
    for _ in 0..25 {
        let at = t.len();
        t.insert(&medium, at, &mut store);
        expected.extend_from_slice(medium.as_bytes());
    }
    verify_table(&t, &expected, "after rollover");

    // Copy pieces via pieces_in + insert_pieces without re-copying bytes.
    let copied = t.pieces_in(10_000..40_000);
    let copied_bytes = expected[10_000..40_000].to_vec();
    t.insert_pieces(copied, 50_000);
    expected.splice(50_000..50_000, copied_bytes);
    verify_table(&t, &expected, "after insert_pieces");
}

#[test]
fn text_model_edits_coalescing_and_undo() {
    let mut model = TextModel::new(PieceTable::from_string("abc\ndef"));
    model.set_selections(vec![Selection::caret(3)]);

    let r1 = model.apply(&[TextEdit::new(3..3, "1")], EditKind::Typing);
    assert_eq!(r1.inserted, vec![3..4]);
    assert_eq!(
        r1.change,
        Some(TextChange {
            first_line: 0,
            old_last_line: 0,
            new_last_line: 0,
        })
    );

    let r2 = model.apply(&[TextEdit::new(4..4, "2")], EditKind::Typing);
    assert_eq!(r2.inserted, vec![4..5]);
    assert_eq!(model.table().string(), "abc12\ndef");
    assert_eq!(model.selections(), &[Selection::caret(5)]);

    let u1 = model.undo();
    assert!(u1.is_some());
    assert_eq!(
        model.table().string(),
        "abc\ndef",
        "typing coalesced into one undo step"
    );

    let redo1 = model.redo();
    assert!(redo1.is_some());
    assert_eq!(model.table().string(), "abc12\ndef");

    // Multi-cursor edit
    model.set_selections(vec![Selection::caret(0), Selection::caret(6)]);
    let edits: Vec<TextEdit> = model
        .selections()
        .iter()
        .map(|s| TextEdit::new(s.range(), "#"))
        .collect();
    let multi = model.apply(&edits, EditKind::Other);
    assert_eq!(multi.inserted, vec![0..1, 7..8]);
    assert_eq!(model.table().string(), "#abc12\n#def");
    assert_eq!(
        model.selections(),
        &[Selection::caret(1), Selection::caret(8)]
    );

    let undo_change = model.undo().expect("undo multi-cursor");
    assert_eq!(model.table().string(), "abc12\ndef");
    assert_eq!(undo_change.first_line, 0);
    assert_eq!(undo_change.old_last_line, 1);

    let id = model.state_id();
    model.apply(&[TextEdit::new(0..0, "x")], EditKind::Other);
    assert_ne!(model.state_id(), id);
    model.undo();
    assert_eq!(model.state_id(), id, "undo restores state identity");
}

#[test]
fn text_model_coalescing_edge_cases() {
    let mut model = TextModel::new(PieceTable::from_string("abcdef"));
    let gen0 = model.generation();
    let id0 = model.state_id();

    // No-op edits do not push undo or increment generation/state_id.
    let noop = model.apply(&[TextEdit::new(2..2, "")], EditKind::Typing);
    assert_eq!(noop.inserted, vec![2..2]);
    assert_eq!(noop.change, None);
    assert!(!model.can_undo());
    assert_eq!(model.generation(), gen0);
    assert_eq!(model.state_id(), id0);

    // Empty selections normalize to caret(0).
    model.set_selections(Vec::new());
    assert_eq!(model.selections(), &[Selection::caret(0)]);

    // DeleteBackward coalescing + breaking coalescing.
    model.set_selections(vec![Selection::caret(6)]);
    model.apply(&[TextEdit::new(5..6, "")], EditKind::DeleteBackward);
    model.apply(&[TextEdit::new(4..5, "")], EditKind::DeleteBackward);
    model.break_undo_coalescing();
    model.apply(&[TextEdit::new(3..4, "")], EditKind::DeleteBackward);
    assert_eq!(model.table().string(), "abc");

    model.undo();
    assert_eq!(model.table().string(), "abcd");
    model.undo();
    assert_eq!(model.table().string(), "abcdef");
    assert_eq!(model.state_id(), id0);

    // Moving selection breaks coalescing.
    model.set_selections(vec![Selection::caret(0)]);
    model.apply(&[TextEdit::new(0..0, "1")], EditKind::Typing);
    model.set_selections(vec![Selection::caret(2)]);
    model.apply(&[TextEdit::new(2..2, "2")], EditKind::Typing);
    assert_eq!(model.table().string(), "1a2bcdef");
    model.undo();
    assert_eq!(model.table().string(), "1abcdef");
    model.undo();
    assert_eq!(model.table().string(), "abcdef");

    // replace_all is a single undoable step.
    let change = model.replace_all(
        PieceTable::from_string("line1\nline2\nline3"),
        vec![Selection::caret(5)],
    );
    assert_eq!(change.line_delta(), 2);
    assert_eq!(model.table().string(), "line1\nline2\nline3");
    assert_eq!(model.selections(), &[Selection::caret(5)]);
    model.undo();
    assert_eq!(model.table().string(), "abcdef");
    assert_eq!(model.state_id(), id0);

    // reset clears history and allocates a fresh state_id.
    let reset_change = model.reset(PieceTable::from_string("fresh"));
    assert_eq!(reset_change.first_line, 0);
    assert!(!model.can_undo());
    assert!(!model.can_redo());
    assert_ne!(model.state_id(), id0);
}

#[test]
fn text_model_random_undo_redo_and_state_id() {
    let mut rng = SplitMix64::new(999);
    let mut model = TextModel::new(PieceTable::from_string("init\n日本語\n"));
    let tokens = ["a", "x", "\n", "あ", "😀", "\r\n", "漢字"];

    // Track the undo/redo timeline independently as `(text, selections, state_id)`.
    let mut undo_hist: Vec<(String, Vec<Selection>, u64)> = Vec::new();
    let mut redo_hist: Vec<(String, Vec<Selection>, u64)> = Vec::new();

    for step in 0..400 {
        let action = rng.next() % 10;
        if action < 5 {
            // Apply an edit (always non-coalescing or explicitly broken to test exact 1-to-1 stack).
            model.break_undo_coalescing();
            let cur_text = model.table().string();
            let cur_bytes = cur_text.as_bytes();
            let a = char_boundary(cur_bytes, (rng.next() as usize) % (cur_bytes.len() + 1));
            let b = char_boundary(
                cur_bytes,
                (a + (rng.next() as usize) % 10).min(cur_bytes.len()),
            );
            let ins = if rng.next().is_multiple_of(3) {
                ""
            } else {
                tokens[(rng.next() as usize) % tokens.len()]
            };
            if a == b && ins.is_empty() {
                continue;
            }
            undo_hist.push((cur_text, model.selections().to_vec(), model.state_id()));
            redo_hist.clear();

            let res = model.apply(&[TextEdit::new(a..b, ins)], EditKind::Other);
            assert!(res.change.is_some());
        } else if action < 8 {
            // Undo an arbitrary number of steps (1..=4).
            let count = 1 + (rng.next() as usize) % 4;
            for _ in 0..count {
                match undo_hist.pop() {
                    Some((exp_text, exp_sel, exp_id)) => {
                        redo_hist.push((
                            model.table().string(),
                            model.selections().to_vec(),
                            model.state_id(),
                        ));
                        let ch = model.undo();
                        assert!(ch.is_some(), "step {step}: undo expected");
                        assert_eq!(model.table().string(), exp_text, "step {step}: undo text");
                        assert_eq!(model.selections(), exp_sel.as_slice(), "step {step}: undo sel");
                        assert_eq!(model.state_id(), exp_id, "step {step}: undo state_id");
                    }
                    None => {
                        assert!(model.undo().is_none());
                    }
                }
            }
        } else {
            // Redo an arbitrary number of steps (1..=4).
            let count = 1 + (rng.next() as usize) % 4;
            for _ in 0..count {
                match redo_hist.pop() {
                    Some((exp_text, exp_sel, exp_id)) => {
                        undo_hist.push((
                            model.table().string(),
                            model.selections().to_vec(),
                            model.state_id(),
                        ));
                        let ch = model.redo();
                        assert!(ch.is_some(), "step {step}: redo expected");
                        assert_eq!(model.table().string(), exp_text, "step {step}: redo text");
                        assert_eq!(model.selections(), exp_sel.as_slice(), "step {step}: redo sel");
                        assert_eq!(model.state_id(), exp_id, "step {step}: redo state_id");
                    }
                    None => {
                        assert!(model.redo().is_none());
                    }
                }
            }
        }
    }

    // Drain entire undo stack back to initial state_id == 0.
    while let Some((exp_text, exp_sel, exp_id)) = undo_hist.pop() {
        assert!(model.undo().is_some());
        assert_eq!(model.table().string(), exp_text);
        assert_eq!(model.selections(), exp_sel.as_slice());
        assert_eq!(model.state_id(), exp_id);
    }
    assert!(!model.can_undo());
    assert_eq!(model.state_id(), 0);
    assert_eq!(model.table().string(), "init\n日本語\n");
}

#[test]
fn navigation_swift_port_and_edge_cases() {
    let t = PieceTable::from_string("hello world\nかな漢字カナ abc\n👨‍👩‍👧 e\u{301}");
    assert_eq!(TextNavigation::next_word(&t, 0), 6);
    assert_eq!(TextNavigation::previous_word(&t, 11), 6);

    let l1 = t.line_start(1);
    assert_eq!(TextNavigation::next_word(&t, l1), l1 + 6, "hiragana run");
    assert_eq!(
        TextNavigation::word_range(&t, l1 + 7),
        (l1 + 6)..(l1 + 12),
        "kanji run"
    );

    let l2 = t.line_start(2);
    let family = "👨‍👩‍👧".len();
    assert_eq!(
        TextNavigation::next_character(&t, l2),
        l2 + family,
        "grapheme cluster"
    );
    assert_eq!(
        TextNavigation::previous_character(&t, t.len()),
        t.len() - "e\u{301}".len()
    );

    // Every interior byte offset of the family emoji and combining accent snaps to cluster start.
    for off in l2..(l2 + family) {
        assert_eq!(snap_to_character(&t, off), l2, "snap inside family at {off}");
    }
    assert_eq!(snap_to_character(&t, l2 + family), l2 + family);
    let accent_start = t.len() - "e\u{301}".len();
    for off in accent_start..t.len() {
        assert_eq!(
            snap_to_character(&t, off),
            accent_start,
            "snap inside e+combining at {off}"
        );
    }
    assert_eq!(snap_to_character(&t, t.len()), t.len());

    // Line-boundary word navigation.
    assert_eq!(next_word(&t, 11), 12);
    assert_eq!(previous_word(&t, 12), 11);

    // Empty line word_range.
    let empty_mid = PieceTable::from_string("a\n\nb");
    assert_eq!(word_range(&empty_mid, 2), 2..2);

    // CharClass coverage.
    assert_eq!(CharClass::of_char('\n'), CharClass::Newline);
    assert_eq!(CharClass::of_char(' '), CharClass::Space);
    assert_eq!(CharClass::of_char('\t'), CharClass::Space);
    assert_eq!(CharClass::of_char('\u{3000}'), CharClass::Space);
    assert_eq!(CharClass::of_char('a'), CharClass::Word);
    assert_eq!(CharClass::of_char('_'), CharClass::Word);
    assert_eq!(CharClass::of_char('あ'), CharClass::Hiragana);
    assert_eq!(CharClass::of_char('ア'), CharClass::Katakana);
    assert_eq!(CharClass::of_char('ｱ'), CharClass::Katakana);
    assert_eq!(CharClass::of_char('漢'), CharClass::Kanji);
    assert_eq!(CharClass::of_char('々'), CharClass::Kanji);
    assert_eq!(CharClass::of_char('Ａ'), CharClass::FullwidthWord);
    assert_eq!(CharClass::of_char('！'), CharClass::Symbol);
    assert_eq!(CharClass::of_char('Ω'), CharClass::Word);

    // Character stepping round-trip across the entire text.
    let mut cur = 0;
    let mut stops = vec![0];
    while cur < t.len() {
        let nxt = next_character(&t, cur);
        assert!(nxt > cur);
        stops.push(nxt);
        cur = nxt;
    }
    let mut rev_stops = vec![t.len()];
    while cur > 0 {
        let prev = previous_character(&t, cur);
        assert!(prev < cur);
        rev_stops.push(prev);
        cur = prev;
    }
    rev_stops.reverse();
    assert_eq!(stops, rev_stops);
}

#[test]
fn text_snapshot_variants() {
    // Empty
    let empty = PieceTable::new();
    let s_empty = TextSnapshot::new(&empty).unwrap();
    assert!(s_empty.is_empty());
    assert_eq!(s_empty.as_bytes(), b"");

    // Single piece (Original ByteBuffer)
    let orig = PieceTable::from_string("hello world");
    let s_orig = TextSnapshot::new(&orig).unwrap();
    assert_eq!(s_orig.as_bytes(), b"hello world");
    assert_eq!(s_orig.bytes(6..11), b"world");

    // Single piece (AddChunk)
    let mut store = AddStore::new();
    let mut add_only = PieceTable::new();
    add_only.insert("typed ", 0, &mut store);
    let end = add_only.len();
    add_only.insert("text", end, &mut store);
    assert_eq!(add_only.piece_count(), 1);
    let s_add = TextSnapshot::new(&add_only).unwrap();
    assert_eq!(s_add.as_bytes(), b"typed text");

    // Multi-piece in-memory
    let mut edited = PieceTable::from_string("hello world");
    edited.insert("rust ", 6, &mut store);
    assert!(edited.piece_count() > 1);
    let s_mem = TextSnapshot::new(&edited).unwrap();
    assert_eq!(s_mem.as_bytes(), b"hello rust world");

    // Multi-piece > 32 MiB spills to private mmap temp file.
    let base_line = "0123456789abcdef0123456789abcdef\n"; // 33 bytes
    let big_bytes = base_line.repeat(1_050_000); // ~34.65 MiB
    let mut big_table = PieceTable::from_buffer(Arc::new(ByteBuffer::from_vec(big_bytes.into_bytes())));
    let mid = big_table.len() / 2;
    big_table.insert("MARKER", mid, &mut store);
    assert!(big_table.piece_count() > 1);
    let s_big = TextSnapshot::new(&big_table).unwrap();
    assert_eq!(s_big.len(), big_table.len());
    assert_eq!(s_big.bytes(mid..(mid + 6)), b"MARKER");
    assert_eq!(s_big.bytes(0..33), base_line.as_bytes());
}

fn concurrent_line(i: usize) -> String {
    format!("line-{i:05}-日本語-😀-padding-0123456789abcdefghijklmnopqrstuvwxyz\n")
}

#[test]
fn add_store_concurrent_snapshots_and_appends() {
    let mut store = AddStore::new();
    let mut table = PieceTable::new();
    let mut expected = Vec::new();

    // Send snapshots (PieceTable clones and zero-copy AddChunk TextSnapshots) to reader threads
    // while the main thread keeps appending: into the chunk the snapshots point at, across into
    // new chunks, and finally dropping the store while readers still hold their snapshots.
    let num_workers = 4;
    let mut senders = Vec::with_capacity(num_workers);
    let mut handles = Vec::with_capacity(num_workers);

    for _ in 0..num_workers {
        let (tx, rx) = mpsc::channel::<(PieceTable, TextSnapshot, usize)>();
        senders.push(tx);
        handles.push(thread::spawn(move || {
            for (snap_table, snap_bytes, lines) in rx {
                let exp: Vec<u8> = (0..lines).flat_map(|i| concurrent_line(i).into_bytes()).collect();
                assert_eq!(snap_table.len(), exp.len());
                assert_eq!(snap_table.bytes_in(0..snap_table.len()), exp);
                assert_eq!(snap_bytes.as_bytes(), exp.as_slice());
                assert_eq!(snap_table.line_feeds(), lines);
            }
        }));
    }

    // About 3.3 MiB in total, so several 1 MiB AddChunks are filled.
    let total_lines = 48_000usize;
    for i in 0..total_lines {
        let line = concurrent_line(i);
        let end = table.len();
        table.insert(&line, end, &mut store);
        expected.extend_from_slice(line.as_bytes());

        if i % 600 == 0 {
            let snap_table = table.clone();
            let snap_view = TextSnapshot::new(&table).unwrap();
            senders[(i / 600) % num_workers].send((snap_table, snap_view, i + 1)).unwrap();
        }
    }
    assert!(expected.len() > 3 << 20);
    drop(store);

    drop(senders);
    for h in handles {
        h.join().expect("reader thread panicked");
    }
    verify_table(&table, &expected, "post-concurrent");
}

#[test]
fn delete_splits_full_leaf_and_merges_small_leaves() {
    let mut store = AddStore::new();
    let mut t = PieceTable::from_string("0123456789");
    let mut expected = b"0123456789".to_vec();

    // Create exactly MAX_LEAF (128) pieces in a single leaf by inserting at offset 0 repeatedly
    // (each insertion at 0 is not a tail extension, so it adds 1 piece).
    for i in 0..127 {
        let s = format!("[{i:03}]");
        t.insert(&s, 0, &mut store);
        expected.splice(0..0, s.bytes());
    }
    assert_eq!(t.piece_count(), PieceTable::MAX_LEAF);
    assert_eq!(t.leaf_count(), 1);

    // Deleting 1 byte strictly inside the last piece ("0123456789") splits it into two pieces,
    // triggering a split of the full 128-piece leaf.
    let del_pos = t.len() - 5;
    t.delete(del_pos..(del_pos + 1));
    expected.drain(del_pos..(del_pos + 1));
    assert_eq!(t.piece_count(), PieceTable::MAX_LEAF + 1);
    assert_eq!(t.leaf_count(), 3); // 129 pieces split into [64, 64, 1] matching Swift splitIfNeeded
    verify_table(&t, &expected, "after splitting full leaf");

    // Deleting most of the table triggers leaf merging back to 1 leaf.
    let cut = t.len() - 10;
    t.delete(0..cut);
    expected.drain(0..cut);
    assert_eq!(t.leaf_count(), 1);
    verify_table(&t, &expected, "after merging small leaves");
}

#[test]
fn text_model_delete_forward_max_undo_and_custom_selections() {
    let mut model = TextModel::new(PieceTable::from_string("abcdef"));
    model.set_selections(vec![Selection::caret(1)]);

    // DeleteForward coalescing.
    model.apply(&[TextEdit::new(1..2, "")], EditKind::DeleteForward);
    model.apply(&[TextEdit::new(1..2, "")], EditKind::DeleteForward);
    assert_eq!(model.table().string(), "adef");
    model.undo();
    assert_eq!(model.table().string(), "abcdef");

    // Custom selections_after closure.
    let res = model.apply_with_selections(
        &[TextEdit::new(1..3, "XYZ")],
        EditKind::Other,
        |inserted| inserted.iter().cloned().map(Selection::from_range).collect(),
    );
    assert_eq!(res.inserted, vec![1..4]);
    assert_eq!(model.selections(), &[Selection::new(1, 4)]);
    assert_eq!(model.table().string(), "aXYZdef");

    // max_undo_levels caps history depth.
    model.set_max_undo_levels(2);
    model.apply(&[TextEdit::new(0..0, "1")], EditKind::Other);
    model.apply(&[TextEdit::new(0..0, "2")], EditKind::Other);
    model.apply(&[TextEdit::new(0..0, "3")], EditKind::Other);
    let mut undos = 0;
    while model.undo().is_some() {
        undos += 1;
    }
    assert_eq!(undos, 2);
}

#[test]
fn editing_types_are_send_and_sync() {
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}

    assert_send::<PieceTable>();
    assert_sync::<PieceTable>();
    assert_send::<TextSnapshot>();
    assert_sync::<TextSnapshot>();
    assert_send::<AddStore>();
    assert_sync::<AddStore>();
    assert_send::<TextModel>();
    assert_send::<Selection>();
    assert_sync::<Selection>();
    assert_send::<TextChange>();
    assert_sync::<TextChange>();
    assert_send::<TextEdit>();
    assert_sync::<TextEdit>();
    assert_send::<EditKind>();
    assert_sync::<EditKind>();
    assert_send::<CharClass>();
    assert_sync::<CharClass>();
}

#[test]
fn invalid_edit_batches_leave_the_model_unchanged() {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    let mut model = TextModel::new(PieceTable::from_string("abc😀def"));
    model.apply(&[TextEdit::new(0..0, "x")], EditKind::Other);
    let (text, generation, state, undo) = (model.table().string(), model.generation(), model.state_id(), model.can_undo());
    let bad: [&[TextEdit]; 4] = [
        // Overlapping ranges.
        &[TextEdit::new(1..6, "yyy"), TextEdit::new(4..9, "")],
        // Inside the emoji (bytes 4..8).
        &[TextEdit::new(5..5, "X")],
        &[TextEdit::new(2..3, "ok"), TextEdit::new(4..6, "")],
        // Out of bounds.
        &[TextEdit::new(3..99, "")],
    ];
    for edits in bad {
        assert!(catch_unwind(AssertUnwindSafe(|| model.apply(edits, EditKind::Other))).is_err(), "{edits:?}");
        assert_eq!(model.table().string(), text);
        assert_eq!((model.generation(), model.state_id(), model.can_undo()), (generation, state, undo));
    }
    // Adjacent ranges and an insertion at the end of a replaced range are fine.
    model.apply(&[TextEdit::new(1..2, "A"), TextEdit::new(2..2, "B"), TextEdit::new(2..4, "C")], EditKind::Other);
    assert_eq!(model.table().string(), "xABC😀def");
}

/// Batches large enough for the one-pass path, against a plain byte vector: many short edits on
/// neighboring lines, scattered ones, deletions across pieces, and ordinary edits in between.
#[test]
fn bulk_edits_match_reference() {
    let mut rng = SplitMix64::new(0xB01D);
    let texts = ["", "\t", "// ", "日本", "\n", "x\ny", "😀", "置き換え後の長めの文字列 with ASCII"];
    for round in 0..12 {
        let line = ["短い行 short\n", "a\n", "\n", "かなり長い行 lorem ipsum dolor sit amet consectetur\n"][round % 4];
        let mut expected = line.repeat(200 + 700 * (round % 5)).into_bytes();
        let mut model = TextModel::new(PieceTable::from_string(std::str::from_utf8(&expected).unwrap()));
        let mut states = vec![(model.state_id(), expected.clone())];
        for step in 0..14 {
            let count = if step % 4 == 3 { 1 + (rng.next() % 5) as usize } else { 32 + (rng.next() % 600) as usize };
            // Dense batches stay near one place; sparse ones spread over the whole text.
            let spread = if step % 3 == 0 { 40 } else { 2 * expected.len() / count + 1 };
            let mut at = char_boundary(&expected, (rng.next() as usize) % (expected.len() / 3 + 1));
            let mut edits = Vec::new();
            for _ in 0..count {
                let start = char_boundary(&expected, at + (rng.next() as usize) % spread);
                let end = if rng.next().is_multiple_of(3) { char_boundary(&expected, start + (rng.next() % 60) as usize) } else { start };
                edits.push(TextEdit::new(start..end, texts[(rng.next() as usize) % texts.len()]));
                at = end;
            }
            let mut next = Vec::new();
            let mut done = 0;
            for e in &edits {
                next.extend_from_slice(&expected[done..e.range.start]);
                next.extend_from_slice(e.text.as_bytes());
                done = e.range.end;
            }
            next.extend_from_slice(&expected[done..]);
            // The order in which edits are given must not matter for distinct positions.
            if edits.windows(2).all(|w| w[0].range.start < w[1].range.start) {
                edits.reverse();
            }
            let old_lines = ref_line_starts(&expected).len();
            let result = model.apply(&edits, EditKind::Other);
            expected = next;
            verify_table(model.table(), &expected, &format!("bulk round {round} step {step}"));
            if let Some(c) = result.change {
                assert_eq!(c.line_delta(), ref_line_starts(&expected).len() as isize - old_lines as isize);
                states.push((model.state_id(), expected.clone()));
            }
        }
        while let Some((id, text)) = states.pop() {
            assert_eq!(model.state_id(), id);
            verify_table(model.table(), &text, "undo of bulk edits");
            assert_eq!(model.undo().is_some(), !states.is_empty());
        }
    }
}

#[test]
fn bulk_edits_keep_tables_compact_and_typing_after_them() {
    let lines = 20_000;
    let mut model = TextModel::new(PieceTable::from_string(&"some text on a line\n".repeat(lines)));
    let edits: Vec<_> = (0..lines).map(|l| model.table().line_start(l)).map(|s| TextEdit::new(s..s, "\t")).collect();
    model.apply(&edits, EditKind::Other);
    assert!(model.table().piece_count() < 10, "{} pieces", model.table().piece_count());
    // Every edit inserted the same stored text; typing right after one of them must extend only that place.
    let mut few = TextModel::new(PieceTable::from_string(&format!("{}\n", "long line ".repeat(100)).repeat(40)));
    let edits: Vec<_> = (0..40).map(|l| few.table().line_start(l)).map(|s| TextEdit::new(s..s, "#")).collect();
    few.apply(&edits, EditKind::Other);
    let at = few.table().line_start(7) + 1;
    few.apply(&[TextEdit::new(at..at, "Z")], EditKind::Typing);
    for l in 0..40 {
        let head = few.table().bytes_in(few.table().line_start(l)..few.table().line_start(l) + 2);
        assert_eq!(head, if l == 7 { b"#Z" } else { b"#l" }, "line {l}");
    }
}
