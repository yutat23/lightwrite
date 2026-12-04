//! Contiguous, immutable document snapshot for search and background work.
//!
//! Unedited (single-piece) documents reuse the underlying buffer or `AddChunk` with
//! zero copying. Multi-piece edited documents are materialized once into memory, or
//! spilled to a private memory-mapped temporary file when larger than 32 MiB.

use std::fmt;
use std::io::{self, BufWriter, Write};
use std::ops::Range;
use std::sync::Arc;

use memmap2::Mmap;

use crate::buffer::ByteBuffer;
use crate::piece::{AddChunk, PieceBuffer, PieceTable};

/// Size limit (32 MiB, matching Swift `OutputSink.memoryLimit`) above which a multi-piece
/// snapshot is materialized into a private memory-mapped temporary file instead of heap RAM.
const SNAPSHOT_MMAP_THRESHOLD: usize = 32 << 20;
const WRITE_BUF_SIZE: usize = 1 << 20;

#[derive(Clone)]
enum SnapshotBacking {
    Empty,
    Original {
        buffer: Arc<ByteBuffer>,
        range: Range<usize>,
    },
    Add {
        chunk: Arc<AddChunk>,
        range: Range<usize>,
    },
    Owned(Arc<[u8]>),
}

/// A contiguous, immutable view of one document generation.
///
/// Cheaply `Clone`able and safe to share across threads (`Send + Sync`), including while
/// the owning [`AddStore`](crate::piece::AddStore) continues appending new bytes.
#[derive(Clone)]
pub struct TextSnapshot {
    backing: SnapshotBacking,
    length: usize,
}

impl fmt::Debug for TextSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextSnapshot")
            .field("length", &self.length)
            .finish()
    }
}

impl AsRef<[u8]> for TextSnapshot {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl TextSnapshot {
    /// Materializes (or zero-copy wraps) `table` into a contiguous byte view.
    ///
    /// Above `SNAPSHOT_MMAP_THRESHOLD` the bytes go to a private temporary file; if that fails the
    /// error is returned rather than retrying in memory (which could need the whole text twice).
    pub fn new(table: &PieceTable) -> io::Result<Self> {
        let length = table.len();
        if length == 0 {
            return Ok(Self {
                backing: SnapshotBacking::Empty,
                length: 0,
            });
        }
        if let Some(piece) = table.single_piece() {
            let range = piece.range();
            let backing = match &piece.buffer {
                PieceBuffer::Original(buf) => SnapshotBacking::Original {
                    buffer: Arc::clone(buf),
                    range,
                },
                PieceBuffer::Add(chunk) => SnapshotBacking::Add {
                    chunk: Arc::clone(chunk),
                    range,
                },
            };
            return Ok(Self { backing, length });
        }
        if length > SNAPSHOT_MMAP_THRESHOLD {
            let buffer = materialize_to_mmap(table)?;
            return Ok(Self {
                backing: SnapshotBacking::Original {
                    buffer: Arc::new(buffer),
                    range: 0..length,
                },
                length,
            });
        }
        let bytes = table.bytes_in(0..length);
        Ok(Self {
            backing: SnapshotBacking::Owned(Arc::from(bytes)),
            length,
        })
    }

    /// Like [`TextSnapshot::new`], but an edited text is always copied into memory (no temporary file).
    pub fn in_memory(table: &PieceTable) -> Self {
        if table.single_piece().is_some() || table.is_empty() {
            if let Ok(s) = Self::new(table) {
                return s;
            }
        }
        let length = table.len();
        Self {
            backing: SnapshotBacking::Owned(Arc::from(table.bytes_in(0..length))),
            length,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.length
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// Returns the entire snapshot as a contiguous byte slice.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match &self.backing {
            SnapshotBacking::Empty => &[],
            SnapshotBacking::Original { buffer, range } => &buffer.as_bytes()[range.clone()],
            SnapshotBacking::Add { chunk, range } => chunk.slice(range.clone()),
            SnapshotBacking::Owned(bytes) => bytes,
        }
    }

    /// Returns the byte slice covering `range`.
    #[inline]
    pub fn bytes(&self, range: Range<usize>) -> &[u8] {
        &self.as_bytes()[range]
    }
}

fn materialize_to_mmap(table: &PieceTable) -> io::Result<ByteBuffer> {
    let tmp = tempfile::tempfile()?;
    let mut writer = BufWriter::with_capacity(WRITE_BUF_SIZE, tmp);
    let mut write_err: Option<io::Error> = None;
    table.for_each_span(0..table.len(), |span| {
        if let Err(e) = writer.write_all(span) {
            write_err = Some(e);
            return false;
        }
        true
    });
    if let Some(e) = write_err {
        return Err(e);
    }
    writer.flush()?;
    let file = writer.into_inner().map_err(|e| e.into_error())?;
    // SAFETY: `file` is a freshly created private temporary file (unlinked on Unix,
    // delete-on-close on Windows) that is never written to again after flushing above.
    let mmap = unsafe { Mmap::map(&file)? };
    Ok(ByteBuffer::from_mapped_unindexed(
        mmap,
        0,
        table.len(),
        #[cfg(windows)]
        Some(file),
    ))
}
