//! Text transformations that return a new document. Never mutate the input behind the UI.
use crate::search::{Regex, ReplacementTemplate, SearchOptions};
use std::{collections::HashMap, sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Filter,
    FilterNumbered,
    Exclude,
    Extract,
    Count,
    CsvToTsv,
    TsvToCsv,
    CsvColumn,
    PrettyJson,
    MinifyJson,
    Diff,
}

pub fn transform(tool: Tool, text: &str, pattern: &str, replacement: &str, options: SearchOptions) -> Result<String, String> {
    use Tool::*;
    match tool {
        PrettyJson | MinifyJson => json(text, tool == PrettyJson),
        CsvToTsv | TsvToCsv | CsvColumn => csv_transform(tool, text, pattern),
        Diff => {
            if pattern == text {
                return Ok("差分はありません。\n".into());
            }
            let diff = similar::TextDiff::configure()
                .timeout(Duration::from_secs(3))
                .diff_lines(pattern, text);
            Ok(diff.unified_diff().header("比較元", "編集中の文書").to_string())
        }
        _ => matches(tool, text, pattern, replacement, options),
    }
}

fn matches(tool: Tool, text: &str, pattern: &str, replacement: &str, options: SearchOptions) -> Result<String, String> {
    if pattern.is_empty() {
        return Err("検索文字列を入力してください。".into());
    }
    let regex = Arc::new(Regex::new(pattern, options).map_err(|e| e.to_string())?);
    let mut matcher = regex.matcher();
    let bytes = text.as_bytes();
    let mut out = String::new();
    if matches!(tool, Tool::Filter | Tool::FilterNumbered | Tool::Exclude) {
        for (i, line) in text.split_inclusive('\n').enumerate() {
            let subject = line.strip_suffix('\n').unwrap_or(line);
            let hit = matcher.find_at(subject.as_bytes(), 0, None, false).is_some();
            if let Some(e) = matcher.last_error() {
                return Err(e.into());
            }
            if hit == (tool != Tool::Exclude) {
                if tool == Tool::FilterNumbered {
                    use std::fmt::Write;
                    let _ = write!(out, "{}\t", i + 1);
                }
                out.push_str(line);
            }
        }
        return Ok(out);
    }
    let template = ReplacementTemplate::new(if replacement.is_empty() { "$&" } else { replacement }, true);
    let mut counts = HashMap::<String, usize>::new();
    let mut overflow = false;
    let mut scratch = Vec::new();
    matcher.for_each_match(
        bytes,
        0..bytes.len(),
        || false,
        |m| {
            scratch.clear();
            template.expand_into(m, bytes, regex.group_names(), &mut scratch);
            let key = String::from_utf8_lossy(&scratch);
            if tool == Tool::Count {
                if let Some(n) = counts.get_mut(key.as_ref()) {
                    *n += 1;
                } else {
                    counts.insert(key.into_owned(), 1);
                }
            } else {
                out.push_str(&key);
                out.push('\n');
            }
            overflow = out.len() > 256 << 20 || counts.len() > 1_000_000;
            !overflow
        },
    );
    if overflow {
        return Err("抽出結果が大きすぎます。検索範囲を絞ってください。".into());
    }
    if let Some(e) = matcher.last_error() {
        return Err(e.into());
    }
    if tool == Tool::Count {
        let mut rows: Vec<_> = counts.into_iter().collect();
        rows.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (key, n) in rows {
            out.push_str(&format!("{key}\t{n}\n"));
        }
    }
    Ok(out)
}

fn csv_transform(tool: Tool, text: &str, pattern: &str) -> Result<String, String> {
    let column = if tool == Tool::CsvColumn {
        Some(
            pattern
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .ok_or("列番号を1以上の整数で入力してください。")?,
        )
    } else {
        None
    };
    let is_tsv = tool == Tool::TsvToCsv;
    let mut input = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(if is_tsv { b'\t' } else { b',' })
        .from_reader(text.as_bytes());
    let mut out = csv::WriterBuilder::new()
        .flexible(true)
        .delimiter(if is_tsv { b',' } else { b'\t' })
        .from_writer(Vec::new());
    let mut extracted = String::new();
    for (i, row) in input.records().enumerate() {
        let row = row.map_err(|e| e.to_string())?;
        if let Some(n) = column {
            extracted.push_str(
                row.get(n)
                    .ok_or_else(|| format!("{} 件目に {} 列目がありません。", i + 1, n + 1))?,
            );
            extracted.push('\n');
        } else {
            out.write_record(&row).map_err(|e| e.to_string())?;
        }
    }
    if column.is_some() {
        return Ok(extracted);
    }
    String::from_utf8(out.into_inner().map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

// Validate first, then change whitespace only. Parsing into Value would discard duplicate
// keys and could round numbers, change their spelling, or reorder objects.
fn json(text: &str, pretty: bool) -> Result<String, String> {
    serde_json::from_str::<serde::de::IgnoredAny>(text).map_err(|e| e.to_string())?;
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    let mut prev = ' ';
    for c in text.chars() {
        if quoted {
            out.push(c);
            if !escaped && c == '"' {
                quoted = false;
            }
            escaped = !escaped && c == '\\';
            continue;
        }
        if c.is_ascii_whitespace() {
            continue;
        }
        let closing = matches!(c, '}' | ']');
        if closing {
            depth = depth.checked_sub(1).ok_or("JSON の括弧が対応していません。")?;
        }
        let opening = matches!(prev, '{' | '[');
        if pretty && (prev == ',' || opening != closing) {
            if depth > 256 || out.len() > 256 << 20 {
                return Err("整形結果が大きすぎます。".into());
            }
            out.push('\n');
            for _ in 0..depth {
                out.push_str("  ");
            }
        }
        if matches!(c, '{' | '[') {
            depth += 1;
        }
        if c == '"' {
            quoted = true;
        }
        out.push(c);
        if pretty && c == ':' {
            out.push(' ');
        }
        prev = c;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formatting_keeps_tokens() {
        let s = r#"{"z":1.20e25,"x":[{},true,"a \"{}\""],"x":null}"#;
        let formatted = json(s, true).unwrap();
        assert!(formatted.contains("\n  \"x\": [\n    {},"));
        assert_eq!(json(&formatted, false).unwrap(), s);
        assert!(json("[1,]", true).is_err());
    }

    #[test]
    fn data_tools() {
        let run = |t, s, p, r| {
            transform(
                t,
                s,
                p,
                r,
                SearchOptions {
                    regex: true,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        assert_eq!(run(Tool::Filter, "x\ny\nxx", "x", ""), "x\nxx");
        assert_eq!(run(Tool::FilterNumbered, "x\ny\nxx", "x", ""), "1\tx\n3\txx");
        assert_eq!(run(Tool::Exclude, "x\ny\nxx", "x", ""), "y\n");
        assert_eq!(run(Tool::Extract, "予定:12 予定:42", "予定:(\\d+)", "$1"), "12\n42\n");
        assert_eq!(run(Tool::Count, "a b a", r"\w", ""), "a\t2\nb\t1\n");
        let csv = "x,\"a,b\"\ny,\"x\nz\"\n";
        assert_eq!(run(Tool::CsvColumn, csv, "2", ""), "a,b\nx\nz\n");
        let tsv = run(Tool::CsvToTsv, csv, "", "");
        assert_eq!(run(Tool::TsvToCsv, &tsv, "", ""), csv);
        assert!(run(Tool::Diff, "a\nb\n", "a\nc\n", "").contains("-c\n+b\n"));
    }
}
