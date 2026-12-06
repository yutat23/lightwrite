//! Character-level (UAX #29 extended grapheme cluster) and Sakura-style script-class
//! word navigation over [`PieceTable`].

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::piece::PieceTable;

const GRAPHEME_WINDOW: usize = 128;
const WORD_WINDOW: usize = 4096;

/// Character-class based word boundaries (Sakura-style: runs of the same script class form a word).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CharClass {
    Space,
    Newline,
    Word,
    Hiragana,
    Katakana,
    Kanji,
    FullwidthWord,
    Symbol,
}

impl CharClass {
    /// Classifies a Unicode scalar value (`u32`), matching Swift `CharClass.init(_:)`.
    pub fn of(v: u32) -> Self {
        match v {
            10 => Self::Newline,
            9 | 32 | 0x3000 => Self::Space,
            0x30..=0x39
            | 0x41..=0x5A
            | 0x61..=0x7A
            | 0x5F
            | 0xC0..=0x24F
            | 0x370..=0x3FF
            | 0x400..=0x4FF => Self::Word,
            0x3041..=0x309F => Self::Hiragana,
            0x30A0..=0x30FF | 0xFF66..=0xFF9F | 0x31F0..=0x31FF => Self::Katakana,
            0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3005
            | 0x3006
            | 0x20000..=0x2FFFF => Self::Kanji,
            0xFF10..=0xFF19 | 0xFF21..=0xFF3A | 0xFF41..=0xFF5A => Self::FullwidthWord,
            _ => {
                if crate::unicode_tables::is_alphabetic(v) {
                    Self::Word
                } else {
                    Self::Symbol
                }
            }
        }
    }

    /// Classifies a Rust `char`.
    #[inline]
    pub fn of_char(c: char) -> Self {
        Self::of(c as u32)
    }
}

/// Namespace mirroring Swift `TextNavigation` for character and word movement.
pub struct TextNavigation;

impl TextNavigation {
    #[inline]
    pub fn next_character(table: &PieceTable, offset: usize) -> usize {
        next_character(table, offset)
    }

    #[inline]
    pub fn previous_character(table: &PieceTable, offset: usize) -> usize {
        previous_character(table, offset)
    }

    #[inline]
    pub fn snap_to_character(table: &PieceTable, offset: usize) -> usize {
        snap_to_character(table, offset)
    }

    #[inline]
    pub fn next_word(table: &PieceTable, offset: usize) -> usize {
        next_word(table, offset)
    }

    #[inline]
    pub fn previous_word(table: &PieceTable, offset: usize) -> usize {
        previous_word(table, offset)
    }

    #[inline]
    pub fn word_range(table: &PieceTable, offset: usize) -> Range<usize> {
        word_range(table, offset)
    }
}

/// Byte offset after the extended grapheme cluster starting at `offset`.
pub fn next_character(table: &PieceTable, offset: usize) -> usize {
    let len = table.len();
    if offset >= len {
        return len;
    }
    let mut end = len.min(offset + GRAPHEME_WINDOW);
    while end < len && table.byte_at(end) & 0xC0 == 0x80 {
        end += 1;
    }
    let bytes = table.bytes_in(offset..end);
    let valid_prefix = match std::str::from_utf8(&bytes) {
        Ok(s) => s,
        Err(e) => {
            if e.valid_up_to() == 0 {
                return (offset + 1).min(len);
            }
            // SAFETY: `0..e.valid_up_to()` is guaranteed valid UTF-8 by `Utf8Error`.
            std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap()
        }
    };
    match valid_prefix.graphemes(true).next() {
        Some(first) => offset + first.len(),
        None => (offset + 1).min(len),
    }
}

/// Byte offset of the start of the extended grapheme cluster ending at `offset`.
pub fn previous_character(table: &PieceTable, offset: usize) -> usize {
    let offset = offset.min(table.len());
    if offset == 0 {
        return 0;
    }
    let start = offset.saturating_sub(GRAPHEME_WINDOW);
    let bytes = table.bytes_in(start..offset);
    let mut k = 0usize;
    while k < bytes.len() && bytes[k] & 0xC0 == 0x80 {
        k += 1;
    }
    let tail = &bytes[k..];
    if tail.is_empty() {
        return offset - 1;
    }
    match std::str::from_utf8(tail) {
        Ok(s) => match s.graphemes(true).next_back() {
            Some(last) => offset - last.len(),
            None => offset - 1,
        },
        Err(e) => {
            if e.error_len().is_none() {
                // `offset` landed mid-UTF-8 sequence; return the start of that incomplete sequence.
                return start + k + e.valid_up_to();
            }
            // Fall back safely on unexpected invalid UTF-8 bytes without underflowing.
            let mut cur = offset - 1;
            while cur > start + k && bytes[cur - start] & 0xC0 == 0x80 {
                cur -= 1;
            }
            cur
        }
    }
}

/// Nearest extended grapheme cluster boundary at or before `offset`.
pub fn snap_to_character(table: &PieceTable, offset: usize) -> usize {
    let len = table.len();
    if offset == 0 {
        return 0;
    }
    if offset >= len {
        return len;
    }
    // First back up to a UTF-8 scalar boundary if `offset` lies inside a multi-byte sequence.
    let mut scalar_pos = offset;
    while scalar_pos > 0 && table.byte_at(scalar_pos) & 0xC0 == 0x80 {
        scalar_pos -= 1;
    }
    if scalar_pos == 0 {
        return 0;
    }
    let prev = previous_character(table, scalar_pos);
    let next = next_character(table, prev);
    if next <= scalar_pos {
        scalar_pos
    } else {
        prev
    }
}

/// Decodes one UTF-8 scalar at `i`. Invalid bytes decode as U+FFFD with length 1
/// (matching Swift `decodeUTF8`).
#[inline]
fn decode_utf8(bytes: &[u8], i: usize) -> (u32, usize) {
    let n = bytes.len();
    let b0 = bytes[i] as u32;
    if b0 < 0x80 {
        return (b0, 1);
    }
    if b0 < 0xE0 {
        if i + 1 < n && b0 >= 0xC2 {
            return (((b0 & 0x1F) << 6) | (bytes[i + 1] as u32 & 0x3F), 2);
        }
    } else if b0 < 0xF0 {
        if i + 2 < n {
            return (
                ((b0 & 0x0F) << 12)
                    | ((bytes[i + 1] as u32 & 0x3F) << 6)
                    | (bytes[i + 2] as u32 & 0x3F),
                3,
            );
        }
    } else if i + 3 < n {
        return (
            ((b0 & 0x07) << 18)
                | ((bytes[i + 1] as u32 & 0x3F) << 12)
                | ((bytes[i + 2] as u32 & 0x3F) << 6)
                | (bytes[i + 3] as u32 & 0x3F),
            4,
        );
    }
    (0xFFFD, 1)
}

fn scalars(table: &PieceTable, range: Range<usize>) -> Vec<(u32, usize)> {
    let bytes = table.bytes_in(range.clone());
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let (v, len) = decode_utf8(&bytes, i);
        out.push((v, range.start + i));
        i += len;
    }
    out
}

/// Byte offset of the start of the next word (skips the current script-class run, then spaces).
pub fn next_word(table: &PieceTable, offset: usize) -> usize {
    let len = table.len();
    if offset >= len {
        return len;
    }
    let line = table.line_at(offset);
    let line_end = table.line_end(line);
    if offset == line_end {
        return offset + 1;
    }
    let mut limit = line_end.min(offset + WORD_WINDOW);
    while limit < line_end && table.byte_at(limit) & 0xC0 == 0x80 {
        limit += 1;
    }
    let sc = scalars(table, offset..limit);
    let Some(&(first_scalar, _)) = sc.first() else {
        return line_end;
    };
    let cls = CharClass::of(first_scalar);
    let mut i = 0usize;
    while i < sc.len() && CharClass::of(sc[i].0) == cls {
        i += 1;
    }
    while i < sc.len() && CharClass::of(sc[i].0) == CharClass::Space && cls != CharClass::Space {
        i += 1;
    }
    if i < sc.len() {
        sc[i].1
    } else {
        limit
    }
}

/// Byte offset of the start of the previous word.
pub fn previous_word(table: &PieceTable, offset: usize) -> usize {
    let offset = offset.min(table.len());
    if offset == 0 {
        return 0;
    }
    let line = table.line_at(offset);
    let line_start = table.line_start(line);
    if offset == line_start {
        return offset - 1;
    }
    let mut start = line_start.max(offset.saturating_sub(WORD_WINDOW));
    while start > line_start && table.byte_at(start) & 0xC0 == 0x80 {
        start -= 1;
    }
    let sc = scalars(table, start..offset);
    let mut end = sc.len();
    while end > 0 && CharClass::of(sc[end - 1].0) == CharClass::Space {
        end -= 1;
    }
    if end == 0 {
        return start;
    }
    let mut i = end - 1;
    let cls = CharClass::of(sc[i].0);
    while i > 0 && CharClass::of(sc[i - 1].0) == cls {
        i -= 1;
    }
    sc[i].1
}

/// Byte range of the word around `offset` (for double-click selection).
pub fn word_range(table: &PieceTable, offset: usize) -> Range<usize> {
    let offset = offset.min(table.len());
    let line = table.line_at(offset);
    let lr = table.line_range(line);
    if lr.is_empty() {
        return offset..offset;
    }
    let a = lr.start.max(offset.saturating_sub(WORD_WINDOW));
    let mut b = lr.end.min(offset + WORD_WINDOW);
    while b < lr.end && table.byte_at(b) & 0xC0 == 0x80 {
        b += 1;
    }
    let mut start = a;
    while start > lr.start && table.byte_at(start) & 0xC0 == 0x80 {
        start -= 1;
    }
    let sc = scalars(table, start..b);
    if sc.is_empty() {
        return offset..offset;
    }
    let mut idx = sc.iter().rposition(|&(_, pos)| pos <= offset).unwrap_or(0);
    if offset == lr.end && idx > 0 {
        idx = sc.len() - 1;
    }
    let cls = CharClass::of(sc[idx].0);
    let mut lo = idx;
    let mut hi = idx;
    while lo > 0 && CharClass::of(sc[lo - 1].0) == cls {
        lo -= 1;
    }
    while hi + 1 < sc.len() && CharClass::of(sc[hi + 1].0) == cls {
        hi += 1;
    }
    let end = if hi + 1 < sc.len() { sc[hi + 1].1 } else { b };
    sc[lo].1..end
}
