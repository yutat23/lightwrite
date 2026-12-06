//! Compares the Rust converters with the system iconv, driven the way Swift's `IconvConverter`
//! drives it (U+FFFD / `?` replacement, one unit skipped per error). macOS only: the tables were
//! generated from its iconv.
#![cfg(target_os = "macos")]

use std::ffi::{c_char, c_int, c_void, CString};

use lightwrite_core::encoding::{decode_all, encode_all, Decoder, Encoder};
use lightwrite_core::TextEncoding;

#[link(name = "iconv")]
extern "C" {
    fn iconv_open(to: *const c_char, from: *const c_char) -> *mut c_void;
    fn iconv(cd: *mut c_void, inbuf: *mut *mut c_char, inleft: *mut usize, outbuf: *mut *mut c_char, outleft: *mut usize) -> usize;
    fn iconv_close(cd: *mut c_void) -> c_int;
}

const E2BIG: i32 = 7;
const EINVAL: i32 = 22;

fn iconv_name(e: TextEncoding) -> &'static str {
    match e {
        TextEncoding::Utf8 => "UTF-8",
        TextEncoding::Utf16Le => "UTF-16LE",
        TextEncoding::Utf16Be => "UTF-16BE",
        TextEncoding::ShiftJis => "CP932",
        TextEncoding::EucJp => "EUC-JP-MS",
        TextEncoding::Iso2022Jp => "ISO-2022-JP",
        TextEncoding::Windows1252 => "CP1252",
    }
}

/// Swift `IconvConverter.convert(_, final: true)` on the whole input.
fn swift_iconv(from: &str, to: &str, input: &[u8], replacement: &[u8], skip_unit: usize) -> (Vec<u8>, usize) {
    let (f, t) = (CString::new(from).unwrap(), CString::new(to).unwrap());
    let cd = unsafe { iconv_open(t.as_ptr(), f.as_ptr()) };
    assert!(cd as isize != -1);
    let mut data = input.to_vec();
    let mut out = Vec::new();
    let mut errors = 0;
    let cap = (data.len() * 4).max(64);
    let mut buf = vec![0u8; cap];
    let mut in_ptr = data.as_mut_ptr() as *mut c_char;
    let mut in_left = data.len();
    while in_left > 0 {
        let mut out_ptr = buf.as_mut_ptr() as *mut c_char;
        let mut out_left = cap;
        let r = unsafe { iconv(cd, &mut in_ptr, &mut in_left, &mut out_ptr, &mut out_left) };
        let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        out.extend_from_slice(&buf[..cap - out_left]);
        if r != usize::MAX {
            break;
        }
        match err {
            E2BIG => continue,
            EINVAL => {
                errors += 1;
                out.extend_from_slice(replacement);
                in_left = 0;
            }
            _ => {
                errors += 1;
                out.extend_from_slice(replacement);
                let mut unit = skip_unit;
                if unit == 0 {
                    let b = unsafe { *(in_ptr as *const u8) };
                    unit = if b < 0xC0 { 1 } else if b < 0xE0 { 2 } else if b < 0xF0 { 3 } else { 4 };
                }
                let skip = unit.max(1).min(in_left);
                in_ptr = unsafe { in_ptr.add(skip) };
                in_left -= skip;
            }
        }
    }
    let mut out_ptr = buf.as_mut_ptr() as *mut c_char;
    let mut out_left = cap;
    unsafe { iconv(cd, std::ptr::null_mut(), std::ptr::null_mut(), &mut out_ptr, &mut out_left) };
    out.extend_from_slice(&buf[..cap - out_left]);
    unsafe { iconv_close(cd) };
    (out, errors)
}

fn iconv_decode(e: TextEncoding, input: &[u8]) -> (Vec<u8>, usize) {
    let unit = if matches!(e, TextEncoding::Utf16Le | TextEncoding::Utf16Be) { 2 } else { 1 };
    swift_iconv(iconv_name(e), "UTF-8", input, "\u{FFFD}".as_bytes(), unit)
}

/// iconv given one character per call on the same conversion state (the Swift loop otherwise).
/// Within a call iconv prefers the set of the previous character, which the Rust core leaves out
/// (see `Encoder`); one character per call is the behaviour without that preference.
fn iconv_encode_per_char(e: TextEncoding, text: &str) -> (Vec<u8>, usize) {
    let q: &[u8] = match e {
        TextEncoding::Utf16Le => &[0x3F, 0],
        TextEncoding::Utf16Be => &[0, 0x3F],
        _ => b"?",
    };
    let (f, t) = (CString::new("UTF-8").unwrap(), CString::new(iconv_name(e)).unwrap());
    let cd = unsafe { iconv_open(t.as_ptr(), f.as_ptr()) };
    assert!(cd as isize != -1);
    let mut out = Vec::new();
    let mut errors = 0;
    let mut buf = [0u8; 256];
    for c in text.chars() {
        let mut bytes = [0u8; 4];
        let s = c.encode_utf8(&mut bytes);
        let mut in_ptr = s.as_mut_ptr() as *mut c_char;
        let mut in_left = s.len();
        let mut out_ptr = buf.as_mut_ptr() as *mut c_char;
        let mut out_left = buf.len();
        let r = unsafe { iconv(cd, &mut in_ptr, &mut in_left, &mut out_ptr, &mut out_left) };
        out.extend_from_slice(&buf[..buf.len() - out_left]);
        if r == usize::MAX {
            errors += 1;
            out.extend_from_slice(q);
        }
    }
    let mut out_ptr = buf.as_mut_ptr() as *mut c_char;
    let mut out_left = buf.len();
    unsafe { iconv(cd, std::ptr::null_mut(), std::ptr::null_mut(), &mut out_ptr, &mut out_left) };
    out.extend_from_slice(&buf[..buf.len() - out_left]);
    unsafe { iconv_close(cd) };
    (out, errors)
}

fn iconv_encode(e: TextEncoding, text: &str) -> (Vec<u8>, usize) {
    let q: &[u8] = match e {
        TextEncoding::Utf16Le => &[0x3F, 0],
        TextEncoding::Utf16Be => &[0, 0x3F],
        _ => b"?",
    };
    swift_iconv("UTF-8", iconv_name(e), text.as_bytes(), q, 0)
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Decodes `input` fed in random pieces.
fn decode_chunked(e: TextEncoding, input: &[u8], rng: &mut Rng) -> (Vec<u8>, usize) {
    let mut d = Decoder::new(e).unwrap();
    let mut out = Vec::new();
    let mut rest = input;
    loop {
        let n = rng.below(rest.len() + 1).min(rng.below(8));
        let (piece, tail) = rest.split_at(n);
        let last = tail.is_empty() && rng.below(2) == 0;
        d.decode(piece, last, &mut |s| {
            out.extend_from_slice(s);
            Ok(())
        })
        .unwrap();
        rest = tail;
        if last {
            break;
        }
        if rest.is_empty() {
            d.decode(&[], true, &mut |s| {
                out.extend_from_slice(s);
                Ok(())
            })
            .unwrap();
            break;
        }
    }
    (out, d.errors())
}

fn encode_chunked(e: TextEncoding, text: &str, rng: &mut Rng) -> (Vec<u8>, usize) {
    let mut enc = Encoder::new(e).unwrap();
    let mut out = Vec::new();
    let mut rest = text.as_bytes();
    while !rest.is_empty() {
        let n = rng.below(rest.len() + 1).min(1 + rng.below(6));
        let (piece, tail) = rest.split_at(n);
        enc.encode(piece, false, &mut |s| {
            out.extend_from_slice(s);
            Ok(())
        })
        .unwrap();
        rest = tail;
    }
    enc.encode(&[], true, &mut |s| {
        out.extend_from_slice(s);
        Ok(())
    })
    .unwrap();
    (out, enc.errors())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

/// Where two outputs first differ, for readable failures on long inputs.
fn first_difference(a: &[u8], b: &[u8]) -> String {
    let i = a.iter().zip(b).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len()));
    let from = i.saturating_sub(12);
    format!("at {i}: [{}] vs [{}]", hex(&a[from..(i + 12).min(a.len())]), hex(&b[from..(i + 12).min(b.len())]))
}

fn check_decode(e: TextEncoding, input: &[u8], rng: &mut Rng) {
    let expected = iconv_decode(e, input);
    let got = decode_all(e, input).unwrap();
    if got != expected {
        panic!(
            "{e:?} decode differs (errors {} vs {}), output {}; input head [{}]",
            got.1,
            expected.1,
            first_difference(&got.0, &expected.0),
            hex(&input[..input.len().min(64)])
        );
    }
    let chunked = decode_chunked(e, input, rng);
    assert_eq!(chunked, expected, "{e:?} chunked decode of [{}]", hex(input));
}

fn check_encode(e: TextEncoding, text: &str, rng: &mut Rng) {
    let expected = iconv_encode_per_char(e, text);
    let got = encode_all(e, text);
    if e == TextEncoding::Iso2022Jp && expected.1 > 0 {
        // Deliberate difference: the core writes `?` in ASCII, iconv in whatever set is active
        // (and after an error iconv's idea of that set is not what it wrote). The output must be
        // iconv's for the text with `?` typed in place of each unencodable character.
        assert_eq!(got.1, expected.1, "{e:?} error count for {text:?}");
        let lossy: String =
            text.chars().map(|c| if iconv_encode_per_char(e, &c.to_string()).1 > 0 { '?' } else { c }).collect();
        assert_eq!(got.0, iconv_encode_per_char(e, &lossy).0, "{e:?} lossy encode of {text:?}");
        assert_eq!(encode_chunked(e, text, rng), got, "{e:?} chunked encode of {text:?}");
        return;
    }
    assert_eq!(got, expected, "{e:?} encode of {text:?} ({})", text.chars().map(|c| format!("U+{:04X}", c as u32)).collect::<Vec<_>>().join(" "));
    let chunked = encode_chunked(e, text, rng);
    assert_eq!(chunked, expected, "{e:?} chunked encode of {text:?}");
}

const TABLE_ENCODINGS: [TextEncoding; 3] = [TextEncoding::ShiftJis, TextEncoding::EucJp, TextEncoding::Windows1252];

#[test]
fn decode_random_bytes_like_iconv() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for e in TABLE_ENCODINGS {
        for _ in 0..20_000 {
            let len = rng.below(12);
            let input: Vec<u8> = (0..len)
                .map(|_| match rng.below(4) {
                    0 => (0x20 + rng.below(0x60)) as u8,
                    1 => (0x80 + rng.below(0x80)) as u8,
                    2 => *rng.pick(&[0x0A, 0x0D, 0x8E, 0x8F, 0x81, 0xA1, 0xFE, 0xFF, 0x80, 0xA0]),
                    _ => rng.below(256) as u8,
                })
                .collect();
            check_decode(e, &input, &mut rng);
        }
    }
}

#[test]
fn decode_utf16_like_iconv() {
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    for e in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
        for _ in 0..20_000 {
            let units = rng.below(8);
            let mut input = Vec::new();
            for _ in 0..units {
                let u: u16 = match rng.below(5) {
                    0 => 0xD800 + rng.below(0x400) as u16,
                    1 => 0xDC00 + rng.below(0x400) as u16,
                    2 => *rng.pick(&[0xFEFF, 0xFFFE, 0xFFFF, 0x0000, 0x000A, 0x000D]),
                    _ => rng.below(0x10000) as u16,
                };
                input.extend_from_slice(&if e == TextEncoding::Utf16Le { u.to_le_bytes() } else { u.to_be_bytes() });
            }
            if rng.below(4) == 0 {
                input.push(rng.below(256) as u8);
            }
            check_decode(e, &input, &mut rng);
        }
    }
}

/// Well-formed ISO-2022-JP (as iconv writes it) decodes exactly like iconv. Malformed input is not
/// compared: Apple's iconv converts 32 characters at a time and, when one of them is incomplete or
/// has no mapping, resets the shift state to ASCII and re-reads the rest as ASCII, which depends on
/// where its batches and the caller's chunks fall. The Rust decoder keeps the state instead.
#[test]
fn decode_iso2022jp_like_iconv() {
    let mut rng = Rng(0x0F0F_1234_5555_AAAA);
    let mut compared = 0;
    for _ in 0..60_000 {
        let len = rng.below(10);
        let text = random_text(&mut rng, len);
        let (bytes, errors) = iconv_encode(TextEncoding::Iso2022Jp, &text);
        if errors == 0 {
            check_decode(TextEncoding::Iso2022Jp, &bytes, &mut rng);
            compared += 1;
        }
    }
    assert!(compared > 5_000, "only {compared} well-formed samples");
}

#[test]
fn decode_malformed_iso2022jp_without_panics() {
    let mut rng = Rng(0x5555_0000_1234_9876);
    let tokens: [&[u8]; 12] = [b"\x1b$B", b"\x1b$@", b"\x1b(B", b"\x1b(J", b"\x1b", b"\x1b$", b"\x1b(", b"\n", b"\x0e", b"\x0f", b"\x8e", b"\x7f"];
    for _ in 0..30_000 {
        let mut input = Vec::new();
        for _ in 0..rng.below(12) {
            match rng.below(4) {
                0 => input.extend_from_slice(rng.pick(&tokens)),
                1 | 2 => input.push((0x21 + rng.below(0x5E)) as u8),
                _ => input.push(rng.below(256) as u8),
            }
        }
        let (whole, errors) = decode_all(TextEncoding::Iso2022Jp, &input).unwrap();
        assert!(std::str::from_utf8(&whole).is_ok());
        assert_eq!(decode_chunked(TextEncoding::Iso2022Jp, &input, &mut rng), (whole, errors), "[{}]", hex(&input));
    }
}

/// Characters to build test strings from: ASCII, controls, the table's characters and others.
fn random_text(rng: &mut Rng, len: usize) -> String {
    const POOL: &str = "aZ09 ~\\\t\n\r\u{7f}¥‾€ŒéÅ™ﬁǅ⁗Ａｱ〜～‖−¢£¬①Ⅰ㈱髙﨑纊亜唖娃阿哀逢腰﨑ⅰ￢∵俠剝𠮷😀\u{3099}が\u{FFFD}\u{0}\u{80}\u{a0}\u{2014}\u{2015}\u{2225}\u{301c}\u{4fe0}\u{555e}\u{9dd7}";
    let pool: Vec<char> = POOL.chars().collect();
    (0..len)
        .map(|_| match rng.below(4) {
            0 => *rng.pick(&pool),
            1 => char::from_u32(0x20 + rng.below(0x5F) as u32).unwrap(),
            2 => char::from_u32(0x3000 + rng.below(0x7000) as u32).unwrap_or('x'),
            _ => loop {
                if let Some(c) = char::from_u32(rng.below(0x30000) as u32) {
                    break c;
                }
            },
        })
        .collect()
}

fn encode_random(e: TextEncoding, seed: u64) {
    let mut rng = Rng(seed);
    for _ in 0..20_000 {
        let len = rng.below(10);
        let text = random_text(&mut rng, len);
        check_encode(e, &text, &mut rng);
    }
}

/// Every scalar of the BMP and the first supplementary plane, in runs, encoded and decoded back.
fn encode_every_scalar(e: TextEncoding) {
    let mut rng = Rng(42);
    let mut text = String::new();
    for c in (0..0x20000u32).filter_map(char::from_u32) {
        text.push(c);
        if text.len() > 4000 {
            check_encode(e, &text, &mut rng);
            // The `?` written for unencodable characters is not a well-formed ISO-2022-JP sequence
            // while shifted (see decode_iso2022jp_like_iconv).
            let (bytes, errors) = encode_all(e, &text);
            if e != TextEncoding::Iso2022Jp || errors == 0 {
                check_decode(e, &bytes, &mut rng);
            }
            text.clear();
        }
    }
    check_encode(e, &text, &mut rng);
}

#[test]
fn encode_cp932_like_iconv() {
    encode_random(TextEncoding::ShiftJis, 1);
    encode_every_scalar(TextEncoding::ShiftJis);
}

#[test]
fn encode_eucjp_like_iconv() {
    encode_random(TextEncoding::EucJp, 2);
    encode_every_scalar(TextEncoding::EucJp);
}

#[test]
fn encode_cp1252_like_iconv() {
    encode_random(TextEncoding::Windows1252, 3);
    encode_every_scalar(TextEncoding::Windows1252);
}

#[test]
fn encode_iso2022jp_like_iconv() {
    encode_random(TextEncoding::Iso2022Jp, 4);
    encode_every_scalar(TextEncoding::Iso2022Jp);
}

/// Where iconv's preference for the previous set shows, the Rust core gives the context-free bytes,
/// which read back as the same text.
#[test]
fn encode_without_the_previous_set_preference() {
    let mut text = "亜".repeat(31);
    text.push('\\');
    let (bytes, errors) = encode_all(TextEncoding::Iso2022Jp, &text);
    assert_eq!(errors, 0);
    assert!(bytes.ends_with(b"\x1b(B\\"), "{}", hex(&bytes[bytes.len() - 8..]));
    assert_eq!(decode_all(TextEncoding::Iso2022Jp, &bytes).unwrap(), (text.into_bytes(), 0));
    // In one iconv call (within its 32-character batch), the backslash goes out as JIS 0x2140.
    let (whole, _) = iconv_encode(TextEncoding::Iso2022Jp, "亜\\");
    assert_eq!(whole, b"\x1b$B0!!@\x1b(B");

    let (bytes, _) = encode_all(TextEncoding::EucJp, "鷗Ⅰ");
    assert_eq!(bytes, [0x8F, 0xEC, 0xBF, 0xAD, 0xB5]);
}

#[test]
fn decode_iso2022jp_revision_announcer_like_iconv() {
    let mut rng = Rng(7);
    for input in [&b"\x1b&@\x1b$B0!\x1b(B"[..], b"\x1b&@A", b"\x1b&@\x1b(B", b"a\x1b&@\x1b$B0!\x1b(Bz\n"] {
        check_decode(TextEncoding::Iso2022Jp, input, &mut rng);
    }
}

#[test]
fn encode_utf16_like_iconv() {
    encode_random(TextEncoding::Utf16Le, 5);
    encode_random(TextEncoding::Utf16Be, 6);
}
