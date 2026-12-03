//! Core UI-independent text engine for LightWrite.

pub mod buffer;
pub mod load;

pub use buffer::{ByteBuffer, IndexInfo};
pub use load::{
    load_bytes, load_file, load_file_with_options, EncodingDetector, LineEnding, LoadError,
    LoadOptions, LoadedText, TextEncoding, DEFAULT_CHUNK_SIZE, DEFAULT_MMAP_THRESHOLD,
};
