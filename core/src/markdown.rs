//! Display-only Markdown. Source locations use UTF-8 bytes, native text runs use UTF-16.
//! Keep the parsed document off the UI thread. Native views only lay out one bounded page.
pub mod edit;
pub mod image;
mod parse;
mod stream;

use crate::search::CancelToken;
use serde::Serialize;
use std::ops::Range;

pub const AUTO_LIMIT: usize = 1024 * 1024;
pub const MAX_BYTES: usize = 8 * AUTO_LIMIT;
pub const TOO_LARGE: &str = "8 MiB を超える文書は原文のみ表示できます。";
const COMPLEX: &str = "行の長さまたは書式の数がプレビューの上限を超えました。原文で確認してください。";
const PAGE_BLOCKS: usize = 256;
const PAGE_BYTES: usize = 48 * 1024;
const PAGE_RUNS: usize = 2048;
const MAX_COLUMNS: usize = 128;

#[derive(Serialize, Debug, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    #[default]
    Paragraph,
    Heading,
    Code,
    Quote,
    List,
    TableHead,
    TableRow,
    Rule,
}

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const STRIKE: u8 = 4;
pub const CODE: u8 = 8;

#[derive(Serialize, Debug, Default)]
pub struct Span {
    pub start: usize,
    pub len: usize,
    pub style: u8,
    pub token: u8,
    pub link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<Box<image::Image>>,
}

#[derive(Serialize, Debug, Default)]
pub struct Block {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
    pub level: usize,
    pub text: String,
    pub spans: Vec<Span>,
    pub columns: Vec<usize>,
}

#[derive(Serialize, Debug)]
pub struct Page<'a> {
    pub index: usize,
    pub count: usize,
    pub blocks: &'a [Block],
}

#[derive(Serialize, Debug)]
pub struct Heading {
    pub level: usize,
    pub start: usize,
    pub title: String,
}

#[derive(Serialize, Debug)]
pub struct Hit {
    pub start: usize,
    pub offset: usize,
    pub length: usize,
}

#[derive(Debug)]
pub struct Preview {
    pages: Vec<Vec<Block>>,
}

impl Preview {
    /// Use the immutable piece table on a worker, including any necessary copying.
    pub fn from_table(table: &crate::PieceTable, cancel: &CancelToken) -> Result<Self, &'static str> {
        if table.len() > MAX_BYTES {
            return Err(TOO_LARGE);
        }
        if cancel.is_cancelled() {
            return Err("中止しました。");
        }
        if let Some(piece) = table.single_piece() {
            return Self::parse(piece.as_bytes(), cancel);
        }
        if table.len() < 256 * 1024 {
            return Self::parse(&table.bytes_in(0..table.len()), cancel);
        }
        // Avoid both a second full copy and retaining large, empty allocator regions
        // after each update. This scratch mapping never touches the file on disk.
        let mut scratch =
            memmap2::MmapMut::map_anon(table.len()).map_err(|_| "プレビュー用メモリを確保できません。")?;
        let mut written = 0;
        table.for_each_span(0..table.len(), |chunk| {
            scratch[written..written + chunk.len()].copy_from_slice(chunk);
            written += chunk.len();
            !cancel.is_cancelled()
        });
        Self::parse(&scratch, cancel)
    }

    pub fn parse(bytes: &[u8], cancel: &CancelToken) -> Result<Self, &'static str> {
        if bytes.len() > MAX_BYTES {
            return Err(TOO_LARGE);
        }
        if cancel.is_cancelled() {
            return Err("中止しました。");
        }
        let text = std::str::from_utf8(bytes).map_err(|_| "UTF-8 で解析できません。")?;
        let mut pages = parse::parse(text, cancel)?;
        if pages.is_empty() {
            pages.push(Vec::new());
        }
        Ok(Self { pages })
    }

    pub fn page(&self, index: usize) -> Page<'_> {
        let index = index.min(self.pages.len() - 1);
        Page {
            index,
            count: self.pages.len(),
            blocks: &self.pages[index],
        }
    }

    pub fn page_index(&self, source: usize) -> usize {
        self.pages
            .partition_point(|p| p.first().is_some_and(|b| b.start <= source))
            .saturating_sub(1)
    }

    fn headings(&self) -> impl Iterator<Item = &Block> {
        self.pages.iter().flatten().filter(|b| b.kind == Kind::Heading)
    }

    pub fn heading_count(&self) -> usize {
        self.headings().count()
    }

    /// Create only the titles needed by the current menu, even with thousands of headings.
    pub fn outline(&self, first: usize, step: usize, limit: usize) -> Vec<Heading> {
        self.headings()
            .skip(first)
            .step_by(step.max(1))
            .take(limit)
            .map(|b| Heading {
                start: b.start,
                level: b.level,
                title: b.text.chars().take(100).collect(),
            })
            .collect()
    }

    /// Find a literal in the displayed text across page boundaries, wrapping once.
    pub fn find(&self, query: &str, source: usize, offset: usize, backwards: bool) -> Option<Hit> {
        if query.is_empty() || self.pages[0].is_empty() {
            return None;
        }
        let mut page = self.page_index(source);
        let mut i = self.pages[page]
            .partition_point(|b| b.start <= source)
            .saturating_sub(1);
        let needle = query.to_ascii_lowercase();
        let n: usize = self.pages.iter().map(Vec::len).sum();
        for step in 0..=n {
            let block = &self.pages[page][i];
            if backwards {
                if i == 0 {
                    page = if page == 0 { self.pages.len() - 1 } else { page - 1 };
                    i = self.pages[page].len();
                }
                i -= 1;
            } else {
                i += 1;
                if i == self.pages[page].len() {
                    page = (page + 1) % self.pages.len();
                    i = 0;
                }
            }
            let text = block.text.to_ascii_lowercase();
            let mut range = 0..text.len();
            if step == 0 {
                let mut pos = 0;
                let end = text
                    .char_indices()
                    .find(|&(_, ch)| {
                        pos += ch.len_utf16();
                        pos > offset
                    })
                    .map_or(text.len(), |(p, _)| p);
                if backwards {
                    range.end = end
                } else {
                    range.start = end
                }
            }
            let found = if backwards {
                text[range.clone()].rfind(&needle)
            } else {
                text[range.clone()].find(&needle)
            };
            if let Some(p) = found {
                return Some(Hit {
                    start: block.start,
                    offset: text[..range.start + p].encode_utf16().count(),
                    length: needle.encode_utf16().count(),
                });
            }
        }
        None
    }
}

#[cfg(test)]
mod tests;
