//! Byte storage (owned or memory-mapped) with a parallel 16 KiB block index
//! for O(log N) line and UTF-16 offset queries.

use std::ops::Range;

use memmap2::Mmap;
use rayon::prelude::*;

#[cfg(windows)]
use std::fs::File;

/// Log2 of the index block size (16 KiB). A lookup scans at most one block, and the index costs
/// 16 bytes per block (1 MiB for a 1 GiB file).
pub const BLOCK_SHIFT: usize = 14;
/// Size of each index block in bytes (16 KiB).
pub const BLOCK_SIZE: usize = 1 << BLOCK_SHIFT;
/// Minimum buffer size to automatically build a block index.
pub const INDEX_THRESHOLD: usize = 32 * 1024;
/// Smaller buffers are indexed on the calling thread (without starting the thread pool).
const PARALLEL_THRESHOLD: usize = 1 << 20;

/// Validation summary returned by [`ByteBuffer::build_index_with_validate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexInfo {
    pub valid_utf8: bool,
    pub cr_count: usize,
}

enum Storage {
    Owned(Vec<u8>),
    Mapped {
        // Declared before `_file` so the mapping is dropped before the handle closes on Windows.
        mmap: Mmap,
        offset: usize,
        len: usize,
        #[cfg(windows)]
        _file: Option<File>,
    },
}

impl Storage {
    #[inline]
    fn as_bytes(&self) -> &[u8] {
        match self {
            Storage::Owned(v) => v.as_slice(),
            Storage::Mapped {
                mmap, offset, len, ..
            } => &mmap[*offset..*offset + *len],
        }
    }
}

/// Immutable byte storage with an optional 16 KiB prefix-sum index of LF and UTF-16 counts.
pub struct ByteBuffer {
    storage: Storage,
    lf_prefix: Vec<usize>,
    u16_prefix: Vec<usize>,
    total_lf: usize,
    total_utf16: usize,
}

impl ByteBuffer {
    /// Creates an empty buffer.
    pub fn empty() -> Self {
        Self {
            storage: Storage::Owned(Vec::new()),
            lf_prefix: Vec::new(),
            u16_prefix: Vec::new(),
            total_lf: 0,
            total_utf16: 0,
        }
    }

    /// Takes ownership of a byte vector and builds the block index if at least [`INDEX_THRESHOLD`].
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        let len = bytes.len();
        let mut buf = Self {
            storage: Storage::Owned(bytes),
            lf_prefix: Vec::new(),
            u16_prefix: Vec::new(),
            total_lf: 0,
            total_utf16: 0,
        };
        if len >= INDEX_THRESHOLD {
            buf.build_index();
        } else if len > 0 {
            let slice = buf.storage.as_bytes();
            buf.total_lf = scan::count_byte(b'\n', slice);
            buf.total_utf16 = scan::count_utf16(slice);
        }
        buf
    }

    /// Copies a byte slice into an owned buffer and builds the block index if large.
    pub fn from_slice(bytes: &[u8]) -> Self {
        Self::from_vec(bytes.to_vec())
    }

    /// Wraps a memory-mapped region `[offset..offset + len]` without building the index yet.
    pub(crate) fn from_mapped_unindexed(
        mmap: Mmap,
        offset: usize,
        len: usize,
        #[cfg(windows)] file: Option<File>,
    ) -> Self {
        debug_assert!(offset + len <= mmap.len());
        if len == 0 {
            return Self::empty();
        }
        Self {
            storage: Storage::Mapped {
                mmap,
                offset,
                len,
                #[cfg(windows)]
                _file: file,
            },
            lf_prefix: Vec::new(),
            u16_prefix: Vec::new(),
            total_lf: 0,
            total_utf16: 0,
        }
    }

    /// Wraps a memory-mapped region `[offset..offset + len]` and builds the block index in parallel.
    pub(crate) fn from_mapped(
        mmap: Mmap,
        offset: usize,
        len: usize,
        #[cfg(windows)] file: Option<File>,
    ) -> Self {
        let mut buf = Self::from_mapped_unindexed(
            mmap,
            offset,
            len,
            #[cfg(windows)]
            file,
        );
        if !buf.is_empty() {
            buf.build_index();
        }
        buf
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        self.storage.as_bytes()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn has_index(&self) -> bool {
        !self.lf_prefix.is_empty()
    }

    #[inline]
    pub fn is_mapped(&self) -> bool {
        matches!(self.storage, Storage::Mapped { .. })
    }

    #[cfg(unix)]
    pub(crate) fn advise_normal(&self) {
        if let Storage::Mapped { mmap, .. } = &self.storage {
            let _ = mmap.advise(memmap2::Advice::Normal);
        }
    }

    /// Builds the 16 KiB block index in parallel using rayon.
    pub fn build_index(&mut self) {
        let _ = self.build_index_inner(false);
    }

    /// Builds the 16 KiB block index in parallel while also validating UTF-8 and counting CRs.
    pub fn build_index_with_validate(&mut self) -> IndexInfo {
        self.build_index_inner(true)
    }

    fn build_index_inner(&mut self, validate: bool) -> IndexInfo {
        let bytes = self.as_bytes();
        let count = bytes.len();
        if count == 0 {
            self.lf_prefix.clear();
            self.u16_prefix.clear();
            self.total_lf = 0;
            self.total_utf16 = 0;
            return IndexInfo {
                valid_utf8: true,
                cr_count: 0,
            };
        }

        let blocks = count.div_ceil(BLOCK_SIZE);
        let scan_block = |i: usize| {
            let s = i << BLOCK_SHIFT;
            let e = (s + BLOCK_SIZE).min(count);
            let chunk = &bytes[s..e];
            let (lf, u16_units) = scan::count_lf_and_utf16(chunk);
            if validate {
                let cr = if memchr::memchr(b'\r', chunk).is_some() {
                    scan::count_byte(b'\r', chunk)
                } else {
                    0
                };
                let valid = scan::validate_utf8_block(bytes, s, e);
                (lf, u16_units, valid, cr)
            } else {
                (lf, u16_units, true, 0)
            }
        };
        let results: Vec<(usize, usize, bool, usize)> = if count < PARALLEL_THRESHOLD {
            (0..blocks).map(scan_block).collect()
        } else {
            (0..blocks).into_par_iter().with_min_len(4).map(scan_block).collect()
        };

        let mut lf_prefix = Vec::with_capacity(blocks + 1);
        let mut u16_prefix = Vec::with_capacity(blocks + 1);
        lf_prefix.push(0);
        u16_prefix.push(0);

        let mut lf_acc = 0usize;
        let mut u16_acc = 0usize;
        let mut all_valid = true;
        let mut cr_total = 0usize;

        for (lf, u16_units, valid, cr) in results {
            lf_acc += lf;
            u16_acc += u16_units;
            lf_prefix.push(lf_acc);
            u16_prefix.push(u16_acc);
            all_valid &= valid;
            cr_total += cr;
        }

        self.lf_prefix = lf_prefix;
        self.u16_prefix = u16_prefix;
        self.total_lf = lf_acc;
        self.total_utf16 = u16_acc;

        IndexInfo {
            valid_utf8: all_valid,
            cr_count: cr_total,
        }
    }

    // --- Counts ---

    /// Total number of LF bytes in the buffer.
    #[inline]
    pub fn line_feeds(&self) -> usize {
        self.total_lf
    }

    /// Total number of lines (`line_feeds() + 1`, always at least 1).
    #[inline]
    pub fn line_count(&self) -> usize {
        self.total_lf + 1
    }

    /// Total UTF-16 code unit length of the buffer.
    #[inline]
    pub fn utf16_len(&self) -> usize {
        self.total_utf16
    }

    #[inline]
    fn lf_before(&self, pos: usize) -> usize {
        let b = pos >> BLOCK_SHIFT;
        let s = b << BLOCK_SHIFT;
        self.lf_prefix[b] + scan::count_byte(b'\n', &self.as_bytes()[s..pos])
    }

    #[inline]
    fn u16_before(&self, pos: usize) -> usize {
        let b = pos >> BLOCK_SHIFT;
        let s = b << BLOCK_SHIFT;
        self.u16_prefix[b] + scan::count_utf16(&self.as_bytes()[s..pos])
    }

    /// Number of LF bytes in `range`.
    pub fn line_feeds_in(&self, range: Range<usize>) -> usize {
        let bytes = self.as_bytes();
        assert!(range.start <= range.end && range.end <= bytes.len());
        if !self.has_index() || range.len() < 2 * BLOCK_SIZE {
            return scan::count_byte(b'\n', &bytes[range]);
        }
        self.lf_before(range.end) - self.lf_before(range.start)
    }

    /// Number of UTF-16 code units in `range`.
    pub fn utf16_count_in(&self, range: Range<usize>) -> usize {
        let bytes = self.as_bytes();
        assert!(range.start <= range.end && range.end <= bytes.len());
        if !self.has_index() || range.len() < 2 * BLOCK_SIZE {
            return scan::count_utf16(&bytes[range]);
        }
        self.u16_before(range.end) - self.u16_before(range.start)
    }

    // --- Line queries ---

    /// Byte offset of the `n`-th (0-based) LF byte in the entire buffer, or `None`.
    pub fn position_of_line_feed(&self, n: usize) -> Option<usize> {
        if n >= self.total_lf {
            return None;
        }
        self.position_of_line_feed_in(n, 0..self.len())
    }

    /// Absolute byte offset of the `n`-th (0-based) LF byte inside `range`, or `None`.
    pub fn position_of_line_feed_in(&self, n: usize, range: Range<usize>) -> Option<usize> {
        let bytes = self.as_bytes();
        assert!(range.start <= range.end && range.end <= bytes.len());
        if !self.has_index() || range.len() < 2 * BLOCK_SIZE {
            return scan::position_of_nth_byte(b'\n', n, &bytes[range.clone()])
                .map(|rel| range.start + rel);
        }
        let target = self.lf_before(range.start).checked_add(n)?;
        if target >= self.total_lf {
            return None;
        }
        let mut lo = 0;
        let mut hi = self.lf_prefix.len() - 1;
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if self.lf_prefix[mid] <= target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let s = lo << BLOCK_SHIFT;
        let e = (s + BLOCK_SIZE).min(bytes.len());
        let pos = s + scan::position_of_nth_byte(b'\n', target - self.lf_prefix[lo], &bytes[s..e])?;
        if pos < range.end {
            Some(pos)
        } else {
            None
        }
    }

    /// Byte offset where 0-based `line` starts.
    pub fn line_start(&self, line: usize) -> usize {
        if line == 0 {
            return 0;
        }
        if line > self.total_lf {
            return self.len();
        }
        self.position_of_line_feed(line - 1).unwrap() + 1
    }

    /// Byte offset where 0-based `line` ends (excluding the trailing LF).
    pub fn line_end(&self, line: usize) -> usize {
        if line >= self.total_lf {
            return self.len();
        }
        self.position_of_line_feed(line).unwrap()
    }

    /// Byte range of 0-based `line` (excluding the trailing LF).
    pub fn line_range(&self, line: usize) -> Range<usize> {
        let start = self.line_start(line);
        if line >= self.total_lf {
            return start..self.len();
        }
        // Most lines are much shorter than a block; scan locally before a second index search.
        let bytes = self.as_bytes();
        let local_end = (start + BLOCK_SIZE).min(bytes.len());
        if let Some(rel) = memchr::memchr(b'\n', &bytes[start..local_end]) {
            return start..(start + rel);
        }
        start..self.line_end(line)
    }

    /// Raw UTF-8 bytes of 0-based `line` (excluding the trailing LF).
    pub fn line_bytes(&self, line: usize) -> &[u8] {
        let r = self.line_range(line);
        &self.as_bytes()[r]
    }

    /// 0-based line index containing `offset` (clamped to buffer length).
    pub fn line_at(&self, offset: usize) -> usize {
        let clamped = offset.min(self.len());
        if self.has_index() {
            self.lf_before(clamped)
        } else {
            scan::count_byte(b'\n', &self.as_bytes()[..clamped])
        }
    }

    // --- UTF-16 coordinate conversion ---

    /// UTF-16 code unit offset corresponding to byte `offset` (clamped to buffer length).
    pub fn utf16_offset_at(&self, offset: usize) -> usize {
        let clamped = offset.min(self.len());
        if self.has_index() {
            self.u16_before(clamped)
        } else {
            scan::count_utf16(&self.as_bytes()[..clamped])
        }
    }

    /// Byte offset corresponding to `units` UTF-16 code units from the start of the buffer.
    pub fn offset_at_utf16(&self, units: usize) -> usize {
        if units == 0 {
            return 0;
        }
        if units >= self.total_utf16 {
            return self.len();
        }
        self.position_after_utf16_in(units, 0..self.len())
    }

    /// Absolute byte offset inside `range` reached after `units` UTF-16 code units from `range.start`.
    pub fn position_after_utf16_in(&self, units: usize, range: Range<usize>) -> usize {
        let bytes = self.as_bytes();
        assert!(range.start <= range.end && range.end <= bytes.len());
        if !self.has_index() || range.len() < 2 * BLOCK_SIZE {
            return range.start + scan::byte_offset_after_utf16(&bytes[range], units);
        }
        let before_start = self.u16_before(range.start);
        let total_in_range = self.u16_before(range.end) - before_start;
        if units >= total_in_range {
            return range.end;
        }
        let target = before_start + units;
        let mut lo = 0;
        let mut hi = self.u16_prefix.len() - 1;
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if self.u16_prefix[mid] <= target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let s = (lo << BLOCK_SHIFT).max(range.start);
        let before = self.u16_before(s);
        s + scan::byte_offset_after_utf16(&bytes[s..range.end], target - before)
    }
}

/// Low-level byte scanning primitives matching Swift's `TextScan`.
pub mod scan {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    const LOWS: u64 = 0x7F7F_7F7F_7F7F_7F7F;
    const LF_PATTERN: u64 = ONES * (b'\n' as u64);

    /// Sets the high bit of each byte that equals zero.
    #[inline]
    fn zero_bytes(x: u64) -> u64 {
        let t = (x & LOWS).wrapping_add(LOWS);
        !(t | x | LOWS)
    }

    /// Counts occurrences of `byte` in `bytes` using branch-free SWAR.
    pub fn count_byte(byte: u8, bytes: &[u8]) -> usize {
        let pattern = ONES.wrapping_mul(byte as u64);
        let mut c = 0usize;
        let mut chunks = bytes.chunks_exact(32);
        for chunk in chunks.by_ref() {
            let w0 = u64::from_ne_bytes(chunk[0..8].try_into().unwrap());
            let w1 = u64::from_ne_bytes(chunk[8..16].try_into().unwrap());
            let w2 = u64::from_ne_bytes(chunk[16..24].try_into().unwrap());
            let w3 = u64::from_ne_bytes(chunk[24..32].try_into().unwrap());
            c += zero_bytes(w0 ^ pattern).count_ones() as usize
                + zero_bytes(w1 ^ pattern).count_ones() as usize
                + zero_bytes(w2 ^ pattern).count_ones() as usize
                + zero_bytes(w3 ^ pattern).count_ones() as usize;
        }
        let mut tail = chunks.remainder().chunks_exact(8);
        for chunk in tail.by_ref() {
            let w = u64::from_ne_bytes(chunk.try_into().unwrap());
            c += zero_bytes(w ^ pattern).count_ones() as usize;
        }
        for &b in tail.remainder() {
            if b == byte {
                c += 1;
            }
        }
        c
    }

    /// Counts LF bytes and UTF-16 code units in a single SWAR pass.
    pub(crate) fn count_lf_and_utf16(bytes: &[u8]) -> (usize, usize) {
        let mut lf = 0usize;
        let mut u16_units = 0usize;
        let mut chunks = bytes.chunks_exact(8);
        for chunk in chunks.by_ref() {
            let w = u64::from_ne_bytes(chunk.try_into().unwrap());
            lf += zero_bytes(w ^ LF_PATTERN).count_ones() as usize;
            if w & HIGHS == 0 {
                u16_units += 8;
            } else {
                let cont = w & !(w << 1) & HIGHS;
                let four = w & (w << 1) & (w << 2) & (w << 3) & HIGHS;
                u16_units += 8 - cont.count_ones() as usize + four.count_ones() as usize;
            }
        }
        for &b in chunks.remainder() {
            if b == b'\n' {
                lf += 1;
            }
            if b & 0xC0 != 0x80 {
                u16_units += 1;
            }
            if b >= 0xF0 {
                u16_units += 1;
            }
        }
        (lf, u16_units)
    }

    /// Counts UTF-16 code units for valid UTF-8 bytes (same SWAR rule as Swift's `TextScan.countUTF16`):
    /// every non-continuation byte contributes 1 unit, and 4-byte lead bytes (`>= 0xF0`) add 1 more.
    pub fn count_utf16(bytes: &[u8]) -> usize {
        let mut c = 0usize;
        let mut chunks = bytes.chunks_exact(8);
        for chunk in chunks.by_ref() {
            let w = u64::from_ne_bytes(chunk.try_into().unwrap());
            if w & HIGHS == 0 {
                c += 8;
            } else {
                // Bit 7 of each byte stays within that byte under left shifts by 1..=3.
                let cont = w & !(w << 1) & HIGHS;
                let four = w & (w << 1) & (w << 2) & (w << 3) & HIGHS;
                c += 8 - cont.count_ones() as usize + four.count_ones() as usize;
            }
        }
        for &b in chunks.remainder() {
            if b & 0xC0 != 0x80 {
                c += 1;
            }
            if b >= 0xF0 {
                c += 1;
            }
        }
        c
    }

    /// Returns the offset of the `nth` (0-based) occurrence of `byte`, or `None`.
    pub fn position_of_nth_byte(byte: u8, nth: usize, bytes: &[u8]) -> Option<usize> {
        let mut remaining = nth;
        let pattern = ONES.wrapping_mul(byte as u64);
        let mut offset = 0usize;

        let mut chunks32 = bytes.chunks_exact(32);
        for chunk in chunks32.by_ref() {
            let w0 = u64::from_ne_bytes(chunk[0..8].try_into().unwrap());
            let w1 = u64::from_ne_bytes(chunk[8..16].try_into().unwrap());
            let w2 = u64::from_ne_bytes(chunk[16..24].try_into().unwrap());
            let w3 = u64::from_ne_bytes(chunk[24..32].try_into().unwrap());
            let k = zero_bytes(w0 ^ pattern).count_ones() as usize
                + zero_bytes(w1 ^ pattern).count_ones() as usize
                + zero_bytes(w2 ^ pattern).count_ones() as usize
                + zero_bytes(w3 ^ pattern).count_ones() as usize;
            if k > remaining {
                break;
            }
            remaining -= k;
            offset += 32;
        }

        let mut chunks8 = bytes[offset..].chunks_exact(8);
        for chunk in chunks8.by_ref() {
            let w = u64::from_ne_bytes(chunk.try_into().unwrap());
            let k = zero_bytes(w ^ pattern).count_ones() as usize;
            if k > remaining {
                break;
            }
            remaining -= k;
            offset += 8;
        }

        for (i, &b) in bytes[offset..].iter().enumerate() {
            if b == byte {
                if remaining == 0 {
                    return Some(offset + i);
                }
                remaining -= 1;
            }
        }
        None
    }

    /// Returns the byte offset after consuming `units` UTF-16 code units, stopping on a character boundary.
    pub fn byte_offset_after_utf16(bytes: &[u8], units: usize) -> usize {
        let mut u = 0usize;
        let mut i = 0usize;
        let n = bytes.len();
        // Skip whole 8-byte words while they fit: a word's units are its lead bytes (plus one per
        // 4-byte lead), so stopping at a word end and finishing below gives the same boundary.
        while i + 8 <= n {
            let w = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
            let k = if w & HIGHS == 0 {
                8
            } else {
                let cont = w & !(w << 1) & HIGHS;
                let four = w & (w << 1) & (w << 2) & (w << 3) & HIGHS;
                8 - cont.count_ones() as usize + four.count_ones() as usize
            };
            if u + k > units {
                break;
            }
            u += k;
            i += 8;
        }
        while i < n && u < units {
            let b = bytes[i];
            if b & 0xC0 == 0x80 {
                i += 1;
                continue;
            }
            let len = if b < 0x80 {
                1
            } else if b < 0xE0 {
                2
            } else if b < 0xF0 {
                3
            } else {
                4
            };
            let w = if b >= 0xF0 { 2 } else { 1 };
            if u + w > units {
                break;
            }
            u += w;
            i += len;
        }
        while i < n && bytes[i] & 0xC0 == 0x80 {
            i += 1;
        }
        i.min(n)
    }

    /// Expected sequence length of a UTF-8 lead byte, or 0 if not a valid lead byte.
    #[inline]
    pub(crate) fn utf8_lead_len(b: u8) -> usize {
        if b < 0x80 {
            1
        } else if (0xC2..=0xDF).contains(&b) {
            2
        } else if (0xE0..=0xEF).contains(&b) {
            3
        } else if (0xF0..=0xF4).contains(&b) {
            4
        } else {
            0
        }
    }

    /// Adjusts a block boundary `pos` past a UTF-8 sequence that started before `pos`.
    /// Returns `None` if that sequence extends beyond `bytes.len()`.
    #[inline]
    fn sequence_end_crossing(bytes: &[u8], pos: usize) -> Option<usize> {
        if pos == 0 || pos == bytes.len() {
            return Some(pos);
        }
        // Look back up to 3 bytes for a lead byte whose sequence crosses `pos`.
        let max_back = pos.min(3);
        for back in 1..=max_back {
            let idx = pos - back;
            let b = bytes[idx];
            if b & 0xC0 == 0x80 {
                continue;
            }
            let len = utf8_lead_len(b);
            if len > back {
                let seq_end = idx + len;
                return if seq_end <= bytes.len() {
                    Some(seq_end)
                } else {
                    None
                };
            }
            break;
        }
        Some(pos)
    }

    /// Validates all UTF-8 sequences starting in `start..end` within `bytes`.
    /// Each sequence crossing a block boundary is validated once by the block containing its lead byte.
    pub fn validate_utf8_block(bytes: &[u8], start: usize, end: usize) -> bool {
        let Some(start_adj) = sequence_end_crossing(bytes, start) else {
            // The previous block owns this truncated sequence and will report false.
            return false;
        };
        let Some(end_adj) = sequence_end_crossing(bytes, end) else {
            return false;
        };
        if start_adj >= end_adj {
            return true;
        }
        std::str::from_utf8(&bytes[start_adj..end_adj]).is_ok()
    }

    /// Validates a UTF-8 prefix sample. A trailing sequence that may have been cut off by the
    /// sample boundary (a lead byte plus fewer continuation bytes than it needs) is ignored,
    /// exactly as the Swift `TextScan.isValidUTF8Sample` does.
    pub fn is_valid_utf8_sample(bytes: &[u8]) -> bool {
        let n = bytes.len();
        let mut end = n;
        let mut k = n;
        let mut back = 0;
        while k > 0 && back < 3 && bytes[k - 1] & 0xC0 == 0x80 {
            k -= 1;
            back += 1;
        }
        if k > 0 && bytes[k - 1] >= 0xC0 {
            let b = bytes[k - 1];
            let len = if b < 0xE0 { 2 } else if b < 0xF0 { 3 } else { 4 };
            if k - 1 + len > n {
                end = k - 1;
            }
        }
        std::str::from_utf8(&bytes[..end]).is_ok()
    }
}
