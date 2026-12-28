//! Core UI-independent text engine for LightWrite.

pub mod buffer;
pub mod encoding;
pub mod grep;
pub mod layout;
pub mod lines;
pub mod load;
pub mod markdown;
pub mod model;
pub mod nav;
pub mod pairs;
pub mod piece;
pub mod rows;
pub mod save;
pub mod search;
pub mod snapshot;
pub mod syntax;
pub mod tools;
pub mod update;
pub mod unicode_tables;

pub use buffer::{ByteBuffer, IndexInfo};
pub use layout::{
    decode_utf8, CellStep, CellWalker, CellWidthTable, CharWidth, LayoutParams, LineLayout, Mark,
    MissingScalarCollector, CELLS_PER_HALF, MAX_ASCII_WIDTH, MAX_TAB_WIDTH,
};
pub use load::{
    load_bytes, load_file, load_file_with_options, EncodingDetector, LineEnding, LoadError,
    LoadOptions, LoadedText, TextEncoding, DEFAULT_CHUNK_SIZE, DEFAULT_MMAP_THRESHOLD,
};
pub use model::{ApplyResult, EditError, EditKind, OffsetMap, PlannedEdits, Selection, TextChange, TextEdit, TextModel};
pub use nav::{CharClass, TextNavigation};
pub use piece::{AddStore, Piece, PieceTable};
pub use rows::{RowIndex, RowPosition, IMMEDIATE_MEASURE_LIMIT};
pub use snapshot::TextSnapshot;
