//! Explicit session snapshots. A draft is always restored as an untitled copy, even
//! when it came from a saved file. The original file may have changed meanwhile.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionDocument {
    pub path: Option<PathBuf>,
    pub caret: usize,
    pub first_row: usize,
    pub encoding: String,
    pub line_ending: String,
    pub bom: bool,
    pub draft: Option<String>,
}

pub fn load(path: &Path) -> io::Result<Vec<SessionDocument>> {
    let file = BufReader::new(fs::File::open(path)?);
    serde_json::from_reader(file).map_err(io::Error::other)
}

pub fn save(path: &Path, documents: &[SessionDocument]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let file = fs::OpenOptions::new().create_new(true).write(true).open(&tmp)?;
    let result = (|| {
        let mut output = BufWriter::new(file);
        serde_json::to_writer(&mut output, documents)?;
        output.flush()?;
        output.get_ref().sync_all()?;
        drop(output);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_snapshot_preserves_drafts_and_replaces_the_previous_session() {
        let root = std::env::temp_dir().join(format!("lw-session-{}", std::process::id()));
        let path = root.join("session.json");
        let documents = [SessionDocument {
            path: Some("テスト.log".into()),
            caret: 5,
            first_row: 4,
            encoding: "Shift_JIS".into(),
            line_ending: "CRLF".into(),
            bom: false,
            draft: Some("編集中\n\0".into()),
        }];
        save(&path, &documents).unwrap();
        assert_eq!(load(&path).unwrap(), documents);
        save(&path, &[]).unwrap();
        assert!(load(&path).unwrap().is_empty());
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
