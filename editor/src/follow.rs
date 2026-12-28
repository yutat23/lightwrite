//! Incremental refresh for append-only UTF-8 logs. For rotations, ambiguous byte
//! boundaries or format changes, the caller falls back to the normal file loader.

use lightwrite_core::{load_bytes, AddStore, LineEnding, PieceTable, TextEncoding};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub fn append_utf8(
    path: &Path,
    old_size: u64,
    new_size: u64,
    mut table: PieceTable,
    ending: LineEnding,
) -> Option<(PieceTable, LineEnding)> {
    let added = new_size.checked_sub(old_size)?;
    if !(1..=8 << 20).contains(&added) || old_size == 0 {
        return None;
    }
    let overlap = old_size.min(4096);
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(old_size - overlap)).ok()?;
    let mut data = vec![0u8; (overlap + added) as usize];
    file.read_exact(&mut data).ok()?;
    let (tail, extra) = data.split_at(overlap as usize);
    if tail.ends_with(b"\r") {
        return None;
    }
    // Compare normalized text from the old tail. A truncate-and-regrow may preserve
    // the file ID, and a 4 KiB probe may begin in the middle of a UTF-8 scalar.
    let offset = tail.iter().position(|b| b & 0xc0 != 0x80)?;
    let prior = load_bytes(&tail[offset..], Some(TextEncoding::Utf8)).ok()?;
    let start = table.len().checked_sub(prior.buffer.len())?;
    if prior.invalid_sequences != 0 || table.bytes_in(start..table.len()) != prior.buffer.as_bytes() {
        return None;
    }
    let suffix = load_bytes(extra, Some(TextEncoding::Utf8)).ok()?;
    if suffix.invalid_sequences != 0 || suffix.has_bom || suffix.mixed_line_endings {
        return None;
    }
    let text = std::str::from_utf8(suffix.buffer.as_bytes()).ok()?;
    if table.line_count() > 1 && text.contains('\n') && suffix.line_ending != ending {
        return None;
    }
    let ending = if table.line_count() < 2 { suffix.line_ending } else { ending };
    table.insert(text, table.len(), &mut AddStore::new());
    Some((table, ending))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_append_valid_unchanged_utf8_logs() {
        let path = std::env::temp_dir().join(format!("lw-tail-{}.log", std::process::id()));
        let mut old = "行".repeat(3000);
        old.push_str("\r\n");
        let table = PieceTable::from_string(&old.replace("\r\n", "\n"));
        let append = |s: &str| {
            std::fs::write(&path, s).unwrap();
            append_utf8(&path, old.len() as u64, s.len() as u64, table.clone(), LineEnding::Crlf)
        };
        let (new, eol) = append(&format!("{old}追加\r\n")).unwrap();
        assert!(new.string().ends_with("\n追加\n"));
        assert_eq!(eol, LineEnding::Crlf);
        assert!(append("短いファイル").is_none());
        assert!(append(&format!("{old}別改行\n")).is_none());
        assert!(append(&"x".repeat(old.len() + 1)).is_none());
        std::fs::remove_file(path).unwrap();
    }
}
