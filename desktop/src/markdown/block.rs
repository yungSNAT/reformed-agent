// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Block-level Markdown parser: headings, fenced code, lists, quotes, GFM tables and paragraphs.

use std::borrow::Cow;

use super::InlineNode;
use super::MarkdownBlock;
use super::inline::parse_inline;

/// Splits normalised Markdown lines into structured blocks.
pub(super) fn parse_blocks(input: &str) -> Vec<MarkdownBlock> {
    // `str::lines` handles `\n` and `\r\n` zero-copy; only `\r\r\n` needs eager `\r\n` folding.
    let normalised: Cow<'_, str> = if input.contains('\r') && input.contains("\r\r\n") {
        Cow::Owned(input.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(input)
    };
    let lines: Vec<&str> = normalised.lines().collect();
    let mut blocks = Vec::new();
    let mut idx = 0;

    while idx < lines.len() {
        if lines[idx].trim().is_empty() {
            idx += 1;
            continue;
        }
        let (block, next_idx) = parse_next_block(&lines, idx);
        blocks.push(block);
        idx = next_idx;
    }
    blocks
}

fn parse_next_block(lines: &[&str], idx: usize) -> (MarkdownBlock, usize) {
    let line = lines[idx];
    if let Some(result) = try_parse_code_fence(lines, idx) {
        return result;
    }
    if let Some(heading) = try_parse_heading(line) {
        return (heading, idx + 1);
    }
    if is_thematic_break(line) {
        return (MarkdownBlock::ThematicBreak, idx + 1);
    }
    if let Some(result) = try_parse_blockquote(lines, idx) {
        return result;
    }
    if let Some(result) = try_parse_table(lines, idx) {
        return result;
    }
    if let Some(result) = try_parse_list(lines, idx) {
        return result;
    }
    parse_paragraph(lines, idx)
}

fn try_parse_code_fence(lines: &[&str], idx: usize) -> Option<(MarkdownBlock, usize)> {
    let trimmed = lines[idx].trim_start();
    let info = trimmed.strip_prefix("```")?;
    let language = sanitize_language(info.trim());
    let start = idx + 1;
    let mut cursor = start;

    while cursor < lines.len() && !lines[cursor].trim_start().starts_with("```") {
        cursor += 1;
    }
    let code = lines[start..cursor].join("\n");
    let next_idx = (cursor + 1).min(lines.len());
    Some((MarkdownBlock::CodeBlock { language, code }, next_idx))
}

fn sanitize_language(raw: &str) -> Option<String> {
    let len = raw
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        .count();
    (len > 0).then(|| raw[..len].to_owned())
}

fn split_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = trimmed[hashes..].strip_prefix(' ')?;
    let level = u8::try_from(hashes).expect("heading depth is in 1..=6");
    Some((level, rest))
}

fn try_parse_heading(line: &str) -> Option<MarkdownBlock> {
    let (level, rest) = split_heading(line.trim_start())?;
    Some(MarkdownBlock::Heading {
        level,
        children: parse_inline(rest.trim()),
    })
}

fn is_thematic_break(line: &str) -> bool {
    let mut marker = None;
    let mut count = 0usize;
    for ch in line.chars().filter(|ch| !ch.is_whitespace()) {
        if !matches!(ch, '-' | '*' | '_') || *marker.get_or_insert(ch) != ch {
            return false;
        }
        count += 1;
    }
    count >= 3
}

fn try_parse_blockquote(lines: &[&str], idx: usize) -> Option<(MarkdownBlock, usize)> {
    let first = strip_blockquote_prefix(lines[idx])?;
    let mut cursor = idx + 1;
    if lines
        .get(cursor)
        .and_then(|line| strip_blockquote_prefix(line))
        .is_none()
    {
        return Some((
            MarkdownBlock::Blockquote {
                children: parse_inline(first.trim()),
            },
            cursor,
        ));
    }
    let mut joined = String::from(first.trim());
    while let Some(rest) = lines
        .get(cursor)
        .and_then(|line| strip_blockquote_prefix(line))
    {
        joined.push(' ');
        joined.push_str(rest.trim());
        cursor += 1;
    }
    Some((
        MarkdownBlock::Blockquote {
            children: parse_inline(&joined),
        },
        cursor,
    ))
}

fn strip_blockquote_prefix(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix('>')?;
    Some(rest.strip_prefix(' ').unwrap_or(rest))
}

fn try_parse_table(lines: &[&str], idx: usize) -> Option<(MarkdownBlock, usize)> {
    if idx + 1 >= lines.len() {
        return None;
    }
    let header_line = lines[idx];
    let sep_line = lines[idx + 1];
    if !header_line.contains('|') || !is_table_separator(sep_line) {
        return None;
    }
    let headers = parse_table_row(header_line, 0);
    let width = headers.len();
    let mut rows = Vec::new();
    let mut cursor = idx + 2;
    while cursor < lines.len() && lines[cursor].contains('|') {
        rows.push(parse_table_row(lines[cursor], width));
        cursor += 1;
    }
    Some((MarkdownBlock::Table { headers, rows }, cursor))
}

fn is_table_separator(line: &str) -> bool {
    line.contains('|') && table_cells(line).all(is_separator_cell)
}

fn is_separator_cell(cell: &str) -> bool {
    let stripped = cell.trim_start_matches(':').trim_end_matches(':');
    stripped.len() >= 3 && stripped.bytes().all(|byte| byte == b'-')
}

fn table_cells(line: &str) -> impl Iterator<Item = &str> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    inner.split('|').map(str::trim)
}

fn parse_table_row(line: &str, expected_cols: usize) -> Vec<Vec<InlineNode>> {
    let mut cells = Vec::with_capacity(expected_cols);
    cells.extend(table_cells(line).map(parse_inline));
    cells
}

fn try_parse_list(lines: &[&str], idx: usize) -> Option<(MarkdownBlock, usize)> {
    if strip_unordered_marker(lines[idx]).is_some() {
        return Some(collect_list(lines, idx, false, 1, strip_unordered_marker));
    }
    let (start, _) = strip_ordered_marker(lines[idx])?;
    Some(collect_list(lines, idx, true, start, |line| {
        strip_ordered_marker(line).map(|(_, text)| text)
    }))
}

fn collect_list(
    lines: &[&str],
    idx: usize,
    ordered: bool,
    start: i32,
    stripper: fn(&str) -> Option<&str>,
) -> (MarkdownBlock, usize) {
    let indent = |line: &str| line.find(|ch: char| !ch.is_whitespace());
    let first_indent = indent(lines[idx]);
    let mut items = Vec::new();
    let mut cursor = idx;
    while cursor < lines.len() {
        let Some(item_text) = stripper(lines[cursor]) else {
            break;
        };
        items.push(parse_inline(item_text.trim()));
        cursor += 1;
        // Steps inside a step have numbers of their own.
        let same_level = |next: &&str| indent(next) == first_indent;
        if ordered && !lines.get(cursor).is_some_and(same_level) {
            break;
        }
    }
    let block = MarkdownBlock::List {
        ordered,
        start,
        items,
    };
    (block, cursor)
}

fn strip_unordered_marker(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
}

/// The number and the text of an ordered list item. A number too large for a list stays as text.
fn strip_ordered_marker(line: &str) -> Option<(i32, &str)> {
    let trimmed = line.trim_start();
    let digits = trimmed
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits == 0 {
        return None;
    }
    let (number, rest) = trimmed.split_at(digits);
    Some((number.parse().ok()?, rest.strip_prefix(". ")?))
}

fn parse_paragraph(lines: &[&str], idx: usize) -> (MarkdownBlock, usize) {
    let mut cursor = idx + 1;
    while cursor < lines.len() && !is_block_boundary(lines, cursor) {
        cursor += 1;
    }
    let children = if cursor == idx + 1 {
        parse_inline(lines[idx].trim())
    } else {
        let joined = join_trimmed_lines(&lines[idx..cursor]);
        parse_inline(&joined)
    };
    (MarkdownBlock::Paragraph { children }, cursor)
}

fn join_trimmed_lines(lines: &[&str]) -> String {
    let capacity =
        lines.iter().map(|line| line.trim().len()).sum::<usize>() + lines.len().saturating_sub(1);
    let mut joined = String::with_capacity(capacity);
    for (offset, line) in lines.iter().enumerate() {
        if offset > 0 {
            joined.push(' ');
        }
        joined.push_str(line.trim());
    }
    joined
}

fn is_block_boundary(lines: &[&str], idx: usize) -> bool {
    let trimmed = lines[idx].trim_start();
    let Some(&first) = trimmed.as_bytes().first() else {
        return true;
    };
    match first {
        b'`' => trimmed.starts_with("```"),
        b'#' => split_heading(trimmed).is_some(),
        b'-' | b'*' => strip_unordered_marker(trimmed).is_some() || is_thematic_break(trimmed),
        b'_' => is_thematic_break(trimmed),
        b'>' => true,
        b'0'..=b'9' => strip_ordered_marker(trimmed).is_some(),
        _ => false,
    }
}
