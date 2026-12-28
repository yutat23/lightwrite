//! pulldown-cmark builds a tree up front. Bound the working set by feeding it
//! complete blocks, resuming long tables at row boundaries and lists at items.
use super::{CancelToken, COMPLEX, MAX_COLUMNS};
use pulldown_cmark::{BrokenLink, CowStr, Event, Options, Parser, Tag, TagEnd};
use std::collections::HashMap;
use std::ops::Range;
use unicase::UniCase;

type Definitions = HashMap<UniCase<String>, String>;
type Result<T> = std::result::Result<T, &'static str>;
const WINDOW_BYTES: usize = 96 * 1024;

fn window_end(rest: &str, scale: usize) -> usize {
    // Very short rows can generate many more nodes than an equal amount of prose.
    let mut lines = 0;
    let mut pipes = 0;
    for (i, byte) in rest.bytes().enumerate() {
        if byte == b'|' {
            pipes += 1;
        } else if byte == b'\n' {
            lines += 1;
            if i >= WINDOW_BYTES * scale || lines >= 1024 * scale || pipes >= 4096 * scale {
                return i + 1;
            }
        }
    }
    rest.len()
}

pub(super) fn walk(
    text: &str,
    cancel: &CancelToken,
    mut visit: impl FnMut(Event<'_>, Range<usize>) -> Result<()>,
) -> Result<()> {
    let mut definitions = Definitions::new();
    // Only cross-window reference links require a preliminary definitions pass.
    if text.contains("]:") && window_end(text, 1) < text.len() {
        scan(
            text,
            cancel,
            &Definitions::new(),
            Some(&mut definitions),
            &mut |_, _| Ok(()),
        )?;
    }
    scan(text, cancel, &definitions, None, &mut visit)
}

fn scan(
    text: &str,
    cancel: &CancelToken,
    references: &Definitions,
    mut collect: Option<&mut Definitions>,
    visit: &mut impl FnMut(Event<'_>, Range<usize>) -> Result<()>,
) -> Result<()> {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut offset = 0;
    let mut scale = 1;
    let mut table_header = String::new();
    let mut next_number = None;
    while offset < text.len() {
        if cancel.is_cancelled() {
            return Err("中止しました。");
        }
        let rest = &text[offset..];
        let length = window_end(rest, scale);
        let last = length == rest.len();
        let prefix = table_header.len();
        let mut scratch = std::mem::take(&mut table_header);
        let chunk = if prefix > 0 {
            scratch.push_str(&rest[..length]);
            &scratch[..]
        } else {
            &rest[..length]
        };

        let resolve = |key: &str| references.get(&UniCase::new(key.to_owned()));
        let callback = |link: BrokenLink<'_>| {
            let url = resolve(&link.reference)?;
            Some((CowStr::Borrowed(url), CowStr::Borrowed("")))
        };
        let mut parser =
            Parser::new_with_broken_link_callback(chunk, options, (!references.is_empty()).then_some(callback))
                .into_offset_iter();
        let mut consumed = length;
        let mut depth = 0;
        let mut split_list = false;
        let end = chunk.trim_end().len();
        for (mut event, range) in parser.by_ref() {
            if cancel.is_cancelled() {
                return Err("中止しました。");
            }
            if depth == 0 {
                if let Event::Start(Tag::List(Some(n))) = &mut event {
                    if let Some(previous) = next_number.take() {
                        *n = previous;
                    }
                }
                if !last && range.end >= end && end > prefix {
                    match &event {
                        Event::Start(Tag::Table(_)) if chunk[range.end..].contains('\n') => (),
                        Event::Start(Tag::Table(cols)) => {
                            // A synthetic header lets the next chunk start with a body row.
                            // Neither the header nor its source positions reach the reader.
                            if cols.len() > MAX_COLUMNS {
                                return Err(COMPLEX);
                            }
                            table_header = format!("{}|\n{}|\n", "|x".repeat(cols.len()), "|---".repeat(cols.len()));
                        }
                        Event::Start(Tag::List(n)) => {
                            split_list = true;
                            next_number = *n;
                        }
                        _ => {
                            // A final paragraph may still become a heading, fence or table.
                            consumed = range.start.saturating_sub(prefix);
                            break;
                        }
                    }
                }
            } else if depth == 1 && split_list && matches!(event, Event::Start(Tag::Item)) {
                if range.end >= end {
                    visit(Event::End(TagEnd::List(next_number.is_some())), offset..offset)?;
                    consumed = range.start.saturating_sub(prefix);
                    break;
                }
                next_number = next_number.map(|n| n.saturating_add(1));
            }
            match event {
                Event::Start(_) => depth += 1,
                Event::End(_) => depth -= 1,
                _ => {}
            }
            if matches!(event, Event::End(TagEnd::Table)) {
                if !table_header.is_empty() && depth == 0 {
                    continue;
                }
            } else if range.start < prefix {
                continue;
            }
            if let Event::Start(Tag::Link {
                ref id,
                ref mut dest_url,
                ..
            }) = event
            {
                if !id.is_empty() && !references.is_empty() {
                    // CommonMark takes the first definition, including earlier windows.
                    if let Some(url) = resolve(id) {
                        *dest_url = CowStr::Borrowed(url);
                    }
                }
            }
            let source = offset + range.start.saturating_sub(prefix)..offset + range.end.saturating_sub(prefix);
            visit(event, source)?;
        }

        if let Some(defs) = collect.as_deref_mut() {
            for (label, def) in parser.reference_definitions().iter() {
                if def.span.start >= prefix && def.span.end <= prefix + consumed {
                    defs.entry(UniCase::new(label.to_owned()))
                        .or_insert_with(|| def.dest.to_string());
                }
            }
        }
        if consumed == 0 {
            // A single nested container cannot monopolize the parser.
            if last || scale >= 8 {
                return Err(COMPLEX);
            }
            scale *= 2;
        } else {
            offset += consumed;
            scale = 1;
        }
    }
    Ok(())
}
