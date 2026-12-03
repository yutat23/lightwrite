//! Conversion between the supported encodings and UTF-8.
//!
//! The Swift app converts with the system iconv (macOS citrus). To convert identically, the
//! tables in `core/data/` are generated from that iconv by `scripts/gen-encoding-tables.c`, and
//! the error handling follows Swift's `IconvConverter`:
//! - decoding: an invalid sequence becomes U+FFFD and one unit (1 byte, 2 for UTF-16) is skipped;
//!   an incomplete sequence at the end of the input becomes one U+FFFD.
//! - encoding: a character the target cannot represent becomes `?` (one error each).
//!
//! UTF-8 itself is not handled here (the loader repairs it in place).

use std::io;
use std::sync::OnceLock;

use crate::load::TextEncoding;

const REPLACEMENT: &[u8] = "\u{FFFD}".as_bytes();
const INVALID: u32 = 0xFFFF_FFFF;
const EMPTY: u32 = 0xFFFF_FFFE;
const MORE: u32 = 0x8000_0000;
const OUT_FLUSH: usize = 64 * 1024;

/// A byte → Unicode trie (see the generator for the format).
struct DecodeTable {
    nodes: Vec<u32>,
    /// Bytes below 0x80 decode to themselves.
    ascii_identity: bool,
}

impl DecodeTable {
    fn parse(data: &[u8]) -> Self {
        let nodes: Vec<u32> = data.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        let ascii_identity = (0..0x80u32).all(|b| nodes[b as usize] == b);
        Self { nodes, ascii_identity }
    }
}

/// Unicode → bytes, as a page table over the scalar range.
struct EncodeTable {
    /// ASCII encodes to itself.
    ascii_identity: bool,
    /// 0x1100 pages of 256 entries; 0 = no page. Entries: (len << 24) | offset into `bytes`, 0 = none.
    pages: Vec<Option<Box<[u32; 256]>>>,
    bytes: Vec<u8>,
}

impl EncodeTable {
    fn parse(data: &[u8]) -> Self {
        let word = |i: usize| u32::from_le_bytes([data[i * 4], data[i * 4 + 1], data[i * 4 + 2], data[i * 4 + 3]]);
        let count = word(0) as usize;
        let bytes = data[4 + count * 8..].to_vec();
        let mut pages: Vec<Option<Box<[u32; 256]>>> = (0..0x1100).map(|_| None).collect();
        for k in 0..count {
            let scalar = word(1 + 2 * k);
            let packed = word(2 + 2 * k);
            let page = pages[(scalar >> 8) as usize].get_or_insert_with(|| Box::new([0; 256]));
            page[(scalar & 0xFF) as usize] = packed;
        }
        let mut t = Self { ascii_identity: false, pages, bytes };
        t.ascii_identity = (0..0x80u32).all(|c| t.get(c) == Some(&[c as u8][..]));
        t
    }

    #[inline]
    fn get(&self, scalar: u32) -> Option<&[u8]> {
        let page = self.pages.get((scalar >> 8) as usize)?.as_ref()?;
        let packed = page[(scalar & 0xFF) as usize];
        if packed == 0 {
            return None;
        }
        let off = (packed & 0x00FF_FFFF) as usize;
        Some(&self.bytes[off..off + (packed >> 24) as usize])
    }
}

macro_rules! table {
    ($name:ident, $ty:ident, $file:literal) => {
        fn $name() -> &'static $ty {
            static T: OnceLock<$ty> = OnceLock::new();
            T.get_or_init(|| $ty::parse(include_bytes!(concat!("../data/", $file))))
        }
    };
}

table!(cp932_dec, DecodeTable, "cp932.dec");
table!(eucjpms_dec, DecodeTable, "eucjpms.dec");
table!(cp1252_dec, DecodeTable, "cp1252.dec");
table!(jis0208_dec, DecodeTable, "iso2022jp-0208.dec");
table!(jis0208_1978_dec, DecodeTable, "iso2022jp-0208-1978.dec");
table!(roman_dec, DecodeTable, "iso2022jp-roman.dec");
table!(cp932_enc, EncodeTable, "cp932.enc");
table!(eucjpms_enc, EncodeTable, "eucjpms.enc");
table!(cp1252_enc, EncodeTable, "cp1252.enc");
table!(jis0208_enc, EncodeTable, "iso2022jp-0208.enc");
table!(jis0208_1978_enc, EncodeTable, "iso2022jp-0208-1978.enc");
table!(roman_enc, EncodeTable, "iso2022jp-roman.enc");

/// ISO-2022-JP character sets (G0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Iso2022Set {
    Ascii,
    Roman,
    Jis0208,
    Jis0208_1978,
}

impl Iso2022Set {
    fn escape(self) -> &'static [u8] {
        match self {
            Iso2022Set::Ascii => b"\x1b(B",
            Iso2022Set::Roman => b"\x1b(J",
            Iso2022Set::Jis0208 => b"\x1b$B",
            Iso2022Set::Jis0208_1978 => b"\x1b$@",
        }
    }

    fn decode_table(self) -> Option<&'static DecodeTable> {
        match self {
            Iso2022Set::Ascii => None,
            Iso2022Set::Roman => Some(roman_dec()),
            Iso2022Set::Jis0208 => Some(jis0208_dec()),
            Iso2022Set::Jis0208_1978 => Some(jis0208_1978_dec()),
        }
    }

    /// Bytes for `c` in this set, if it has it.
    fn encode(self, c: u32) -> Option<&'static [u8]> {
        match self {
            Iso2022Set::Ascii => (c < 0x80).then(|| &ASCII_BYTES[c as usize..c as usize + 1]),
            Iso2022Set::Roman => roman_enc().get(c),
            Iso2022Set::Jis0208 => jis0208_enc().get(c),
            Iso2022Set::Jis0208_1978 => jis0208_1978_enc().get(c),
        }
    }
}

static ASCII_BYTES: [u8; 128] = {
    let mut a = [0u8; 128];
    let mut i = 0;
    while i < 128 {
        a[i] = i as u8;
        i += 1;
    }
    a
};

/// Result of decoding one character at the start of a byte slice.
enum Step {
    /// A scalar and the number of bytes it took.
    Char(u32, usize),
    /// Bytes consumed without output (shift sequences).
    Skip(usize),
    /// Invalid at the first byte.
    Invalid,
    /// The slice ends inside a sequence.
    Incomplete,
}

#[derive(Clone, Copy)]
enum DecodeKind {
    Table(&'static DecodeTable),
    Utf16 { big_endian: bool },
    Iso2022Jp,
}

/// Streaming decoder to UTF-8.
pub struct Decoder {
    kind: DecodeKind,
    /// Bytes of an incomplete sequence carried over from the previous call.
    pending: Vec<u8>,
    /// ISO-2022-JP: the set designated to G0; `None` for one ISO-2022-JP does not have.
    g0: Option<Iso2022Set>,
    errors: usize,
    out: Vec<u8>,
}

impl Decoder {
    /// `None` for UTF-8 (repaired by the loader instead).
    pub fn new(encoding: TextEncoding) -> Option<Self> {
        let kind = match encoding {
            TextEncoding::Utf8 => return None,
            TextEncoding::Utf16Le => DecodeKind::Utf16 { big_endian: false },
            TextEncoding::Utf16Be => DecodeKind::Utf16 { big_endian: true },
            TextEncoding::ShiftJis => DecodeKind::Table(cp932_dec()),
            TextEncoding::EucJp => DecodeKind::Table(eucjpms_dec()),
            TextEncoding::Windows1252 => DecodeKind::Table(cp1252_dec()),
            TextEncoding::Iso2022Jp => DecodeKind::Iso2022Jp,
        };
        Some(Self { kind, pending: Vec::new(), g0: Some(Iso2022Set::Ascii), errors: 0, out: Vec::with_capacity(OUT_FLUSH + 64) })
    }

    /// Number of replaced sequences so far.
    pub fn errors(&self) -> usize {
        self.errors
    }

    /// Decodes `input`; `last` marks the end of the text. UTF-8 goes to `emit` in pieces.
    pub fn decode<F>(&mut self, mut input: &[u8], last: bool, emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        if !self.pending.is_empty() {
            // Resolve the carried-over sequence with a few more bytes (sequences are at most 4 long).
            let take = input.len().min(16);
            let mut tmp = std::mem::take(&mut self.pending);
            let carried = tmp.len();
            tmp.extend_from_slice(&input[..take]);
            let used = self.run(&tmp, last && take == input.len(), emit)?;
            if used < carried {
                // Still incomplete (the input was short).
                self.pending = tmp.split_off(used);
                return self.flush(emit);
            }
            input = &input[used - carried..];
        }
        let used = self.run(input, last, emit)?;
        self.pending.extend_from_slice(&input[used..]);
        self.flush(emit)
    }

    /// Decodes as much of `data` as possible; returns the bytes used. Without `last`, an incomplete
    /// sequence at the end is left unused; with it, it becomes one U+FFFD.
    fn run<F>(&mut self, data: &[u8], last: bool, emit: &mut F) -> io::Result<usize>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        let mut i = 0;
        let unit = match self.kind {
            DecodeKind::Utf16 { .. } => 2,
            _ => 1,
        };
        while i < data.len() {
            if let DecodeKind::Table(t) = self.kind {
                if t.ascii_identity && data[i] < 0x80 {
                    let run = data[i..].iter().position(|&b| b >= 0x80).unwrap_or(data.len() - i);
                    self.push_run(&data[i..i + run], emit)?;
                    i += run;
                    continue;
                }
            }
            match self.step(&data[i..], last) {
                Step::Char(c, n) => {
                    let mut buf = [0u8; 4];
                    let s = char::from_u32(c).unwrap_or('\u{FFFD}').encode_utf8(&mut buf);
                    self.push(s.as_bytes(), emit)?;
                    i += n;
                }
                Step::Skip(n) => i += n,
                Step::Invalid => {
                    self.errors += 1;
                    self.push(REPLACEMENT, emit)?;
                    i += unit.min(data.len() - i);
                }
                Step::Incomplete => {
                    if !last {
                        return Ok(i);
                    }
                    self.errors += 1;
                    self.push(REPLACEMENT, emit)?;
                    return Ok(data.len());
                }
            }
        }
        Ok(i)
    }

    fn step(&mut self, b: &[u8], last: bool) -> Step {
        match self.kind {
            DecodeKind::Table(t) => walk(t, b),
            DecodeKind::Utf16 { big_endian } => {
                let unit = |k: usize| {
                    let (x, y) = (b[k] as u32, b[k + 1] as u32);
                    if big_endian { x << 8 | y } else { y << 8 | x }
                };
                if b.len() < 2 {
                    return Step::Incomplete;
                }
                let u = unit(0);
                match u {
                    0xD800..=0xDBFF => {
                        if b.len() < 4 {
                            return Step::Incomplete;
                        }
                        let v = unit(2);
                        if (0xDC00..=0xDFFF).contains(&v) {
                            Step::Char(0x10000 + ((u - 0xD800) << 10) + (v - 0xDC00), 4)
                        } else {
                            Step::Invalid
                        }
                    }
                    0xDC00..=0xDFFF => Step::Invalid,
                    _ => Step::Char(u, 2),
                }
            }
            DecodeKind::Iso2022Jp => self.step_iso2022jp(b, last),
        }
    }

    /// One step of ISO-2022-JP, after citrus `_ISO2022_sgetwchar` restricted to the sets of ISO-2022-JP.
    /// `last`: `b` runs to the end of the text.
    fn step_iso2022jp(&mut self, b: &[u8], last: bool) -> Step {
        let c = b[0];
        if c == 0x1B {
            return match parse_designation(b) {
                Designation::Incomplete => Step::Incomplete,
                Designation::None => Step::Char(0x1B, 1),
                Designation::Other(len) => Step::Skip(len),
                Designation::G0(len, Some(set)) => {
                    self.g0 = Some(set);
                    Step::Skip(len)
                }
                Designation::G0(len, None) => match b.get(len) {
                    // A set ISO-2022-JP does not have (e.g. ESC ( I, JIS X 0201 katakana). iconv fails
                    // on the escape sequence together with the character after it, and goes on in ASCII.
                    None if !last => Step::Incomplete,
                    Some(&next) if (0x21..=0x7E).contains(&next) => {
                        self.g0 = Some(Iso2022Set::Ascii);
                        Step::Invalid
                    }
                    _ => {
                        self.g0 = None;
                        Step::Skip(len)
                    }
                },
            };
        }
        if c == 0x0E || c == 0x0F {
            return Step::Skip(1);
        }
        if c >= 0x80 {
            return Step::Invalid;
        }
        // Controls, space and DEL are always themselves.
        if !(0x21..=0x7E).contains(&c) {
            return Step::Char(c as u32, 1);
        }
        let Some(set) = self.g0 else {
            // A character in an unsupported set: iconv starts over in ASCII from it.
            self.g0 = Some(Iso2022Set::Ascii);
            return Step::Char(c as u32, 1);
        };
        let Some(table) = set.decode_table() else { return Step::Char(c as u32, 1) };
        if set == Iso2022Set::Roman {
            return walk(table, b);
        }
        if b.len() < 2 {
            return Step::Incomplete;
        }
        if !(0x21..=0x7E).contains(&b[1]) {
            // Not a 94×94 pair: citrus passes the first byte through.
            return Step::Char(c as u32, 1);
        }
        walk(table, b)
    }

    #[inline]
    fn push<F>(&mut self, bytes: &[u8], emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        self.out.extend_from_slice(bytes);
        if self.out.len() >= OUT_FLUSH {
            self.flush(emit)?;
        }
        Ok(())
    }

    /// Like `push`, but hands a long run to `emit` directly instead of copying it.
    fn push_run<F>(&mut self, bytes: &[u8], emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        if bytes.len() < OUT_FLUSH {
            return self.push(bytes, emit);
        }
        self.flush(emit)?;
        emit(bytes)
    }

    fn flush<F>(&mut self, emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        if !self.out.is_empty() {
            emit(&self.out)?;
            self.out.clear();
        }
        Ok(())
    }
}

enum Designation {
    /// Not an escape sequence citrus knows: the ESC is an ordinary character.
    None,
    /// A prefix of one: more bytes are needed.
    Incomplete,
    /// Designates G0, to a set of ISO-2022-JP or (`None`) another one; the length of the sequence.
    G0(usize, Option<Iso2022Set>),
    /// Designates G1–G3, which ISO-2022-JP text never invokes.
    Other(usize),
}

/// Parses the designation sequences of citrus' `seqtable` at `b[0] == ESC`:
/// ESC I F (94/96 sets, I = ( ) * + , - . /), ESC I I' F, ESC $ F (F = @ A B), ESC $ I F,
/// ESC & F ESC $ F.
fn parse_designation(b: &[u8]) -> Designation {
    let is_final = |x: u8| (0x30..=0x7F).contains(&x);
    let is_interm = |x: u8| (0x20..=0x2F).contains(&x);
    let plane = |x: u8| match x {
        b'(' | b',' => Some(0),
        b')' | b'*' | b'+' | b'-' | b'.' | b'/' => Some(1),
        _ => None,
    };
    let Some(&b1) = b.get(1) else { return Designation::Incomplete };
    let Some(&b2) = b.get(2) else {
        return if b1 == b'$' || b1 == b'&' || plane(b1).is_some() { Designation::Incomplete } else { Designation::None };
    };
    let result = |len: usize, g: usize, set: Option<Iso2022Set>| if g == 0 { Designation::G0(len, set) } else { Designation::Other(len) };
    if b1 == b'&' {
        // ESC & F ESC $ F': a revision announcer (ESC & @ for JIS X 0208-1990) and the designation.
        let pattern = |k: usize, x: u8| match k {
            2 => is_final(x),
            3 => x == 0x1B,
            4 => x == b'$',
            _ => matches!(x, b'@' | b'A' | b'B'),
        };
        for k in 2..6 {
            match b.get(k) {
                None => return Designation::Incomplete,
                Some(&x) if !pattern(k, x) => return Designation::None,
                _ => {}
            }
        }
        let set = match b[5] {
            b'@' => Some(Iso2022Set::Jis0208_1978),
            b'B' => Some(Iso2022Set::Jis0208),
            _ => None,
        };
        return Designation::G0(6, set);
    }
    if b1 == b'$' {
        if matches!(b2, b'@' | b'A' | b'B') {
            let set = match b2 {
                b'@' => Some(Iso2022Set::Jis0208_1978),
                b'B' => Some(Iso2022Set::Jis0208),
                _ => None,
            };
            return Designation::G0(3, set);
        }
        let Some(g) = plane(b2) else { return Designation::None };
        let Some(&f) = b.get(3) else { return Designation::Incomplete };
        if !is_final(f) {
            return Designation::None;
        }
        let set = match (b2, f) {
            (b'(', b'@') => Some(Iso2022Set::Jis0208_1978),
            (b'(', b'B') => Some(Iso2022Set::Jis0208),
            _ => None,
        };
        return result(4, g, set);
    }
    let Some(g) = plane(b1) else { return Designation::None };
    if is_final(b2) {
        let set = match (b1, b2) {
            (b'(', b'B') => Some(Iso2022Set::Ascii),
            (b'(', b'J') => Some(Iso2022Set::Roman),
            _ => None,
        };
        return result(3, g, set);
    }
    if is_interm(b2) {
        let Some(&f) = b.get(3) else { return Designation::Incomplete };
        if is_final(f) {
            return result(4, g, None);
        }
    }
    Designation::None
}

#[inline]
fn walk(t: &DecodeTable, b: &[u8]) -> Step {
    let mut node = 0usize;
    for (k, &byte) in b.iter().enumerate() {
        let v = t.nodes[node * 256 + byte as usize];
        match v {
            INVALID => return Step::Invalid,
            EMPTY => return Step::Skip(k + 1),
            _ if v & MORE != 0 => node = (v & !MORE) as usize,
            _ => return Step::Char(v, k + 1),
        }
    }
    Step::Incomplete
}

#[derive(Clone, Copy)]
enum EncodeKind {
    Table(&'static EncodeTable),
    Utf16 { big_endian: bool },
    Iso2022Jp,
}

/// Streaming encoder from UTF-8. The input must be valid UTF-8 (the text buffer always is),
/// but it may be split anywhere between calls.
///
/// Each character gets the bytes iconv gives it on its own. Within one call, iconv also prefers
/// the character set used just before (EUC-JP-MS: JIS X 0212 for Ⅰ after 鷗; ISO-2022-JP: 0x2140
/// for `\` after a kanji, which reads back as U+FF3C), but only inside its 32-character batches,
/// so the Swift app's output for those characters depends on where its pieces and batches end.
/// The Rust core does not reproduce that.
pub struct Encoder {
    kind: EncodeKind,
    pending: Vec<u8>,
    /// ISO-2022-JP: the set the output is in. A `?` for an unencodable character is always
    /// written in ASCII (iconv and Swift write it in the current set; see `push_replacement`).
    shifted: Iso2022Set,
    errors: usize,
    out: Vec<u8>,
}

impl Encoder {
    /// `None` for UTF-8 (written as is).
    pub fn new(encoding: TextEncoding) -> Option<Self> {
        let kind = match encoding {
            TextEncoding::Utf8 => return None,
            TextEncoding::Utf16Le => EncodeKind::Utf16 { big_endian: false },
            TextEncoding::Utf16Be => EncodeKind::Utf16 { big_endian: true },
            TextEncoding::ShiftJis => EncodeKind::Table(cp932_enc()),
            TextEncoding::EucJp => EncodeKind::Table(eucjpms_enc()),
            TextEncoding::Windows1252 => EncodeKind::Table(cp1252_enc()),
            TextEncoding::Iso2022Jp => EncodeKind::Iso2022Jp,
        };
        Some(Self {
            kind,
            pending: Vec::new(),
            shifted: Iso2022Set::Ascii,
            errors: 0,
            out: Vec::with_capacity(OUT_FLUSH + 64),
        })
    }

    /// Number of characters replaced with `?` so far.
    pub fn errors(&self) -> usize {
        self.errors
    }

    /// Encodes UTF-8 `input`; `last` marks the end (ISO-2022-JP then returns to ASCII).
    pub fn encode<F>(&mut self, input: &[u8], last: bool, emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        let mut rest = input;
        if !self.pending.is_empty() {
            let need = utf8_len(self.pending[0]) - self.pending.len();
            let take = need.min(rest.len());
            self.pending.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if take == need {
                let seq = std::mem::take(&mut self.pending);
                self.encode_valid(std::str::from_utf8(&seq).unwrap_or("\u{FFFD}"), emit)?;
            }
        }
        if self.pending.is_empty() {
            let (valid, tail) = split_incomplete_tail(rest);
            self.encode_valid(std::str::from_utf8(valid).unwrap_or("\u{FFFD}"), emit)?;
            self.pending.extend_from_slice(tail);
        }
        if last {
            if !self.pending.is_empty() {
                // Truncated input: one replacement, like iconv's EINVAL at the end.
                self.pending.clear();
                self.errors += 1;
                self.push_replacement(emit)?;
            }
            if matches!(self.kind, EncodeKind::Iso2022Jp) && self.shifted != Iso2022Set::Ascii {
                self.push(Iso2022Set::Ascii.escape(), emit)?;
                self.shifted = Iso2022Set::Ascii;
            }
        }
        self.flush(emit)
    }

    fn encode_valid<F>(&mut self, s: &str, emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        match self.kind {
            EncodeKind::Table(t) => {
                let mut bytes = s.as_bytes();
                while !bytes.is_empty() {
                    let run = bytes.iter().position(|&b| b >= 0x80).unwrap_or(bytes.len());
                    if run > 0 && t.ascii_identity {
                        self.push_run(&bytes[..run], emit)?;
                        bytes = &bytes[run..];
                        continue;
                    }
                    let ch = std::str::from_utf8(&bytes[..utf8_len(bytes[0]).min(bytes.len())]).ok().and_then(|c| c.chars().next());
                    let len = ch.map_or(1, char::len_utf8);
                    match ch.and_then(|c| t.get(c as u32)) {
                        Some(enc) => self.push(enc, emit)?,
                        None => {
                            self.errors += 1;
                            self.push_replacement(emit)?;
                        }
                    }
                    bytes = &bytes[len..];
                }
            }
            EncodeKind::Utf16 { big_endian } => {
                for c in s.chars() {
                    let mut units = [0u16; 2];
                    for &u in c.encode_utf16(&mut units).iter() {
                        let b = if big_endian { u.to_be_bytes() } else { u.to_le_bytes() };
                        self.push(&b, emit)?;
                    }
                }
            }
            EncodeKind::Iso2022Jp => {
                for c in s.chars() {
                    self.encode_iso2022jp(c as u32, emit)?;
                }
            }
        }
        Ok(())
    }

    fn encode_iso2022jp<F>(&mut self, c: u32, emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        // Controls always go out in ASCII; other characters in the first set that has them.
        let found = if c < 0x20 {
            Some((Iso2022Set::Ascii, &ASCII_BYTES[c as usize..c as usize + 1]))
        } else {
            [Iso2022Set::Ascii, Iso2022Set::Roman, Iso2022Set::Jis0208, Iso2022Set::Jis0208_1978]
                .into_iter()
                .find_map(|set| set.encode(c).map(|b| (set, b)))
        };
        let Some((set, bytes)) = found else {
            self.errors += 1;
            return self.push_replacement(emit);
        };
        if self.shifted != set {
            self.push(set.escape(), emit)?;
            self.shifted = set;
        }
        self.push(bytes, emit)
    }

    fn push_replacement<F>(&mut self, emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        // `?` goes out in ASCII, as if typed. iconv (and Swift) write it in whatever set is active,
        // so in JIS X 0208 it pairs with the next byte and garbles the following character.
        if matches!(self.kind, EncodeKind::Iso2022Jp) && self.shifted != Iso2022Set::Ascii {
            self.push(Iso2022Set::Ascii.escape(), emit)?;
            self.shifted = Iso2022Set::Ascii;
        }
        let q: &[u8] = match self.kind {
            EncodeKind::Utf16 { big_endian: false } => &[0x3F, 0],
            EncodeKind::Utf16 { big_endian: true } => &[0, 0x3F],
            _ => b"?",
        };
        self.push(q, emit)
    }

    #[inline]
    fn push<F>(&mut self, bytes: &[u8], emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        self.out.extend_from_slice(bytes);
        if self.out.len() >= OUT_FLUSH {
            self.flush(emit)?;
        }
        Ok(())
    }

    /// Like `push`, but hands a long run to `emit` directly instead of copying it.
    fn push_run<F>(&mut self, bytes: &[u8], emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        if bytes.len() < OUT_FLUSH {
            return self.push(bytes, emit);
        }
        self.flush(emit)?;
        emit(bytes)
    }

    fn flush<F>(&mut self, emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        if !self.out.is_empty() {
            emit(&self.out)?;
            self.out.clear();
        }
        Ok(())
    }
}

fn utf8_len(b: u8) -> usize {
    match b {
        0xF0.. => 4,
        0xE0.. => 3,
        0xC0.. => 2,
        _ => 1,
    }
}

/// Splits valid UTF-8 into the complete characters and a trailing incomplete one.
fn split_incomplete_tail(b: &[u8]) -> (&[u8], &[u8]) {
    let start = b.len().saturating_sub(3);
    for i in (start..b.len()).rev() {
        if b[i] & 0xC0 != 0x80 {
            if i + utf8_len(b[i]) > b.len() {
                return b.split_at(i);
            }
            break;
        }
    }
    (b, &[])
}

/// Decodes a whole byte slice (BOM already removed) of an encoding other than UTF-8.
/// Returns the UTF-8 and the number of replaced sequences.
pub fn decode_all(encoding: TextEncoding, data: &[u8]) -> Option<(Vec<u8>, usize)> {
    let mut d = Decoder::new(encoding)?;
    let mut out = Vec::with_capacity(data.len() * 3 / 2);
    d.decode(data, true, &mut |s| {
        out.extend_from_slice(s);
        Ok(())
    })
    .expect("writing to a Vec does not fail");
    Some((out, d.errors()))
}

/// Encodes valid UTF-8 text. Returns the bytes and the number of characters replaced with `?`.
pub fn encode_all(encoding: TextEncoding, text: &str) -> (Vec<u8>, usize) {
    let Some(mut e) = Encoder::new(encoding) else { return (text.as_bytes().to_vec(), 0) };
    let mut out = Vec::with_capacity(text.len());
    e.encode(text.as_bytes(), true, &mut |s| {
        out.extend_from_slice(s);
        Ok(())
    })
    .expect("writing to a Vec does not fail");
    (out, e.errors())
}
