//! Piece table and append-only edit storage (`AddStore`).
//!
//! `PieceTable` stores text as a two-level chunked sequence of pieces (leaves of up to
//! 128 pieces wrapped in `Arc`), making clones cheap O(leaves) snapshots for undo and
//! background tasks.

use std::cell::UnsafeCell;
use std::fmt;
use std::mem::MaybeUninit;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::buffer::{scan, ByteBuffer};

/// Fixed-capacity append-only byte chunk shared between the writer (`AddStore`)
/// and any number of concurrent readers (snapshots, undo records, background threads).
///
/// # Safety invariants
/// - `data` is a fixed-size boxed slice that is never reallocated or moved for the
///   lifetime of the `Arc<AddChunk>`.
/// - Only the single owning `AddStore` (which is `!Clone` and mutates solely through
///   `&mut self`) may call [`AddChunk::append`]. It writes strictly into the unpublished
///   tail `published..published + n` and then publishes the new length with
///   `Ordering::Release`.
/// - Readers load `published` with `Ordering::Acquire` before forming any `&[u8]`
///   within `0..published`. Bytes below `published` are fully initialized and immutable
///   forever, and disjoint from all future writes.
pub(crate) struct AddChunk {
    data: Box<[UnsafeCell<MaybeUninit<u8>>]>,
    published: AtomicUsize,
}

// SAFETY: Concurrent access is synchronized via `published` (Release on write, Acquire on read).
// Writes only touch indices `>= published` from the unique owning `AddStore` (`&mut self`),
// while readers only access immutable initialized indices `< published`.
unsafe impl Send for AddChunk {}
unsafe impl Sync for AddChunk {}

impl AddChunk {
    fn new(capacity: usize) -> Self {
        let mut vec: Vec<UnsafeCell<MaybeUninit<u8>>> = Vec::with_capacity(capacity);
        // SAFETY: `UnsafeCell<MaybeUninit<u8>>` is `#[repr(transparent)]` over `MaybeUninit<u8>`,
        // which permits uninitialized bytes. We never read any element before initializing it
        // and advancing `published`.
        unsafe {
            vec.set_len(capacity);
        }
        Self {
            data: vec.into_boxed_slice(),
            published: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn capacity(&self) -> usize {
        self.data.len()
    }

    #[inline]
    fn published_len(&self) -> usize {
        self.published.load(Ordering::Acquire)
    }

    #[inline]
    fn remaining(&self) -> usize {
        // Relaxed is sufficient for the single writer (`AddStore`).
        self.capacity() - self.published.load(Ordering::Relaxed)
    }

    /// Appends `bytes` to the unpublished tail and publishes them with `Ordering::Release`.
    ///
    /// # Safety
    /// Must only be called by the single owning `AddStore` (no concurrent writers),
    /// and `bytes.len()` must be `<= self.remaining()`.
    unsafe fn append(&self, bytes: &[u8]) -> usize {
        let start = self.published.load(Ordering::Relaxed);
        let n = bytes.len();
        debug_assert!(start + n <= self.data.len());
        if n > 0 {
            // Taking the subslice `&self.data[start..start + n]` yields a pointer with
            // SharedReadWrite provenance covering exactly the unpublished target region,
            // strictly disjoint from `[0..start]` that readers may borrow.
            let dst = self.data[start..start + n].as_ptr() as *mut u8;
            // SAFETY: Caller guarantees exclusive writer access and `start + n <= capacity`.
            // No reader can observe indices `>= start` until the Release store below, and
            // `bytes` cannot overlap the uninitialized tail of `self.data`.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, n);
            }
            self.published.store(start + n, Ordering::Release);
        }
        start
    }

    /// Returns an immutable view of `range`, verified to lie within the published prefix.
    #[inline]
    pub(crate) fn slice(&self, range: Range<usize>) -> &[u8] {
        let published = self.published.load(Ordering::Acquire);
        assert!(
            range.start <= range.end && range.end <= published,
            "AddChunk range {:?} out of published bounds 0..{}",
            range,
            published
        );
        let src = self.data[range.start..range.end].as_ptr() as *const u8;
        // SAFETY: The `Acquire` load of `published` synchronizes with the writer's `Release`
        // store, ensuring all bytes in `range` are initialized and will never be modified
        // again. `UnsafeCell<MaybeUninit<u8>>` has identical layout to `u8`.
        unsafe { std::slice::from_raw_parts(src, range.len()) }
    }
}

/// Backing storage referenced by a [`Piece`]: either an immutable [`ByteBuffer`]
/// (original document or a large dedicated insertion) or an append-only [`AddChunk`].
#[derive(Clone)]
pub(crate) enum PieceBuffer {
    Original(Arc<ByteBuffer>),
    Add(Arc<AddChunk>),
}

impl PieceBuffer {
    #[inline]
    fn ptr_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (PieceBuffer::Original(a), PieceBuffer::Original(b)) => Arc::ptr_eq(a, b),
            (PieceBuffer::Add(a), PieceBuffer::Add(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    #[inline]
    pub(crate) fn slice(&self, range: Range<usize>) -> &[u8] {
        match self {
            PieceBuffer::Original(buf) => &buf.as_bytes()[range],
            PieceBuffer::Add(chunk) => chunk.slice(range),
        }
    }

    #[inline]
    fn line_feeds_in(&self, range: Range<usize>) -> usize {
        match self {
            PieceBuffer::Original(buf) => buf.line_feeds_in(range),
            PieceBuffer::Add(chunk) => scan::count_byte(b'\n', chunk.slice(range)),
        }
    }

    #[inline]
    fn utf16_count_in(&self, range: Range<usize>) -> usize {
        match self {
            PieceBuffer::Original(buf) => buf.utf16_count_in(range),
            PieceBuffer::Add(chunk) => scan::count_utf16(chunk.slice(range)),
        }
    }

    #[inline]
    fn position_of_line_feed_in(&self, n: usize, range: Range<usize>) -> Option<usize> {
        match self {
            PieceBuffer::Original(buf) => buf.position_of_line_feed_in(n, range),
            PieceBuffer::Add(chunk) => {
                let start = range.start;
                scan::position_of_nth_byte(b'\n', n, chunk.slice(range)).map(|rel| start + rel)
            }
        }
    }

    #[inline]
    fn position_after_utf16_in(&self, units: usize, range: Range<usize>) -> usize {
        match self {
            PieceBuffer::Original(buf) => buf.position_after_utf16_in(units, range),
            PieceBuffer::Add(chunk) => {
                let start = range.start;
                start + scan::byte_offset_after_utf16(chunk.slice(range), units)
            }
        }
    }
}

/// A contiguous span of a buffer with cached LF and UTF-16 code-unit counts.
#[derive(Clone)]
pub struct Piece {
    pub(crate) buffer: PieceBuffer,
    pub(crate) start: usize,
    pub(crate) length: usize,
    pub(crate) line_feeds: usize,
    pub(crate) utf16: usize,
}

impl fmt::Debug for Piece {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Piece")
            .field("start", &self.start)
            .field("length", &self.length)
            .field("line_feeds", &self.line_feeds)
            .field("utf16", &self.utf16)
            .finish()
    }
}

impl Piece {
    fn new(buffer: PieceBuffer, start: usize, length: usize) -> Self {
        let range = start..(start + length);
        let line_feeds = buffer.line_feeds_in(range.clone());
        let utf16 = buffer.utf16_count_in(range);
        Self {
            buffer,
            start,
            length,
            line_feeds,
            utf16,
        }
    }

    fn with_counts(
        buffer: PieceBuffer,
        start: usize,
        length: usize,
        line_feeds: usize,
        utf16: usize,
    ) -> Self {
        Self {
            buffer,
            start,
            length,
            line_feeds,
            utf16,
        }
    }

    #[inline]
    pub fn start(&self) -> usize {
        self.start
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.length
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    #[inline]
    pub fn range(&self) -> Range<usize> {
        self.start..(self.start + self.length)
    }

    #[inline]
    pub fn line_feeds(&self) -> usize {
        self.line_feeds
    }

    #[inline]
    pub fn utf16(&self) -> usize {
        self.utf16
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        self.buffer.slice(self.range())
    }

    /// Sub-piece `offset..offset + len` (relative to this piece), computing counts
    /// from the cheaper side (or via the `ByteBuffer` block index in O(block)).
    fn slice(&self, offset: usize, len: usize) -> Piece {
        debug_assert!(offset + len <= self.length);
        if len == self.length {
            return self.clone();
        }
        if len * 2 > self.length {
            // Count the removed part(s) instead.
            let mut lf = self.line_feeds;
            let mut u = self.utf16;
            if offset > 0 {
                let r = self.start..(self.start + offset);
                lf -= self.buffer.line_feeds_in(r.clone());
                u -= self.buffer.utf16_count_in(r);
            }
            let tail = self.length - offset - len;
            if tail > 0 {
                let r = (self.start + offset + len)..(self.start + self.length);
                lf -= self.buffer.line_feeds_in(r.clone());
                u -= self.buffer.utf16_count_in(r);
            }
            return Piece::with_counts(self.buffer.clone(), self.start + offset, len, lf, u);
        }
        Piece::new(self.buffer.clone(), self.start + offset, len)
    }
}

/// Append-only storage for inserted text. Shared via `Arc` chunks by all snapshots
/// of one document, while only the owning `AddStore` may append.
pub struct AddStore {
    current: Option<Arc<AddChunk>>,
}

impl Default for AddStore {
    fn default() -> Self {
        Self::new()
    }
}

impl AddStore {
    /// Fixed chunk size (1 MiB), matching Swift `AddStore.chunkSize`.
    pub const CHUNK_SIZE: usize = 1 << 20;
    /// Insertions larger than this threshold (256 KiB) receive a dedicated `ByteBuffer`.
    pub const LARGE_INSERT_THRESHOLD: usize = Self::CHUNK_SIZE / 4;

    pub fn new() -> Self {
        Self { current: None }
    }

    /// Appends `bytes` and returns a [`Piece`] referencing the stored span.
    pub fn store(&mut self, bytes: &[u8]) -> Piece {
        let n = bytes.len();
        if n == 0 {
            return Piece::with_counts(
                PieceBuffer::Original(Arc::new(ByteBuffer::empty())),
                0,
                0,
                0,
                0,
            );
        }
        let lf = scan::count_byte(b'\n', bytes);
        let u = scan::count_utf16(bytes);
        if n > Self::LARGE_INSERT_THRESHOLD {
            let buf = Arc::new(ByteBuffer::from_slice(bytes));
            return Piece::with_counts(PieceBuffer::Original(buf), 0, n, lf, u);
        }
        let need_new = match &self.current {
            Some(c) => c.remaining() < n,
            None => true,
        };
        if need_new {
            self.current = Some(Arc::new(AddChunk::new(Self::CHUNK_SIZE)));
        }
        let chunk = self.current.as_ref().unwrap();
        // SAFETY: `AddStore` is not `Clone`, `store` takes `&mut self`, and only `AddStore`
        // ever calls `AddChunk::append` on `self.current`. We checked `remaining() >= n` above.
        let start = unsafe { chunk.append(bytes) };
        Piece::with_counts(PieceBuffer::Add(Arc::clone(chunk)), start, n, lf, u)
    }

    /// True if `piece` ends exactly at the write head of the current chunk, so it can be extended.
    pub fn is_tail(&self, piece: &Piece) -> bool {
        let Some(current) = &self.current else {
            return false;
        };
        match &piece.buffer {
            PieceBuffer::Add(chunk) => {
                Arc::ptr_eq(chunk, current) && piece.start + piece.length == current.published_len()
            }
            PieceBuffer::Original(_) => false,
        }
    }
}

#[derive(Clone)]
struct Leaf {
    pieces: Vec<Piece>,
    bytes: usize,
    line_feeds: usize,
    utf16: usize,
}

impl Leaf {
    fn new(pieces: Vec<Piece>) -> Self {
        let mut leaf = Self {
            pieces,
            bytes: 0,
            line_feeds: 0,
            utf16: 0,
        };
        leaf.recount();
        leaf
    }

    fn recount(&mut self) {
        self.bytes = 0;
        self.line_feeds = 0;
        self.utf16 = 0;
        for p in &self.pieces {
            self.bytes += p.length;
            self.line_feeds += p.line_feeds;
            self.utf16 += p.utf16;
        }
    }
}

/// Collects pieces into leaves, joining long runs of short pieces into one buffer.
#[derive(Default)]
struct PieceJoiner {
    leaves: Vec<Arc<Leaf>>,
    pieces: Vec<Piece>,
    run: Vec<Piece>,
    run_bytes: usize,
}

impl PieceJoiner {
    /// A piece shorter than this costs more as a piece than as a copy.
    const SHORT: usize = 512;
    /// Shorter runs stay as pieces (editing with a few carets copies nothing).
    const MIN_RUN: usize = 32;
    const MAX_RUN_BYTES: usize = 1 << 20;

    fn push(&mut self, piece: Piece) {
        if piece.length < Self::SHORT {
            self.run_bytes += piece.length;
            self.run.push(piece);
            if self.run_bytes >= Self::MAX_RUN_BYTES {
                self.end_run();
            }
        } else {
            self.end_run();
            self.pieces.push(piece);
        }
        if self.pieces.len() >= PieceTable::MAX_LEAF {
            self.end_leaves();
        }
    }

    fn push_leaf(&mut self, leaf: &Arc<Leaf>) {
        self.end_run();
        self.end_leaves();
        self.leaves.push(Arc::clone(leaf));
    }

    fn end_run(&mut self) {
        if self.run.len() < Self::MIN_RUN {
            self.pieces.append(&mut self.run);
        } else {
            let mut bytes = Vec::with_capacity(self.run_bytes);
            let (mut line_feeds, mut utf16) = (0, 0);
            for p in self.run.drain(..) {
                bytes.extend_from_slice(p.as_bytes());
                line_feeds += p.line_feeds;
                utf16 += p.utf16;
            }
            let n = bytes.len();
            let buffer = PieceBuffer::Original(Arc::new(ByteBuffer::from_vec(bytes)));
            self.pieces.push(Piece::with_counts(buffer, 0, n, line_feeds, utf16));
        }
        self.run_bytes = 0;
    }

    fn end_leaves(&mut self) {
        // Half-full leaves leave room for the edits that follow.
        for chunk in self.pieces.chunks(PieceTable::MAX_LEAF / 2) {
            self.leaves.push(Arc::new(Leaf::new(chunk.to_vec())));
        }
        self.pieces.clear();
    }

    fn finish(mut self) -> Vec<Arc<Leaf>> {
        self.end_run();
        self.end_leaves();
        self.leaves
    }
}

/// Totals of the text up to some point.
#[derive(Clone, Copy, Default)]
struct Totals {
    bytes: usize,
    line_feeds: usize,
    utf16: usize,
}

/// Text represented as a two-level chunked sequence of [`Piece`]s.
///
/// Cloning is O(leaves) via `Arc<Leaf>` sharing, and mutations copy-on-write only
/// the modified leaves via `Arc::make_mut`. Lookups find their leaf by binary search in `ends`.
#[derive(Clone)]
pub struct PieceTable {
    leaves: Vec<Arc<Leaf>>,
    /// Totals through the end of each leaf.
    ends: Vec<Totals>,
    length: usize,
    line_feeds: usize,
    utf16_length: usize,
}

impl Default for PieceTable {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for PieceTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PieceTable")
            .field("length", &self.length)
            .field("line_feeds", &self.line_feeds)
            .field("utf16_length", &self.utf16_length)
            .field("leaves", &self.leaves.len())
            .field("pieces", &self.piece_count())
            .finish()
    }
}

impl From<ByteBuffer> for PieceTable {
    fn from(buffer: ByteBuffer) -> Self {
        Self::from_buffer(Arc::new(buffer))
    }
}

impl From<Arc<ByteBuffer>> for PieceTable {
    fn from(buffer: Arc<ByteBuffer>) -> Self {
        Self::from_buffer(buffer)
    }
}

impl From<&str> for PieceTable {
    fn from(s: &str) -> Self {
        Self::from_string(s)
    }
}

impl From<String> for PieceTable {
    fn from(s: String) -> Self {
        Self::from_buffer(Arc::new(ByteBuffer::from_vec(s.into_bytes())))
    }
}

impl PieceTable {
    /// Maximum number of pieces stored in one leaf before splitting.
    pub const MAX_LEAF: usize = 128;

    /// Creates an empty piece table.
    pub fn new() -> Self {
        Self {
            leaves: Vec::new(),
            ends: Vec::new(),
            length: 0,
            line_feeds: 0,
            utf16_length: 0,
        }
    }

    /// Creates a piece table covering the entire `buffer` in O(1).
    pub fn from_buffer(buffer: Arc<ByteBuffer>) -> Self {
        if buffer.is_empty() {
            return Self::new();
        }
        let length = buffer.len();
        let line_feeds = buffer.line_feeds();
        let utf16 = buffer.utf16_len();
        let piece = Piece::with_counts(PieceBuffer::Original(buffer), 0, length, line_feeds, utf16);
        let mut t = Self {
            leaves: vec![Arc::new(Leaf::new(vec![piece]))],
            ends: Vec::new(),
            length: 0,
            line_feeds: 0,
            utf16_length: 0,
        };
        t.recount(0);
        t
    }

    /// Creates a piece table covering `range` within `buffer`.
    pub fn from_buffer_range(buffer: Arc<ByteBuffer>, range: Range<usize>) -> Self {
        assert!(range.start <= range.end && range.end <= buffer.len());
        if range.is_empty() {
            return Self::new();
        }
        if range.start == 0 && range.end == buffer.len() {
            return Self::from_buffer(buffer);
        }
        let piece = Piece::new(PieceBuffer::Original(buffer), range.start, range.len());
        let mut t = Self {
            leaves: vec![Arc::new(Leaf::new(vec![piece]))],
            ends: Vec::new(),
            length: 0,
            line_feeds: 0,
            utf16_length: 0,
        };
        t.recount(0);
        t
    }

    /// Creates a piece table initialized with UTF-8 string `s`.
    pub fn from_string(s: &str) -> Self {
        if s.is_empty() {
            return Self::new();
        }
        let buf = Arc::new(ByteBuffer::from_slice(s.as_bytes()));
        Self::from_buffer(buf)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.length
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    #[inline]
    pub fn line_feeds(&self) -> usize {
        self.line_feeds
    }

    /// Total number of lines (`line_feeds() + 1`, always at least 1).
    #[inline]
    pub fn line_count(&self) -> usize {
        self.line_feeds + 1
    }

    #[inline]
    pub fn utf16_len(&self) -> usize {
        self.utf16_length
    }

    pub fn piece_count(&self) -> usize {
        self.leaves.iter().map(|l| l.pieces.len()).sum()
    }

    pub fn leaf_count(&self) -> usize {
        self.leaves.len()
    }

    /// Returns the single piece covering the entire document, if contiguous.
    pub(crate) fn single_piece(&self) -> Option<&Piece> {
        if self.leaves.len() == 1 && self.leaves[0].pieces.len() == 1 {
            Some(&self.leaves[0].pieces[0])
        } else {
            None
        }
    }

    /// Brings the totals up to date after `leaves[from..]` changed.
    fn recount(&mut self, from: usize) {
        let from = from.min(self.ends.len()).min(self.leaves.len());
        self.ends.truncate(from);
        let mut t = self.before(from);
        for l in &self.leaves[from..] {
            t.bytes += l.bytes;
            t.line_feeds += l.line_feeds;
            t.utf16 += l.utf16;
            self.ends.push(t);
        }
        self.length = t.bytes;
        self.line_feeds = t.line_feeds;
        self.utf16_length = t.utf16;
    }

    /// Totals of the text before `leaf`.
    #[inline]
    fn before(&self, leaf: usize) -> Totals {
        if leaf == 0 { Totals::default() } else { self.ends[leaf - 1] }
    }

    // --- Location ---

    /// Returns `(leaf_idx, piece_idx, inner_offset)`.
    /// Caller must ensure `!self.leaves.is_empty()`.
    /// For `offset == self.length`, returns `(last_leaf, last_leaf.pieces.len(), 0)`.
    fn locate(&self, offset: usize) -> (usize, usize, usize) {
        debug_assert!(!self.leaves.is_empty());
        let li = self.ends.partition_point(|t| t.bytes <= offset);
        if li == self.leaves.len() {
            return (li - 1, self.leaves[li - 1].pieces.len(), 0);
        }
        let mut p = self.before(li).bytes;
        for (pi, piece) in self.leaves[li].pieces.iter().enumerate() {
            if offset < p + piece.length {
                return (li, pi, offset - p);
            }
            p += piece.length;
        }
        unreachable!("the leaf totals cover its pieces")
    }

    // --- Editing ---

    /// Inserts `bytes` at byte `offset`, storing them in `store`.
    pub fn insert_bytes(&mut self, bytes: &[u8], offset: usize, store: &mut AddStore) {
        assert!(offset <= self.length, "insert offset {offset} out of bounds {}", self.length);
        if bytes.is_empty() {
            return;
        }
        let n = bytes.len();
        if self.leaves.is_empty() {
            let piece = store.store(bytes);
            self.leaves.push(Arc::new(Leaf::new(vec![piece])));
            self.recount(0);
            return;
        }
        let (li, pi, inner) = self.locate(offset);
        if inner == 0 {
            // Insertion between pieces: try to extend the preceding piece in place.
            let prev_loc = if pi > 0 {
                Some((li, pi - 1))
            } else if li > 0 {
                Some((li - 1, self.leaves[li - 1].pieces.len() - 1))
            } else {
                None
            };
            if let Some((pli, ppi)) = prev_loc {
                if store.is_tail(&self.leaves[pli].pieces[ppi])
                    && n <= AddStore::LARGE_INSERT_THRESHOLD
                {
                    let prev_buf = self.leaves[pli].pieces[ppi].buffer.clone();
                    let prev_end =
                        self.leaves[pli].pieces[ppi].start + self.leaves[pli].pieces[ppi].length;
                    let piece = store.store(bytes);
                    if piece.buffer.ptr_eq(&prev_buf) && piece.start == prev_end {
                        let leaf = Arc::make_mut(&mut self.leaves[pli]);
                        let target = &mut leaf.pieces[ppi];
                        target.length += n;
                        target.line_feeds += piece.line_feeds;
                        target.utf16 += piece.utf16;
                        leaf.bytes += n;
                        leaf.line_feeds += piece.line_feeds;
                        leaf.utf16 += piece.utf16;
                        self.recount(pli);
                        return;
                    }
                    Arc::make_mut(&mut self.leaves[li]).pieces.insert(pi, piece);
                } else {
                    let piece = store.store(bytes);
                    Arc::make_mut(&mut self.leaves[li]).pieces.insert(pi, piece);
                }
            } else {
                let piece = store.store(bytes);
                Arc::make_mut(&mut self.leaves[li]).pieces.insert(pi, piece);
            }
        } else {
            let old = self.leaves[li].pieces[pi].clone();
            let left = old.slice(0, inner);
            let right = Piece::with_counts(
                old.buffer,
                old.start + inner,
                old.length - inner,
                old.line_feeds - left.line_feeds,
                old.utf16 - left.utf16,
            );
            let piece = store.store(bytes);
            let leaf = Arc::make_mut(&mut self.leaves[li]);
            leaf.pieces.splice(pi..=pi, [left, piece, right]);
        }
        Arc::make_mut(&mut self.leaves[li]).recount();
        self.split_if_needed(li);
        self.recount(li);
    }

    /// Inserts UTF-8 string `text` at byte `offset`.
    pub fn insert(&mut self, text: &str, offset: usize, store: &mut AddStore) {
        self.insert_bytes(text.as_bytes(), offset, store);
    }

    /// Inserts an existing list of pieces at byte `offset` without copying their bytes.
    pub fn insert_pieces(&mut self, pieces: Vec<Piece>, offset: usize) {
        assert!(offset <= self.length, "insert offset {offset} out of bounds {}", self.length);
        if pieces.is_empty() {
            return;
        }
        if self.leaves.is_empty() {
            self.leaves.push(Arc::new(Leaf::new(pieces)));
            self.split_if_needed(0);
            self.recount(0);
            return;
        }
        let (li, pi, inner) = self.locate(offset);
        if inner == 0 {
            Arc::make_mut(&mut self.leaves[li])
                .pieces
                .splice(pi..pi, pieces);
        } else {
            let old = self.leaves[li].pieces[pi].clone();
            let left = old.slice(0, inner);
            let right = Piece::with_counts(
                old.buffer,
                old.start + inner,
                old.length - inner,
                old.line_feeds - left.line_feeds,
                old.utf16 - left.utf16,
            );
            let mut replacement = Vec::with_capacity(pieces.len() + 2);
            replacement.push(left);
            replacement.extend(pieces);
            replacement.push(right);
            Arc::make_mut(&mut self.leaves[li])
                .pieces
                .splice(pi..=pi, replacement);
        }
        Arc::make_mut(&mut self.leaves[li]).recount();
        self.split_if_needed(li);
        self.recount(li);
    }

    fn split_if_needed(&mut self, li: usize) {
        if self.leaves[li].pieces.len() <= Self::MAX_LEAF {
            return;
        }
        let all = &self.leaves[li].pieces;
        let half = Self::MAX_LEAF / 2;
        let mut chunks = Vec::with_capacity(all.len().div_ceil(half));
        for chunk in all.chunks(half) {
            chunks.push(Arc::new(Leaf::new(chunk.to_vec())));
        }
        self.leaves.splice(li..=li, chunks);
    }

    /// Deletes byte `range` from the table.
    pub fn delete(&mut self, range: Range<usize>) {
        assert!(
            range.start <= range.end && range.end <= self.length,
            "delete range {:?} out of bounds 0..{}",
            range,
            self.length
        );
        if range.is_empty() {
            return;
        }
        let first = self.ends.partition_point(|t| t.bytes <= range.start);
        let mut li = first;
        let mut pos = self.before(first).bytes;
        // Leaves the range covers completely go in one step.
        let mut gone = first;
        while gone < self.leaves.len() && self.before(gone).bytes >= range.start && self.ends[gone].bytes <= range.end {
            gone += 1;
        }
        if gone > first {
            pos = self.ends[gone - 1].bytes;
            self.leaves.drain(first..gone);
        }
        while li < self.leaves.len() && pos < range.end {
            let leaf_len = self.leaves[li].bytes;
            let mut kept = Vec::with_capacity(self.leaves[li].pieces.len() + 1);
            let mut p = pos;
            for piece in &self.leaves[li].pieces {
                let ps = p;
                let pe = p + piece.length;
                p = pe;
                if pe <= range.start || ps >= range.end {
                    kept.push(piece.clone());
                    continue;
                }
                if ps < range.start {
                    kept.push(piece.slice(0, range.start - ps));
                }
                if pe > range.end {
                    kept.push(piece.slice(range.end - ps, pe - range.end));
                }
            }
            pos += leaf_len;
            if kept.is_empty() {
                self.leaves.remove(li);
            } else {
                let needs_split = kept.len() > Self::MAX_LEAF;
                self.leaves[li] = Arc::new(Leaf::new(kept));
                if needs_split {
                    // Splitting can only happen when a single piece strictly contained `range`,
                    // so `pos >= range.end` and no further leaves overlap `range`.
                    self.split_if_needed(li);
                    break;
                }
                li += 1;
            }
        }
        self.merge_small_leaves(first.saturating_sub(1), li + 1);
        self.recount(first.saturating_sub(1));
    }

    /// Replaces `range` with `text`.
    pub fn replace(&mut self, range: Range<usize>, text: &str, store: &mut AddStore) {
        let start = range.start;
        self.delete(range);
        self.insert(text, start, store);
    }

    /// Merges neighbors among `leaves[from..=to]` that fit in half a leaf.
    fn merge_small_leaves(&mut self, from: usize, to: usize) {
        let mut i = from;
        let mut last = to.min(self.leaves.len().saturating_sub(1));
        while i < last {
            let total = self.leaves[i].pieces.len() + self.leaves[i + 1].pieces.len();
            if total <= Self::MAX_LEAF / 2 {
                let mut pieces = Vec::with_capacity(total);
                pieces.extend_from_slice(&self.leaves[i].pieces);
                pieces.extend_from_slice(&self.leaves[i + 1].pieces);
                self.leaves[i] = Arc::new(Leaf::new(pieces));
                self.leaves.remove(i + 1);
                last -= 1;
            } else {
                i += 1;
            }
        }
    }

    /// Replaces many ranges in one pass: O(pieces + edits), where separate edits would each update
    /// the totals of every leaf after them. `edits` are ascending and do not overlap.
    ///
    /// Runs of short pieces (an edit on every line) are joined into one buffer, so that the table
    /// stays quick to read and to edit afterwards. Leaves without edits stay shared.
    pub(crate) fn replace_many(&mut self, edits: &[(Range<usize>, &str)], store: &mut AddStore) {
        let (Some(first), Some(last)) = (edits.first(), edits.last()) else { return };
        assert!(last.0.end <= self.length, "edit out of bounds {}", self.length);
        if self.leaves.is_empty() {
            *self = Self::from_string(&edits.iter().map(|e| e.1).collect::<String>());
            return;
        }
        // Leaves before the first edit and after the last one are kept as they are.
        let lo = self.ends.partition_point(|t| t.bytes < first.0.start);
        let hi = self.ends.partition_point(|t| t.bytes < last.0.end).max(lo);
        let mut out = PieceJoiner::default();
        let mut inserted: Option<(&str, Piece)> = None;
        let mut insert = |text, out: &mut PieceJoiner| {
            // The same text again (an indent, a comment sign) needs no storage of its own.
            let piece = match &inserted {
                _ if str::is_empty(text) => return,
                Some((t, piece)) if *t == text => piece.clone(),
                _ => store.store(text.as_bytes()),
            };
            out.push(piece.clone());
            inserted = Some((text, piece));
        };
        let mut pos = self.before(lo).bytes;
        let mut edits = edits.iter().peekable();
        // End of the last deleted range.
        let mut deleted = 0;
        for leaf in &self.leaves[lo..=hi] {
            if deleted <= pos && edits.peek().is_none_or(|e| e.0.start >= pos + leaf.bytes) {
                out.push_leaf(leaf);
                pos += leaf.bytes;
                continue;
            }
            for piece in &leaf.pieces {
                let end = pos + piece.length;
                let mut at = pos.max(deleted);
                while let Some((range, text)) = edits.next_if(|e| e.0.start < end) {
                    if range.start > at {
                        out.push(piece.slice(at - pos, range.start - at));
                    }
                    insert(text, &mut out);
                    at = range.end;
                    deleted = range.end;
                }
                if at < end {
                    out.push(piece.slice(at - pos, end - at));
                }
                pos = end;
            }
        }
        // What is left goes to the very end.
        for (_, text) in edits {
            insert(text, &mut out);
        }
        self.leaves.splice(lo..=hi, out.finish());
        self.merge_small_leaves(lo.saturating_sub(1), lo + 1);
        self.recount(lo.saturating_sub(1));
    }

    /// Returns sliced pieces covering `range`.
    pub fn pieces_in(&self, range: Range<usize>) -> Vec<Piece> {
        assert!(range.start <= range.end && range.end <= self.length);
        let mut out = Vec::new();
        if range.is_empty() {
            return out;
        }
        let first = self.ends.partition_point(|t| t.bytes <= range.start);
        let mut pos = self.before(first).bytes;
        for leaf in &self.leaves[first..] {
            if pos >= range.end {
                break;
            }
            for piece in &leaf.pieces {
                let ps = pos;
                let pe = pos + piece.length;
                pos = pe;
                if pe <= range.start {
                    continue;
                }
                if ps >= range.end {
                    break;
                }
                let a = ps.max(range.start);
                let b = pe.min(range.end);
                out.push(piece.slice(a - ps, b - a));
            }
        }
        out
    }

    // --- Reading ---

    /// Calls `body` with each contiguous byte span covering `range`, in order.
    /// Stops early if `body` returns `false`.
    pub fn for_each_span<F>(&self, range: Range<usize>, mut body: F)
    where
        F: FnMut(&[u8]) -> bool,
    {
        assert!(range.start <= range.end && range.end <= self.length);
        if range.is_empty() {
            return;
        }
        let first = self.ends.partition_point(|t| t.bytes <= range.start);
        let mut pos = self.before(first).bytes;
        for leaf in &self.leaves[first..] {
            if pos >= range.end {
                return;
            }
            for piece in &leaf.pieces {
                let ps = pos;
                let pe = pos + piece.length;
                pos = pe;
                if pe <= range.start {
                    continue;
                }
                if ps >= range.end {
                    return;
                }
                let a = ps.max(range.start);
                let b = pe.min(range.end);
                let slice = piece
                    .buffer
                    .slice((piece.start + (a - ps))..(piece.start + (b - ps)));
                if !body(slice) {
                    return;
                }
            }
        }
    }

    /// Copies the bytes in `range` into a `Vec<u8>`.
    pub fn bytes_in(&self, range: Range<usize>) -> Vec<u8> {
        let mut out = Vec::with_capacity(range.len());
        self.for_each_span(range, |span| {
            out.extend_from_slice(span);
            true
        });
        out
    }

    /// Decodes the bytes in `range` as UTF-8 (replacing any invalid bytes with U+FFFD).
    pub fn string_in(&self, range: Range<usize>) -> String {
        let bytes = self.bytes_in(range);
        match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        }
    }

    /// Decodes the full text as UTF-8.
    pub fn string(&self) -> String {
        self.string_in(0..self.length)
    }

    /// Returns the byte at `offset`.
    pub fn byte_at(&self, offset: usize) -> u8 {
        assert!(offset < self.length, "byte offset {offset} out of bounds {}", self.length);
        let mut out = 0u8;
        self.for_each_span(offset..(offset + 1), |span| {
            out = span[0];
            false
        });
        out
    }

    // --- Lines ---

    /// Byte offset of the `n`-th (0-based) LF byte, or `None` if `n >= line_feeds()`.
    pub fn position_of_line_feed(&self, n: usize) -> Option<usize> {
        if n >= self.line_feeds {
            return None;
        }
        let li = self.ends.partition_point(|t| t.line_feeds <= n);
        let before = self.before(li);
        let mut remaining = n - before.line_feeds;
        let mut pos = before.bytes;
        for piece in &self.leaves.get(li)?.pieces {
            if remaining >= piece.line_feeds {
                remaining -= piece.line_feeds;
                pos += piece.length;
                continue;
            }
            let abs = piece
                .buffer
                .position_of_line_feed_in(remaining, piece.range())?;
            return Some(pos + abs - piece.start);
        }
        None
    }

    /// Byte offset where 0-based `line` starts.
    pub fn line_start(&self, line: usize) -> usize {
        if line == 0 {
            return 0;
        }
        if line > self.line_feeds {
            return self.length;
        }
        self.position_of_line_feed(line - 1).unwrap() + 1
    }

    /// Byte offset where 0-based `line` ends (excluding the trailing LF).
    pub fn line_end(&self, line: usize) -> usize {
        if line >= self.line_feeds {
            return self.length;
        }
        self.position_of_line_feed(line).unwrap()
    }

    /// Byte range of 0-based `line` (excluding the trailing LF).
    pub fn line_range(&self, line: usize) -> Range<usize> {
        let start = self.line_start(line);
        // Most lines end close by, which is quicker to scan than to look up.
        const NEAR: usize = 1024;
        let near = (start + NEAR).min(self.length);
        let (mut pos, mut end) = (start, None);
        self.for_each_span(start..near, |span| {
            end = memchr::memchr(b'\n', span).map(|i| pos + i);
            pos += span.len();
            end.is_none()
        });
        let end = end.unwrap_or_else(|| if near == self.length { near } else { self.line_end(line) });
        start..end
    }

    /// Copies the raw UTF-8 bytes of 0-based `line` (excluding the trailing LF).
    pub fn line_bytes(&self, line: usize) -> Vec<u8> {
        self.bytes_in(self.line_range(line))
    }

    /// 0-based line index containing `offset`.
    pub fn line_at(&self, offset: usize) -> usize {
        let li = self.ends.partition_point(|t| t.bytes <= offset);
        let Some(leaf) = self.leaves.get(li) else { return self.line_feeds };
        let Totals { bytes: mut pos, line_feeds: mut lines, .. } = self.before(li);
        for piece in &leaf.pieces {
            if offset >= pos + piece.length {
                lines += piece.line_feeds;
                pos += piece.length;
                continue;
            }
            return lines
                + piece
                    .buffer
                    .line_feeds_in(piece.start..(piece.start + offset - pos));
        }
        self.line_feeds
    }

    // --- UTF-16 coordinates ---

    /// UTF-16 code-unit offset corresponding to byte `offset`.
    pub fn utf16_offset_at(&self, offset: usize) -> usize {
        let li = self.ends.partition_point(|t| t.bytes <= offset);
        let Some(leaf) = self.leaves.get(li) else { return self.utf16_length };
        let Totals { bytes: mut pos, utf16: mut units, .. } = self.before(li);
        for piece in &leaf.pieces {
            if offset >= pos + piece.length {
                units += piece.utf16;
                pos += piece.length;
                continue;
            }
            return units
                + piece
                    .buffer
                    .utf16_count_in(piece.start..(piece.start + offset - pos));
        }
        self.utf16_length
    }

    /// Byte offset corresponding to `units` UTF-16 code units from the start.
    pub fn offset_at_utf16(&self, units: usize) -> usize {
        if units == 0 {
            return 0;
        }
        let li = self.ends.partition_point(|t| t.utf16 <= units);
        let Some(leaf) = self.leaves.get(li) else { return self.length };
        let before = self.before(li);
        let mut remaining = units - before.utf16;
        let mut pos = before.bytes;
        for piece in &leaf.pieces {
            if remaining >= piece.utf16 {
                remaining -= piece.utf16;
                pos += piece.length;
                continue;
            }
            let abs = piece
                .buffer
                .position_after_utf16_in(remaining, piece.range());
            return pos + abs - piece.start;
        }
        self.length
    }

    /// Lengths of identical leading and trailing spans judged by shared piece identity
    /// (cheap, conservative).
    pub(crate) fn common_edges(&self, other: &PieceTable) -> (usize, usize) {
        let same = |x: &Piece, y: &Piece| {
            x.buffer.ptr_eq(&y.buffer) && x.start == y.start && x.length == y.length
        };

        let mut prefix = 0usize;
        let mut a_fwd = self.leaves.iter().flat_map(|l| l.pieces.iter());
        let mut b_fwd = other.leaves.iter().flat_map(|l| l.pieces.iter());
        while let (Some(x), Some(y)) = (a_fwd.next(), b_fwd.next()) {
            if same(x, y) {
                prefix += x.length;
                continue;
            }
            if x.buffer.ptr_eq(&y.buffer) && x.start == y.start {
                prefix += x.length.min(y.length);
            }
            break;
        }

        let max_suffix = self.length.min(other.length).saturating_sub(prefix);
        let mut suffix = 0usize;
        let mut a_rev = self.leaves.iter().rev().flat_map(|l| l.pieces.iter().rev());
        let mut b_rev = other.leaves.iter().rev().flat_map(|l| l.pieces.iter().rev());
        while let (Some(x), Some(y)) = (a_rev.next(), b_rev.next()) {
            if same(x, y) {
                suffix += x.length;
                continue;
            }
            if x.buffer.ptr_eq(&y.buffer) && x.start + x.length == y.start + y.length {
                suffix += x.length.min(y.length);
            }
            break;
        }

        (prefix, suffix.min(max_suffix))
    }
}
