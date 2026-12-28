//! Markdown source edits. Both front ends apply the entire plan as one ordinary undo step.
use crate::{CharWidth, PieceTable, Selection};
use serde::Serialize;
use std::ops::Range;

/// Replacement bounds are in the old document, selections in the new one (UTF-8 bytes).
#[derive(Debug, Serialize)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub anchor: usize,
    pub head: usize,
}

impl Edit {
    fn new(range: Range<usize>, text: String, select: Range<usize>) -> Self {
        Self {
            start: range.start,
            end: range.end,
            text,
            anchor: select.start,
            head: select.end,
        }
    }

    fn caret(range: Range<usize>, text: String) -> Self {
        let end = text.len();
        Self::new(range, text, end..end)
    }
}

const FORMAT_LIMIT: usize = 4 * 1024 * 1024;
const TOO_LARGE: &str = "一度に整形できる範囲を超えています。選択範囲を小さくしてください。";

pub fn format(table: &PieceTable, selections: &[Selection], command: &str) -> Result<Vec<Edit>, &'static str> {
    let mut ranges: Vec<_> = selections.iter().map(Selection::range).collect();
    ranges.sort_by_key(|r| r.start);
    let mut result: Vec<Edit> = Vec::new();
    let mut delta = 0isize;
    let mut budget = FORMAT_LIMIT;
    let mut fences = FenceScan::default();
    for range in ranges {
        if range.end > table.len()
            || [range.start, range.end]
                .iter()
                .any(|&pos| pos < table.len() && table.byte_at(pos) & 0xc0 == 0x80)
        {
            return Err("選択範囲が正しくありません。");
        }
        let mut edit = match command {
            "enter" | "enterIndent" => newline(table, range, command == "enterIndent", &mut fences),
            "bold" | "italic" | "strike" | "code" | "link" => {
                budget = budget.checked_sub(range.len()).ok_or(TOO_LARGE)?;
                inline(table, range, command)
            }
            _ => {
                let first = table.line_at(range.start);
                let last = table.line_at(if range.is_empty() { range.end } else { range.end - 1 });
                let lines = table.line_start(first)..table.line_end(last);
                if result
                    .last()
                    .is_some_and(|prev| prev.start == lines.start && prev.end == lines.end)
                {
                    continue;
                }
                budget = budget.checked_sub(lines.len()).ok_or(TOO_LARGE)?;
                block(table, lines, range, command)?
            }
        };
        if let Some(prev) = result.last() {
            if prev.start == edit.start && prev.end == edit.end && prev.text == edit.text {
                continue;
            }
            if prev.end > edit.start {
                return Err("書式の適用範囲が重なっています。");
            }
        }
        let base = edit.start.saturating_add_signed(delta);
        edit.anchor += base;
        edit.head += base;
        delta += edit.text.len() as isize - (edit.end - edit.start) as isize;
        result.push(edit);
    }
    Ok(result)
}

fn inline(table: &PieceTable, r: Range<usize>, command: &str) -> Edit {
    let text = table.string_in(r.clone());
    if command == "link" {
        let label = if text.is_empty() { "リンク" } else { &text };
        let pos = label.len() + 3;
        return Edit::new(r, format!("[{label}](https://)"), pos..pos + 8);
    }
    let code;
    let mark = match command {
        "bold" => "**",
        // Intraword underscores don't produce emphasis in e.g. 日本_語_です.
        "italic" => "*",
        "strike" => "~~",
        _ => {
            code = "`".repeat(longest_run(&text, '`') + 1);
            &code
        }
    };
    let n = mark.len();
    let pad = command == "code" && (text.starts_with('`') || text.ends_with('`'));
    let space = if pad { " " } else { "" };
    let before = format!("{mark}{space}");
    let after = format!("{space}{mark}");
    let edge = before.len();
    // A single star toggles italics, two denote bold and three combine both.
    let has_italic = |start: usize, end: usize| {
        if command != "italic" {
            return true;
        }
        let stars = |pos| table.byte_at(pos) == b'*';
        let left = (start.saturating_sub(3)..start).rev().take_while(|&i| stars(i)).count();
        let right = (end..(end + 3).min(table.len())).take_while(|&i| stars(i)).count();
        left != 2 && right != 2
    };
    if r.start >= edge
        && r.end + edge <= table.len()
        && table.string_in(r.start - edge..r.start) == before
        && table.string_in(r.end..r.end + edge) == after
        && has_italic(r.start, r.end)
    {
        return Edit::new(r.start - edge..r.end + edge, text, 0..r.len());
    }
    if text.len() >= 2 * n && text.starts_with(mark) && text.ends_with(mark) && has_italic(r.start + n, r.end - n) {
        return Edit::new(r.clone(), text[n..text.len() - n].into(), 0..r.len() - 2 * n);
    }
    Edit::new(r.clone(), format!("{before}{text}{after}"), edge..edge + r.len())
}

fn longest_run(text: &str, marker: char) -> usize {
    text.split(|c| c != marker).map(str::len).max().unwrap_or_default()
}

fn block(
    table: &PieceTable,
    lines: Range<usize>,
    selection: Range<usize>,
    command: &str,
) -> Result<Edit, &'static str> {
    let source = table.string_in(lines.clone());
    if command == "fence" {
        let marker = "`".repeat((longest_run(&source, '`') + 1).max(3));
        let n = marker.len() + 1;
        let prefix = format!("{marker}\n");
        let suffix = format!("\n{marker}");
        if lines.start >= n
            && lines.end + n <= table.len()
            && table.string_in(lines.start - n..lines.start) == prefix
            && table.string_in(lines.end..lines.end + n) == suffix
        {
            return Ok(Edit::new(lines.start - n..lines.end + n, source, 0..lines.len()));
        }
        return Ok(Edit::new(
            lines,
            format!("{prefix}{source}{suffix}"),
            n..n + source.len(),
        ));
    }
    if command == "table" {
        let content = "| 項目 | 内容 |\n| --- | --- |\n| 値 | 説明 |";
        // Insert below the selected lines, without splitting prose or existing markup.
        let at = lines.end;
        let lead = if at > 0 && table.byte_at(at - 1) != b'\n' {
            "\n\n"
        } else {
            ""
        };
        let tail = if at + 1 < table.len() && table.byte_at(at + 1) != b'\n' {
            "\n"
        } else {
            ""
        };
        let pos = lead.len() + 2;
        return Ok(Edit::new(
            at..at,
            format!("{lead}{content}{tail}"),
            pos..pos + "項目".len(),
        ));
    }
    if command == "alignTable" {
        let mut first = table.line_at(lines.start);
        let mut last = table.line_at(lines.end);
        if selection.is_empty() {
            let candidate = |i| {
                let r = table.line_range(i);
                r.len() <= 64 * 1024 && table.string_in(r).contains('|')
            };
            while first > 0 && lines.end - table.line_start(first - 1) <= FORMAT_LIMIT && candidate(first - 1) {
                first -= 1
            }
            while last + 1 < table.line_count()
                && table.line_end(last + 1) - table.line_start(first) <= FORMAT_LIMIT
                && candidate(last + 1)
            {
                last += 1
            }
        }
        let whole = table.line_start(first)..table.line_end(last);
        let text = align_table(&table.string_in(whole.clone()))?;
        let n = text.len();
        return Ok(Edit::new(whole, text, 0..n));
    }
    let prefix = match command {
        "h1" => "# ",
        "h2" => "## ",
        "h3" => "### ",
        "h4" => "#### ",
        "h5" => "##### ",
        "h6" => "###### ",
        "quote" => "> ",
        "bullet" => "- ",
        "number" => "1. ",
        "task" => "- [ ] ",
        _ => return Err("不明な Markdown 書式です。"),
    };
    let is_heading = command.starts_with('h');
    let without = |line: &str| -> usize {
        if is_heading {
            let n = line.bytes().take_while(|&b| b == b'#').count();
            if (1..=6).contains(&n) && line.as_bytes().get(n) == Some(&b' ') {
                return n + 1;
            }
        }
        if command == "number" {
            if let Some((n, _)) = line.split_once(". ") {
                if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
                    return n.len() + 2;
                }
            }
        }
        if command == "task" && (line.starts_with("- [x] ") || line.starts_with("- [X] ")) {
            return 6;
        }
        if line.starts_with(prefix) {
            prefix.len()
        } else {
            0
        }
    };
    let remove = source.split('\n').all(|line| {
        let line = line.trim_start_matches([' ', '\t']);
        if is_heading {
            line.starts_with(prefix)
        } else {
            without(line) != 0
        }
    });
    let mut out = String::new();
    let mut caret = 0;
    for (i, line) in source.split('\n').enumerate() {
        if i > 0 {
            out.push('\n')
        }
        let body = line.trim_start_matches([' ', '\t']);
        let indent = line.len() - body.len();
        out.push_str(&line[..indent]);
        if !remove {
            if command == "number" {
                out.push_str(&format!("{}. ", i + 1))
            } else {
                out.push_str(prefix)
            }
        }
        let strip = if remove || is_heading || command == "number" {
            without(body)
        } else {
            0
        };
        caret = out.len() + selection.start.saturating_sub(lines.start + indent + strip);
        out.push_str(&body[strip..]);
    }
    let selected = if selection.is_empty() {
        caret..caret
    } else {
        0..out.len()
    };
    Ok(Edit::new(lines, out, selected))
}

fn newline(table: &PieceTable, range: Range<usize>, auto_indent: bool, fences: &mut FenceScan) -> Edit {
    let line = table.line_at(range.start);
    let start = table.line_start(line);
    let before = table.string_in(start..range.start.min(start + 16 * 1024));
    let indent = &before[..before.len() - before.trim_start_matches([' ', '\t']).len()];
    if range.is_empty() && range.start - start == before.len() {
        let body = before.trim_start_matches([' ', '\t', '>']);
        let list_indent = &before[..before.len() - body.len()];
        if let Some((prefix, empty)) = list_prefix(body) {
            // Only inspect the document if this looks like a list. Never scan a huge file on Enter.
            if start <= super::AUTO_LIMIT && !fences.in_code(table, start, indent) {
                if !empty {
                    return Edit::caret(range, format!("\n{list_indent}{prefix}"));
                }
                if range.end == table.line_end(line) {
                    return Edit::caret(start + list_indent.len()..range.end, String::new());
                }
            }
        }
    }
    Edit::caret(range, format!("\n{}", if auto_indent { indent } else { "" }))
}

fn list_prefix(line: &str) -> Option<(String, bool)> {
    let (marker, body) = line.split_once([' ', '\t'])?;
    let mut next = if matches!(marker, "-" | "+" | "*") {
        marker.to_string()
    } else {
        let number = marker.strip_suffix(['.', ')'])?;
        if number.len() > 9 || !number.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        format!("{}{}", number.parse::<u32>().ok()? + 1, &marker[number.len()..])
    };
    next.push(' ');
    let mut body = body.trim_start();
    if let Some(rest) = ["[ ]", "[x]", "[X]"].iter().find_map(|p| body.strip_prefix(p)) {
        if rest.is_empty() || rest.starts_with([' ', '\t']) {
            next.push_str("[ ] ");
            body = rest.trim_start();
        }
    }
    Some((next, body.is_empty()))
}

/// Selections arrive in document order. A multi-cursor Enter scans each prefix only once.
#[derive(Default)]
struct FenceScan {
    pos: usize,
    open: Option<(u8, usize)>,
    list: bool,
}

impl FenceScan {
    fn in_code(&mut self, table: &PieceTable, start: usize, indent: &str) -> bool {
        for line in table.string_in(self.pos..start).lines() {
            let s = line.trim_start_matches([' ', '\t', '>']);
            if self.open.is_none() && !s.is_empty() && line.len() - s.len() < 4 {
                self.list = s.split_once([' ', '\t']).is_some_and(|(m, _)| {
                    matches!(m, "-" | "+" | "*")
                        || m.strip_suffix(['.', ')'])
                            .is_some_and(|n| !n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit()))
                });
            }
            let Some(marker @ (b'`' | b'~')) = s.bytes().next() else {
                continue;
            };
            let n = s.bytes().take_while(|&b| b == marker).count();
            if n < 3 {
                continue;
            }
            match self.open {
                None if marker != b'`' || !s[n..].contains('`') => self.open = Some((marker, n)),
                Some((c, len)) if c == marker && n >= len && s[n..].trim().is_empty() => self.open = None,
                _ => (),
            }
        }
        self.pos = start;
        self.open.is_some() || (!self.list && (indent.len() >= 4 || indent.contains('\t')))
    }
}

fn cells(line: &str) -> Vec<&str> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut result = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    for (pos, c) in line.char_indices() {
        if c == '|' && !escaped {
            result.push(line[start..pos].trim());
            start = pos + 1;
        }
        escaped = c == '\\' && !escaped;
    }
    if start < line.len() {
        result.push(line[start..].trim())
    }
    result
}

pub(super) fn width(s: &str) -> usize {
    s.chars().map(|c| CharWidth::cells(c as u32)).sum()
}

fn align_table(input: &str) -> Result<String, &'static str> {
    let invalid = "見出し行と区切り行を含む、列数のそろった表を選んでください。";
    let mut rows = Vec::new();
    for line in input.lines() {
        if rows.len() >= 128_000 || line.len() > 128 * 1024 {
            return Err(TOO_LARGE);
        }
        let row = cells(line);
        if row.is_empty() || rows.first().is_some_and(|head: &Vec<&str>| head.len() != row.len()) {
            return Err(invalid);
        }
        if row.len() > super::MAX_COLUMNS || row.len() * (rows.len() + 1) > 1_000_000 {
            return Err(TOO_LARGE);
        }
        rows.push(row);
    }
    if rows.len() < 2
        || !input.contains('|')
        || rows[1].iter().any(|s| {
            let dashes = s.trim_matches(':');
            dashes.is_empty() || !dashes.bytes().all(|b| b == b'-')
        })
    {
        return Err(invalid);
    }
    let mut widths = vec![3; rows[0].len()];
    for (i, row) in rows.iter().enumerate() {
        for (j, s) in row.iter().enumerate() {
            let min = if i == 1 {
                3 + usize::from(s.starts_with(':')) + usize::from(s.ends_with(':'))
            } else {
                width(s)
            };
            widths[j] = widths[j].max(min);
        }
    }
    if (widths.iter().sum::<usize>() + widths.len() * 3).saturating_mul(rows.len()) > FORMAT_LIMIT {
        return Err(TOO_LARGE);
    }
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            out.push('\n')
        }
        out.push('|');
        for (&size, s) in widths.iter().zip(row) {
            out.push(' ');
            if i == 1 {
                let left = s.starts_with(':');
                let right = s.ends_with(':');
                if left {
                    out.push(':')
                }
                out.push_str(&"-".repeat(size - usize::from(left) - usize::from(right)));
                if right {
                    out.push(':')
                }
            } else {
                out.push_str(s);
                out.push_str(&" ".repeat(size - width(s)));
            }
            out.push_str(" |");
        }
    }
    Ok(out)
}
