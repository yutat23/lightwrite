use std::io::Write;

use lightwrite_core::buffer::{scan, BLOCK_SIZE};
use lightwrite_core::{
    load_bytes, load_file_with_options, ByteBuffer, EncodingDetector, LineEnding,
    LoadOptions, LoadedText, TextEncoding,
};
use tempfile::NamedTempFile;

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

fn ref_line_starts(bytes: &[u8]) -> Vec<usize> {
    let mut starts = vec![0];
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    starts
}

fn ref_utf16_len(bytes: &[u8]) -> usize {
    std::str::from_utf8(bytes)
        .expect("valid utf8")
        .encode_utf16()
        .count()
}

fn verify_buffer_against_ref(buf: &ByteBuffer, expected: &[u8]) {
    assert_eq!(buf.len(), expected.len());
    assert_eq!(buf.as_bytes(), expected);

    let starts = ref_line_starts(expected);
    assert_eq!(buf.line_count(), starts.len());
    assert_eq!(buf.line_feeds(), starts.len() - 1);
    assert_eq!(buf.utf16_len(), ref_utf16_len(expected));

    let probes = [
        0,
        starts.len() / 4,
        starts.len() / 2,
        starts.len().saturating_sub(2),
        starts.len() - 1,
    ];
    for line in probes {
        let s = starts[line];
        let e = if line + 1 < starts.len() {
            starts[line + 1] - 1
        } else {
            expected.len()
        };
        assert_eq!(buf.line_start(line), s, "line_start({line})");
        assert_eq!(buf.line_end(line), e, "line_end({line})");
        assert_eq!(buf.line_range(line), s..e, "line_range({line})");
        assert_eq!(buf.line_bytes(line), &expected[s..e], "line_bytes({line})");
        assert_eq!(buf.line_at(s), line, "line_at({s})");
        if line > 0 {
            assert_eq!(buf.position_of_line_feed(line - 1), Some(s - 1));
        }
    }
    assert_eq!(buf.position_of_line_feed(starts.len() - 1), None);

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
    let step = (boundaries.len() / 13).max(1);
    for &off in boundaries.iter().step_by(step).chain(std::iter::once(&expected.len())) {
        let u = buf.utf16_offset_at(off);
        assert_eq!(u, ref_utf16_len(&expected[..off]), "utf16_offset_at({off})");
        assert_eq!(buf.offset_at_utf16(u), off, "offset_at_utf16({u})");
    }
}

fn write_temp(bytes: &[u8]) -> NamedTempFile {
    let mut f = NamedTempFile::new().expect("create temp file");
    f.write_all(bytes).expect("write temp file");
    f.flush().expect("flush temp file");
    f
}

#[test]
fn types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ByteBuffer>();
    assert_send_sync::<LoadedText>();
}

#[test]
fn scan_counts_match_reference() {
    let s = "a\nb😀\nあい\n";
    let b = s.as_bytes();
    assert_eq!(scan::count_byte(b'\n', b), 3);
    assert_eq!(scan::count_utf16(b), s.encode_utf16().count());
    assert_eq!(scan::position_of_nth_byte(b'\n', 1, b), Some(7));
    assert_eq!(scan::position_of_nth_byte(b'\n', 3, b), None);

    let long = "x😀\nあ".repeat(1000);
    let lb = long.as_bytes();
    assert_eq!(scan::count_utf16(lb), long.encode_utf16().count());
    assert_eq!(scan::count_byte(b'\n', lb), 1000);
}

#[test]
fn indexed_large_buffer_matches_reference() {
    let mut rng = SplitMix64::new(7);
    let parts = ["line ", "テキスト", "😀", "\n", "abc\n", "長い行の内容"];
    let mut bytes = Vec::new();
    while bytes.len() < 600_000 {
        let p = parts[(rng.next() as usize) % parts.len()];
        bytes.extend_from_slice(p.as_bytes());
    }
    let buf = ByteBuffer::from_slice(&bytes);
    assert!(buf.has_index());
    verify_buffer_against_ref(&buf, &bytes);

    // Also test range queries spanning multiple blocks.
    let r = 10_000..400_000;
    assert_eq!(buf.line_feeds_in(r.clone()), scan::count_byte(b'\n', &bytes[r.clone()]));
    assert_eq!(buf.utf16_count_in(r.clone()), scan::count_utf16(&bytes[r.clone()]));
    let fifth = scan::position_of_nth_byte(b'\n', 500, &bytes[r.clone()]).map(|x| r.start + x);
    assert_eq!(buf.position_of_line_feed_in(500, r), fifth);
}

#[test]
fn block_boundary_multibyte_utf16_and_validation() {
    // Place a 3-byte char ('あ') and a 4-byte char ('😀') straddling 64 KiB block boundaries,
    // and end right after a straddling 3-byte char so the final block has only continuation bytes.
    let mut bytes = vec![b'a'; BLOCK_SIZE - 1];
    bytes.extend_from_slice("😀".as_bytes()); // 4 bytes: 65535..65539
    while bytes.len() < 2 * BLOCK_SIZE - 2 {
        bytes.push(b'b');
    }
    bytes.extend_from_slice("あ".as_bytes()); // 3 bytes: 131070..131073 (only 1 continuation byte in block 2)

    let mut buf = ByteBuffer::from_vec(bytes.clone());
    let info = buf.build_index_with_validate();
    assert!(info.valid_utf8);
    assert_eq!(info.cr_count, 0);
    verify_buffer_against_ref(&buf, &bytes);

    // Probe offsets right around the 4-byte surrogate pair at BLOCK_SIZE - 1.
    let emoji_start = BLOCK_SIZE - 1;
    let emoji_u16 = buf.utf16_offset_at(emoji_start);
    assert_eq!(buf.offset_at_utf16(emoji_u16), emoji_start);
    // Asking for the middle of the surrogate pair stops at the character boundary before it.
    assert_eq!(buf.offset_at_utf16(emoji_u16 + 1), emoji_start);
    assert_eq!(buf.offset_at_utf16(emoji_u16 + 2), emoji_start + 4);

    // Probe the final straddling 3-byte char at EOF.
    let end_u16 = buf.utf16_len();
    assert_eq!(buf.offset_at_utf16(end_u16), bytes.len());
    assert_eq!(buf.offset_at_utf16(end_u16 - 1), bytes.len() - 3);

    // Stray continuation byte right at a 64 KiB block boundary must fail validation.
    let mut bad = vec![b'a'; BLOCK_SIZE];
    bad.push(0x80);
    bad.extend_from_slice(b"tail");
    let mut bad_buf = ByteBuffer::from_vec(bad);
    let bad_info = bad_buf.build_index_with_validate();
    assert!(!bad_info.valid_utf8);
}

#[test]
fn very_long_line_spans_multiple_blocks() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"first\n");
    bytes.extend(std::iter::repeat_n(b'x', 5 * BLOCK_SIZE + 123));
    bytes.extend_from_slice(b"\nlast");

    let buf = ByteBuffer::from_vec(bytes.clone());
    assert!(buf.has_index());
    assert_eq!(buf.line_count(), 3);
    assert_eq!(buf.line_bytes(0), b"first");
    assert_eq!(buf.line_bytes(1).len(), 5 * BLOCK_SIZE + 123);
    assert_eq!(buf.line_bytes(2), b"last");
}

#[test]
fn other_encodings_are_detected_and_decoded() {
    let text = |bytes: &[u8], forced: Option<TextEncoding>| {
        let t = load_bytes(bytes, forced).unwrap();
        (String::from_utf8(t.buffer.as_bytes().to_vec()).unwrap(), t.encoding, t.has_bom, t.invalid_sequences)
    };

    // UTF-16 with BOMs
    assert_eq!(text(&[0xFF, 0xFE, b'a', 0x00], None), ("a".into(), TextEncoding::Utf16Le, true, 0));
    assert_eq!(text(&[0xFE, 0xFF, 0x00, b'a'], None), ("a".into(), TextEncoding::Utf16Be, true, 0));

    // UTF-16 LE without BOM (NUL parity), CRLF normalized
    let utf16le_no_bom: Vec<u8> = "hello world\r\ntest".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    assert_eq!(EncodingDetector::detect(&utf16le_no_bom), (TextEncoding::Utf16Le, false));
    let t = load_bytes(&utf16le_no_bom, None).unwrap();
    assert_eq!(t.buffer.as_bytes(), b"hello world\ntest");
    assert_eq!(t.line_ending, LineEnding::Crlf);

    // ISO-2022-JP
    let jis = b"\x1B$B$3$s$K$A$O\x1B(B\n";
    assert_eq!(EncodingDetector::detect(jis), (TextEncoding::Iso2022Jp, false));
    assert_eq!(text(jis, None), ("こんにちは\n".into(), TextEncoding::Iso2022Jp, false, 0));

    // Shift_JIS ("日本語のテキスト")
    let sjis = [0x93, 0xFA, 0x96, 0x7B, 0x8C, 0xEA, 0x82, 0xCC, 0x83, 0x65, 0x83, 0x4C, 0x83, 0x58, 0x83, 0x67];
    assert_eq!(EncodingDetector::detect(&sjis), (TextEncoding::ShiftJis, false));
    assert_eq!(text(&sjis, None), ("日本語のテキスト".into(), TextEncoding::ShiftJis, false, 0));

    // EUC-JP ("日本語のテキスト")
    let euc = [0xC6, 0xFC, 0xCB, 0xDC, 0xB8, 0xEC, 0xA4, 0xCE, 0xA5, 0xC6, 0xA5, 0xAD, 0xA5, 0xB9, 0xA5, 0xC8];
    assert_eq!(EncodingDetector::detect(&euc), (TextEncoding::EucJp, false));
    assert_eq!(text(&euc, None), ("日本語のテキスト".into(), TextEncoding::EucJp, false, 0));

    // Forced encoding; invalid and truncated sequences become U+FFFD
    assert_eq!(text(b"hello", Some(TextEncoding::ShiftJis)), ("hello".into(), TextEncoding::ShiftJis, false, 0));
    assert_eq!(text(&[0x81, 0x20, 0x41, 0x82], Some(TextEncoding::ShiftJis)), ("\u{FFFD} A\u{FFFD}".into(), TextEncoding::ShiftJis, false, 2));
}

#[test]
fn bom_and_line_endings_in_memory_and_file() {
    let sample = "日本語のテキスト\nSecond line ①②\n半角ｶﾀｶﾅ\n";
    for &bom in &[false, true] {
        for le in [LineEnding::Lf, LineEnding::Crlf, LineEnding::Cr] {
            let mut raw = Vec::new();
            if bom {
                raw.extend_from_slice(TextEncoding::Utf8.bom());
            }
            let replaced = sample.replace('\n', std::str::from_utf8(le.bytes()).unwrap());
            raw.extend_from_slice(replaced.as_bytes());

            let loaded = load_bytes(&raw, None).unwrap();
            assert_eq!(loaded.encoding, TextEncoding::Utf8);
            assert_eq!(loaded.has_bom, bom);
            assert_eq!(loaded.line_ending, le);
            assert!(!loaded.mixed_line_endings);
            assert_eq!(loaded.invalid_sequences, 0);
            assert_eq!(loaded.buffer.as_bytes(), sample.as_bytes());

            // Also verify via file (small path, large general path, and macOS clonefile path).
            let f = write_temp(&raw);
            for (threshold, allow_clone) in [(1024 * 1024, true), (0, false), (0, true)] {
                let opts = LoadOptions {
                    mmap_threshold: threshold,
                    chunk_size: 7,
                    allow_clonefile: allow_clone,
                    ..Default::default()
                };
                let fl = load_file_with_options(f.path(), opts).unwrap();
                assert_eq!(fl.encoding, TextEncoding::Utf8);
                assert_eq!(fl.has_bom, bom);
                assert_eq!(fl.line_ending, le);
                assert!(!fl.mixed_line_endings);
                assert_eq!(fl.invalid_sequences, 0);
                assert_eq!(fl.buffer.as_bytes(), sample.as_bytes());
            }
        }
    }
}

#[test]
fn empty_file_and_bom_only_and_no_trailing_newline() {
    // Empty file
    let empty_f = write_temp(b"");
    for (threshold, allow_clone) in [(1024, true), (0, false), (0, true)] {
        let l = load_file_with_options(
            empty_f.path(),
            LoadOptions {
                mmap_threshold: threshold,
                allow_clonefile: allow_clone,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(l.buffer.is_empty());
        assert!(!l.has_bom);
        assert_eq!(l.line_count(), 1);
        assert_eq!(l.buffer.line_bytes(0), b"");
        assert_eq!(l.line_ending, LineEnding::Lf);
        assert!(!l.mixed_line_endings);
        assert_eq!(l.invalid_sequences, 0);
    }

    // BOM only
    let bom_f = write_temp(&[0xEF, 0xBB, 0xBF]);
    for (threshold, allow_clone) in [(1024, true), (0, false), (0, true)] {
        let l = load_file_with_options(
            bom_f.path(),
            LoadOptions {
                mmap_threshold: threshold,
                allow_clonefile: allow_clone,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(l.buffer.is_empty());
        assert!(l.has_bom);
        assert_eq!(l.line_count(), 1);
        assert_eq!(l.buffer.line_bytes(0), b"");
        assert_eq!(l.line_ending, LineEnding::Lf);
        assert!(!l.mixed_line_endings);
        assert_eq!(l.invalid_sequences, 0);
    }

    // No trailing newline
    let no_nl = write_temp(b"first\nsecond");
    let l = load_file_with_options(
        no_nl.path(),
        LoadOptions {
            mmap_threshold: 0,
            chunk_size: 4,
            allow_clonefile: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(l.buffer.line_count(), 2);
    assert_eq!(l.buffer.line_bytes(0), b"first");
    assert_eq!(l.buffer.line_bytes(1), b"second");
    assert_eq!(l.line_ending, LineEnding::Lf);
}

#[test]
fn standalone_cr_and_mixed_line_ending_tie_breaking() {
    // Standalone CR only, including trailing CR and consecutive CRs.
    let f = write_temp(b"a\rb\r\rc\r");
    for chunk_size in [1, 2, 3, 4, 16] {
        let l = load_file_with_options(
            f.path(),
            LoadOptions {
                mmap_threshold: 0,
                chunk_size,
                allow_clonefile: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(l.buffer.as_bytes(), b"a\nb\n\nc\n");
        assert_eq!(l.line_ending, LineEnding::Cr);
        assert!(!l.mixed_line_endings);
    }

    // Mixed: 1 CRLF, 2 CR, 1 LF -> CR wins.
    let l = load_bytes(b"a\r\nb\rc\nd\r", None).unwrap();
    assert_eq!(l.buffer.as_bytes(), b"a\nb\nc\nd\n");
    assert!(l.mixed_line_endings);
    assert_eq!(l.line_ending, LineEnding::Cr);

    // Tie-breaking matches Swift: LF > CRLF > CR.
    let tie_lf_crlf = load_bytes(b"a\nb\r\n", None).unwrap();
    assert!(tie_lf_crlf.mixed_line_endings);
    assert_eq!(tie_lf_crlf.line_ending, LineEnding::Lf);

    let tie_crlf_cr = load_bytes(b"a\r\nb\r", None).unwrap();
    assert!(tie_crlf_cr.mixed_line_endings);
    assert_eq!(tie_crlf_cr.line_ending, LineEnding::Crlf);

    // CRLF majority.
    let crlf_maj = load_bytes(b"a\r\nb\r\nc\n", None).unwrap();
    assert!(crlf_maj.mixed_line_endings);
    assert_eq!(crlf_maj.line_ending, LineEnding::Crlf);
}

#[test]
fn crlf_split_across_chunk_boundaries() {
    // Construct input where \r and \n land right on chunk boundaries for chunk sizes 1..=8.
    let input = b"123\r\n4567\r\n\r\n8\r\n9\r\r\n";
    let expected = b"123\n4567\n\n8\n9\n\n";
    let f = write_temp(input);

    for chunk_size in 1..=10 {
        let l = load_file_with_options(
            f.path(),
            LoadOptions {
                mmap_threshold: 0,
                chunk_size,
                allow_clonefile: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(l.buffer.as_bytes(), expected, "chunk_size={chunk_size}");
        assert_eq!(l.line_ending, LineEnding::Crlf, "chunk_size={chunk_size}");
        assert!(l.mixed_line_endings, "chunk_size={chunk_size}");
    }
}

#[test]
fn invalid_utf8_repair_and_chunk_boundary_splits() {
    // Swift IOTests case: [0x61, 0xFF, 0x62, 0xE3, 0x81] -> "a\u{FFFD}b\u{FFFD}\u{FFFD}", invalid=3.
    let swift_case = [0x61u8, 0xFF, 0x62, 0xE3, 0x81];
    let loaded = load_bytes(&swift_case, Some(TextEncoding::Utf8)).unwrap();
    assert_eq!(loaded.buffer.as_bytes(), "a\u{FFFD}b\u{FFFD}\u{FFFD}".as_bytes());
    assert_eq!(loaded.invalid_sequences, 3);

    // Complex mix: valid 1/2/3/4-byte UTF-8, overlongs, surrogate, truncated at EOF,
    // invalid lead followed by valid 2-byte/3-byte char, and CRLF.
    let mut complex = Vec::new();
    complex.extend_from_slice("éあ😀\r\n".as_bytes());
    complex.extend_from_slice(&[0xFF, 0x80, 0xC0, 0xAF]); // invalid bytes + overlong '/'
    complex.extend_from_slice("漢字\r".as_bytes());
    complex.extend_from_slice(&[0xF0, 0xE3, 0x81, 0x82]); // bad 4-byte lead + valid 'あ'
    complex.extend_from_slice(&[0xED, 0xA0, 0x80]); // UTF-8 encoded surrogate U+D800
    complex.extend_from_slice(&[0xF0, 0xC2, 0xA0]); // bad 4-byte lead + valid U+00A0
    complex.extend_from_slice(&[0xE3, 0x81]); // truncated 3-byte at EOF

    let baseline = load_bytes(&complex, Some(TextEncoding::Utf8)).unwrap();
    assert!(std::str::from_utf8(baseline.buffer.as_bytes()).is_ok());

    let f = write_temp(&complex);
    for chunk_size in [1, 2, 3, 4, 5, 7, 13, 64] {
        let streamed = load_file_with_options(
            f.path(),
            LoadOptions {
                forced_encoding: Some(TextEncoding::Utf8),
                mmap_threshold: 0,
                chunk_size,
                allow_clonefile: false,
            },
        )
        .unwrap();
        assert_eq!(
            streamed.buffer.as_bytes(),
            baseline.buffer.as_bytes(),
            "output mismatch for chunk_size={chunk_size}"
        );
        assert_eq!(
            streamed.invalid_sequences, baseline.invalid_sequences,
            "invalid count mismatch for chunk_size={chunk_size}"
        );
        assert_eq!(
            streamed.line_ending, baseline.line_ending,
            "line_ending mismatch for chunk_size={chunk_size}"
        );
        assert_eq!(
            streamed.mixed_line_endings, baseline.mixed_line_endings,
            "mixed mismatch for chunk_size={chunk_size}"
        );
    }
}

#[test]
fn large_file_lf_and_crlf_mapped_paths() {
    let mut s = String::new();
    for i in 0..120_000 {
        s.push_str(&format!("{i} 行目のテキスト abcdefg\n"));
    }

    // LF file: exceeds threshold (set to 1 MiB) -> macOS clonefile + mmap (or streaming temp file + mmap).
    let lf_file = write_temp(s.as_bytes());
    let lf_loaded = load_file_with_options(
        lf_file.path(),
        LoadOptions {
            mmap_threshold: 1 << 20,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(lf_loaded.buffer.is_mapped());
    assert!(lf_loaded.buffer.has_index());
    assert_eq!(lf_loaded.line_ending, LineEnding::Lf);
    assert!(!lf_loaded.mixed_line_endings);
    assert_eq!(lf_loaded.buffer.line_count(), 120_001);
    assert_eq!(
        lf_loaded.buffer.line_bytes(99_999),
        "99999 行目のテキスト abcdefg".as_bytes()
    );

    // CRLF file of the same content -> 1-pass streaming normalization + temp file mmap.
    let crlf_text = s.replace('\n', "\r\n");
    let crlf_file = write_temp(crlf_text.as_bytes());
    let crlf_loaded = load_file_with_options(
        crlf_file.path(),
        LoadOptions {
            mmap_threshold: 1 << 20,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(crlf_loaded.buffer.is_mapped());
    assert!(crlf_loaded.buffer.has_index());
    assert_eq!(crlf_loaded.line_ending, LineEnding::Crlf);
    assert!(!crlf_loaded.mixed_line_endings);
    assert_eq!(crlf_loaded.buffer.len(), lf_loaded.buffer.len());
    assert_eq!(
        crlf_loaded.buffer.line_bytes(5),
        "5 行目のテキスト abcdefg".as_bytes()
    );
}

#[test]
fn late_cr_and_late_invalid_utf8_past_sample_fallback() {
    // First 1.2 MiB is clean LF UTF-8, followed by CRLF and invalid UTF-8.
    // On macOS this exercises the clonefile validation discovering CR/invalid bytes past the sample
    // and falling back cleanly to the general streaming path.
    let mut data = Vec::with_capacity(1_300_000);
    while data.len() < 1_200_000 {
        data.extend_from_slice(b"clean ascii line\n");
    }
    data.extend_from_slice(b"late crlf\r\n");
    data.extend_from_slice(&[b'x', 0xFF, b'y', b'\n']);

    let f = write_temp(&data);
    let loaded = load_file_with_options(
        f.path(),
        LoadOptions {
            mmap_threshold: 512 * 1024,
            allow_clonefile: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(loaded.buffer.is_mapped());
    assert_eq!(loaded.line_ending, LineEnding::Lf);
    assert!(loaded.mixed_line_endings);
    assert_eq!(loaded.invalid_sequences, 1);
    let n = loaded.buffer.line_count();
    assert_eq!(loaded.buffer.line_bytes(n - 3), b"late crlf");
    assert_eq!(loaded.buffer.line_bytes(n - 2), "x\u{FFFD}y".as_bytes());
}

// Helper trait to keep test assertions concise.
trait LoadedExt {
    fn line_count(&self) -> usize;
}
impl LoadedExt for LoadedText {
    fn line_count(&self) -> usize {
        self.buffer.line_count()
    }
}

#[test]
fn utf8_sample_ignores_cut_off_tail_like_swift() {
    // A lead byte plus too few continuation bytes at the end may have been cut by the sample.
    assert!(scan::is_valid_utf8_sample(&[0xE0, 0x80]));
    assert!(scan::is_valid_utf8_sample("日本".as_bytes()[..4].as_ref()));
    assert!(!scan::is_valid_utf8_sample(&[0xE0, 0x80, 0x41]));
    assert!(!scan::is_valid_utf8_sample(&[0x80, 0x41]));
    let (enc, _) = EncodingDetector::detect(&[0x61, 0xE0, 0x80]);
    assert_eq!(enc, TextEncoding::Utf8);
}

#[test]
fn line_feed_search_with_huge_n_is_none() {
    let mut b = ByteBuffer::from_vec(vec![b'\n'; 4 * BLOCK_SIZE]);
    b.build_index();
    assert_eq!(b.position_of_line_feed_in(usize::MAX, 1..4 * BLOCK_SIZE), None);
    assert_eq!(b.position_of_line_feed_in(0, 1..4 * BLOCK_SIZE), Some(1));
}

/// The word-skipping `byte_offset_after_utf16` against a character-by-character reference.
#[test]
fn byte_offset_after_utf16_matches_reference() {
    fn reference(bytes: &[u8], units: usize) -> usize {
        let s = std::str::from_utf8(bytes).unwrap();
        let mut u = 0;
        for (i, c) in s.char_indices() {
            if u + c.len_utf16() > units {
                return i;
            }
            u += c.len_utf16();
        }
        bytes.len()
    }
    let parts = ["a", "bc", "é", "あ", "😀", "\n", "abcdefgh", "漢字かな", "👨‍👩‍👧"];
    let mut seed = 0x1234_5678_u64;
    for _ in 0..300 {
        let mut s = String::new();
        let n = (seed % 60) as usize;
        for _ in 0..n {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            s.push_str(parts[(seed % parts.len() as u64) as usize]);
        }
        let total: usize = s.encode_utf16().count();
        for units in 0..=total + 2 {
            assert_eq!(scan::byte_offset_after_utf16(s.as_bytes(), units), reference(s.as_bytes(), units), "{s:?} {units}");
        }
    }
}
