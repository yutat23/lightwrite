//! A preview freezes both the operation and the identity of its inputs. Only selected
//! files can be applied; a cancelled or incomplete preview cannot be used to write.
use super::{GrepSearch, GrepSummary};
use crate::save::{encode_table, save_checked, unencodable_count, SaveOptions};
use crate::search::{replace_all, CancelToken, Regex, ReplacementTemplate};
use crate::{load_file_with_options, LoadOptions, PieceTable, TextEncoding, TextSnapshot};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, serde::Serialize)]
pub struct GrepChange {
    pub line: usize,
    pub before: String,
    pub after: String,
}

#[derive(Debug)]
pub struct GrepReplaceFile {
    pub path: PathBuf,
    pub changes: Vec<GrepChange>,
    canonical: PathBuf,
    digest: [u8; 32],
    options: SaveOptions,
}
pub struct GrepReplacePlan {
    pub summary: GrepSummary,
    files: Vec<GrepReplaceFile>,
    regex: Arc<Regex>,
    template: ReplacementTemplate,
}

fn check_path(path: &Path) -> io::Result<PathBuf> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.permissions().readonly() {
        return Err(io::Error::other("読み取り専用または通常のファイルではありません"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(io::Error::other("ハードリンクは置換できません"));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
        let file = File::open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file owns the open handle and info is writable for the duration of the call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if info.nNumberOfLinks != 1 {
            return Err(io::Error::other("ハードリンクは置換できません"));
        }
    }
    path.canonicalize()
}

fn hash_file(path: &Path) -> io::Result<[u8; 32]> {
    let mut h = Sha256::new();
    io::copy(&mut File::open(path)?, &mut h)?;
    Ok(h.finalize().into())
}

fn hash_table(table: &PieceTable, options: &SaveOptions) -> io::Result<[u8; 32]> {
    let mut h = Sha256::new();
    if encode_table(table, options, |b| {
        h.update(b);
        Ok(())
    })? != 0
    {
        return Err(io::Error::other("元の文字コードに変換できません"));
    }
    Ok(h.finalize().into())
}

fn fragment(bytes: &[u8]) -> String {
    // Context windows can start or end partway through a scalar. Drop those partial
    // characters rather than displaying a replacement character as part of the file.
    let mut clipped = &bytes[..bytes.len().min(192)];
    while clipped.first().is_some_and(|b| b & 0xc0 == 0x80) {
        clipped = &clipped[1..];
    }
    let text = match std::str::from_utf8(clipped) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&clipped[..e.valid_up_to()]).unwrap(),
    };
    let mut s = text.replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t");
    if bytes.len() > 192 {
        s.push('…');
    }
    s
}

impl GrepSearch {
    pub fn preview_replace(&self, replacement: &str, cancel: &CancelToken) -> GrepReplacePlan {
        let mut plan = GrepReplacePlan {
            summary: GrepSummary::default(),
            files: Vec::new(),
            regex: self.regex.clone(),
            template: ReplacementTemplate::new(replacement, self.options.search.regex),
        };
        let limit = self.options.max_hits;
        self.walk_files(cancel, |path| {
            if path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(".lightwrite.bak"))
            {
                return true;
            }
            plan.summary.files_searched += 1;
            match plan.preview_file(&path, self.options.encoding, limit, cancel) {
                Ok(Some(file)) => {
                    plan.summary.files_matched += 1;
                    plan.summary.hits += file.changes.len();
                    plan.files.push(file);
                }
                Ok(None) => {}
                Err(error) => plan.summary.errors.push(format!("{}: {error}", path.display())),
            }
            !plan.summary.truncated && !cancel.is_cancelled()
        });
        plan.summary.errors.extend(self.summary().errors.iter().cloned());
        plan.summary.cancelled = cancel.is_cancelled();
        plan
    }
}

impl GrepReplacePlan {
    pub fn files(&self) -> &[GrepReplaceFile] {
        &self.files
    }

    fn preview_file(
        &mut self,
        path: &Path,
        encoding: Option<TextEncoding>,
        limit: usize,
        cancel: &CancelToken,
    ) -> io::Result<Option<GrepReplaceFile>> {
        let loaded = load_file_with_options(
            path,
            LoadOptions {
                forced_encoding: encoding,
                ..Default::default()
            },
        )
        .map_err(io::Error::other)?;
        let bytes = loaded.buffer.as_bytes();
        if bytes.contains(&0) {
            self.summary.skipped_binary += 1;
            return Ok(None);
        }
        let mut matcher = self.regex.matcher();
        let mut changes = Vec::new();
        let mut scratch = Vec::new();
        let mut line = 1;
        let mut last = 0;
        let mut unsafe_match = false;
        let mut added = 0usize;
        matcher.for_each_match(
            bytes,
            0..bytes.len(),
            || cancel.is_cancelled(),
            |m| {
                let range = m.range();
                scratch.clear();
                self.template.expand_into(m, bytes, self.regex.group_names(), &mut scratch);
                if bytes[range.clone()] == scratch {
                    return true;
                }
                if self.summary.hits + changes.len() >= limit {
                    self.summary.truncated = true;
                    return false;
                }
                added = added.saturating_add(scratch.len());
                if added > 256 << 20
                    || std::str::from_utf8(&bytes[range.clone()]).is_err()
                    || std::str::from_utf8(&scratch).is_err()
                {
                    unsafe_match = true;
                    return false;
                }
                line += memchr::memchr_iter(b'\n', &bytes[last..range.start]).count();
                last = range.start;
                let left = &bytes[range.start.saturating_sub(40)..range.start];
                let right = &bytes[range.end..bytes.len().min(range.end + 40)];
                let left = fragment(left.rsplit(|&b| b == b'\n').next().unwrap());
                let right = fragment(right.split(|&b| b == b'\n').next().unwrap());
                let show = |s: &[u8]| format!("{left}【{}】{right}", fragment(s));
                changes.push(GrepChange {
                    line,
                    before: show(&bytes[range]),
                    after: show(&scratch),
                });
                true
            },
        );
        if unsafe_match {
            return Err(io::Error::other("置換結果が大きすぎるか、文字の途中で一致しました"));
        }
        if let Some(e) = matcher.last_error() {
            return Err(io::Error::other(e.to_string()));
        }
        if changes.is_empty() || cancel.is_cancelled() {
            return Ok(None);
        }
        if loaded.invalid_sequences > 0 || loaded.mixed_line_endings {
            return Err(io::Error::other("不正な文字または改行コードの混在があります"));
        }
        let canonical = check_path(path)?;
        let options = SaveOptions::new(loaded.encoding, loaded.has_bom, loaded.line_ending);
        let table = PieceTable::from_buffer(Arc::new(loaded.buffer));
        let digest = hash_table(&table, &options)?;
        if hash_file(path)? != digest {
            return Err(io::Error::other("元のバイト列を保持できないか、ファイルが変更されました"));
        }
        Ok(Some(GrepReplaceFile {
            path: path.to_path_buf(),
            changes,
            canonical,
            digest,
            options,
        }))
    }

    pub fn apply(&self, selected: &[usize], open_paths: &[PathBuf], cancel: &CancelToken) -> GrepSummary {
        let mut result = GrepSummary::default();
        if self.summary.truncated || self.summary.cancelled || selected.iter().any(|&i| i >= self.files.len()) {
            result.errors.push("プレビューをやり直してください。".into());
            return result;
        }
        let open: std::collections::HashSet<_> = open_paths
            .iter()
            .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()))
            .collect();
        let mut indices = selected.to_vec();
        indices.sort_unstable();
        indices.dedup();
        for i in indices {
            if cancel.is_cancelled() {
                break;
            }
            let file = &self.files[i];
            result.files_searched += 1;
            let r = if open.contains(&file.canonical) || open.contains(&file.path) {
                Err(io::Error::other("開いているファイルです"))
            } else {
                self.apply_one(file, cancel)
            };
            match r {
                Ok(()) => {
                    result.files_matched += 1;
                    result.hits += file.changes.len();
                }
                Err(e) => result.errors.push(format!("{}: {e}", file.path.display())),
            }
        }
        result.cancelled = cancel.is_cancelled();
        result
    }

    fn apply_one(&self, f: &GrepReplaceFile, cancel: &CancelToken) -> io::Result<()> {
        let changed = || io::Error::other("プレビュー後にファイルが変更されました");
        let check = || {
            if check_path(&f.path)? != f.canonical || hash_file(&f.path)? != f.digest {
                return Err(changed());
            }
            if cancel.is_cancelled() {
                return Err(io::Error::other("中止しました"));
            }
            Ok(())
        };
        check()?;
        let loaded = load_file_with_options(
            &f.path,
            LoadOptions {
                forced_encoding: Some(f.options.encoding),
                ..Default::default()
            },
        )
        .map_err(io::Error::other)?;
        let table = PieceTable::from_buffer(Arc::new(loaded.buffer));
        if hash_table(&table, &f.options)? != f.digest {
            return Err(changed());
        }
        let snap = TextSnapshot::new(&table)?;
        let replaced = replace_all(&self.regex, &self.template, &snap, None, Some(cancel), |_| {})
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("中止しました"))?;
        let output = PieceTable::from_buffer(Arc::new(replaced.buffer));
        if unencodable_count(&output, f.options.encoding) != 0 {
            return Err(io::Error::other("置換結果を元の文字コードで保存できません"));
        }
        check()?;
        // Create a private, uniquely named backup without overwriting an earlier one.
        let dir = f.path.parent().unwrap();
        let mut backup = tempfile::NamedTempFile::new_in(dir)?;
        let mut src = File::open(&f.path)?;
        io::copy(&mut src, backup.as_file_mut())?;
        drop(src);
        backup.flush()?;
        backup.as_file().sync_all()?;
        if hash_file(backup.path())? != f.digest {
            return Err(changed());
        }
        for n in 0..10000 {
            let mut name = f.path.file_name().unwrap().to_owned();
            if n > 0 {
                name.push(format!(".{n}"));
            }
            name.push(".lightwrite.bak");
            match backup.persist_noclobber(dir.join(name)) {
                Ok(_) => return save_checked(&output, &f.path, &f.options, Some(&check)).map_err(io::Error::other),
                Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => backup = e.file,
                Err(e) => return Err(e.error),
            }
        }
        Err(io::Error::other("バックアップのファイル名を確保できません"))
    }
}
