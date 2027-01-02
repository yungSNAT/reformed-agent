// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Block-level Markdown parser: headings, fenced code, lists, quotes, GFM tables and paragraphs.

use super::InlineNode;
use super::MarkdownBlock;
use super::inline::parse_inline;

/// Splits normalised Markdown lines into structured blocks.
pub(super) fn parse_blocks(input: &str) -> Vec<MarkdownBlock> {
    let normalised = input.replace("\r\n", "\n");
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
    let mut code_lines = Vec::new();
    let mut cursor = idx + 1;

    while cursor < lines.len() {
        if lines[cursor].trim_start().starts_with("```") {
            cursor += 1;
            break;
        }
        code_lines.push(lines[cursor]);
        cursor += 1;
    }
    let block = MarkdownBlock::CodeBlock {
        language,
        code: code_lines.join("\n"),
    };
    Some((block, cursor))
}

fn sanitize_language(raw: &str) -> Option<String> {
    let token: String = raw
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        .collect();
    if token.is_empty() { None } else { Some(token) }
}

fn try_parse_heading(line: &str) -> Option<MarkdownBlock> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = trimmed[hashes..].strip_prefix(' ')?;
    let level = u8::try_from(hashes).expect("heading depth is in 1..=6");
    Some(MarkdownBlock::Heading {
        level,
        children: parse_inline(rest.trim()),
    })
}

fn is_thematic_break(line: &str) -> bool {
    let compact: String = line.chars().filter(|ch| !ch.is_whitespace()).collect();
    if compact.len() < 3 {
        return false;
    }
    let first = compact.as_bytes()[0];
    matches!(first, b'-' | b'*' | b'_') && compact.bytes().all(|byte| byte == first)
}

fn try_parse_blockquote(lines: &[&str], idx: usize) -> Option<(MarkdownBlock, usize)> {
    let mut parts = Vec::new();
    let mut cursor = idx;
    while cursor < lines.len() {
        let Some(rest) = strip_blockquote_prefix(lines[cursor]) else {
            break;
        };
        parts.push(rest.trim());
        cursor += 1;
    }
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join(" ");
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
    if !is_table_start(lines, idx) {
        return None;
    }
    let headers = parse_table_row(lines[idx]);
    let mut rows = Vec::new();
    let mut cursor = idx + 2;
    while cursor < lines.len() && is_table_body_row(lines[cursor]) {
        rows.push(parse_table_row(lines[cursor]));
        cursor += 1;
    }
    Some((MarkdownBlock::Table { headers, rows }, cursor))
}

fn is_table_start(lines: &[&str], idx: usize) -> bool {
    lines[idx].contains('|')
        && lines
            .get(idx + 1)
            .is_some_and(|line| is_table_separator(line))
}

fn is_table_separator(line: &str) -> bool {
    if !line.contains('|') {
        return false;
    }
    let cells = split_table_cells(line);
    !cells.is_empty() && cells.iter().all(|cell| is_separator_cell(cell))
}

fn is_separator_cell(cell: &str) -> bool {
    let stripped = cell.trim().trim_start_matches(':').trim_end_matches(':');
    !stripped.is_empty() && stripped.bytes().all(|byte| byte == b'-')
}

fn is_table_body_row(line: &str) -> bool {
    !line.trim().is_empty() && line.contains('|')
}

/// The cells of a table row. As in GFM, `\|` is a pipe in the text, also inside inline code.
fn split_table_cells(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner
        .strip_suffix('|')
        .filter(|rest| !rest.ends_with('\\'))
        .unwrap_or(inner);
    let mut cells: Vec<String> = Vec::new();
    for part in inner.split('|') {
        match cells.last_mut().filter(|cell| cell.ends_with('\\')) {
            Some(cell) => {
                cell.pop();
                cell.push('|');
                cell.push_str(part);
            }
            None => cells.push(part.to_owned()),
        }
    }
    cells
}

fn parse_table_row(line: &str) -> Vec<Vec<InlineNode>> {
    split_table_cells(line)
        .iter()
        .map(|cell| parse_inline(cell.trim()))
        .collect()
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
    let mut items = Vec::new();
    let mut cursor = idx;
    while cursor < lines.len() {
        let Some(item_text) = stripper(lines[cursor]) else {
            break;
        };
        items.push(parse_inline(item_text.trim()));
        cursor += 1;
        // Steps inside a step have numbers of their own.
        let same_level = |next: &&str| indent(next) == indent(lines[idx]);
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
    let (number, rest) = trimmed.split_at(digits);
    Some((number.parse().ok()?, rest.strip_prefix(". ")?))
}

fn parse_paragraph(lines: &[&str], idx: usize) -> (MarkdownBlock, usize) {
    let mut parts = vec![lines[idx].trim()];
    let mut cursor = idx + 1;
    while cursor < lines.len() && !is_block_boundary(lines, cursor) {
        parts.push(lines[cursor].trim());
        cursor += 1;
    }
    let joined = parts.join(" ");
    (
        MarkdownBlock::Paragraph {
            children: parse_inline(&joined),
        },
        cursor,
    )
}

fn is_block_boundary(lines: &[&str], idx: usize) -> bool {
    let line = lines[idx];
    line.trim().is_empty()
        || line.trim_start().starts_with("```")
        || try_parse_heading(line).is_some()
        || is_thematic_break(line)
        || strip_blockquote_prefix(line).is_some()
        || strip_unordered_marker(line).is_some()
        || strip_ordered_marker(line).is_some()
        || is_table_start(lines, idx)
}
