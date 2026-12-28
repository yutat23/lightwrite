use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;

use lightwrite_core::{
    decode_utf8, unicode_tables, CellWalker, CellWidthTable, CharClass, CharWidth, EditKind,
    LayoutParams, LineLayout, Mark, MissingScalarCollector, PieceTable, RowIndex, RowPosition,
    TextChange, TextEdit, TextModel, CELLS_PER_HALF, MAX_ASCII_WIDTH, MAX_TAB_WIDTH,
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

    fn range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next() as usize) % upper
        }
    }
}

fn layout_default(s: &str, wrap: Option<usize>, tab: usize) -> LineLayout {
    LineLayout::new(
        s.as_bytes(),
        LayoutParams::new(tab, wrap, 1),
        CharWidth::cells,
    )
}

#[test]
fn proportional_widths_cache_ascii_and_keep_control_rules() {
    let mut widths = CellWidthTable::proportional(280);
    let sample = "iWWiiWWii \tあ\u{301}😀".as_bytes();
    let missing = vec!['i' as u32, 'W' as u32, 'あ' as u32, '😀' as u32];
    assert_eq!(widths.missing_scalars(sample), missing);
    let mut out = Vec::new();
    widths.collect_missing_with(sample, &mut HashSet::new(), &mut out);
    assert_eq!(out, missing);
    let revision = widths.revision();
    assert_eq!(widths.cells('W' as u32), 280);
    widths.register_advances(3.64, &[('i' as u32, 3.432), ('W' as u32, 10.842)]);
    assert_ne!(widths.revision(), revision);
    assert_eq!(widths.cells('i' as u32), 264);
    assert_eq!(widths.cells('W' as u32), 834);
    let measured = widths.revision();
    widths.register_cells(&[('あ' as u32, 1000), ('😀' as u32, 1024), (0x301, 99), (32, 99)]);
    assert_eq!(widths.revision(), measured);
    assert_eq!(widths.cells(32), 280);
    assert_eq!(widths.cells(0x301), 0);
    assert!(widths.missing_scalars(sample).is_empty());
    let copy = widths.clone();
    widths.clear_measured();
    assert_eq!(widths.missing_scalars(sample), missing);
    assert_eq!(copy.cells('あ' as u32), 1000);
    assert_eq!(copy.cells('😀' as u32), 1024);
}

#[test]
fn proportional_layout_round_trips_wrapping_tabs_and_selection() {
    let mut widths = CellWidthTable::proportional(280);
    widths.register_cells(&[('i' as u32, 264), ('W' as u32, 834), ('あ' as u32, 1000)]);
    let bytes = "WWWiiiWW\tiあ".as_bytes();
    let width = |v| widths.cells(v);
    let boundaries = [
        (0, 0), (1, 834), (2, 1668), (3, 2502), (4, 2766), (5, 3030),
        (6, 3294), (7, 4128), (8, 4962), (9, 5600), (10, 5864), (13, 6864),
    ];
    for wrap in [None, Some(900), Some(2200), Some(3300)] {
        let params = LayoutParams::new(4, wrap, 280).with_proportional(true);
        let layout = LineLayout::new(bytes, params, width);
        assert_eq!(layout.total_cells(), 6864);
        assert_eq!(LineLayout::count_rows(bytes, params, width), layout.row_count());
        assert_eq!(layout.byte_range_for_cells(bytes, params, width, 2502, 3294), (3..6, 2502, 3294));
        for (byte, expected) in boundaries {
            let (cell, row) = layout.cell_and_row(bytes, params, width, byte);
            assert_eq!(cell, expected);
            assert_eq!(layout.byte_at_row_cell(bytes, params, width, row, cell as f64), byte);
        }
    }
}

#[test]
fn proportional_row_index_remeasures_after_an_estimate() {
    let table = PieceTable::from("WWWW\niiii");
    let mut rows = RowIndex::new(table.line_count());
    let mut widths = CellWidthTable::proportional(280);
    let p = LayoutParams::new(4, Some(1120), 280).with_proportional(true);
    rows.measure_chunk_with_table(&table, p, &widths, 10, None);
    assert_eq!(rows.total_rows(), 2);
    widths.register_cells(&[('W' as u32, 834), ('i' as u32, 264)]);
    rows.measure_chunk_with_table(&table, p, &widths, 10, None);
    assert_eq!(rows.params(), Some(p));
    assert_eq!(rows.total_rows(), 5);
    assert_eq!(rows.position_of_row(4), RowPosition::new(1, 0));
    rows.measure_chunk_with_table(&table, p.with_proportional(false), &widths, 10, None);
    assert_eq!(rows.total_rows(), 2);
}

#[test]
#[cfg(target_pointer_width = "64")]
fn proportional_long_line_checkpoints_keep_large_positions() {
    let bytes = vec![b'W'; 300_000];
    let params = LayoutParams::new(4, None, 4096).with_proportional(true);
    let width = |_| 16_000;
    let layout = LineLayout::new(&bytes, params, width);
    assert!(layout.total_cells() > u32::MAX as usize);
    for i in [1023, 1024, 1025, 299_999, bytes.len()] {
        let cell = i * 16_000;
        assert_eq!(layout.cell_and_row(&bytes, params, width, i), (cell, 0));
        assert_eq!(layout.byte_at_row_cell(&bytes, params, width, 0, cell as f64), i);
    }
}

// --- Ported from Tests/LightWriteTests/FeatureTests.swift ---

#[test]
fn swift_line_layout_and_wrapping() {
    let l = layout_default("a\tbあc", None, 4);
    assert_eq!(l.total_cells(), 1 + 3 + 1 + 2 + 1);

    let w = layout_default("hello world foo bar", Some(12), 4);
    let row_bytes: Vec<usize> = w.rows().iter().map(|m| m.byte).collect();
    assert_eq!(row_bytes, vec![0, 12], "word wrap keeps words whole");

    let jp_str = "あ".repeat(10);
    let jp = layout_default(&jp_str, Some(8), 4);
    assert_eq!(jp.row_count(), 3);
    let jp_cells: Vec<usize> = jp.rows().iter().map(|m| m.cell).collect();
    assert_eq!(jp_cells, vec![0, 8, 16]);

    let bytes = "ab漢字cd".as_bytes();
    let walker = CellWalker::new(bytes, 4, 1, CharWidth::cells);
    let start = Mark::new(0, 0);
    assert_eq!(walker.cell_at_byte(5, start), 4);
    assert_eq!(
        walker.byte_nearest_cell(2.9, start, bytes.len()),
        2,
        "left half of wide char"
    );
    assert_eq!(
        walker.byte_nearest_cell(3.1, start, bytes.len()),
        5,
        "right half of wide char"
    );
    assert_eq!(walker.byte_nearest_cell(4.0, start, bytes.len()), 5);
    assert_eq!(
        walker.byte_nearest_cell(99.0, start, bytes.len()),
        bytes.len()
    );

    let mut long = String::new();
    for i in 0..2000 {
        long.push_str(&format!("word{i} "));
    }
    let ll = layout_default(&long, None, 4);
    assert!(ll.checkpoints().len() > 10, "long lines get checkpoints");
    let cp = ll.checkpoints()[5];
    let b2 = long.as_bytes();
    let walker2 = CellWalker::new(b2, 4, 1, CharWidth::cells);
    assert_eq!(
        walker2.cell_at_byte(cp.byte + 7, ll.mark_before_byte(cp.byte + 7)),
        cp.cell + 7
    );
}

// --- decode_utf8, CharWidth, unicode_tables ---

#[test]
fn decode_utf8_valid_and_invalid() {
    let s = "Aéあ😀";
    let b = s.as_bytes();
    assert_eq!(decode_utf8(b, 0), (0x41, 1));
    assert_eq!(decode_utf8(b, 1), (0x00E9, 2));
    assert_eq!(decode_utf8(b, 3), (0x3042, 3));
    assert_eq!(decode_utf8(b, 6), (0x1F600, 4));

    // Invalid lead bytes and truncated sequences decode as U+FFFD with len 1.
    assert_eq!(decode_utf8(&[0x80], 0), (0xFFFD, 1));
    assert_eq!(decode_utf8(&[0xC0, 0x80], 0), (0xFFFD, 1));
    assert_eq!(decode_utf8(&[0xC1, 0xBF], 0), (0xFFFD, 1));
    assert_eq!(decode_utf8(&[0xC2], 0), (0xFFFD, 1));
    assert_eq!(decode_utf8(&[0xE3, 0x81], 0), (0xFFFD, 1));
    assert_eq!(decode_utf8(&[0xF0, 0x9F, 0x98], 0), (0xFFFD, 1));
}

#[test]
fn char_width_and_unicode_tables() {
    // Tables must be strictly sorted and non-overlapping.
    for w in unicode_tables::MN_ME_RANGES.windows(2) {
        assert!(w[0].0 <= w[0].1);
        assert!(w[0].1 + 1 < w[1].0);
    }
    for w in unicode_tables::ALPHABETIC_RANGES.windows(2) {
        assert!(w[0].0 <= w[0].1);
        assert!(w[0].1 + 1 < w[1].0);
    }

    // ASCII & Latin-1
    assert_eq!(CharWidth::cells(b'a' as u32), 1);
    assert!(!CharWidth::is_zero_width(b'a' as u32));
    assert!(!CharWidth::is_wide(b'a' as u32));

    // Zero-width marks (Mn, Me, ZWJ, variation selectors, skin tones, Hangul vowels/finals)
    assert!(CharWidth::is_zero_width(0x0301)); // Combining acute accent (Mn)
    assert!(CharWidth::is_zero_width(0x20DD)); // Combining enclosing circle (Me)
    assert!(CharWidth::is_zero_width(0x20E3)); // Combining enclosing keycap (Me)
    assert!(CharWidth::is_zero_width(0x3099)); // Combining katakana-hiragana voiced mark (Mn)
    assert!(CharWidth::is_zero_width(0x200D)); // ZWJ
    assert!(CharWidth::is_zero_width(0xFE0F)); // Variation Selector-16
    assert!(CharWidth::is_zero_width(0x1F3FB)); // Emoji skin tone modifier
    assert!(CharWidth::is_zero_width(0x1160)); // Hangul Jungseong Filler
    assert_eq!(CharWidth::cells(0x0301), 0);
    assert_eq!(CharWidth::cells(0x3099), 0); // Zero-width takes precedence over wide range
    assert_eq!(CharWidth::cells(0x1F3FB), 0);

    // Surrogates and out-of-range scalars are not zero-width
    assert!(!CharWidth::is_zero_width(0xD800));
    assert!(!CharWidth::is_zero_width(0xDFFF));
    assert!(!CharWidth::is_zero_width(0x11_0000));

    // Wide characters
    assert_eq!(CharWidth::cells('あ' as u32), 2);
    assert_eq!(CharWidth::cells('漢' as u32), 2);
    assert_eq!(CharWidth::cells('😀' as u32), 2);
    assert_eq!(CharWidth::cells('𠮷' as u32), 2);
    assert_eq!(CharWidth::cells('　' as u32), 2); // U+3000 fullwidth space
    assert_eq!(CharWidth::cells('ｶ' as u32), 1); // halfwidth katakana

    // Swift `isAlphabetic` parity check in nav::CharClass (including Swift PUA entries)
    assert_eq!(CharClass::of(0x05D0), CharClass::Word); // Hebrew Alef
    assert_eq!(CharClass::of(0xF882), CharClass::Word); // Swift isAlphabetic PUA scalar
    assert_eq!(CharClass::of(0x2605), CharClass::Symbol); // Black Star
    assert_eq!(CharClass::of(0xD800), CharClass::Symbol); // Surrogate

    // Exhaustive 0..=0x10FFFF FNV-1a parity against Swift CharWidth.cells / isZeroWidth / isWide.
    let mut h_cells: u64 = 14_695_981_039_346_656_037;
    let mut h_zero: u64 = 14_695_981_039_346_656_037;
    let mut h_wide: u64 = 14_695_981_039_346_656_037;
    for v in 0u32..=0x10_FFFF {
        h_cells = (h_cells ^ CharWidth::cells(v) as u64).wrapping_mul(1_099_511_628_211);
        h_zero = (h_zero ^ u64::from(CharWidth::is_zero_width(v))).wrapping_mul(1_099_511_628_211);
        h_wide = (h_wide ^ u64::from(CharWidth::is_wide(v))).wrapping_mul(1_099_511_628_211);
    }
    assert_eq!(h_cells, 5_768_044_303_343_001_744);
    assert_eq!(h_zero, 11_996_738_524_721_613_487);
    assert_eq!(h_wide, 11_219_331_591_200_759_533);
}

#[test]
fn swift_reference_differential_cases() {
    // Complex line with tabs, Japanese, ZWJ family emoji, combining marks, and ascii_width = 1 / 6.
    let complex = "a\t\tb\t日本語\t👨‍👩‍👧‍👦\te\u{0301}\u{0308}か\u{3099}".as_bytes();
    let p1 = LayoutParams::new(4, Some(14), 1);
    let l1 = LineLayout::new(complex, p1, CharWidth::cells);
    assert_eq!(l1.total_cells(), 27);
    assert_eq!(l1.rows(), &[Mark::new(0, 0), Mark::new(8, 14)]);

    let p6 = LayoutParams::new(4, Some(84), 6);
    let l6 = LineLayout::new(complex, p6, |v| CharWidth::cells(v) * 6);
    assert_eq!(l6.total_cells(), 162);
    assert_eq!(l6.rows(), &[Mark::new(0, 0), Mark::new(8, 84)]);

    // Invalid UTF-8 bytes match Swift decodeUTF8 + layout.
    let invalid: &[u8] = &[0x41, 0x80, 0xC0, 0xC2, 0xE3, 0x81, 0xF0, 0x9F, 0x98, 0x42];
    let li = LineLayout::new(invalid, LayoutParams::new(4, Some(8), 1), CharWidth::cells);
    assert_eq!(li.total_cells(), 7);
    assert_eq!(li.rows(), &[Mark::new(0, 0)]);

    // Long line checkpoints and wrap positions match Swift bit-for-bit.
    let long = "word123 あいう、。👨‍👩‍👧\t".repeat(180);
    let lb = long.as_bytes();
    let l_nowrap = LineLayout::new(lb, LayoutParams::new(4, None, 1), CharWidth::cells);
    assert_eq!(l_nowrap.total_cells(), 4320);
    assert_eq!(
        l_nowrap.checkpoints(),
        &[
            Mark::new(0, 0),
            Mark::new(1025, 590),
            Mark::new(2050, 1172),
            Mark::new(3074, 1760),
            Mark::new(4101, 2348),
            Mark::new(5125, 2929),
            Mark::new(6149, 3518),
            Mark::new(7174, 4100),
        ]
    );

    let l_wrap = LineLayout::new(lb, LayoutParams::new(4, Some(20), 1), CharWidth::cells);
    assert_eq!(l_wrap.total_cells(), 4320);
    assert_eq!(
        &l_wrap.rows()[..7],
        &[
            Mark::new(0, 0),
            Mark::new(41, 20),
            Mark::new(65, 42),
            Mark::new(104, 64),
            Mark::new(140, 84),
            Mark::new(176, 104),
            Mark::new(210, 120),
        ]
    );
    assert_eq!(l_wrap.checkpoints(), l_nowrap.checkpoints());
}

// --- Wrapping, Kinsoku, ZWJ, Params ---

#[test]
fn kinsoku_hanging_punctuation_and_word_wrap() {
    // 4 wide chars = 8 cells; adding '。' (2 cells) reaches 10 <= wrap(8) + 2*1, so it hangs.
    let hang_ok = layout_default("ああああ。", Some(8), 4);
    assert_eq!(hang_ok.row_count(), 1);
    assert_eq!(hang_ok.total_cells(), 10);

    // A second '。' reaches 12 > 8 + 2, so it wraps to the next row.
    let hang_overflow = layout_default("ああああ。。", Some(8), 4);
    assert_eq!(hang_overflow.row_count(), 2);
    assert_eq!(hang_overflow.rows()[1].byte, "ああああ。".len());
    assert_eq!(hang_overflow.rows()[1].cell, 10);

    // ASCII comma/period also hang when within wrap + 2*unit.
    let ascii_hang = layout_default("12345678.", Some(8), 4);
    assert_eq!(ascii_hang.row_count(), 1);

    // Single word longer than wrap width must break mid-word.
    let long_word = layout_default("abcdefghijkl", Some(8), 4);
    assert_eq!(long_word.row_count(), 2);
    assert_eq!(long_word.rows()[1], Mark::new(8, 8));

    // LayoutParams clamps tab_width >= 1, ascii_width >= 1, wrap_columns >= 8.
    let p = LayoutParams::new(0, Some(3), 0);
    assert_eq!(p.tab_width, 1);
    assert_eq!(p.ascii_width, 1);
    assert_eq!(p.wrap_columns, Some(8));
}

#[test]
fn zwj_and_combining_cluster_navigation() {
    // Family emoji: man + ZWJ + woman + ZWJ + girl -> only the first emoji contributes width 2.
    let family = "👨‍👩‍👧";
    let l = layout_default(family, None, 4);
    assert_eq!(l.total_cells(), 2);

    // Clicking inside the cluster snaps to start or end of the entire cluster.
    let w = CellWalker::new(family.as_bytes(), 4, 1, CharWidth::cells);
    assert_eq!(w.byte_nearest_cell(0.5, Mark::new(0, 0), family.len()), 0);
    assert_eq!(
        w.byte_nearest_cell(1.5, Mark::new(0, 0), family.len()),
        family.len()
    );

    // Combining acute mark stays attached to 'e'.
    let combined = "ae\u{0301}b";
    let w2 = CellWalker::new(combined.as_bytes(), 4, 1, CharWidth::cells);
    assert_eq!(w2.cell_at_byte(combined.len(), Mark::new(0, 0)), 3);
    assert_eq!(w2.byte_nearest_cell(1.2, Mark::new(0, 0), combined.len()), 1);
    assert_eq!(
        w2.byte_nearest_cell(1.8, Mark::new(0, 0), combined.len()),
        1 + "e\u{0301}".len()
    );
}

#[test]
fn geometry_helpers_match_swift_behavior() {
    // Wrapped line: row 0 = "hello " (0..6), row 1 = "world" (6..11) with wrap = 8.
    let s = "hello world";
    let b = s.as_bytes();
    let params = LayoutParams::new(4, Some(8), 1);
    let l = LineLayout::new(b, params, CharWidth::cells);
    assert_eq!(l.row_count(), 2);
    assert_eq!(l.row_range(0), 0..6);
    assert_eq!(l.row_range(1), 6..11);

    assert_eq!(l.cell_and_row(b, params, CharWidth::cells, 0), (0, 0));
    assert_eq!(l.cell_and_row(b, params, CharWidth::cells, 5), (5, 0));
    assert_eq!(l.cell_and_row(b, params, CharWidth::cells, 6), (6, 1));
    assert_eq!(l.cell_and_row(b, params, CharWidth::cells, 11), (11, 1));

    // Clicking past the right edge of a non-last wrapped row stays before the row-end offset.
    assert_eq!(
        l.byte_at_row_cell(b, params, CharWidth::cells, 0, 100.0),
        5
    );
    // On the last row, clicking past the end reaches byte_length.
    assert_eq!(
        l.byte_at_row_cell(b, params, CharWidth::cells, 1, 100.0),
        11
    );

    // byte_range_for_cells includes partially covered wide characters.
    let jp = "ab漢字cd";
    let jb = jp.as_bytes();
    let jp_params = LayoutParams::default();
    let jl = LineLayout::new(jb, jp_params, CharWidth::cells);
    // 'a'=0, 'b'=1, '漢'=2..4, '字'=4..6, 'c'=6, 'd'=7
    let (range, sc, ec) = jl.byte_range_for_cells(jb, jp_params, CharWidth::cells, 3, 5);
    assert_eq!(range, 2..8); // covers both '漢' (bytes 2..5) and '字' (bytes 5..8)
    assert_eq!((sc, ec), (2, 6));
}

// --- CellWidthTable batch API ---

#[test]
fn cell_width_table_full_width_grid_and_batch_api() {
    // 1. full_width_grid = true
    let mut grid = CellWidthTable::new(true);
    assert!(grid.full_width_grid());
    assert_eq!(grid.cells(b'A' as u32), CELLS_PER_HALF);
    assert_eq!(grid.cells(0x7F), CELLS_PER_HALF);
    assert_eq!(grid.cells(0x9F), CELLS_PER_HALF);
    assert_eq!(grid.cells('あ' as u32), CELLS_PER_HALF * 2);
    assert_eq!(grid.cells(0x0301), 0);
    assert_eq!(grid.cells(0x3099), 0); // zero-width beats wide
    assert_eq!(grid.cells(0x1F3FB), 0); // skin tone beats wide
    assert!(grid.is_known('あ' as u32));
    assert!(grid.is_known(0x0301));
    assert!(!grid.is_known('é' as u32));
    assert!(!grid.is_known('★' as u32));

    // Core rules cannot be overwritten by register().
    grid.register('あ' as u32, 7);
    assert_eq!(grid.cells('あ' as u32), CELLS_PER_HALF * 2);
    grid.register(0x0301, 6);
    assert_eq!(grid.cells(0x0301), 0);

    // Batch collect_missing skips ASCII, wide, and zero-width; deduplicates repeats.
    let mut missing = Vec::new();
    grid.collect_missing("hello あいう éé★ α★\u{0301}".as_bytes(), &mut missing);
    assert_eq!(missing, vec!['é' as u32, '★' as u32, 'α' as u32]);

    // Subsequent collect_missing into the same vec avoids cross-call duplicates.
    grid.collect_missing("★ β é".as_bytes(), &mut missing);
    assert_eq!(
        missing,
        vec!['é' as u32, '★' as u32, 'α' as u32, 'β' as u32]
    );

    // Register advances: half_width = 10.0; > 14.0 snaps to 12, <= 14.0 snaps to 6.
    grid.register_advances(
        10.0,
        &[
            ('é' as u32, 10.0),
            ('★' as u32, 15.0),
            ('α' as u32, 14.0),
            ('β' as u32, 14.1),
        ],
    );
    assert_eq!(grid.known_cells('é' as u32), Some(6));
    assert_eq!(grid.known_cells('★' as u32), Some(12));
    assert_eq!(grid.known_cells('α' as u32), Some(6));
    assert_eq!(grid.known_cells('β' as u32), Some(12));
    assert!(grid.missing_scalars("hello あいう é★αβ".as_bytes()).is_empty());

    // 2. full_width_grid = false (natural advance rounded to 1/6 half-width, clamped 3..=12)
    let mut natural = CellWidthTable::new(false);
    assert!(!natural.is_known('あ' as u32));
    let m2 = natural.missing_scalars("abc あ漢\u{3099}".as_bytes());
    assert_eq!(m2, vec!['あ' as u32, '漢' as u32]);

    // half_width = 6.0 -> 1 cell = 1.0 pt.
    assert_eq!(natural.cells_for_advance(1.0, 6.0), 3); // clamped to half/2
    assert_eq!(natural.cells_for_advance(10.6, 6.0), 11);
    assert_eq!(natural.cells_for_advance(20.0, 6.0), 12); // clamped to 2*half
    natural.register_advances(6.0, &[('あ' as u32, 11.2), ('漢' as u32, 10.4)]);
    assert_eq!(natural.cells('あ' as u32), 11);
    assert_eq!(natural.cells('漢' as u32), 10);

    // Clearing restores unmeasured state while keeping core rules.
    natural.clear_measured();
    assert!(!natural.is_known('あ' as u32));
    assert_eq!(natural.known_cells(0x3099), Some(0));
}

// --- Randomized line layout & byte <-> cell round-trip ---

#[test]
fn random_lines_layout_and_byte_cell_consistency() {
    let atoms = [
        "a",
        "hello",
        "word123",
        " ",
        "\t",
        "あ",
        "漢字",
        "、",
        "。",
        ",",
        ".",
        "é",
        "e\u{0301}",
        "e\u{0301}\u{0308}",
        "か\u{3099}",
        "😀",
        "👍🏽",
        "👨‍👩‍👧",
        "👩‍💻",
        "\u{200B}",
        "\u{FE0F}",
        "　",
        "ｶﾅ",
        "★",
    ];

    let mut rng = SplitMix64::new(0x5EED_CAFE_1234);

    let mut width_table = CellWidthTable::new(false);
    width_table.register_cells(&[
        ('あ' as u32, 11),
        ('漢' as u32, 12),
        ('字' as u32, 12),
        ('、' as u32, 11),
        ('。' as u32, 11),
        ('é' as u32, 6),
        ('か' as u32, 11),
        ('😀' as u32, 12),
        ('👍' as u32, 12),
        ('👨' as u32, 12),
        ('👩' as u32, 12),
        ('　' as u32, 11),
        ('ｶ' as u32, 6),
        ('ﾅ' as u32, 6),
        ('★' as u32, 9),
    ]);

    for case in 0..80 {
        let len_atoms = if case % 10 == 0 {
            // Long lines that produce multiple checkpoints.
            400 + rng.range(300)
        } else {
            rng.range(80)
        };
        let mut s = String::new();
        for _ in 0..len_atoms {
            s.push_str(atoms[rng.range(atoms.len())]);
        }
        let bytes = s.as_bytes();
        let use_table = case % 2 == 1;
        let tab_width = [1, 2, 4, 8][rng.range(4)];
        let ascii_width = if use_table { CELLS_PER_HALF } else { 1 };
        let wrap_columns = if case % 4 == 0 {
            None
        } else {
            let base = 8 + rng.range(30);
            Some(base * ascii_width)
        };
        let params = LayoutParams::new(tab_width, wrap_columns, ascii_width);

        if use_table {
            verify_line_layout(bytes, params, |v| width_table.cells(v));
        } else {
            verify_line_layout(bytes, params, CharWidth::cells);
        }
    }
}

fn verify_line_layout<F: Fn(u32) -> usize + Copy>(bytes: &[u8], params: LayoutParams, width: F) {
    let layout = LineLayout::new(bytes, params, width);
    let walker = CellWalker::with_params(bytes, params, width);

    // count_rows must match LineLayout::new exactly.
    assert_eq!(LineLayout::count_rows(bytes, params, width), layout.row_count());
    assert_eq!(layout.byte_length(), bytes.len());
    assert_eq!(layout.rows()[0], Mark::new(0, 0));
    assert_eq!(layout.checkpoints()[0], Mark::new(0, 0));

    // Verify all rows are strictly increasing byte offsets on UTF-8 boundaries and match cell scan.
    for r in 0..layout.row_count() {
        let m = layout.rows()[r];
        if r > 0 {
            assert!(m.byte > layout.rows()[r - 1].byte);
            assert!(m.cell >= layout.rows()[r - 1].cell);
        }
        if m.byte < bytes.len() {
            assert_ne!(bytes[m.byte] & 0xC0, 0x80, "row start on continuation byte");
        }
        assert_eq!(walker.cell_at_byte(m.byte, Mark::new(0, 0)), m.cell);
        let rr = layout.row_range(r);
        assert_eq!(rr.start, m.byte);
        if r + 1 < layout.row_count() {
            assert_eq!(rr.end, layout.rows()[r + 1].byte);
        } else {
            assert_eq!(rr.end, bytes.len());
        }
    }

    // Verify every checkpoint matches full scan from 0.
    for (idx, &cp) in layout.checkpoints().iter().enumerate() {
        if idx > 0 {
            assert!(cp.byte > layout.checkpoints()[idx - 1].byte);
            assert!(cp.cell >= layout.checkpoints()[idx - 1].cell);
        }
        assert_eq!(walker.cell_at_byte(cp.byte, Mark::new(0, 0)), cp.cell);
    }

    // Walk clusters from 0 and verify byte <-> cell round-trips and mark acceleration.
    let mut i = 0usize;
    let mut cell = 0usize;
    let mut checked = 0usize;
    let stride = (bytes.len() / 120).max(1);

    while i < bytes.len() {
        let step = walker.step(i, cell);
        let mut cluster_len = step.len;
        while i + cluster_len < bytes.len() {
            let next = walker.step(i + cluster_len, cell + step.width);
            if next.width != 0 || next.scalar == 9 {
                break;
            }
            cluster_len += next.len;
        }

        if checked.is_multiple_of(stride) {
            // mark_before_byte acceleration matches scan from 0.
            let m_byte = layout.mark_before_byte(i);
            assert!(m_byte.byte <= i);
            assert_eq!(walker.cell_at_byte(i, m_byte), cell);

            // row_for_byte places i inside row_range.
            let row = layout.row_for_byte(i);
            let rr = layout.row_range(row);
            assert!(rr.contains(&i));

            // Round-trip byte -> cell -> byte for non-zero-width clusters.
            if step.width > 0 {
                let left_target = cell as f64 + (step.width as f64) * 0.25;
                let right_target = cell as f64 + (step.width as f64) * 0.75;
                let m_cell = layout.mark_before_cell(cell);
                assert!(m_cell.cell <= cell);
                assert_eq!(
                    walker.byte_nearest_cell(left_target, m_cell, bytes.len()),
                    i
                );
                assert_eq!(
                    walker.byte_nearest_cell(right_target, m_cell, bytes.len()),
                    i + cluster_len
                );
                assert_eq!(
                    walker.byte_at_or_after_cell(cell, m_cell, bytes.len()),
                    walker.byte_at_or_after_cell(cell, Mark::new(0, 0), bytes.len())
                );
            }
        }

        cell += step.width;
        i += cluster_len;
        checked += 1;
    }

    assert_eq!(layout.total_cells(), cell);
    assert_eq!(
        walker.cell_at_byte(bytes.len(), layout.mark_before_byte(bytes.len())),
        cell
    );
}

// --- RowIndex unit, progressive measure, TextModel integration, and fuzz tests ---

#[test]
fn row_index_basics_and_clamping() {
    let empty = RowIndex::new(0);
    assert_eq!(empty.line_count(), 0);
    assert_eq!(empty.total_rows(), 0);
    assert_eq!(empty.row_count(0), 0);
    assert_eq!(empty.first_row(0), 0);
    assert_eq!(empty.position_of_row(0), RowPosition::new(0, 0));

    let mut idx = RowIndex::new(5);
    assert_eq!(idx.total_rows(), 5);
    idx.set_row_count(0, 2);
    idx.set_row_count(2, 3);
    idx.set_row_count(4, 2);
    // Counts: [2, 1, 3, 1, 2], total = 9
    assert_eq!(idx.total_rows(), 9);
    assert_eq!(idx.first_row(0), 0);
    assert_eq!(idx.first_row(1), 2);
    assert_eq!(idx.first_row(2), 3);
    assert_eq!(idx.first_row(3), 6);
    assert_eq!(idx.first_row(4), 7);
    assert_eq!(idx.first_row(5), 9);
    assert_eq!(idx.first_row(99), 9);

    let expected = [
        (0, 0),
        (0, 1),
        (1, 0),
        (2, 0),
        (2, 1),
        (2, 2),
        (3, 0),
        (4, 0),
        (4, 1),
        (4, 1), // clamped
        (4, 1), // clamped
    ];
    for (r, &(l, sub)) in expected.iter().enumerate() {
        assert_eq!(idx.position_of_row(r), RowPosition::new(l, sub), "row {r}");
    }

    // Setting row count to 0 clamps to 1; out-of-bounds line is ignored.
    idx.set_row_count(2, 0);
    assert_eq!(idx.row_count(2), 1);
    assert_eq!(idx.total_rows(), 7);
    idx.set_row_count(99, 5);
    assert_eq!(idx.total_rows(), 7);
}

#[test]
fn row_index_progressive_measurement_across_pieces() {
    // Build a fragmented PieceTable where lines cross piece boundaries.
    let mut model = TextModel::new(PieceTable::from_string("short\n"));
    let long_a = "ああああああああああ"; // 20 cells -> 3 rows at wrap 8
    let long_b = "hello world foo bar baz"; // wraps into 3 rows at wrap 10
    model.apply(
        &[TextEdit::new(
            model.table().len()..model.table().len(),
            format!("{long_a}\n{long_b}\n\nend"),
        )],
        EditKind::Other,
    );
    // Split mid-line to ensure pieces cross lines.
    let mid = model.table().line_start(1) + 6;
    model.apply(&[TextEdit::new(mid..mid, "漢字")], EditKind::Other);

    let params = LayoutParams::new(4, Some(8), 1);
    let table = model.table();
    let expected: Vec<usize> = (0..table.line_count())
        .map(|l| LineLayout::count_rows(&table.line_bytes(l), params, CharWidth::cells))
        .collect();

    // Measure 1 line at a time, then verify full match.
    let mut idx = RowIndex::new(table.line_count());
    let mut steps = 0;
    while !idx.is_fully_measured() {
        let m = idx.measure_chunk(table, params, CharWidth::cells, 1, None);
        assert!(m > 0);
        steps += 1;
        assert!(steps <= table.line_count() + 1);
    }
    assert_eq!(idx.measured_up_to(), table.line_count());
    verify_row_index(&idx, &expected, "progressive 1-by-1");

    // Also test time-budgeted measure_chunk.
    let mut idx2 = RowIndex::new(table.line_count());
    idx2.measure_chunk(
        table,
        params,
        CharWidth::cells,
        usize::MAX,
        Some(Duration::from_secs(5)),
    );
    assert!(idx2.is_fully_measured());
    verify_row_index(&idx2, &expected, "budgeted");
}

#[test]
fn row_index_tracks_text_model_edits() {
    let mut rng = SplitMix64::new(0x1234_5678_9ABC);
    let parts = [
        "a",
        "hello world ",
        "日本語テキスト",
        "\n",
        "\n\n",
        "1234567890",
        "。",
        "😀",
    ];
    let params = LayoutParams::new(4, Some(10), 1);

    let mut model = TextModel::new(PieceTable::from_string("initial line\nsecond line"));
    let mut idx = RowIndex::new(model.table().line_count());
    idx.measure_all(model.table(), params, CharWidth::cells);

    for step in 0..300 {
        let len = model.table().len();
        let mut a = rng.range(len + 1);
        while a < len && model.table().byte_at(a) & 0xC0 == 0x80 {
            a += 1;
        }
        let mut b = (a + rng.range(24)).min(len);
        while b < len && model.table().byte_at(b) & 0xC0 == 0x80 {
            b += 1;
        }
        let mut insert = String::new();
        if rng.range(3) != 0 {
            for _ in 0..(1 + rng.range(4)) {
                insert.push_str(parts[rng.range(parts.len())]);
            }
        }
        let res = model.apply(&[TextEdit::new(a..b, insert)], EditKind::Other);
        if let Some(ch) = res.change {
            idx.apply_change(ch, model.table(), params, CharWidth::cells);
        }

        if step % 25 == 0 || step == 299 {
            let table = model.table();
            let expected: Vec<usize> = (0..table.line_count())
                .map(|l| LineLayout::count_rows(&table.line_bytes(l), params, CharWidth::cells))
                .collect();
            verify_row_index(&idx, &expected, &format!("model edit step {step}"));
        }
    }
}

#[test]
fn row_index_random_edits_vs_naive_reference() {
    let mut rng = SplitMix64::new(0xDEAD_BEEF_F00D);
    let mut ref_counts: Vec<usize> = vec![1; 20];
    let mut idx = RowIndex::new(20);

    for step in 0..2000 {
        let n = ref_counts.len();
        match rng.range(6) {
            0 | 1 if n > 0 => {
                // Single-line row count change.
                let line = rng.range(n);
                let count = 1 + rng.range(8);
                ref_counts[line] = count;
                idx.set_row_count(line, count);
            }
            2 => {
                // Insert 1..=6 lines at arbitrary position.
                let at = rng.range(n + 1);
                let k = 1 + rng.range(6);
                let added: Vec<usize> = (0..k).map(|_| 1 + rng.range(6)).collect();
                ref_counts.splice(at..at, added.iter().copied());
                idx.insert_lines(at, &added);
            }
            3 if n > 1 => {
                // Delete a subrange (keeping at least 1 line most of the time).
                let start = rng.range(n);
                let del = 1 + rng.range((n - start).min(6));
                let end = start + del;
                ref_counts.drain(start..end);
                idx.remove_lines(start..end);
            }
            4 if n > 0 => {
                // Replace subrange via TextChange with explicit counts.
                let first = rng.range(n);
                let old_last = (first + rng.range(5)).min(n - 1);
                let new_k = 1 + rng.range(6);
                let fresh: Vec<usize> = (0..new_k).map(|_| 1 + rng.range(7)).collect();
                let new_line_count = n - (old_last - first + 1) + new_k;
                let ch = TextChange {
                    first_line: first,
                    old_last_line: old_last,
                    new_last_line: first + new_k - 1,
                };
                ref_counts.splice(first..=old_last, fresh.iter().copied());
                idx.apply_change_with_counts(ch, new_line_count, Some(&fresh));
            }
            _ if n > 0 => {
                // Replace subrange via TextChange with deferred (None -> 1 row each).
                let first = rng.range(n);
                let old_last = (first + rng.range(4)).min(n - 1);
                let new_k = 1 + rng.range(5);
                let new_line_count = n - (old_last - first + 1) + new_k;
                let ch = TextChange {
                    first_line: first,
                    old_last_line: old_last,
                    new_last_line: first + new_k - 1,
                };
                ref_counts.splice(first..=old_last, std::iter::repeat_n(1, new_k));
                idx.apply_change_with_counts(ch, new_line_count, None);
            }
            _ => {
                // Refill when empty.
                let k = 1 + rng.range(10);
                ref_counts = vec![1; k];
                idx.reset(k);
            }
        }

        // Prevent runaway size while testing both tiny and medium sizes.
        if ref_counts.len() > 250 {
            let cut = ref_counts.len() - 100;
            ref_counts.drain(0..cut);
            idx.remove_lines(0..cut);
        }

        if step % 20 == 0 || step == 1999 {
            verify_row_index(&idx, &ref_counts, &format!("fuzz step {step}"));
        }
    }
}

fn verify_row_index(idx: &RowIndex, ref_counts: &[usize], ctx: &str) {
    let n = ref_counts.len();
    assert_eq!(idx.line_count(), n, "line_count ({ctx})");
    let total: usize = ref_counts.iter().sum();
    assert_eq!(idx.total_rows(), total, "total_rows ({ctx})");

    let mut prefix = 0usize;
    for (line, &count) in ref_counts.iter().enumerate() {
        assert_eq!(idx.row_count(line), count, "row_count({line}) ({ctx})");
        assert_eq!(idx.first_row(line), prefix, "first_row({line}) ({ctx})");
        for sub in 0..count {
            assert_eq!(
                idx.position_of_row(prefix + sub),
                RowPosition::new(line, sub),
                "position_of_row({}) ({ctx})",
                prefix + sub
            );
        }
        prefix += count;
    }
    assert_eq!(idx.first_row(n), total, "first_row(n) ({ctx})");
    if n > 0 {
        let last_pos = RowPosition::new(n - 1, ref_counts[n - 1] - 1);
        assert_eq!(idx.position_of_row(total), last_pos, "clamped total ({ctx})");
        assert_eq!(
            idx.position_of_row(total + 50),
            last_pos,
            "clamped total+50 ({ctx})"
        );
    }
}

// --- Review fix tests: config/revision invalidation, overflow safety, panic safety, rules, batch collector ---

#[test]
fn row_index_invalidates_on_params_and_width_table_changes() {
    // 1. Wrapping -> no wrap -> wrapping -> wider wrap -> tab width change.
    let table = PieceTable::from_string("123456789\n\t12345");
    let mut idx = RowIndex::new(table.line_count());

    let wrap8 = LayoutParams::new(4, Some(8), 1);
    idx.measure_all(&table, wrap8, CharWidth::cells);
    assert!(idx.is_fully_measured());
    assert_eq!(idx.row_count(0), 2);
    assert_eq!(idx.row_count(1), 2); // "\t"(4) + "12345"(5) = 9 > 8
    assert_eq!(idx.total_rows(), 4);

    // Switching directly to no-wrap via measure_chunk must invalidate stale counts.
    let no_wrap = LayoutParams::new(4, None, 1);
    let measured = idx.measure_chunk(&table, no_wrap, CharWidth::cells, 100, None);
    assert_eq!(measured, 2);
    assert_eq!(idx.row_count(0), 1);
    assert_eq!(idx.row_count(1), 1);
    assert_eq!(idx.total_rows(), 2);

    // Switching back to wrap 8 with tab_width = 2 changes line 1 from 2 rows to 1 row.
    let wrap8_tab2 = LayoutParams::new(2, Some(8), 1);
    let measured = idx.measure_chunk(&table, wrap8_tab2, CharWidth::cells, 100, None);
    assert_eq!(measured, 2);
    assert_eq!(idx.row_count(0), 2);
    assert_eq!(idx.row_count(1), 1); // "\t"(2) + "12345"(5) = 7 <= 8
    assert_eq!(idx.total_rows(), 3);

    // Switching to wrap 16 makes every line fit on 1 row.
    let wrap16 = LayoutParams::new(4, Some(16), 1);
    idx.measure_all(&table, wrap16, CharWidth::cells);
    assert_eq!(idx.row_count(0), 1);
    assert_eq!(idx.row_count(1), 1);
    assert_eq!(idx.total_rows(), 2);

    // 2. CellWidthTable revision invalidation when font widths are registered later.
    let star_table = PieceTable::from_string("★★★★★★★★");
    let mut widths = CellWidthTable::new(true);
    let p_grid = LayoutParams::new(4, Some(8 * CELLS_PER_HALF), CELLS_PER_HALF);
    let mut ridx = RowIndex::new(star_table.line_count());

    // Initially '★' is unmeasured (falls back to 6 cells -> 8 * 6 = 48 <= 48 -> 1 row).
    ridx.measure_all_with_table(&star_table, p_grid, &widths);
    assert_eq!(ridx.row_count(0), 1);
    assert_eq!(ridx.width_revision(), Some(widths.revision()));
    assert!(!ridx.configure_with_table(p_grid, &widths));

    // Registering '★' as full-width (12 cells -> 8 * 12 = 96 -> 2 rows) bumps revision.
    let rev_before = widths.revision();
    widths.register_advances(10.0, &[('★' as u32, 16.0)]);
    assert_ne!(widths.revision(), rev_before);

    let remeasured = ridx.measure_chunk_with_table(&star_table, p_grid, &widths, 100, None);
    assert_eq!(remeasured, 1);
    assert_eq!(ridx.row_count(0), 2);
    assert_eq!(ridx.total_rows(), 2);

    // Replacing with a new CellWidthTable instance also invalidates via configure_with_table.
    let widths2 = CellWidthTable::new(true);
    assert!(ridx.configure_with_table(p_grid, &widths2));
    assert_eq!(ridx.total_rows(), 1);
    assert!(!ridx.is_fully_measured());

    // Configuring no-wrap resets rows immediately and marks fully measured.
    let p_nowrap = LayoutParams::new(4, None, CELLS_PER_HALF);
    ridx.measure_all_with_table(&star_table, p_grid, &widths);
    assert_eq!(ridx.row_count(0), 2);
    assert!(ridx.configure_with_table(p_nowrap, &widths));
    assert_eq!(ridx.row_count(0), 1);
    assert_eq!(ridx.total_rows(), 1);
    assert!(ridx.is_fully_measured());

    // 3. apply_change_with_table invalidates stale untouched lines if widths changed.
    let mut model = TextModel::new(PieceTable::from_string("★★★★★★★★\nshort"));
    let mut midx = RowIndex::new(model.table().line_count());
    let mut widths3 = CellWidthTable::new(true);
    midx.measure_all_with_table(model.table(), p_grid, &widths3);
    assert_eq!(midx.row_count(0), 1);

    widths3.register_cells(&[('★' as u32, 12)]);
    let edit_pos = model.table().len();
    let res = model.apply(&[TextEdit::new(edit_pos..edit_pos, "!")], EditKind::Other);
    midx.apply_change_with_table(res.change.unwrap(), model.table(), p_grid, &widths3);
    assert!(!midx.is_fully_measured());
    midx.measure_all_with_table(model.table(), p_grid, &widths3);
    assert_eq!(midx.row_count(0), 2);
    assert_eq!(midx.row_count(1), 1);
}

#[test]
fn layout_overflow_safety_on_extreme_inputs() {
    let sample = "a\tbcdefghijあいう。、\txyz".as_bytes();

    // Huge tab_width and ascii_width via both LayoutParams::new and raw struct literals.
    let huge_params_list = [
        LayoutParams::new(usize::MAX / 2 + 1, Some(16), 2),
        LayoutParams::new(usize::MAX, None, usize::MAX),
        LayoutParams {
            proportional: false,
            tab_width: usize::MAX / 2 + 1,
            wrap_columns: Some(16),
            ascii_width: 2,
        },
        LayoutParams {
            proportional: false,
            tab_width: usize::MAX,
            wrap_columns: Some(usize::MAX),
            ascii_width: usize::MAX,
        },
        LayoutParams {
            proportional: false,
            tab_width: 0,
            wrap_columns: Some(0),
            ascii_width: 0,
        },
    ];

    let clamped = LayoutParams::new(usize::MAX, Some(3), usize::MAX);
    assert_eq!(clamped.tab_width, MAX_TAB_WIDTH);
    assert_eq!(clamped.ascii_width, MAX_ASCII_WIDTH);
    assert_eq!(clamped.wrap_columns, Some(8));

    let width_fns: [&dyn Fn(u32) -> usize; 3] = [
        &CharWidth::cells,
        &|_| usize::MAX,
        &|_| usize::MAX / 2 + 1,
    ];

    for params in huge_params_list {
        for &wfn in &width_fns {
            let layout = LineLayout::new(sample, params, wfn);
            assert_eq!(
                LineLayout::count_rows(sample, params, wfn),
                layout.row_count()
            );
            let walker = CellWalker::with_params(sample, params, wfn);
            let _ = walker.cell_at_byte(sample.len(), Mark::new(0, 0));
            let _ = walker.byte_nearest_cell(1e30, Mark::new(0, 0), sample.len());
            let _ = walker.byte_at_or_after_cell(usize::MAX, Mark::new(0, 0), sample.len());
            let _ = layout.cell_and_row(sample, params, wfn, sample.len());
            let _ = layout.byte_at_row_cell(sample, params, wfn, 0, f64::INFINITY);
            let _ = layout.byte_range_for_cells(sample, params, wfn, 0, usize::MAX);
        }
    }

    // Direct CellWalker::new with overflowing tab_width * ascii_width must not panic.
    let w = CellWalker::new(sample, usize::MAX / 2 + 1, 2, |_| usize::MAX);
    assert!(w.step(1, 0).width >= 1);
    assert_eq!(w.cell_at_byte(sample.len(), Mark::new(0, 0)), usize::MAX);
}

#[test]
fn row_index_remains_consistent_when_width_callback_panics() {
    let mut text = String::new();
    for i in 0..20 {
        if i > 0 {
            text.push('\n');
        }
        // Include non-ASCII on every line so the width callback is invoked.
        text.push_str(&format!("line{i:02} あいうえおかきくけこ"));
    }
    let table = PieceTable::from_string(&text);
    let params = LayoutParams::new(4, Some(10), 1);

    // Measure the first 5 lines cleanly.
    let mut idx = RowIndex::new(table.line_count());
    let first_measured = idx.measure_chunk(&table, params, CharWidth::cells, 5, None);
    assert_eq!(first_measured, 5);

    let mut expected_before: Vec<usize> = vec![1; table.line_count()];
    for (l, slot) in expected_before.iter_mut().enumerate().take(5) {
        *slot = LineLayout::count_rows(&table.line_bytes(l), params, CharWidth::cells);
    }
    verify_row_index(&idx, &expected_before, "before panic");

    // Trigger a panic mid-way through measuring the remaining lines (after several lines succeed).
    let calls = std::cell::Cell::new(0usize);
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        idx.measure_chunk(
            &table,
            params,
            |v| {
                let n = calls.get() + 1;
                calls.set(n);
                assert!(n < 35, "simulated width panic");
                CharWidth::cells(v)
            },
            usize::MAX,
            None,
        );
    }));
    assert!(panicked.is_err());

    // Index must still be 100% consistent (extra_rows, total_rows, Fenwick, measured_up_to).
    assert_eq!(idx.measured_up_to(), 5);
    verify_row_index(&idx, &expected_before, "after caught panic");

    // Subsequent normal measurement completes accurately.
    idx.measure_all(&table, params, CharWidth::cells);
    let expected_all: Vec<usize> = (0..table.line_count())
        .map(|l| LineLayout::count_rows(&table.line_bytes(l), params, CharWidth::cells))
        .collect();
    verify_row_index(&idx, &expected_all, "recovery after panic");
}

#[test]
fn cell_width_table_enforces_width_rules_and_batch_collector() {
    // 1. full_width_grid = true: direct register / register_cells snap to 6 or 12 only.
    let mut grid = CellWidthTable::new(true);
    let r0 = grid.revision();
    grid.register('é' as u32, 7);
    assert_eq!(grid.known_cells('é' as u32), Some(CELLS_PER_HALF));
    // A first registration of a scalar nobody asked about keeps the revision.
    assert_eq!(grid.revision(), r0);
    // Overwriting a measured width changes it.
    grid.register('é' as u32, 12);
    grid.register('é' as u32, 6);
    let r1 = grid.revision();
    assert_ne!(r1, r0);

    // Re-registering with a value that normalizes to the same width does not bump revision.
    grid.register('é' as u32, 8);
    assert_eq!(grid.known_cells('é' as u32), Some(CELLS_PER_HALF));
    assert_eq!(grid.revision(), r1);

    grid.register_cells(&[
        ('★' as u32, 9),
        ('α' as u32, 0),
        ('β' as u32, usize::MAX),
    ]);
    assert_eq!(grid.known_cells('★' as u32), Some(CELLS_PER_HALF * 2));
    assert_eq!(grid.known_cells('α' as u32), Some(CELLS_PER_HALF));
    assert_eq!(grid.known_cells('β' as u32), Some(CELLS_PER_HALF * 2));

    // 2. full_width_grid = false: direct register / register_cells clamp to 3..=12.
    let mut natural = CellWidthTable::new(false);
    natural.register_cells(&[
        ('é' as u32, 0),
        ('α' as u32, 2),
        ('β' as u32, 7),
        ('★' as u32, 13),
        ('あ' as u32, usize::MAX),
    ]);
    assert_eq!(natural.known_cells('é' as u32), Some(3));
    assert_eq!(natural.known_cells('α' as u32), Some(3));
    assert_eq!(natural.known_cells('β' as u32), Some(7));
    assert_eq!(natural.known_cells('★' as u32), Some(12));
    assert_eq!(natural.known_cells('あ' as u32), Some(12));

    // 3. Batch MissingScalarCollector & collect_missing_spans avoid quadratic rebuilds.
    let fresh = CellWidthTable::new(false);
    let mut lines: Vec<String> = Vec::with_capacity(1500);
    for i in 0..1500u32 {
        // Mix repeated and distinct non-ASCII BMP scalars (0x3400.. is CJK Extension A).
        let c = char::from_u32(0x3400 + (i % 500)).unwrap();
        lines.push(format!("ascii prefix {i} {c} é★"));
    }

    let mut collector = MissingScalarCollector::new();
    for line in &lines {
        collector.collect(&fresh, line.as_bytes());
    }
    assert_eq!(collector.len(), 502); // 500 distinct CJK + 'é' + '★'

    let mut spans_out = Vec::new();
    fresh.collect_missing_spans(lines.iter().map(|s| s.as_bytes()), &mut spans_out);
    assert_eq!(collector.scalars(), spans_out.as_slice());

    let mut seen = HashSet::new();
    let mut with_out = Vec::new();
    for line in &lines {
        fresh.collect_missing_with(line.as_bytes(), &mut seen, &mut with_out);
    }
    assert_eq!(with_out, spans_out);

    let combined: String = lines.join("\n");
    assert_eq!(fresh.missing_scalars(combined.as_bytes()), spans_out);

    collector.clear();
    assert!(collector.is_empty());
    assert!(collector.into_vec().is_empty());
}

// --- Minimal JSON parser for Swift-generated layout fixture parity verification ---

#[derive(Debug)]
enum JsonVal {
    Null,
    Int(i64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(HashMap<String, JsonVal>),
}

impl JsonVal {
    fn as_obj(&self) -> &HashMap<String, JsonVal> {
        match self {
            JsonVal::Obj(m) => m,
            _ => panic!("expected JSON object"),
        }
    }

    fn as_arr(&self) -> &[JsonVal] {
        match self {
            JsonVal::Arr(v) => v,
            _ => panic!("expected JSON array"),
        }
    }

    fn as_str(&self) -> &str {
        match self {
            JsonVal::Str(s) => s,
            _ => panic!("expected JSON string"),
        }
    }

    fn as_i64(&self) -> i64 {
        match self {
            JsonVal::Int(n) => *n,
            _ => panic!("expected JSON int"),
        }
    }

    fn as_usize(&self) -> usize {
        usize::try_from(self.as_i64()).expect("non-negative int")
    }

    fn as_opt_usize(&self) -> Option<usize> {
        match self {
            JsonVal::Null => None,
            JsonVal::Int(n) => Some(usize::try_from(*n).expect("non-negative int")),
            _ => panic!("expected nullable int"),
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(input: &'a str) -> JsonVal {
        let mut p = Self {
            bytes: input.as_bytes(),
            pos: 0,
        };
        let v = p.parse_value();
        p.skip_ws();
        assert_eq!(p.pos, p.bytes.len(), "trailing bytes in JSON");
        v
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> u8 {
        self.bytes[self.pos]
    }

    fn parse_value(&mut self) -> JsonVal {
        self.skip_ws();
        match self.peek() {
            b'{' => self.parse_obj(),
            b'[' => self.parse_arr(),
            b'"' => JsonVal::Str(self.parse_str()),
            b'n' => {
                assert_eq!(&self.bytes[self.pos..self.pos + 4], b"null");
                self.pos += 4;
                JsonVal::Null
            }
            b'-' | b'0'..=b'9' => JsonVal::Int(self.parse_int()),
            other => panic!("unexpected JSON byte {other} at {}", self.pos),
        }
    }

    fn parse_obj(&mut self) -> JsonVal {
        self.pos += 1; // '{'
        let mut map = HashMap::new();
        self.skip_ws();
        if self.peek() == b'}' {
            self.pos += 1;
            return JsonVal::Obj(map);
        }
        loop {
            self.skip_ws();
            let key = self.parse_str();
            self.skip_ws();
            assert_eq!(self.peek(), b':');
            self.pos += 1;
            let val = self.parse_value();
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    break;
                }
                other => panic!("expected ',' or '}}', got {other}"),
            }
        }
        JsonVal::Obj(map)
    }

    fn parse_arr(&mut self) -> JsonVal {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == b']' {
            self.pos += 1;
            return JsonVal::Arr(items);
        }
        loop {
            items.push(self.parse_value());
            self.skip_ws();
            match self.peek() {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    break;
                }
                other => panic!("expected ',' or ']', got {other}"),
            }
        }
        JsonVal::Arr(items)
    }

    fn parse_str(&mut self) -> String {
        assert_eq!(self.peek(), b'"');
        self.pos += 1;
        let start = self.pos;
        while self.bytes[self.pos] != b'"' {
            assert_ne!(self.bytes[self.pos], b'\\', "unexpected escape in fixture");
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .unwrap()
            .to_owned();
        self.pos += 1; // '"'
        s
    }

    fn parse_int(&mut self) -> i64 {
        let start = self.pos;
        if self.bytes[self.pos] == b'-' {
            self.pos += 1;
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .unwrap()
            .parse::<i64>()
            .unwrap()
    }
}

fn hex_decode(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0);
    let b = hex.as_bytes();
    let nibble = |c: u8| match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => panic!("invalid hex char {c}"),
    };
    (0..b.len())
        .step_by(2)
        .map(|i| (nibble(b[i]) << 4) | nibble(b[i + 1]))
        .collect()
}

fn verify_fixture_case<F: Fn(u32) -> usize + Copy>(
    name: &str,
    bytes: &[u8],
    params: LayoutParams,
    width: F,
    obj: &HashMap<String, JsonVal>,
) {
    let layout = LineLayout::new(bytes, params, width);
    let walker = CellWalker::with_params(bytes, params, width);

    let expected_total = obj["total_cells"].as_usize();
    assert_eq!(layout.total_cells(), expected_total, "{name}: total_cells");

    let expected_rows: Vec<Mark> = obj["rows"]
        .as_arr()
        .iter()
        .map(|m| {
            let pair = m.as_arr();
            Mark::new(pair[0].as_usize(), pair[1].as_usize())
        })
        .collect();
    assert_eq!(layout.rows(), expected_rows.as_slice(), "{name}: rows");
    assert_eq!(
        LineLayout::count_rows(bytes, params, width),
        expected_rows.len(),
        "{name}: count_rows"
    );

    let expected_cps: Vec<Mark> = obj["checkpoints"]
        .as_arr()
        .iter()
        .map(|m| {
            let pair = m.as_arr();
            Mark::new(pair[0].as_usize(), pair[1].as_usize())
        })
        .collect();
    assert_eq!(
        layout.checkpoints(),
        expected_cps.as_slice(),
        "{name}: checkpoints"
    );

    let expected_btc = obj["byte_to_cell"].as_arr();
    let expected_btr = obj["byte_to_row"].as_arr();
    assert_eq!(expected_btc.len(), bytes.len() + 1, "{name}: btc len");
    assert_eq!(expected_btr.len(), bytes.len() + 1, "{name}: btr len");
    for b in 0..=bytes.len() {
        let got_cell = walker.cell_at_byte(b, layout.mark_before_byte(b));
        let got_row = layout.row_for_byte(b);
        assert_eq!(
            got_cell,
            expected_btc[b].as_usize(),
            "{name}: byte_to_cell[{b}]"
        );
        assert_eq!(
            got_row,
            expected_btr[b].as_usize(),
            "{name}: byte_to_row[{b}]"
        );
        assert_eq!(
            layout.cell_and_row(bytes, params, width, b),
            (got_cell, got_row),
            "{name}: cell_and_row({b})"
        );
    }

    for entry in obj["cell_to_byte"].as_arr() {
        let pair = entry.as_arr();
        let q = pair[0].as_i64();
        let expected_byte = pair[1].as_usize();
        let target = q as f64 / 4.0;
        let c_floor = if target > 0.0 { target as usize } else { 0 };
        let got = walker.byte_nearest_cell(target, layout.mark_before_cell(c_floor), bytes.len());
        assert_eq!(got, expected_byte, "{name}: cell_to_byte({q}/4)");
    }

    for entry in obj["cell_at_or_after"].as_arr() {
        let triple = entry.as_arr();
        let c = triple[0].as_usize();
        let expected = Mark::new(triple[1].as_usize(), triple[2].as_usize());
        let got = walker.byte_at_or_after_cell(c, layout.mark_before_cell(c), bytes.len());
        assert_eq!(got, expected, "{name}: cell_at_or_after({c})");
    }

    for entry in obj["row_cell_to_byte"].as_arr() {
        let triple = entry.as_arr();
        let row = triple[0].as_usize();
        let q = triple[1].as_i64();
        let expected_byte = triple[2].as_usize();
        let got = layout.byte_at_row_cell(bytes, params, width, row, q as f64 / 4.0);
        assert_eq!(got, expected_byte, "{name}: row_cell_to_byte({row}, {q}/4)");
    }
}

#[test]
fn swift_generated_fixtures_exact_parity() {
    let fixture_path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/layout.json");
    let raw = std::fs::read_to_string(fixture_path)
        .expect("core/tests/fixtures/layout.json must exist (written by the former Swift core)");
    let root = JsonParser::parse(&raw);
    let root_obj = root.as_obj();
    assert_eq!(root_obj["schema_version"].as_i64(), 1);

    let parse_overrides = |key: &str| -> Vec<(u32, usize)> {
        root_obj[key]
            .as_arr()
            .iter()
            .map(|e| {
                let pair = e.as_arr();
                (pair[0].as_i64() as u32, pair[1].as_usize())
            })
            .collect()
    };

    let mut full_grid = CellWidthTable::new(true);
    full_grid.register_cells(&parse_overrides("full_width_overrides"));

    let mut natural_grid = CellWidthTable::new(false);
    natural_grid.register_cells(&parse_overrides("natural_overrides"));

    let cases = root_obj["cases"].as_arr();
    assert!(cases.len() >= 40, "expected >= 40 Swift fixture cases");

    for case in cases {
        let obj = case.as_obj();
        let name = obj["name"].as_str();
        let bytes = hex_decode(obj["bytes_hex"].as_str());
        let params = LayoutParams::new(
            obj["tab_width"].as_usize(),
            obj["wrap_columns"].as_opt_usize(),
            obj["ascii_width"].as_usize(),
        );
        match obj["width_mode"].as_str() {
            "char_width" => verify_fixture_case(name, &bytes, params, CharWidth::cells, obj),
            "full_width_grid" => {
                verify_fixture_case(name, &bytes, params, |v| full_grid.cells(v), obj)
            }
            "natural_grid" => {
                verify_fixture_case(name, &bytes, params, |v| natural_grid.cells(v), obj)
            }
            other => panic!("unknown width_mode: {other}"),
        }
    }
}

#[test]
fn row_index_review_regressions() {
    use lightwrite_core::{LayoutParams, PieceTable, RowIndex};
    use std::time::Duration;
    // Nine `é` (the width callback decides their width; ASCII never asks it).
    let table = PieceTable::from_string(&format!("{}\nx", "\u{e9}".repeat(9)));
    let params = LayoutParams::new(4, Some(48), 6); // eight half-width characters per row
    let narrow = |_: u32| 6usize;
    let wide = |_: u32| 12usize;
    let mut idx = RowIndex::new(table.line_count());
    // A huge budget must not overflow.
    idx.measure_chunk(&table, params, narrow, usize::MAX, Some(Duration::MAX));
    assert_eq!(idx.row_count(0), 2);
    // Switching from a table to a raw callback re-measures.
    let mut widths = lightwrite_core::CellWidthTable::new(false);
    widths.register(0xE9, 6);
    idx.measure_all_with_table(&table, params, &widths);
    let with_table = idx.row_count(0);
    idx.measure_all(&table, params, wide);
    assert_eq!(idx.width_revision(), None);
    assert_eq!((with_table, idx.row_count(0)), (2, 3));
    idx.measure_all_with_table(&table, params, &widths);
    assert_eq!(idx.row_count(0), with_table, "back to the table re-measures");
}

#[test]
fn width_revision_changes_only_when_a_used_width_changes() {
    let mut t = CellWidthTable::new(false);
    let r0 = t.revision();
    // New scalars measured before anyone asks: no change.
    t.register_cells(&[('é' as u32, 6), ('★' as u32, 12)]);
    assert_eq!(t.revision(), r0);
    // An estimate handed out, then measured the same: no change.
    assert_eq!(t.cells('ü' as u32), CELLS_PER_HALF);
    t.register('ü' as u32, CELLS_PER_HALF);
    assert_eq!(t.revision(), r0);
    // An estimate handed out, then measured differently: change.
    assert_eq!(t.cells('♪' as u32), CELLS_PER_HALF);
    t.register_advances(10.0, &[('♪' as u32, 20.0)]);
    let r1 = t.revision();
    assert_ne!(r1, r0);
    // Overwriting a measured width: change; clearing: change, and estimates are forgotten.
    t.register('é' as u32, 9);
    let r2 = t.revision();
    assert_ne!(r2, r1);
    t.clear_measured();
    let r3 = t.revision();
    assert_ne!(r3, r2);
    t.register('♪' as u32, 12);
    assert_eq!(t.revision(), r3);
    // A clone keeps the estimate marks.
    assert_eq!(t.cells('♫' as u32), CELLS_PER_HALF);
    let mut c = t.clone();
    c.register('♫' as u32, 12);
    assert_ne!(c.revision(), r3);
    // Copies that then diverge never share a revision (each starts with its own).
    let fresh = CellWidthTable::new(false);
    let (mut a, mut b) = (fresh.clone(), fresh.clone());
    a.register('β' as u32, 3);
    b.register('β' as u32, 12);
    assert_ne!(a.revision(), b.revision());
    assert_ne!(a.revision(), fresh.revision());

    // A RowIndex keeps its measurements when new scalars are registered before use.
    let table = PieceTable::from_string("abc\n漢字かな\nxyz");
    let p = LayoutParams::new(4, Some(80 * CELLS_PER_HALF), CELLS_PER_HALF);
    let mut w = CellWidthTable::new(true);
    let mut idx = RowIndex::new(table.line_count());
    idx.measure_all_with_table(&table, p, &w);
    w.register('Ω' as u32, 6);
    assert!(!idx.configure_with_table(p, &w));
}
