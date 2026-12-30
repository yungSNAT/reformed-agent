// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Tables in a reply.

use std::fmt::Alignment;
use std::iter::Peekable;

use super::*;

/// The rows of the table that `first` starts, each as its cells. The second one is the line under
/// the header. Without that line `first` is the only row, if it looks like one.
pub(super) fn take_table(
    first: &str,
    lines: &mut Peekable<impl Iterator<Item = String>>,
) -> Option<Vec<Vec<String>>> {
    if !first.contains('|') {
        return None;
    }
    let Some(rule) = lines.next_if(|line| is_header_rule(line)) else {
        return parse_table_cells(first).map(|cells| vec![cells]);
    };
    let columns = table_cells(&rule).len();
    let has_border = |line: &str| line.trim_start().starts_with('|');
    let cells = |line: &str| {
        let mut cells = table_cells(line);
        // In a table without borders, a short row that starts with `|` has a blank first cell.
        if !has_border(&rule) && has_border(line) && cells.len() < columns {
            cells.insert(0, String::new());
        }
        cells
    };
    let mut rows = vec![cells(first), cells(&rule)];
    // Under a rule with borders, `2.` starts the next list item. Without them it can be a cell.
    let next_item = |line: &str| {
        has_border(&rule) && parse_markdown_numbered_marker(line.trim_start()).is_some()
    };
    while let Some(row) = lines.next_if(|line| is_row(line) && !next_item(line)) {
        rows.push(cells(&row));
    }
    Some(rows)
}

/// Whether `line` is the one under the header of a table.
pub(super) fn is_header_rule(line: &str) -> bool {
    is_row(line) && is_rule(&table_cells(line), "-")
}

/// Whether `line` belongs to the table above it: it has a `|` and starts no other kind of block.
fn is_row(line: &str) -> bool {
    let line = line.trim_start();
    let blocks = ["#", ">", "- ", "* ", "+ ", "```", "~~~"];
    line.contains('|') && !blocks.iter().any(|block| line.starts_with(block))
}

/// Whether the cells stand for a line across the table, with `dashes` in 1 of them.
fn is_rule(cells: &[String], dashes: &str) -> bool {
    let text = cells.join("|");
    text.contains(dashes) && text.chars().all(|ch| "-:|".contains(ch))
}

/// Whether `text` reads as an amount or a number. A blank or a lone sign, such as `-` for nil or
/// the start of an amount that is still arriving, does too.
fn is_amount(text: &str) -> bool {
    let number = text
        .trim_start_matches(['(', '-', '−', '–', '—', '+', '$', '€', '£', '*', ' '])
        .trim_end_matches([')', '%', '*', ' '])
        .replace(|ch: char| ch.is_ascii_digit() || ch == ',', "");
    matches!(number.as_str(), "" | ".")
}

/// A cell as it is shown.
struct Cell {
    chars: Vec<(char, Style)>,
    text: String,
}

impl Cell {
    /// `alone` says that no other cell of the row has text. Such a cell is a heading or a note, so
    /// it stays whole.
    fn new(source: &str, alone: bool, style: Style, code_style: Style) -> Self {
        let mut chars = inline_markdown_chars(source, style, code_style);
        // A shortened link would show a wrong address.
        if !alone && chars.len() > 24 && !source.contains("](") && !names_address(source) {
            chars.truncate(23);
            chars.push(('…', style));
        }
        let text = chars.iter().map(|(ch, _)| ch).collect();
        Self { chars, text }
    }
}

/// The most blank cells that are added to the short rows of a table.
const MAX_ADDED_CELLS: usize = 10_000;

/// Draw the rows from `take_table`, all with the same columns.
pub(super) fn table_lines(
    rows: &[Vec<String>],
    style: Style,
    code_style: Style,
    frame_style: Style,
) -> Vec<Line<'static>> {
    let count = rows.iter().map(Vec::len).max().unwrap_or_default();
    let added: usize = rows.iter().map(|row| count - row.len()).sum();
    if added > MAX_ADDED_CELLS {
        // A runaway row of `|` would add that many cells to every other row.
        return rows
            .iter()
            .flat_map(|row| table_lines(std::slice::from_ref(row), style, code_style, frame_style))
            .collect();
    }
    // A line across the table is `None`. In the body `| - | - |` is a row of nil amounts.
    let shown: Vec<Option<Vec<Cell>>> = rows
        .iter()
        .enumerate()
        .map(|(at, row)| {
            let rule = at == 1 || is_rule(row, "---");
            let alone = row.iter().filter(|cell| !cell.is_empty()).count() < 2;
            let cell = |column: usize| {
                let source = row.get(column).map_or("", String::as_str);
                Cell::new(source, alone, style, code_style)
            };
            (!rule).then(|| (0..count).map(cell).collect())
        })
        .collect();
    let columns: Vec<(usize, Alignment)> = (0..count)
        .map(|column| {
            let cells = shown.iter().flatten();
            let cells: Vec<&str> = cells.map(|row| row[column].text.as_str()).collect();
            // A longer note or address hangs over its column, so that the other rows stay short.
            let widths = cells.iter().map(|text| text.width());
            let width = widths
                .filter(|width| *width <= TRANSCRIPT_CONTENT_WRAP_COLS)
                .max();
            let body = cells.get(1..).unwrap_or_default();
            let amounts = body.iter().all(|text| is_amount(text))
                && body.concat().contains(|ch: char| ch.is_ascii_digit());
            let mark = rows.get(1).and_then(|marks| marks.get(column));
            let mark = mark.map_or("", String::as_str);
            let alignment = match (mark.starts_with(':'), mark.ends_with(':')) {
                (true, true) => Alignment::Center,
                (false, marked) if marked || amounts => Alignment::Right,
                _ => Alignment::Left,
            };
            (width.unwrap_or_default(), alignment)
        })
        .collect();
    let rule: Vec<String> = columns
        .iter()
        .map(|(width, _)| "─".repeat(width + 2))
        .collect();
    let rule = format!("    ├{}┤", rule.join("┼"));

    shown
        .into_iter()
        .map(|row| {
            let Some(row) = row else {
                return Line::from(Span::styled(rule.clone(), frame_style));
            };
            let mut spans = vec![Span::styled("    │", frame_style)];
            for (cell, (width, alignment)) in row.into_iter().zip(&columns) {
                let gap = width.saturating_sub(cell.text.width());
                let before = match alignment {
                    Alignment::Left => 0,
                    Alignment::Center => gap / 2,
                    Alignment::Right => gap,
                };
                let after = " ".repeat(gap - before);
                spans.push(Span::styled(" ".repeat(before + 1), frame_style));
                push_inline_spans(&mut spans, cell.chars);
                spans.push(Span::styled(format!("{after} │"), frame_style));
            }
            Line::from(spans)
        })
        .collect()
}
