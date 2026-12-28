use super::*;
use crate::syntax::{LanguageRegistry, Tokenizer};
use pulldown_cmark::{CodeBlockKind, Event, Tag, TagEnd};

const MAX_BLOCKS: usize = 128_000;
const MAX_SPANS: usize = 200_000;
const MAX_BLOCK_BYTES: usize = 128 * 1024;
const MAX_LINK: usize = 2048;

pub(super) fn web_link(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty()
        && !authority.contains('@')
        && url.len() <= MAX_LINK
        && !url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '"' | '<' | '>'))
}

#[derive(Default)]
struct Builder {
    pages: Vec<Vec<Block>>,
    count: usize,
    page_bytes: usize,
    page_runs: usize,
    page_images: usize,
    current: Option<Block>,
    units: usize,
    style: u8,
    styles: Vec<u8>,
    link: Option<String>,
    lists: Vec<Option<u64>>,
    quote: usize,
    rows_start: usize,
    columns: Vec<usize>,
    cell: usize,
    cell_start: usize,
    registry: Option<LanguageRegistry>,
    tokenizer: Option<Tokenizer>,
    total_spans: usize,
    link_bytes: usize,
    image: Option<(Option<image::Image>, String, usize)>,
}

impl Builder {
    fn flush(&mut self) -> Result<(), &'static str> {
        let Some(mut b) = self.current.take() else {
            return Ok(());
        };
        if b.kind == Kind::Code {
            if b.text.ends_with('\n') {
                b.text.pop();
            }
            if let Some(mut tokenizer) = self.tokenizer.take() {
                color_code(&mut b, &mut tokenizer);
            }
        }
        self.units = 0;
        if b.text.is_empty() && b.kind != Kind::Code {
            return Ok(());
        }
        self.total_spans += b.spans.len();
        if self.total_spans > MAX_SPANS || self.count >= MAX_BLOCKS || b.spans.len() > 8192 {
            return Err(COMPLEX);
        }
        let images = b.spans.iter().filter(|s| s.image.is_some()).count();
        if self.pages.last().is_none_or(|p| {
            p.len() >= PAGE_BLOCKS
                || self.page_images + images > 8
                || self.page_bytes + b.text.len() > PAGE_BYTES
                || self.page_runs + b.spans.len() > PAGE_RUNS
        }) {
            self.pages.push(Vec::new());
            self.page_bytes = 0;
            self.page_runs = 0;
            self.page_images = 0;
        }
        self.page_images += images;
        self.page_bytes += b.text.len();
        self.page_runs += b.spans.len();
        self.count += 1;
        self.pages.last_mut().unwrap().push(b);
        Ok(())
    }

    fn begin(&mut self, kind: Kind, level: usize, r: Range<usize>) -> Result<(), &'static str> {
        self.flush()?;
        self.current = Some(Block {
            kind,
            start: r.start,
            end: r.end,
            level,
            ..Default::default()
        });
        Ok(())
    }

    fn paragraph(&mut self, r: Range<usize>) -> Result<(), &'static str> {
        if self.current.is_none() {
            if self.quote > 0 {
                self.begin(Kind::Quote, self.quote, r)?
            } else {
                self.begin(Kind::Paragraph, self.lists.len(), r)?
            }
        }
        Ok(())
    }

    fn append(&mut self, value: &str, style: u8) -> Result<(), &'static str> {
        let Some(b) = &mut self.current else {
            return Ok(());
        };
        if b.text.len() + value.len() > MAX_BLOCK_BYTES || b.spans.len() > 8192 {
            return Err(COMPLEX);
        }
        let len = value.encode_utf16().count();
        if (style != 0 || self.link.is_some()) && len > 0 {
            self.link_bytes += self.link.as_ref().map_or(0, String::len);
            if self.link_bytes > MAX_BYTES {
                return Err(COMPLEX);
            }
            b.spans.push(Span {
                start: self.units,
                len,
                style,
                link: self.link.clone(),
                ..Default::default()
            });
        }
        b.text.push_str(value);
        self.units += len;
        Ok(())
    }

    fn image(&mut self, image: Option<image::Image>, alt: &str, r: Range<usize>) -> Result<(), &'static str> {
        self.paragraph(r)?;
        let start = self.units;
        let link = self.link.take();
        self.append("［画像", 0)?;
        if let Some(img) = &image {
            self.link_bytes += img.src.len();
            if self.link_bytes > MAX_BYTES {
                return Err(COMPLEX);
            }
            if img.remote {
                self.append("を読み込む ", 0)?;
                self.append(img.src.split('/').nth(2).unwrap_or_default(), 0)?;
            }
        }
        if !alt.is_empty() {
            self.append(" ", 0)?;
            self.append(alt, 0)?;
        }
        self.append("］", 0)?;
        self.link = link;
        if let Some(img) = image {
            self.current.as_mut().unwrap().spans.push(Span {
                start,
                len: self.units - start,
                image: Some(Box::new(img)),
                link: self.link.clone(),
                ..Default::default()
            });
        }
        Ok(())
    }

    fn push_style(&mut self, style: u8) {
        self.styles.push(self.style);
        self.style |= style;
    }

    fn code(&mut self, kind: CodeBlockKind<'_>, r: Range<usize>) -> Result<(), &'static str> {
        self.begin(Kind::Code, 0, r)?;
        if let CodeBlockKind::Fenced(info) = kind {
            if let Some(name) = info.split_whitespace().next().filter(|s| s.len() <= 64) {
                let registry = self.registry.get_or_insert_with(LanguageRegistry::new);
                let language = registry
                    .definitions()
                    .iter()
                    .find(|d| d.name.eq_ignore_ascii_case(name))
                    .and_then(|d| registry.language(&d.name))
                    .or_else(|| registry.detect(&format!("code.{name}"), ""));
                self.tokenizer = language.map(|l| l.tokenizer());
            }
        }
        Ok(())
    }

    fn start(&mut self, t: Tag<'_>, r: Range<usize>) -> Result<(), &'static str> {
        match t {
            Tag::Heading { level, .. } => self.begin(Kind::Heading, level as usize, r)?,
            Tag::Paragraph | Tag::HtmlBlock => self.paragraph(r)?,
            Tag::CodeBlock(kind) => self.code(kind, r)?,
            Tag::BlockQuote(_) => {
                self.flush()?;
                self.quote += 1;
            }
            Tag::List(start) => {
                self.flush()?;
                self.lists.push(start);
            }
            Tag::Item => {
                self.begin(Kind::List, self.lists.len(), r)?;
                if let Some(Some(n)) = self.lists.last_mut() {
                    let prefix = format!("{}. ", *n);
                    *n = n.saturating_add(1);
                    self.append(&prefix, 0)?;
                } else {
                    self.append("• ", 0)?;
                }
            }
            Tag::Table(cols) => {
                self.flush()?;
                if cols.len() > MAX_COLUMNS {
                    return Err(COMPLEX);
                }
                self.columns = vec![3; cols.len()];
                self.rows_start = self.count;
            }
            Tag::TableHead | Tag::TableRow => {
                let kind = if matches!(t, Tag::TableHead) {
                    Kind::TableHead
                } else {
                    Kind::TableRow
                };
                self.begin(kind, 0, r)?;
                self.cell = 0;
            }
            Tag::TableCell => {
                if self.cell > 0 {
                    self.append("\t", 0)?
                }
                self.cell_start = self.current.as_ref().map_or(0, |b| b.text.len());
            }
            Tag::Emphasis => self.push_style(ITALIC),
            Tag::Strong => self.push_style(BOLD),
            Tag::Strikethrough => self.push_style(STRIKE),
            Tag::Link { dest_url, .. } => {
                if web_link(&dest_url) {
                    self.link = Some(dest_url.to_string());
                }
            }
            Tag::Image { dest_url, .. } => {
                self.paragraph(r)?;
                self.image = Some((image::Image::new(&dest_url, None), String::new(), 0));
            }
            _ => {}
        }
        Ok(())
    }

    fn end(&mut self, t: TagEnd) -> Result<(), &'static str> {
        match t {
            TagEnd::Paragraph
            | TagEnd::Heading(_)
            | TagEnd::CodeBlock
            | TagEnd::HtmlBlock
            | TagEnd::Item
            | TagEnd::TableRow
            | TagEnd::TableHead => self.flush()?,
            TagEnd::BlockQuote(_) => {
                self.flush()?;
                self.quote = self.quote.saturating_sub(1);
            }
            TagEnd::List(_) => {
                self.flush()?;
                self.lists.pop();
            }
            TagEnd::TableCell => {
                if let (Some(width), Some(b)) = (self.columns.get_mut(self.cell), &self.current) {
                    *width = (*width).max(edit::width(&b.text[self.cell_start..]));
                }
                self.cell += 1;
            }
            TagEnd::Table => {
                self.flush()?;
                let rows = self.count - self.rows_start;
                if rows.saturating_mul(self.columns.len()) > 1_000_000 {
                    return Err(COMPLEX);
                }
                for row in self.pages.iter_mut().flatten().rev().take(rows) {
                    row.columns.clone_from(&self.columns)
                }
                self.columns.clear();
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.style = self.styles.pop().unwrap_or_default()
            }
            TagEnd::Link => self.link = None,
            _ => {}
        }
        Ok(())
    }
}

fn color_code(b: &mut Block, tokenizer: &mut Tokenizer) {
    let mut state = 0;
    let mut base = 0;
    for line in b.text.split('\n') {
        if line.len() > 8192 {
            break;
        }
        let (tokens, next) = tokenizer.tokens(line.as_bytes(), state);
        state = next;
        let mut pos = 0;
        for t in tokens {
            if b.spans.len() >= PAGE_RUNS {
                return;
            }
            let Some(gap) = line.get(pos..t.range.start) else {
                continue;
            };
            let Some(value) = line.get(t.range.clone()) else {
                continue;
            };
            base += gap.encode_utf16().count();
            let len = value.encode_utf16().count();
            b.spans.push(Span {
                start: base,
                len,
                token: t.token_type as u8,
                ..Default::default()
            });
            base += len;
            pos = t.range.end;
        }
        base += line[pos..].encode_utf16().count() + 1;
    }
}

pub(super) fn parse(text: &str, cancel: &CancelToken) -> Result<Vec<Vec<Block>>, &'static str> {
    // Reject pathological inputs before allocating the parser's block tree.
    let mut lines = 0;
    for line in text.split('\n') {
        lines += 1;
        if line.len() > MAX_BLOCK_BYTES || lines > 256_000 {
            return Err(COMPLEX);
        }
    }
    let mut b = Builder::default();
    stream::walk(text, cancel, |e, r| {
        // The alt text may contain nested markup. Emit one non-overlapping UTF-16 run.
        if let Some((_, alt, depth)) = &mut b.image {
            match e {
                Event::Start(Tag::Image { .. }) => *depth += 1,
                Event::End(TagEnd::Image) if *depth > 0 => *depth -= 1,
                Event::End(TagEnd::Image) => {
                    let (img, alt, _) = b.image.take().unwrap();
                    b.image(img, &alt, r)?;
                }
                Event::Text(s) | Event::Code(s) => alt.push_str(&s),
                Event::HardBreak | Event::SoftBreak => alt.push(' '),
                _ => {}
            }
            return Ok(());
        }
        if let Event::Html(s) | Event::InlineHtml(s) = &e {
            if let Some((src, alt, width)) = image::tag(s) {
                return b.image(image::Image::new(src, width), alt, r);
            }
        }
        let is_code = matches!(e, Event::Code(_));
        match e {
            Event::Start(t) => b.start(t, r)?,
            Event::End(t) => b.end(t)?,
            Event::TaskListMarker(checked) => {
                if let Some(item) = &mut b.current {
                    if item.kind == Kind::List {
                        item.text.clear();
                        b.units = 0;
                    }
                }
                b.append(if checked { "☑ " } else { "☐ " }, 0)?;
            }
            Event::Text(s) | Event::Code(s) | Event::Html(s) | Event::InlineHtml(s) => {
                b.paragraph(r)?;
                let style = if is_code { b.style | CODE } else { b.style };
                b.append(&s, style)?;
            }
            Event::Rule => {
                b.begin(Kind::Rule, 0, r)?;
                b.append("━━━━━━━━━━━━━━━━", 0)?;
                b.flush()?;
            }
            Event::HardBreak => b.append("\n", 0)?,
            Event::SoftBreak => b.append(" ", 0)?,
            _ => {}
        }
        Ok(())
    })?;
    b.flush()?;
    Ok(b.pages)
}
