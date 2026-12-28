//! Parsing never touches disk or the network. Only a reader's current page requests bytes.
use serde::Serialize;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

const LIMIT: u64 = 8 << 20;

#[derive(Debug, Serialize)]
pub struct Image {
    pub src: String,
    pub remote: bool,
    pub width: Option<u16>,
}

// Recognize a single inert img tag. No HTML interpretation, styles or event handlers.
pub(super) fn tag(s: &str) -> Option<(&str, &str, Option<u16>)> {
    let s = s.trim().strip_suffix('>')?;
    let mut attrs = s.get(4..)?.trim_end_matches('/').trim();
    if !s.get(..4)?.eq_ignore_ascii_case("<img") || !s.get(4..)?.starts_with(char::is_whitespace) {
        return None;
    }
    let (mut src, mut alt, mut width) = (None, "", None);
    while !attrs.is_empty() {
        let (name, rest) = attrs.split_once('=')?;
        let rest = rest.trim_start();
        let quote = rest.chars().next()?;
        if !matches!(quote, '\'' | '"') {
            return None;
        }
        let (value, tail) = rest[1..].split_once(quote)?;
        if value.contains(['<', '>']) {
            return None;
        }
        match name.trim_end().to_ascii_lowercase().as_str() {
            "src" if src.is_none() => src = Some(value),
            "alt" => alt = value,
            "width" => width = value.parse().ok().filter(|n| *n > 0),
            "height" | "title" | "loading" => (),
            _ => return None,
        }
        attrs = tail.trim_start();
    }
    Some((src?, alt, width))
}

fn relative(src: &str) -> Option<PathBuf> {
    let raw = src.split(['?', '#']).next()?;
    let mut bytes = raw.bytes();
    let mut decoded = Vec::with_capacity(raw.len());
    while let Some(c) = bytes.next() {
        decoded.push(if c == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)?;
            let lo = (bytes.next()? as char).to_digit(16)?;
            (hi * 16 + lo) as u8
        } else {
            c
        })
    }
    let path = String::from_utf8(decoded).ok()?;
    if path.is_empty() || path.contains([':', '\\']) || path.chars().any(char::is_control) {
        return None;
    }
    let p = PathBuf::from(path);
    if !p
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    Some(p)
}

fn remote(src: &str) -> Option<bool> {
    if src.is_empty() || src.len() > 2048 {
        return None;
    }
    if super::parse::web_link(src) {
        return Some(true);
    }
    relative(src).map(|_| false)
}

impl Image {
    pub(super) fn new(src: &str, width: Option<u16>) -> Option<Self> {
        Some(Self {
            remote: remote(src)?,
            src: src.to_owned(),
            width,
        })
    }
}

fn local(doc: &Path, src: &str) -> Option<Vec<u8>> {
    if !doc.is_absolute() {
        return None;
    }
    let root = doc.parent()?.canonicalize().ok()?;
    let mut file = root.clone();
    for component in relative(src)?.components() {
        file.push(component);
        let meta = file.symlink_metadata().ok()?;
        if meta.is_symlink() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return None;
            }
        }
    }
    let file = file.canonicalize().ok()?;
    let meta = file.metadata().ok()?;
    if !file.starts_with(root) || !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(file)
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

// No ambient curl configuration, URL glob expansion, cookies or automatic redirects.
fn download(src: &str) -> Option<Vec<u8>> {
    let mut child = crate::update::system_curl()
        .ok()?
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--globoff",
            "--proto",
            "=https,http",
            "--connect-timeout",
            "5",
            "--max-time",
            "12",
            "--max-filesize",
            &LIMIT.to_string(),
            "--url",
            src,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut data = Vec::new();
    let result = child.stdout.take()?.take(LIMIT + 1).read_to_end(&mut data);
    if result.is_err() || data.len() as u64 > LIMIT {
        let _ = child.kill();
    }
    if !child.wait().ok()?.success() || result.is_err() {
        return None;
    }
    Some(data)
}

/// A user gesture grants one request for this exact URL, never the rest of the document.
pub fn read(doc: Option<&Path>, src: &str, clicked: bool) -> Option<Vec<u8>> {
    let data = match (remote(src)?, clicked) {
        (true, true) => download(src)?,
        (false, false) => local(doc?, src)?,
        _ => return None,
    };
    let raster = data.starts_with(b"\x89PNG\r\n\x1a\n")
        || data.starts_with(b"\xff\xd8\xff")
        || data.starts_with(b"GIF87a")
        || data.starts_with(b"GIF89a");
    (raster && data.len() as u64 <= LIMIT).then_some(data)
}
