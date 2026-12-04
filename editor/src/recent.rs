//! Recent files list persisted as a JSON array of paths (max 10 entries).

use std::fs;
use std::io;
use std::path::Path;

/// Maximum number of recent files kept in the menu and persisted to `recent.json`.
pub const MAX_RECENT_FILES: usize = 10;

/// Ordered list of recently opened or saved file paths, most recent first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentFiles {
    entries: Vec<String>,
}

impl RecentFiles {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Inserts `path` at the front, removing any duplicate and capping at [`MAX_RECENT_FILES`].
    pub fn add(&mut self, path: &str, case_insensitive: bool) {
        if path.is_empty() {
            return;
        }
        self.entries.retain(|existing| {
            if case_insensitive {
                !existing.eq_ignore_ascii_case(path)
            } else {
                existing != path
            }
        });
        self.entries.insert(0, path.to_string());
        self.entries.truncate(MAX_RECENT_FILES);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Decodes a JSON array of strings, deduplicating and capping at [`MAX_RECENT_FILES`].
    /// Invalid JSON yields an empty list.
    pub fn from_json_bytes(bytes: &[u8], case_insensitive: bool) -> Self {
        let Ok(raw) = serde_json::from_slice::<Vec<String>>(bytes) else {
            return Self::new();
        };
        let mut out = Self::new();
        for path in raw {
            if path.is_empty() || out.entries.len() >= MAX_RECENT_FILES {
                continue;
            }
            let dup = out.entries.iter().any(|existing| {
                if case_insensitive {
                    existing.eq_ignore_ascii_case(&path)
                } else {
                    existing == &path
                }
            });
            if !dup {
                out.entries.push(path);
            }
        }
        out
    }

    pub fn to_json_pretty(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(&self.entries)
    }

    /// Reads `path`, returning an empty list if the file is missing or unreadable.
    pub fn load_from_file(path: &Path, case_insensitive: bool) -> Self {
        match fs::read(path) {
            Ok(bytes) => Self::from_json_bytes(&bytes, case_insensitive),
            Err(_) => Self::new(),
        }
    }

    /// Writes `self` as JSON to `path`, creating parent directories if necessary.
    pub fn save_to_file(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let json = self
            .to_json_pretty()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(path, json)
    }
}
