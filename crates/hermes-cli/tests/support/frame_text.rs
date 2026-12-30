// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use unicode_width::UnicodeWidthChar;

/// Whether `output` draws `expected`. A frame moves the cursor over cells that already show the
/// right character, so up to a quarter of the text can be such cells.
pub fn draws(output: &[u8], expected: &[u8]) -> bool {
    if output
        .windows(expected.len())
        .any(|window| window == expected)
    {
        return true;
    }
    let expected: Vec<char> = String::from_utf8_lossy(expected).chars().collect();
    drawn_cells(&String::from_utf8_lossy(output))
        .windows(expected.len())
        .any(|cells| {
            let skipped = cells.iter().filter(|cell| cell.is_none()).count();
            let mut pairs = cells.iter().zip(&expected);
            cells[0].is_some()
                && skipped <= expected.len() / 4
                && pairs.all(|(cell, ch)| cell.is_none_or(|cell| cell == *ch))
        })
}

/// The characters of `output` in the order they are drawn, with `None` for each cell that the
/// cursor moves over and a line feed for any other move.
fn drawn_cells(output: &str) -> Vec<Option<char>> {
    let mut cells = Vec::new();
    let (mut row, mut column) = (0, 0);
    for part in output.split_inclusive(|ch: char| ('@'..='~').contains(&ch) && ch != '[') {
        let (text, code) = part.split_at(part.find('\u{1b}').unwrap_or(part.len()));
        for ch in text.chars() {
            cells.push(Some(ch));
            column += ch.width().unwrap_or(0);
        }
        if let Some((to_row, to_column)) = position(code) {
            let gap = to_column.checked_sub(column).filter(|_| to_row == row);
            match gap {
                Some(gap) => cells.extend(std::iter::repeat_n(None, gap)),
                None => cells.push(Some('\n')),
            }
            (row, column) = (to_row, to_column);
        }
    }
    cells
}

/// The row and column that a cursor move such as `ESC [12;6H` goes to.
fn position(code: &str) -> Option<(usize, usize)> {
    let (row, column) = code
        .strip_prefix("\u{1b}[")?
        .strip_suffix('H')?
        .split_once(';')?;
    Some((row.parse().ok()?, column.parse().ok()?))
}
