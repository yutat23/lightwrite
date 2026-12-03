//! Core UI-independent text engine for LightWrite.

pub mod buffer;
pub mod encoding;
pub mod grep;
pub mod load;
pub mod model;
pub mod nav;
pub mod piece;
pub mod save;
pub mod search;
pub mod snapshot;
pub mod syntax;

pub use buffer::{ByteBuffer, IndexInfo};
pub use load::{
    load_bytes, load_file, load_file_with_options, EncodingDetector, LineEnding, LoadError,
    LoadOptions, LoadedText, TextEncoding, DEFAULT_CHUNK_SIZE, DEFAULT_MMAP_THRESHOLD,
};
pub use model::{ApplyResult, EditKind, Selection, TextChange, TextEdit, TextModel};
pub use nav::{CharClass, TextNavigation};
pub use piece::{AddStore, Piece, PieceTable};
pub use snapshot::TextSnapshot;
