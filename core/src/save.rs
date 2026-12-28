//! Saving text (Swift `TextWriter`): re-encoding, line endings, BOM and a safe replace of the
//! file on disk.
//!
//! The text is written to a staging file in the target's folder and flushed to disk, then moved
//! over the target: `rename` on Unix, `ReplaceFileW` on Windows (which keeps the original's
//! attributes, ACL and creation time, and is retried while another process holds the file open).
//! If anything fails before that, the original is left as it was and the text stays in memory.
//!
//! On Unix a replacement must keep what the original had: owner, group, mode, ACL and extended
//! attributes (macOS). When it cannot (someone else's file in a folder we may write to) or the
//! file has other hard links, the original is overwritten in place instead, from the staging
//! file, which is kept if that write fails.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Seek, Write};
use std::path::{Path, PathBuf};

use crate::encoding::Encoder;
use crate::load::{LineEnding, TextEncoding};
use crate::piece::PieceTable;

/// How to write the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveOptions {
    pub encoding: TextEncoding,
    /// Write a byte order mark (only for encodings that have one).
    pub bom: bool,
    pub line_ending: LineEnding,
    /// Save even when some characters become `?` in `encoding`.
    pub allow_lossy: bool,
}

impl SaveOptions {
    pub fn new(encoding: TextEncoding, bom: bool, line_ending: LineEnding) -> Self {
        Self { encoding, bom, line_ending, allow_lossy: false }
    }
}

#[derive(Debug)]
pub enum SaveError {
    /// `count` characters cannot be represented in `encoding`; nothing was written.
    Unencodable { count: usize, encoding: TextEncoding },
    /// The save failed; the original file is unchanged.
    Io(io::Error),
    /// The save failed after the original started to change. The complete new contents are in
    /// `saved_copy` (and, on Windows, the original may be at `original` under another name).
    Interrupted { error: io::Error, saved_copy: Option<PathBuf>, original: Option<PathBuf> },
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SaveError::Unencodable { count, encoding } => write!(
                f,
                "{count} 文字を {} に変換できません。別の文字コードを選んでください。",
                encoding.display_name()
            ),
            SaveError::Io(e) => e.fmt(f),
            SaveError::Interrupted { error, saved_copy, original } => {
                write!(f, "保存が途中で失敗しました: {error}")?;
                if let Some(p) = saved_copy {
                    write!(f, "\n保存しようとした内容: {}", p.display())?;
                }
                if let Some(p) = original {
                    write!(f, "\n元のファイル: {}", p.display())?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for SaveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SaveError::Io(e) | SaveError::Interrupted { error: e, .. } => Some(e),
            SaveError::Unencodable { .. } => None,
        }
    }
}

impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> Self {
        SaveError::Io(e)
    }
}

/// Streams `table` encoded as `options` says to `sink` in chunks of about 1 MiB. Returns the
/// number of characters replaced with `?`. `allow_lossy` is ignored here.
pub fn encode_table<F>(table: &PieceTable, options: &SaveOptions, sink: F) -> io::Result<usize>
where
    F: FnMut(&[u8]) -> io::Result<()>,
{
    let mut out = Chunked { buf: Vec::with_capacity(Chunked::<F>::SIZE.min(table.len() + 16)), sink };
    if options.bom {
        out.write(options.encoding.bom())?;
    }
    let mut encoder = Encoder::new(options.encoding);
    let mut output = |bytes: &[u8], last: bool, out: &mut Chunked<F>| match &mut encoder {
        Some(e) => e.encode(bytes, last, &mut |b: &[u8]| out.write(b)),
        None => out.write(bytes),
    };
    let eol = options.line_ending.bytes();
    let mut line_buf = Vec::new();
    let mut result = Ok(());
    table.for_each_span(0..table.len(), |span| {
        // A piece can be the whole (mapped) file: work in slices to bound the memory used.
        for slice in span.chunks(Chunked::<F>::SIZE) {
            result = if options.line_ending == LineEnding::Lf {
                output(slice, false, &mut out)
            } else {
                line_buf.clear();
                let mut start = 0;
                for lf in memchr::memchr_iter(b'\n', slice) {
                    line_buf.extend_from_slice(&slice[start..lf]);
                    line_buf.extend_from_slice(eol);
                    start = lf + 1;
                }
                line_buf.extend_from_slice(&slice[start..]);
                output(&line_buf, false, &mut out)
            };
            if result.is_err() {
                return false;
            }
        }
        true
    });
    result?;
    output(&[], true, &mut out)?;
    out.flush()?;
    Ok(encoder.map_or(0, |e| e.errors()))
}

/// Gathers output into chunks of about 1 MiB before handing it to the sink.
struct Chunked<F> {
    buf: Vec<u8>,
    sink: F,
}

impl<F: FnMut(&[u8]) -> io::Result<()>> Chunked<F> {
    const SIZE: usize = 1 << 20;

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() >= Self::SIZE {
            self.flush()?;
            return (self.sink)(bytes);
        }
        self.buf.extend_from_slice(bytes);
        if self.buf.len() >= Self::SIZE {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            (self.sink)(&self.buf)?;
            self.buf.clear();
        }
        Ok(())
    }
}

/// The encoded bytes and the number of characters replaced with `?`.
pub fn encode_to_vec(table: &PieceTable, options: &SaveOptions) -> (Vec<u8>, usize) {
    let mut out = Vec::with_capacity(table.len() + 16);
    let errors = encode_table(table, options, |b| {
        out.extend_from_slice(b);
        Ok(())
    })
    .expect("writing to a Vec does not fail");
    (out, errors)
}

/// Number of characters that cannot be represented in `encoding` (0 for UTF-8 / UTF-16).
pub fn unencodable_count(table: &PieceTable, encoding: TextEncoding) -> usize {
    if matches!(encoding, TextEncoding::Utf8 | TextEncoding::Utf16Le | TextEncoding::Utf16Be) {
        return 0;
    }
    let options = SaveOptions::new(encoding, false, LineEnding::Lf);
    encode_table(table, &options, |_| Ok(())).expect("discarding output does not fail")
}

/// Saves `table` to `path`. Characters that do not fit `encoding` fail the save (nothing is
/// written) unless `allow_lossy` is set. Symbolic links are followed and stay links.
pub fn save_file(table: &PieceTable, path: impl AsRef<Path>, options: &SaveOptions) -> Result<(), SaveError> {
    save_checked(table, path.as_ref(), options, None)
}

/// Batch edits must recheck the original *after* the last potentially slow encode and sync.
/// They never use the fallback that writes in place (e.g. for hard links).
pub(crate) fn save_checked(
    table: &PieceTable, path: &Path, options: &SaveOptions,
    check: Option<&dyn Fn() -> io::Result<()>>,
) -> Result<(), SaveError> {
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL character").into());
    }
    let target = resolve_target(path)?;
    let existing = match fs::metadata(&target) {
        Ok(m) if m.is_dir() => return Err(io::Error::new(io::ErrorKind::IsADirectory, "is a folder").into()),
        // A FIFO or device would block or be replaced by a regular file.
        Ok(m) if !m.is_file() => return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file").into()),
        Ok(m) => Some(m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let dir = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    // Private until it has the original's permissions; a new file gets the usual 0666 & ~umask.
    let mut staging = Staging::create(&dir, existing.is_none())?;
    let errors = {
        let mut w = BufWriter::with_capacity(1 << 20, staging.file());
        let errors = encode_table(table, options, |b| w.write_all(b))?;
        w.flush()?;
        errors
    };
    if errors > 0 && !options.allow_lossy {
        return Err(SaveError::Unencodable { count: errors, encoding: options.encoding });
    }
    if let Some(meta) = &existing {
        if !platform::take_metadata(staging.file(), &target, meta) {
            if check.is_some() {
                return Err(io::Error::other("元の属性を保って安全に置換できません").into());
            }
            return overwrite_in_place(&mut staging, &target, &dir);
        }
    }
    staging.file().sync_all()?;
    staging.close();
    platform::replace(&mut staging, &target, existing.is_some(), check)?;
    platform::sync_dir(&dir);
    Ok(())
}

/// Copies the staging file over the original, keeping the original's identity (inode, owner,
/// links). A copy of the original is made first; if the overwrite fails part way, both copies
/// are kept and reported.
fn overwrite_in_place(staging: &mut Staging, target: &Path, dir: &Path) -> Result<(), SaveError> {
    staging.file().sync_all()?;
    let mut backup = Staging::create(dir, false)?;
    {
        let mut original = File::open(target)?;
        io::copy(&mut original, backup.file())?;
        backup.file().sync_all()?;
    }
    let mut out = OpenOptions::new().write(true).open(target)?;
    let result = (|| {
        let src = staging.file();
        src.rewind()?;
        let n = io::copy(src, &mut out)?;
        out.set_len(n)?;
        out.sync_all()
    })();
    result.map_err(|error| {
        staging.keep();
        backup.keep();
        SaveError::Interrupted { error, saved_copy: Some(staging.path.clone()), original: Some(backup.path.clone()) }
    })
}

/// The file to write: a chain of symbolic links is followed (even to a missing file) so the
/// links themselves survive the save.
fn resolve_target(path: &Path) -> io::Result<PathBuf> {
    let mut p = path.to_path_buf();
    for _ in 0..40 {
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => {
                let dest = fs::read_link(&p)?;
                p = match p.parent() {
                    Some(parent) if dest.is_relative() => parent.join(dest),
                    _ => dest,
                };
            }
            Ok(_) => return Ok(p),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(p),
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("too many levels of symbolic links"))
}

/// A uniquely named file next to the target, deleted on drop unless kept or moved away.
struct Staging {
    path: PathBuf,
    file: Option<File>,
    keep: bool,
}

impl Staging {
    /// A short name, so it fits wherever the target's name does.
    fn create(dir: &Path, new_file: bool) -> io::Result<Self> {
        #[cfg(not(unix))]
        let _ = new_file;
        for _ in 0..100 {
            let path = dir.join(format!(".lw-{}.tmp", unique_suffix()));
            let mut o = OpenOptions::new();
            o.read(true).write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(if new_file { 0o666 } else { 0o600 });
            }
            match o.open(&path) {
                Ok(file) => return Ok(Self { path, file: Some(file), keep: false }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free name for a temporary file"))
    }

    fn file(&mut self) -> &mut File {
        self.file.as_mut().expect("staging file is open")
    }

    /// Closes the handle (Windows cannot move an open file).
    fn close(&mut self) {
        self.file = None;
    }

    fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        self.file = None;
        if !self.keep {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn unique_suffix() -> String {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let h = RandomState::new().hash_one((std::process::id(), std::time::SystemTime::now(), n));
    format!("{h:016x}")
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::AsRawFd;

    /// Gives the staging file the original's owner, group, mode, ACL and extended attributes.
    /// False when that is not possible or the original has other hard links.
    pub(super) fn take_metadata(file: &File, target: &Path, meta: &fs::Metadata) -> bool {
        if meta.nlink() > 1 {
            return false;
        }
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is an open descriptor owned by `file` for the duration of the calls.
        unsafe {
            if (meta.uid(), meta.gid()) != (libc::geteuid(), file.metadata().map_or(u32::MAX, |m| m.gid()))
                && libc::fchown(fd, meta.uid(), meta.gid()) != 0
            {
                return false;
            }
        }
        #[cfg(target_os = "macos")]
        if !copy_acl_and_xattrs(target, fd) {
            return false;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = target;
        // SAFETY: as above.
        unsafe { libc::fchmod(fd, (meta.mode() & 0o7777) as libc::mode_t) == 0 }
    }

    #[cfg(target_os = "macos")]
    fn copy_acl_and_xattrs(target: &Path, fd: libc::c_int) -> bool {
        let Ok(src) = File::open(target) else { return false };
        // SAFETY: both descriptors are open; a null state is allowed.
        unsafe { libc::fcopyfile(src.as_raw_fd(), fd, std::ptr::null_mut(), libc::COPYFILE_ACL | libc::COPYFILE_XATTR) == 0 }
    }

    /// Renames the staging file over the target; a new file never replaces one that another
    /// process created in the meantime.
    pub(super) fn replace(
        staging: &mut Staging, target: &Path, exists: bool, check: Option<&dyn Fn() -> io::Result<()>>,
    ) -> io::Result<()> {
        if let Some(check) = check { check()?; }
        if exists {
            fs::rename(&staging.path, target)?;
        } else {
            rename_exclusive(&staging.path, target)?;
        }
        staging.keep();
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let (f, t) = (CString::new(from.as_os_str().as_bytes())?, CString::new(to.as_os_str().as_bytes())?);
        // SAFETY: both are valid NUL-terminated paths.
        if unsafe { libc::renamex_np(f.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
        fs::hard_link(from, to)?;
        let _ = fs::remove_file(from);
        Ok(())
    }

    /// Makes the rename durable. Best effort: the save has happened either way.
    pub(super) fn sync_dir(dir: &Path) {
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_LOCK_VIOLATION,
        ERROR_SHARING_VIOLATION, ERROR_UNABLE_TO_MOVE_REPLACEMENT, ERROR_UNABLE_TO_MOVE_REPLACEMENT_2,
        ERROR_UNABLE_TO_REMOVE_REPLACED,
    };
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, ReplaceFileW, MOVEFILE_WRITE_THROUGH};

    /// `ReplaceFileW` carries the original's attributes and security over itself.
    pub(super) fn take_metadata(_file: &File, _target: &Path, _meta: &fs::Metadata) -> bool {
        true
    }

    /// A NUL-terminated `\\?\` path, so the Win32 calls take long paths like Rust's own file APIs.
    fn wide(p: &Path) -> Vec<u16> {
        let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let s: Vec<u16> = abs.as_os_str().encode_wide().collect();
        let bs = u16::from(b'\\');
        let prefix: Vec<u16> = if s.starts_with(&[bs, bs, u16::from(b'?'), bs]) {
            Vec::new()
        } else if s.starts_with(&[bs, bs]) {
            // \\server\share -> \\?\UNC\server\share
            return r"\\?\UNC".encode_utf16().chain(s[1..].iter().copied()).chain(Some(0)).collect();
        } else {
            r"\\?\".encode_utf16().collect()
        };
        prefix.into_iter().chain(s).chain(Some(0)).collect()
    }

    fn last_error() -> (io::Error, u32) {
        let e = io::Error::last_os_error();
        let code = e.raw_os_error().unwrap_or(0) as u32;
        (e, code)
    }

    /// Moves the staging file into place. Sharing violations and similar are retried for about
    /// two seconds (editors, virus scanners and indexers often hold a file for a moment).
    pub(super) fn replace(
        staging: &mut Staging, target: &Path, mut exists: bool, check: Option<&dyn Fn() -> io::Result<()>>,
    ) -> Result<(), SaveError> {
        // The staging file has a short name (see `Staging::create`).
        let (from, to) = (wide(&staging.path), wide(target));
        let backup_path = target.with_file_name(format!(".lw-{}.bak", unique_suffix()));
        let backup = wide(&backup_path);
        let mut delay = Duration::from_millis(20);
        let mut attempt = 0;
        loop {
            // Even a short sharing violation can outlast another writer's edit or a cancellation.
            if let Some(check) = check { check()?; }
            // SAFETY: all paths are NUL-terminated wide strings that outlive the calls.
            let ok = unsafe {
                if exists {
                    // A backup name makes failures leave both files under known names. No
                    // "ignore merge errors" flags: losing the original's ACL fails the save.
                    ReplaceFileW(to.as_ptr(), from.as_ptr(), backup.as_ptr(), 0, std::ptr::null(), std::ptr::null())
                } else {
                    MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH)
                }
            };
            if ok != 0 {
                staging.keep();
                if exists {
                    let _ = fs::remove_file(&backup_path);
                }
                return Ok(());
            }
            let (err, code) = last_error();
            match code {
                // Only an ordinary Save can recreate a file that went away after the last check.
                ERROR_FILE_NOT_FOUND if exists && check.is_none() => {
                    exists = false;
                    continue;
                }
                // Someone created the file meanwhile: don't overwrite it.
                ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS if !exists => {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the file was created by someone else").into());
                }
                // The original was moved to the backup name and the new file could not take its
                // place: put the original back.
                ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 => {
                    let restored = unsafe { MoveFileExW(backup.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } != 0;
                    if restored {
                        return Err(err.into());
                    }
                    staging.keep();
                    return Err(SaveError::Interrupted {
                        error: err,
                        saved_copy: Some(staging.path.clone()),
                        original: Some(backup_path),
                    });
                }
                _ => {}
            }
            let transient = matches!(
                code,
                ERROR_SHARING_VIOLATION
                    | ERROR_LOCK_VIOLATION
                    | ERROR_ACCESS_DENIED
                    | ERROR_UNABLE_TO_REMOVE_REPLACED
                    | ERROR_UNABLE_TO_MOVE_REPLACEMENT
            );
            attempt += 1;
            if !transient || attempt >= 8 {
                return Err(err.into());
            }
            std::thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_millis(500));
        }
    }

    pub(super) fn sync_dir(_dir: &Path) {}
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn batch_replace_rechecks_before_retrying_a_sharing_violation() {
        use std::cell::Cell;
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locked.txt");
        fs::write(&path, "original").unwrap();
        let _lock = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&path)
            .unwrap();
        let calls = Cell::new(0);
        let check = || {
            calls.set(calls.get() + 1);
            if calls.get() == 1 { Ok(()) } else { Err(io::Error::other("cancelled")) }
        };
        let options = SaveOptions::new(TextEncoding::Utf8, false, LineEnding::Lf);
        let err = save_checked(&PieceTable::from_string("new"), &path, &options, Some(&check)).unwrap_err();
        assert_eq!(err.to_string(), "cancelled");
        assert_eq!(calls.get(), 2);
        assert_eq!(fs::read(path).unwrap(), b"original");
    }

    #[test]
    fn batch_replace_does_not_recreate_a_deleted_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deleted.txt");
        fs::write(&path, "original").unwrap();
        let options = SaveOptions::new(TextEncoding::Utf8, false, LineEnding::Lf);
        let check = || fs::remove_file(&path);
        assert!(save_checked(&PieceTable::from_string("new"), &path, &options, Some(&check)).is_err());
        assert!(!path.exists());
    }
}
