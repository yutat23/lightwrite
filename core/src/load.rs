//! File loading, encoding detection, UTF-8 repair, and newline normalization.

use std::fmt;
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::SystemTime;

use memmap2::Mmap;

use crate::buffer::{scan, ByteBuffer};
use crate::encoding::Decoder;

/// Default file size threshold (16 MiB) above which files are streamed to a private
/// temporary file and memory-mapped instead of held in a heap `Vec<u8>`.
pub const DEFAULT_MMAP_THRESHOLD: usize = 16 * 1024 * 1024;
/// Default streaming read/write chunk size (1 MiB).
pub const DEFAULT_CHUNK_SIZE: usize = 1024 * 1024;
/// Sample size used for encoding detection (1 MiB, matching the Swift core).
const ENCODING_SAMPLE_SIZE: usize = 1024 * 1024;

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const UTF16_LE_BOM: &[u8] = &[0xFF, 0xFE];
const UTF16_BE_BOM: &[u8] = &[0xFE, 0xFF];
const REPLACEMENT_UTF8: &[u8] = &[0xEF, 0xBF, 0xBD];

/// Supported and detectable text encodings (matching Swift `TextEncoding`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextEncoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    ShiftJis,
    EucJp,
    Iso2022Jp,
    Windows1252,
}

impl TextEncoding {
    pub fn display_name(self) -> &'static str {
        match self {
            TextEncoding::Utf8 => "UTF-8",
            TextEncoding::Utf16Le => "UTF-16 LE",
            TextEncoding::Utf16Be => "UTF-16 BE",
            TextEncoding::ShiftJis => "Shift_JIS",
            TextEncoding::EucJp => "EUC-JP",
            TextEncoding::Iso2022Jp => "JIS (ISO-2022-JP)",
            TextEncoding::Windows1252 => "Western (Windows-1252)",
        }
    }

    pub fn bom(self) -> &'static [u8] {
        match self {
            TextEncoding::Utf8 => UTF8_BOM,
            TextEncoding::Utf16Le => UTF16_LE_BOM,
            TextEncoding::Utf16Be => UTF16_BE_BOM,
            _ => &[],
        }
    }

    pub fn supports_bom(self) -> bool {
        !self.bom().is_empty()
    }
}

/// Line ending style detected in a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineEnding {
    Lf,
    Crlf,
    Cr,
}

impl LineEnding {
    pub fn display_name(self) -> &'static str {
        match self {
            LineEnding::Lf => "LF",
            LineEnding::Crlf => "CRLF",
            LineEnding::Cr => "CR",
        }
    }

    pub fn bytes(self) -> &'static [u8] {
        match self {
            LineEnding::Lf => b"\n",
            LineEnding::Crlf => b"\r\n",
            LineEnding::Cr => b"\r",
        }
    }
}

/// Result of loading a text file or byte slice.
pub struct LoadedText {
    pub buffer: ByteBuffer,
    pub encoding: TextEncoding,
    pub has_bom: bool,
    pub line_ending: LineEnding,
    pub mixed_line_endings: bool,
    /// Number of invalid UTF-8 bytes replaced with U+FFFD during decoding.
    pub invalid_sequences: usize,
}

/// Errors that can occur while loading a file.
#[derive(Debug)]
pub enum LoadError {
    Io(io::Error),
    UnsupportedEncoding(TextEncoding),
    /// The source file changed in size or modification timestamp while being read.
    ModifiedDuringLoad,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Io(e) => write!(f, "I/O error: {e}"),
            LoadError::UnsupportedEncoding(enc) => {
                write!(f, "unsupported encoding: {}", enc.display_name())
            }
            LoadError::ModifiedDuringLoad => {
                write!(f, "source file was modified while loading")
            }
        }
    }
}

impl std::error::Error for LoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LoadError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for LoadError {
    fn from(err: io::Error) -> Self {
        LoadError::Io(err)
    }
}

/// Configuration for [`load_file_with_options`].
#[derive(Debug, Clone, Copy)]
pub struct LoadOptions {
    pub forced_encoding: Option<TextEncoding>,
    /// Files at least this large use the temporary-file + mmap (or macOS clonefile) path.
    pub mmap_threshold: usize,
    /// Streaming read/write chunk size in bytes.
    pub chunk_size: usize,
    /// Enables the macOS APFS `clonefile` fast path for valid LF-only UTF-8 files.
    pub allow_clonefile: bool,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            forced_encoding: None,
            mmap_threshold: DEFAULT_MMAP_THRESHOLD,
            chunk_size: DEFAULT_CHUNK_SIZE,
            allow_clonefile: true,
        }
    }
}

/// Encoding detector matching Swift's `EncodingDetector`.
pub struct EncodingDetector;

impl EncodingDetector {
    /// Detects encoding and BOM presence from the leading bytes of a file.
    pub fn detect(sample: &[u8]) -> (TextEncoding, bool) {
        if sample.starts_with(UTF8_BOM) {
            return (TextEncoding::Utf8, true);
        }
        if sample.starts_with(UTF16_LE_BOM) {
            return (TextEncoding::Utf16Le, true);
        }
        if sample.starts_with(UTF16_BE_BOM) {
            return (TextEncoding::Utf16Be, true);
        }
        if sample.is_empty() {
            return (TextEncoding::Utf8, false);
        }

        // UTF-16 without BOM: many NUL bytes on one parity.
        let m = sample.len().min(64 * 1024);
        let mut even_nul = 0usize;
        let mut odd_nul = 0usize;
        for (i, &b) in sample[..m].iter().enumerate() {
            if b == 0 {
                if i & 1 == 0 {
                    even_nul += 1;
                } else {
                    odd_nul += 1;
                }
            }
        }
        if even_nul + odd_nul > m / 8 {
            if odd_nul > even_nul * 4 {
                return (TextEncoding::Utf16Le, false);
            }
            if even_nul > odd_nul * 4 {
                return (TextEncoding::Utf16Be, false);
            }
        }

        let mut has_high = false;
        let mut has_esc = false;
        let n = sample.len();
        for i in 0..n {
            let b = sample[i];
            if b >= 0x80 {
                has_high = true;
                break;
            }
            if b == 0x1B && i + 2 < n && sample[i + 1] == 0x24 && (sample[i + 2] == 0x42 || sample[i + 2] == 0x40) {
                has_esc = true;
            }
        }
        if !has_high && has_esc {
            return (TextEncoding::Iso2022Jp, false);
        }

        if scan::is_valid_utf8_sample(sample) {
            return (TextEncoding::Utf8, false);
        }

        let (sjis_chars, sjis_errors) = sjis_score(sample);
        let (euc_chars, euc_errors) = euc_score(sample);
        if sjis_errors == 0 && euc_errors == 0 {
            let enc = if euc_chars > sjis_chars {
                TextEncoding::EucJp
            } else {
                TextEncoding::ShiftJis
            };
            return (enc, false);
        }
        if sjis_errors <= euc_errors && sjis_errors * 50 < sjis_chars.max(1) {
            return (TextEncoding::ShiftJis, false);
        }
        if euc_errors < sjis_errors && euc_errors * 50 < euc_chars.max(1) {
            return (TextEncoding::EucJp, false);
        }
        let enc = if sjis_errors <= euc_errors {
            TextEncoding::ShiftJis
        } else {
            TextEncoding::Windows1252
        };
        (enc, false)
    }
}

fn sjis_score(bytes: &[u8]) -> (usize, usize) {
    let n = bytes.len();
    let mut i = 0;
    let mut chars = 0;
    let mut errors = 0;
    while i < n {
        let b = bytes[i];
        if b < 0x80 || (0xA1..=0xDF).contains(&b) {
            i += 1;
            continue;
        }
        if (0x81..=0x9F).contains(&b) || (0xE0..=0xFC).contains(&b) {
            if i + 1 >= n {
                break;
            }
            let t = bytes[i + 1];
            if (0x40..=0x7E).contains(&t) || (0x80..=0xFC).contains(&t) {
                chars += 1;
                i += 2;
                continue;
            }
        }
        errors += 1;
        i += 1;
    }
    (chars, errors)
}

fn euc_score(bytes: &[u8]) -> (usize, usize) {
    let n = bytes.len();
    let mut i = 0;
    let mut chars = 0;
    let mut errors = 0;
    while i < n {
        let b = bytes[i];
        if b < 0x80 {
            i += 1;
            continue;
        }
        if b == 0x8E {
            if i + 1 >= n {
                break;
            }
            if (0xA1..=0xDF).contains(&bytes[i + 1]) {
                chars += 1;
                i += 2;
                continue;
            }
        } else if b == 0x8F {
            if i + 2 >= n {
                break;
            }
            if (0xA1..=0xFE).contains(&bytes[i + 1]) && (0xA1..=0xFE).contains(&bytes[i + 2]) {
                chars += 1;
                i += 3;
                continue;
            }
        } else if (0xA1..=0xFE).contains(&b) {
            if i + 1 >= n {
                break;
            }
            if (0xA1..=0xFE).contains(&bytes[i + 1]) {
                chars += 1;
                i += 2;
                continue;
            }
        }
        errors += 1;
        i += 1;
    }
    (chars, errors)
}

fn resolve_encoding(sample: &[u8], forced: Option<TextEncoding>) -> Result<(TextEncoding, bool), LoadError> {
    let (encoding, has_bom) = if let Some(enc) = forced {
        let bom = enc.bom();
        let has_bom = !bom.is_empty() && sample.starts_with(bom);
        (enc, has_bom)
    } else {
        EncodingDetector::detect(sample)
    };
    Ok((encoding, has_bom))
}

/// Turns the file's bytes into UTF-8: UTF-8 is repaired in place, other encodings are converted.
enum TextDecoder {
    Utf8(Utf8Repairer),
    Other(Decoder),
}

impl TextDecoder {
    fn new(encoding: TextEncoding) -> Self {
        match Decoder::new(encoding) {
            Some(d) => TextDecoder::Other(d),
            None => TextDecoder::Utf8(Utf8Repairer::new()),
        }
    }

    fn process<F>(&mut self, input: &[u8], emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        match self {
            TextDecoder::Utf8(r) => r.process(input, emit),
            TextDecoder::Other(d) => d.decode(input, false, emit),
        }
    }

    fn finish<F>(&mut self, emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        match self {
            TextDecoder::Utf8(r) => r.finish(emit),
            TextDecoder::Other(d) => d.decode(&[], true, emit),
        }
    }

    /// Number of sequences replaced with U+FFFD.
    fn invalid(&self) -> usize {
        match self {
            TextDecoder::Utf8(r) => r.invalid,
            TextDecoder::Other(d) => d.errors(),
        }
    }

    /// Expected size of the UTF-8 output for `input_len` bytes (Swift's capacity hints).
    fn capacity_hint(&self, input_len: usize) -> usize {
        match self {
            TextDecoder::Utf8(_) => input_len,
            TextDecoder::Other(_) => input_len.saturating_mul(3) / 2,
        }
    }
}

/// Streaming UTF-8 validator and byte-by-byte U+FFFD repairer matching Swift's `repairUTF8`.
struct Utf8Repairer {
    pending: [u8; 4],
    pending_len: usize,
    invalid: usize,
}

impl Utf8Repairer {
    fn new() -> Self {
        Self {
            pending: [0; 4],
            pending_len: 0,
            invalid: 0,
        }
    }

    #[inline]
    fn shift_pending(&mut self, count: usize) {
        self.pending.copy_within(count..self.pending_len, 0);
        self.pending_len -= count;
    }

    fn process<F>(&mut self, input: &[u8], emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        let mut consumed = 0usize;

        while self.pending_len > 0 {
            let b0 = self.pending[0];
            if b0 < 0x80 {
                emit(&[b0])?;
                self.shift_pending(1);
                continue;
            }
            let expected = scan::utf8_lead_len(b0);
            if expected == 0 {
                emit(REPLACEMENT_UTF8)?;
                self.invalid += 1;
                self.shift_pending(1);
                continue;
            }
            let remaining_in = input.len() - consumed;
            let total = self.pending_len + remaining_in;
            if total < expected {
                self.pending[self.pending_len..total].copy_from_slice(&input[consumed..]);
                self.pending_len = total;
                return Ok(());
            }

            let mut seq = [0u8; 4];
            let from_pending = self.pending_len.min(expected);
            seq[..from_pending].copy_from_slice(&self.pending[..from_pending]);
            let from_input = expected - from_pending;
            if from_input > 0 {
                seq[from_pending..expected].copy_from_slice(&input[consumed..consumed + from_input]);
            }

            if std::str::from_utf8(&seq[..expected]).is_ok() {
                emit(&seq[..expected])?;
                if from_input > 0 {
                    consumed += from_input;
                    self.pending_len = 0;
                } else {
                    self.shift_pending(expected);
                }
            } else {
                emit(REPLACEMENT_UTF8)?;
                self.invalid += 1;
                self.shift_pending(1);
            }
        }

        let mut rest = &input[consumed..];
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(_) => {
                    emit(rest)?;
                    break;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if valid > 0 {
                        emit(&rest[..valid])?;
                    }
                    let tail = &rest[valid..];
                    if e.error_len().is_none() {
                        // Incomplete valid UTF-8 prefix at the end of this chunk.
                        self.pending[..tail.len()].copy_from_slice(tail);
                        self.pending_len = tail.len();
                        break;
                    } else {
                        // Replace each invalid byte individually (matching Swift `repairUTF8`).
                        emit(REPLACEMENT_UTF8)?;
                        self.invalid += 1;
                        rest = &tail[1..];
                    }
                }
            }
        }

        Ok(())
    }

    fn finish<F>(&mut self, emit: &mut F) -> io::Result<()>
    where
        F: FnMut(&[u8]) -> io::Result<()>,
    {
        while self.pending_len > 0 {
            let b0 = self.pending[0];
            if b0 < 0x80 {
                emit(&[b0])?;
                self.shift_pending(1);
                continue;
            }
            let expected = scan::utf8_lead_len(b0);
            if expected >= 2
                && expected <= self.pending_len
                && std::str::from_utf8(&self.pending[..expected]).is_ok()
            {
                emit(&self.pending[..expected])?;
                self.shift_pending(expected);
            } else {
                emit(REPLACEMENT_UTF8)?;
                self.invalid += 1;
                self.shift_pending(1);
            }
        }
        Ok(())
    }
}

/// Output sink for normalized UTF-8 bytes: either an in-memory `Vec<u8>` or a buffered temp file.
enum OutputSink {
    Memory(Vec<u8>),
    TempFile {
        file: File,
        buf: Vec<u8>,
        flush_threshold: usize,
        written: usize,
    },
}

impl OutputSink {
    fn memory(capacity: usize) -> Self {
        Self::Memory(Vec::with_capacity(capacity))
    }

    fn temp_file(file: File, buf_capacity: usize) -> Self {
        let cap = buf_capacity.max(64 * 1024);
        Self::TempFile {
            file,
            buf: Vec::with_capacity(cap),
            flush_threshold: cap,
            written: 0,
        }
    }

    #[inline]
    fn write_slice(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        match self {
            OutputSink::Memory(v) => {
                v.extend_from_slice(bytes);
                Ok(())
            }
            OutputSink::TempFile {
                file,
                buf,
                flush_threshold,
                written,
            } => {
                if buf.is_empty() && bytes.len() >= *flush_threshold {
                    file.write_all(bytes)?;
                    *written += bytes.len();
                    return Ok(());
                }
                if buf.len() + bytes.len() > buf.capacity() {
                    if !buf.is_empty() {
                        file.write_all(buf)?;
                        *written += buf.len();
                        buf.clear();
                    }
                    if bytes.len() >= *flush_threshold {
                        file.write_all(bytes)?;
                        *written += bytes.len();
                        return Ok(());
                    }
                }
                buf.extend_from_slice(bytes);
                Ok(())
            }
        }
    }

    #[inline]
    fn write_byte(&mut self, b: u8) -> io::Result<()> {
        match self {
            OutputSink::Memory(v) => {
                v.push(b);
                Ok(())
            }
            OutputSink::TempFile {
                file,
                buf,
                written,
                ..
            } => {
                if buf.len() == buf.capacity() {
                    file.write_all(buf)?;
                    *written += buf.len();
                    buf.clear();
                }
                buf.push(b);
                Ok(())
            }
        }
    }

    fn finish_memory(self) -> Vec<u8> {
        match self {
            OutputSink::Memory(v) => v,
            OutputSink::TempFile { .. } => unreachable!(),
        }
    }

    fn finish_temp_file(self) -> io::Result<(File, usize)> {
        match self {
            OutputSink::TempFile {
                mut file,
                buf,
                mut written,
                ..
            } => {
                if !buf.is_empty() {
                    file.write_all(&buf)?;
                    written += buf.len();
                }
                file.flush()?;
                Ok((file, written))
            }
            OutputSink::Memory(_) => unreachable!(),
        }
    }
}

/// Streaming CRLF / standalone CR -> LF normalizer that tracks newline counts.
struct NewlineNormalizer {
    pending_cr: bool,
    crlf: usize,
    cr: usize,
}

impl NewlineNormalizer {
    fn new() -> Self {
        Self {
            pending_cr: false,
            crlf: 0,
            cr: 0,
        }
    }

    fn process(&mut self, input: &[u8], out: &mut OutputSink) -> io::Result<()> {
        if input.is_empty() {
            return Ok(());
        }
        let mut i = 0usize;
        if self.pending_cr {
            self.pending_cr = false;
            if input[0] == b'\n' {
                self.crlf += 1;
                i = 1;
            } else {
                self.cr += 1;
            }
            out.write_byte(b'\n')?;
        }
        let mut start = i;
        let n = input.len();
        while i < n {
            let Some(rel) = memchr::memchr(b'\r', &input[i..]) else {
                break;
            };
            let j = i + rel;
            if j > start {
                out.write_slice(&input[start..j])?;
            }
            if j + 1 == n {
                self.pending_cr = true;
                return Ok(());
            }
            if input[j + 1] == b'\n' {
                self.crlf += 1;
                i = j + 2;
            } else {
                self.cr += 1;
                i = j + 1;
            }
            out.write_byte(b'\n')?;
            start = i;
        }
        if start < n {
            out.write_slice(&input[start..])?;
        }
        Ok(())
    }

    fn finish(&mut self, out: &mut OutputSink) -> io::Result<()> {
        if self.pending_cr {
            self.pending_cr = false;
            self.cr += 1;
            out.write_byte(b'\n')?;
        }
        Ok(())
    }
}

/// Decides dominant line ending and mixed flag using the exact tie-breaking rule of Swift `TextLoader`:
/// `LF > CRLF > CR` on ties, defaulting to `LF` when no newlines exist.
fn resolve_line_ending(total_lf: usize, crlf: usize, cr: usize) -> (LineEnding, bool) {
    let lf = total_lf.saturating_sub(crlf + cr);
    let present = usize::from(lf > 0) + usize::from(crlf > 0) + usize::from(cr > 0);
    let ending = if lf >= crlf && lf >= cr {
        LineEnding::Lf
    } else if crlf >= cr {
        LineEnding::Crlf
    } else {
        LineEnding::Cr
    };
    (ending, present > 1)
}

/// Snapshot of file size and mtime used to detect concurrent source edits during loading.
struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
}

impl FileFingerprint {
    fn from_meta(meta: &Metadata) -> Self {
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }

    fn matches(&self, meta: &Metadata, observed_bytes: u64) -> bool {
        observed_bytes == self.len
            && meta.len() == self.len
            && meta.modified().ok() == self.modified
    }
}

/// Reads up to `buf.len()` bytes, retrying on `EINTR` and stopping at EOF.
fn read_chunk(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Maps a private backing file and builds the 64 KiB block index in parallel.
pub(crate) fn map_private_file(file: File, offset: usize, len: usize) -> io::Result<ByteBuffer> {
    if len == 0 {
        return Ok(ByteBuffer::empty());
    }
    // SAFETY: `file` is a private temporary file (unlinked on Unix, delete-on-close on Windows)
    // that is never written to again after this point, so no concurrent modification or truncation
    // can occur while the mapping is live.
    let mmap = unsafe { Mmap::map(&file)? };
    #[cfg(unix)]
    let _ = mmap.advise(memmap2::Advice::Sequential);

    let buffer = ByteBuffer::from_mapped(
        mmap,
        offset,
        len,
        #[cfg(windows)]
        Some(file),
    );

    #[cfg(unix)]
    // Switching back to Normal avoids unnecessary read-ahead on random line lookups.
    buffer.advise_normal();

    Ok(buffer)
}

/// Loads a text buffer from an in-memory byte slice.
pub fn load_bytes(data: &[u8], forced_encoding: Option<TextEncoding>) -> Result<LoadedText, LoadError> {
    let sample_len = data.len().min(ENCODING_SAMPLE_SIZE);
    let (encoding, has_bom) = resolve_encoding(&data[..sample_len], forced_encoding)?;
    let bom_len = if has_bom { encoding.bom().len() } else { 0 };
    let body = &data[bom_len..];

    if encoding == TextEncoding::Utf8 && std::str::from_utf8(body).is_ok() && memchr::memchr(b'\r', body).is_none() {
        let buffer = ByteBuffer::from_slice(body);
        return Ok(LoadedText {
            buffer,
            encoding,
            has_bom,
            line_ending: LineEnding::Lf,
            mixed_line_endings: false,
            invalid_sequences: 0,
        });
    }

    let mut decoder = TextDecoder::new(encoding);
    let mut sink = OutputSink::memory(decoder.capacity_hint(body.len()));
    let mut norm = NewlineNormalizer::new();
    decoder.process(body, &mut |span| norm.process(span, &mut sink))?;
    decoder.finish(&mut |span| norm.process(span, &mut sink))?;
    norm.finish(&mut sink)?;

    let buffer = ByteBuffer::from_vec(sink.finish_memory());
    let (line_ending, mixed_line_endings) = resolve_line_ending(buffer.line_feeds(), norm.crlf, norm.cr);
    Ok(LoadedText {
        buffer,
        encoding,
        has_bom,
        line_ending,
        mixed_line_endings,
        invalid_sequences: decoder.invalid(),
    })
}

/// Loads a text file with default options (16 MiB mmap threshold, auto encoding detection).
pub fn load_file(path: impl AsRef<Path>) -> Result<LoadedText, LoadError> {
    load_file_with_options(path, LoadOptions::default())
}

/// Loads a text file with custom [`LoadOptions`].
pub fn load_file_with_options(
    path: impl AsRef<Path>,
    options: LoadOptions,
) -> Result<LoadedText, LoadError> {
    let path = path.as_ref();
    let file = File::open(path)?;
    let meta_before = file.metadata()?;
    let fp_before = FileFingerprint::from_meta(&meta_before);
    let file_len = meta_before.len();

    if file_len < options.mmap_threshold as u64 {
        return load_small_file(file, fp_before, options.forced_encoding);
    }

    load_large_file(file, path, fp_before, options)
}

/// Reads a small file completely into memory, closes the file handle immediately, and processes it.
fn load_small_file(
    mut file: File,
    fp_before: FileFingerprint,
    forced_encoding: Option<TextEncoding>,
) -> Result<LoadedText, LoadError> {
    let mut data = Vec::with_capacity(fp_before.len as usize);
    file.read_to_end(&mut data)?;
    let meta_after = file.metadata()?;
    drop(file);

    if !fp_before.matches(&meta_after, data.len() as u64) {
        return Err(LoadError::ModifiedDuringLoad);
    }

    let sample_len = data.len().min(ENCODING_SAMPLE_SIZE);
    let (encoding, has_bom) = resolve_encoding(&data[..sample_len], forced_encoding)?;
    let bom_len = if has_bom { encoding.bom().len() } else { 0 };
    let body = &data[bom_len..];

    if encoding == TextEncoding::Utf8 && std::str::from_utf8(body).is_ok() && memchr::memchr(b'\r', body).is_none() {
        if bom_len > 0 {
            data.drain(..bom_len);
        }
        let buffer = ByteBuffer::from_vec(data);
        return Ok(LoadedText {
            buffer,
            encoding,
            has_bom,
            line_ending: LineEnding::Lf,
            mixed_line_endings: false,
            invalid_sequences: 0,
        });
    }

    let mut decoder = TextDecoder::new(encoding);
    let mut sink = OutputSink::memory(decoder.capacity_hint(body.len()));
    let mut norm = NewlineNormalizer::new();
    decoder.process(body, &mut |span| norm.process(span, &mut sink))?;
    decoder.finish(&mut |span| norm.process(span, &mut sink))?;
    norm.finish(&mut sink)?;

    let buffer = ByteBuffer::from_vec(sink.finish_memory());
    let (line_ending, mixed_line_endings) = resolve_line_ending(buffer.line_feeds(), norm.crlf, norm.cr);
    Ok(LoadedText {
        buffer,
        encoding,
        has_bom,
        line_ending,
        mixed_line_endings,
        invalid_sequences: decoder.invalid(),
    })
}

/// Streams a large file into a private temporary file (1 pass: UTF-8 repair + LF normalization)
/// and memory-maps the temporary file. Uses macOS COW `clonefile` when valid UTF-8 with no CR.
fn load_large_file(
    mut file: File,
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))] path: &Path,
    fp_before: FileFingerprint,
    options: LoadOptions,
) -> Result<LoadedText, LoadError> {
    let chunk_size = options.chunk_size.max(1);

    // Read the initial sample for encoding detection (never mmap the original file).
    let sample_cap = (fp_before.len as usize).min(ENCODING_SAMPLE_SIZE);
    let mut sample = vec![0u8; sample_cap];
    let sample_len = read_chunk(&mut file, &mut sample)?;
    sample.truncate(sample_len);

    let (encoding, has_bom) = resolve_encoding(&sample, options.forced_encoding)?;
    let bom_len = if has_bom { encoding.bom().len() } else { 0 };
    let sample_body = &sample[bom_len..];

    // macOS fast path: if the sample is valid UTF-8 with no CR, try APFS clonefile (COW) + mmap.
    #[cfg(target_os = "macos")]
    if options.allow_clonefile
        && encoding == TextEncoding::Utf8
        && scan::is_valid_utf8_sample(sample_body)
        && memchr::memchr(b'\r', sample_body).is_none()
    {
        if let Some(buffer) = try_macos_clone_path(&file, path, bom_len, &fp_before)? {
            return Ok(LoadedText {
                buffer,
                encoding,
                has_bom,
                line_ending: LineEnding::Lf,
                mixed_line_endings: false,
                invalid_sequences: 0,
            });
        }
    }

    // General path: 1-pass decoding (or UTF-8 repair) + LF normalization into a private temporary file.
    let tmp = tempfile::tempfile()?;
    let mut sink = OutputSink::temp_file(tmp, chunk_size.max(DEFAULT_CHUNK_SIZE));
    let mut decoder = TextDecoder::new(encoding);
    let mut norm = NewlineNormalizer::new();

    for piece in sample_body.chunks(chunk_size) {
        decoder.process(piece, &mut |span| norm.process(span, &mut sink))?;
    }

    let mut total_read = sample_len as u64;
    let mut read_buf = vec![0u8; chunk_size];
    loop {
        let n = read_chunk(&mut file, &mut read_buf)?;
        if n == 0 {
            break;
        }
        total_read += n as u64;
        decoder.process(&read_buf[..n], &mut |span| norm.process(span, &mut sink))?;
    }

    decoder.finish(&mut |span| norm.process(span, &mut sink))?;
    norm.finish(&mut sink)?;

    let meta_after = file.metadata()?;
    drop(file);
    if !fp_before.matches(&meta_after, total_read) {
        return Err(LoadError::ModifiedDuringLoad);
    }

    let (tmp_file, out_len) = sink.finish_temp_file()?;
    let buffer = map_private_file(tmp_file, 0, out_len)?;
    let (line_ending, mixed_line_endings) = resolve_line_ending(buffer.line_feeds(), norm.crlf, norm.cr);
    Ok(LoadedText {
        buffer,
        encoding,
        has_bom,
        line_ending,
        mixed_line_endings,
        invalid_sequences: decoder.invalid(),
    })
}

#[cfg(target_os = "macos")]
fn try_macos_clone_path(
    file: &File,
    source_path: &Path,
    bom_len: usize,
    fp_before: &FileFingerprint,
) -> Result<Option<ByteBuffer>, LoadError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::AsRawFd;

    extern "C" {
        fn fclonefileat(
            srcfd: libc::c_int,
            dst_dirfd: libc::c_int,
            dst: *const libc::c_char,
            flags: u32,
        ) -> libc::c_int;
    }

    // Clone into a fresh private directory (mode 0700, created by us) so no other user can swap
    // the clone between creating and opening it. Try the system temp dir first, then a directory
    // next to the source (clones only work within one volume).
    let mut parents = vec![std::env::temp_dir()];
    if let Some(parent) = source_path.parent() {
        if !parent.as_os_str().is_empty() {
            parents.push(parent.to_path_buf());
        }
    }

    let mut cloned_file = None;
    for parent in parents {
        let Ok(dir) = tempfile::Builder::new().prefix(".lightwrite-").tempdir_in(&parent) else {
            continue;
        };
        let dst = dir.path().join("clone");
        let Ok(c_dst) = CString::new(dst.as_os_str().as_bytes()) else {
            continue;
        };
        // SAFETY: `file.as_raw_fd()` is a valid open file descriptor, `AT_FDCWD` is valid,
        // and `c_dst` is a valid NUL-terminated path string.
        let rc = unsafe { fclonefileat(file.as_raw_fd(), libc::AT_FDCWD, c_dst.as_ptr(), 0) };
        if rc != 0 {
            continue;
        }
        let opened = File::open(&dst);
        // Map only a clone that is unlinked: then nothing else can reach (and truncate) it.
        let unlinked = std::fs::remove_file(&dst).is_ok();
        match opened {
            Ok(cf) if unlinked => {
                cloned_file = Some(cf);
                break;
            }
            _ => return Ok(None),
        }
    }

    let Some(cf) = cloned_file else {
        return Ok(None);
    };

    let clone_len = cf.metadata()?.len();
    let meta_after = file.metadata()?;
    if !fp_before.matches(&meta_after, clone_len) {
        return Err(LoadError::ModifiedDuringLoad);
    }

    let body_len = (clone_len as usize).saturating_sub(bom_len);
    if body_len == 0 {
        return Ok(Some(ByteBuffer::empty()));
    }

    // SAFETY: `cf` is an unlinked APFS COW clone owned exclusively by this process,
    // completely isolated from subsequent edits or truncations of the original file.
    let mmap = unsafe { Mmap::map(&cf)? };
    let _ = mmap.advise(memmap2::Advice::Sequential);
    drop(cf);

    let mut buffer = ByteBuffer::from_mapped_unindexed(mmap, bom_len, body_len);
    let info = buffer.build_index_with_validate();
    if info.valid_utf8 && info.cr_count == 0 {
        buffer.advise_normal();
        return Ok(Some(buffer));
    }

    // Found CR or invalid UTF-8 beyond the initial sample: fall back to the general streaming path.
    Ok(None)
}
