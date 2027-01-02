// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use ratatui::buffer::CellWidth;
use ratatui::text::StyledGrapheme;

use super::*;

/// Render the message history area.
pub(in crate::tui) fn role_visuals(
    role: hermes_core::MessageRole,
    styles: &crate::theme::ResolvedStyles,
    colors: &crate::theme::RatatuiColors,
) -> (&'static str, &'static str, Style, Style) {
    let role_bg = colors.background;
    match role {
        hermes_core::MessageRole::User => (
            "◆",
            "USER",
            styles.user_input,
            styles.user_input.remove_modifier(Modifier::BOLD),
        ),
        hermes_core::MessageRole::Assistant => (
            "●",
            "REFORMED",
            styles.assistant_label,
            styles.assistant_response,
        ),
        hermes_core::MessageRole::System => {
            ("◇", "SYSTEM", styles.system_message, styles.system_message)
        }
        hermes_core::MessageRole::Tool => (
            "◈",
            "TOOL",
            styles.tool_call.bg(styles.tool_call.bg.unwrap_or(role_bg)),
            Style::default().fg(colors.status_bar_text).bg(role_bg),
        ),
    }
}

pub(in crate::tui) fn render_inline_with_code(
    prefix: &str,
    text: &str,
    base_style: Style,
    code_style: Style,
) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    if !prefix.is_empty() {
        spans.push(Span::styled(prefix.to_string(), base_style));
    }

    let mut in_code = false;
    let mut current = String::new();
    for ch in text.chars() {
        if ch == '`' {
            if !current.is_empty() {
                spans.push(Span::styled(
                    std::mem::take(&mut current),
                    if in_code { code_style } else { base_style },
                ));
            }
            in_code = !in_code;
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        spans.push(Span::styled(
            current,
            if in_code { code_style } else { base_style },
        ));
    }
    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base_style));
    }
    Line::from(spans)
}

/// The signs that a backslash turns into plain text.
const ESCAPABLE: &str = "`*_~[]";
/// The signs that emphasis is written with.
const EMPHASIS: &str = "*_~";

/// The length of the backticks that start `text`, and of the code they open if it is closed.
fn code_span(text: &[char]) -> (usize, Option<usize>) {
    let fence = text.iter().take_while(|ch| **ch == '`').count();
    let code_len = text[fence..]
        .chunk_by(|a, b| (*a == '`') == (*b == '`'))
        .scan(0usize, |start, run| {
            let found = (*start, run[0] == '`' && run.len() == fence);
            *start += run.len();
            Some(found)
        })
        .find_map(|(start, closes)| closes.then_some(start));
    (fence, code_len)
}

/// Whether a 4-char slice starts with `www.` (ASCII case-insensitive) or contains `://` at offset 1.
fn starts_address_prefix(start: &[char]) -> bool {
    match start {
        [w1, w2, w3, '.']
            if w1.eq_ignore_ascii_case(&'w')
                && w2.eq_ignore_ascii_case(&'w')
                && w3.eq_ignore_ascii_case(&'w') =>
        {
            true
        }
        [_, ':', '/', '/'] => true,
        _ => false,
    }
}

/// The length of the unlabelled address that starts `text`, or 0. It runs to the next blank,
/// `<`, `>` or backtick.
fn address_len(text: &[char]) -> usize {
    const LONGEST_SCHEME: usize = 32;
    let scheme = text
        .iter()
        .take(LONGEST_SCHEME)
        .take_while(|ch| ch.is_ascii_alphanumeric() || "+-.".contains(**ch))
        .count();
    let starts_address = text[scheme..].starts_with(&[':', '/', '/'])
        || text.get(..4).is_some_and(starts_address_prefix);
    if !starts_address {
        return 0;
    }
    text.iter()
        .take_while(|ch| !ch.is_whitespace() && !"<>`".contains(**ch))
        .count()
}

/// Whether `text` has an address in it.
pub(super) fn names_address(text: &str) -> bool {
    text.contains("://")
        || text
            .as_bytes()
            .windows(4)
            .any(|window| window.eq_ignore_ascii_case(b"www."))
}

/// Whether `text` may require inline Markdown or Unicode normalization passes.
pub(super) fn has_inline_markdown_trigger(text: &str) -> bool {
    let bytes = text.as_bytes();
    for (idx, &byte) in bytes.iter().enumerate() {
        if byte >= 0x80 || matches!(byte, b'\\' | b'`' | b'[' | b'!' | b'*' | b'_' | b'~') {
            return true;
        }
        if byte == b':' && bytes.get(idx + 1..idx + 3) == Some(b"//") {
            return true;
        }
        if (byte == b'w' || byte == b'W')
            && bytes
                .get(idx..idx + 4)
                .is_some_and(|window| window.eq_ignore_ascii_case(b"www."))
        {
            return true;
        }
    }
    false
}

/// A character of an address as shown: a hidden one could pass for another address.
fn address_char(ch: char) -> char {
    let hidden = ch.width().is_none()
        || matches!(ch, '\u{ad}' | '\u{2800}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}'
            | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}');
    if hidden {
        char::REPLACEMENT_CHARACTER
    } else {
        ch
    }
}

/// `line` with every hidden character marked if an address is in it.
pub(super) fn mark_hidden(line: &str) -> std::borrow::Cow<'_, str> {
    if !names_address(line) {
        return line.into();
    }
    line.chars()
        .map(|ch| if ch == '\t' { ch } else { address_char(ch) })
        .collect()
}

/// Where an escaped sign, code, a link or an address starts, its length; elsewhere 0. The signs
/// in them are not emphasis.
fn whole_runs(chars: &[char]) -> Vec<usize> {
    let mut runs = vec![0; chars.len()];
    let mut in_windows_path = false;
    let mut next = 0usize;
    for at in 0..chars.len() {
        if at < next {
            continue;
        }
        let rest = &chars[at..];
        let before = at.checked_sub(1).map(|before| chars[before]);
        // A folder's name can have blanks, so a path is taken to go on to the end of the text.
        in_windows_path |= starts_windows_path(before, rest);
        let is_separator = in_windows_path
            || before.is_some_and(char::is_alphanumeric) && rest[1..].starts_with(&['_', '_']);
        runs[at] = if rest[0] == '\\'
            && !is_separator
            && rest.get(1).is_some_and(|next| ESCAPABLE.contains(*next))
        {
            2
        } else if rest[0] == '`' {
            let (fence, code_len) = code_span(rest);
            next = at + fence;
            code_len.map_or(0, |len| fence + len + fence)
        } else if let Some((.., len)) = markdown_link(before, rest) {
            len
        } else if before.is_some_and(|ch| ch.is_ascii_alphanumeric()) {
            0
        } else {
            address_len(rest)
        };
        next = next.max(at + runs[at]);
    }
    runs
}

/// Whether `text` starts with a Windows path, such as `C:\_x` or `\\server\_x`. Its backslashes
/// escape nothing.
fn starts_windows_path(before: Option<char>, text: &[char]) -> bool {
    !before.is_some_and(|ch| ch.is_alphanumeric() || ch == '\\')
        && match text {
            [drive, ':', '\\', ..] => drive.is_ascii_alphabetic(),
            ['\\', '\\', server, ..] => server.is_alphanumeric(),
            _ => false,
        }
}

/// Inline Markdown in a reply as the characters to show, each with its style.
/// A marker without its partner is plain text and stays.
pub(super) fn inline_markdown_chars(
    text: &str,
    base: Style,
    code_style: Style,
) -> Vec<(char, Style)> {
    let chars: Vec<char> = text.chars().collect();
    let whole = whole_runs(&chars);
    let looks = emphasis(&chars, &whole);
    let mut shown: Vec<(char, Style)> = Vec::with_capacity(chars.len());
    let mut next = 0usize;
    for at in 0..chars.len() {
        if at < next {
            continue;
        }
        next = at + whole[at].max(1);
        let run = &chars[at..next];
        let before = at.checked_sub(1).map(|before| chars[before]);
        let style = base.add_modifier(looks[at].unwrap_or_default());
        if whole[at] == 0 {
            shown.extend(looks[at].map(|_| (run[0], style)));
        } else if run[0] == '\\' {
            shown.push((run[1], style));
        } else if let (fence, Some(code_len)) = code_span(run) {
            let code: String = run[fence..fence + code_len].iter().collect();
            shown.extend(mark_hidden(&code).chars().map(|ch| (ch, code_style)));
        } else if let Some((label, address, _)) = markdown_link(before, run) {
            let label = inline_markdown_chars(&label, style, code_style);
            let seen = label.iter().map(|(ch, _)| *ch);
            let label_text: String = seen.filter(|ch| address_char(*ch) == *ch).collect();
            let label_text = label_text.trim();
            // A label that is itself an address could name a different place, so it goes.
            let names_it =
                !label_text.is_empty() && label_text != address && !names_address(label_text);
            let address = address.chars().map(|ch| (ch, style));
            if names_it {
                shown.extend(
                    label
                        .iter()
                        .map(|(ch, style)| (*ch, style.add_modifier(Modifier::UNDERLINED))),
                );
                shown.extend([(' ', style), ('(', style)]);
                shown.extend(address);
                shown.push((')', style));
            } else {
                shown.extend(address);
            }
        } else {
            // Emphasis around the address may end inside its run. Between `<` and `>` a backslash
            // is part of the address.
            let address = run.iter().enumerate().filter(|(offset, ch)| {
                let next = run.get(offset + 1);
                before == Some('<')
                    || **ch != '\\'
                    || !next.is_some_and(|next| ESCAPABLE.contains(*next))
            });
            shown.extend(address.filter_map(|(offset, ch)| {
                Some((address_char(*ch), base.add_modifier(looks[at + offset]?)))
            }));
        }
    }
    // Direction overrides could redraw a link's address in another order.
    shown.retain(|(ch, _)| !is_direction_override(*ch));
    shown
}

/// Whether a character changes the order in which a terminal draws the ones around it.
fn is_direction_override(ch: char) -> bool {
    matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Signs that can open emphasis: where they start, how many have no partner yet and the character
/// before them.
struct Opener {
    sign: char,
    at: usize,
    left: usize,
    before: Option<char>,
}

/// How each character looks, and `None` for a marker that does not show. As in Markdown, a marker
/// belongs to the nearest one like it before it. Names, file patterns and sums have the same
/// signs, so where the text could be one of those, the signs stay.
fn emphasis(chars: &[char], whole: &[usize]) -> Vec<Option<Modifier>> {
    const LONGEST: usize = 1_000;
    let mut looks = vec![Some(Modifier::empty()); chars.len()];
    let mut openers: Vec<Opener> = Vec::new();
    let mut address_end = 0usize;
    let mut next_start = 0usize;
    for start in 0..chars.len() {
        if start < next_start {
            continue;
        }
        if whole[start] > 0 {
            address_end = start + whole[start];
            next_start = start + closing_signs_at(&chars[start..address_end]);
            continue;
        }
        next_start = start + sign_count(&chars[start..]);
        let before = start.checked_sub(1).map(|before| chars[before]);
        let after = &chars[next_start..];
        let mut at = start;
        for run in chars[start..next_start].chunk_by(PartialEq::eq) {
            let sign = run[0];
            let mut close = at;
            let mut left = run.len();
            at += run.len();
            if left > 3 || sign == '~' && left != 2 {
                continue;
            }
            let narrow = left == 1 || sign == '_';
            let next = after.first().copied();
            let closes = closes_emphasis(before, next, narrow);
            // 3 signs can end 2 looks.
            for _ in (0..2).take_while(|_| closes) {
                let partner = openers.iter().enumerate().rev();
                let partner = partner
                    .take_while(|(_, opener)| close - opener.at < LONGEST)
                    .find(|(_, opener)| {
                        opener.sign == sign
                            && (opener.left.min(left) > 1 || opener.left & left & 1 == 1)
                    })
                    .map(|(index, _)| index);
                let Some(index) = partner else { break };
                let opener = &mut openers[index];
                let len = opener.left.min(left).min(2);
                let inside = opener.at + opener.left..close;
                if is_literal(opener, &chars[inside.clone()], after, len) {
                    openers.truncate(index);
                    break;
                }
                let look = match (sign, len) {
                    ('~', _) => Modifier::CROSSED_OUT,
                    (_, 2) => Modifier::BOLD,
                    _ => Modifier::ITALIC,
                };
                looks[inside.start - len..inside.start].fill(None);
                looks[close..close + len].fill(None);
                looks[inside]
                    .iter_mut()
                    .flatten()
                    .for_each(|had| *had |= look);
                close += len;
                left -= len;
                opener.left -= len;
                let used_up = opener.left == 0;
                openers.truncate(index + usize::from(!used_up));
            }
            if left == run.len() && at > address_end && opens_emphasis(before, next, narrow) {
                openers.push(Opener {
                    sign,
                    at: close,
                    left,
                    before,
                });
            }
        }
    }
    looks
}

fn sign_count(text: &[char]) -> usize {
    text.iter().take_while(|ch| EMPHASIS.contains(**ch)).count()
}

/// Whether signs between these 2 characters can open emphasis; `narrow` for 1 sign and for `_`.
fn opens_emphasis(before: Option<char>, next: Option<char>, narrow: bool) -> bool {
    // Not `a * b`, `count(*)` or `*, x`.
    let Some(next) = next.filter(|ch| !ch.is_whitespace() && !",;)]}|".contains(*ch)) else {
        return false;
    };
    if narrow {
        // Not `a*b`, `a/_b_`, `'*'`, `*.rs`, `*/5` or `*-*`.
        !"./:-".contains(next)
            && before.is_none_or(|ch| {
                ch.is_whitespace() || "([{".contains(ch) || !ch.is_ascii() && !ch.is_alphanumeric()
            })
    } else {
        // Not `x**2`, `f(x)**y`, `C:\**` or `src/**/x`.
        !before.is_some_and(|ch| {
            ch.is_ascii_alphanumeric()
                || ")]}\\".contains(ch)
                || ch.is_ascii_graphic()
                    && !"([{".contains(ch)
                    && next.is_ascii_punctuation()
                    && !"`[<".contains(next)
        })
    }
}

/// Whether signs between these 2 characters can close emphasis.
fn closes_emphasis(before: Option<char>, next: Option<char>, narrow: bool) -> bool {
    before.is_some_and(|ch| !ch.is_whitespace())
        && !(narrow && next.is_some_and(char::is_alphanumeric))
}

/// Whether `text`, between an opener and the `len` signs before `after`, is part of a name, a
/// file pattern or a call, so that its signs stay.
fn is_literal(opener: &Opener, text: &[char], after: &[char], len: usize) -> bool {
    let next = after.first().copied();
    // `(_x) or (y_)`
    let mut depth = 0i32;
    let leaves_brackets = opener.before == Some('(')
        && text.iter().any(|ch| {
            depth += i32::from(*ch == '(') - i32::from(*ch == ')');
            depth < 0
        });
    let is_name = if opener.sign == '_' && len == 2 {
        // `__init__`
        text.iter()
            .all(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
    } else {
        // `**kwargs or x**y`, but not `**API**s`
        len == 2
            && next.is_some_and(|ch| {
                ch.is_ascii_digit()
                    || ch.is_ascii_alphabetic() && text.iter().any(|ch| ch.is_whitespace())
            })
    };
    // `*test*.py` and `_x_@y`, but not `*Hamlet*'s`
    let word_goes_on = (len == 1 || opener.sign == '_')
        && (next.is_some_and(|ch| "/@".contains(ch))
            || after
                .iter()
                .take_while(|ch| {
                    !ch.is_whitespace()
                        && !"'`".contains(**ch)
                        && (ch.is_ascii() || ch.is_alphanumeric())
                })
                .any(|ch| ch.is_alphanumeric()));
    // `**/x/**`
    let is_pattern = opener.sign == '*'
        && (opener.before == Some('/') || text.first() == Some(&'/'))
        && (text.last() == Some(&'/') || next == Some('/'));
    leaves_brackets || is_name || word_goes_on || is_pattern
}

/// Where the signs after an address in a run of `whole_runs` start, as `**` there can end the
/// emphasis around it; otherwise the run's length. An address with the same sign in it keeps them.
fn closing_signs_at(run: &[char]) -> usize {
    if matches!(run[0], '\\' | '`' | '[' | '!') {
        return run.len();
    }
    let body = run
        .iter()
        .rposition(|ch| ch.is_ascii_alphanumeric())
        .unwrap_or(run.len());
    let (address, tail) = run.split_at(body);
    tail.iter()
        .position(|ch| EMPHASIS.contains(*ch))
        .filter(|at| {
            let signs = &tail[*at..*at + sign_count(&tail[*at..])];
            !signs.iter().any(|sign| address.contains(sign))
        })
        .map_or(run.len(), |at| body + at)
}

/// The label, address and length of the `[label](address)` or `![label](address)` that starts
/// `text`, as they are to be shown. After a word it is code, such as `map[key](x)`, unless the
/// target is a web address.
fn markdown_link(before: Option<char>, text: &[char]) -> Option<(String, String, usize)> {
    const LONGEST: usize = 2_000;
    let open = usize::from(text[0] == '!');
    if text.get(open) != Some(&'[') {
        return None;
    }
    let label_len = text[open + 1..]
        .iter()
        .take(LONGEST)
        .position(|ch| matches!(ch, '[' | ']'))?;
    let label_end = open + 1 + label_len;
    if !text[label_end..].starts_with(&[']', '(']) {
        return None;
    }
    let target = &text[label_end + 2..];
    let mut depth = 0usize;
    let mut escaped = false;
    let target_len = target.iter().take(LONGEST).position(|ch| {
        if std::mem::take(&mut escaped) {
            return false;
        }
        match ch {
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' if depth == 0 => return true,
            ')' => depth -= 1,
            _ => {}
        }
        false
    })?;
    let target: String = target[..target_len].iter().collect();
    let target = target.trim_matches([' ', '\t']);
    let (address, title) = match target.strip_prefix('<') {
        Some(target) => {
            let mut ends = target.match_indices('>').map(|(end, _)| end);
            let end = ends.find(|end| !target[..*end].ends_with('\\'))?;
            (&target[..end], &target[end + 1..])
        }
        None => target.split_once([' ', '\t']).unwrap_or((target, "")),
    };
    // Text after the address that is not a whole title could be part of it, so nothing is dropped.
    let title = title.trim_start_matches([' ', '\t']);
    let is_title = title.is_empty()
        || ['"', '\''].iter().any(|quote| {
            let inner = title.strip_prefix(*quote);
            let inner = inner.and_then(|title| title.strip_suffix(*quote));
            inner.is_some_and(|title| !title.contains(*quote))
        });
    let regex = address.strip_prefix('\\').unwrap_or_default();
    let is_code = !names_address(address)
        && (before.is_some_and(|ch| ch.is_ascii_alphanumeric() || "_)]".contains(ch))
            || address.starts_with('?')
            || regex.starts_with(|ch: char| ch.is_ascii_alphanumeric()));
    if address.is_empty() || is_code || !is_title {
        return None;
    }
    // A backslash is part of a Windows path, but only escapes a sign in a web address.
    let escapes = address.contains("://");
    let mut rest = address.chars().peekable();
    let mut address = String::new();
    while let Some(ch) = rest.next() {
        let next = rest.next_if(|next| escapes && ch == '\\' && next.is_ascii_punctuation());
        address.push(address_char(next.unwrap_or(ch)));
    }
    let label = text[open + 1..label_end].iter().collect();
    Some((label, address, label_end + 2 + target_len + 1))
}

/// Add characters as spans, 1 for each run of a style.
pub(super) fn push_inline_spans(
    spans: &mut Vec<Span<'static>>,
    chars: impl IntoIterator<Item = (char, Style)>,
) {
    let start = spans.len();
    for (ch, style) in chars {
        match spans[start..].last_mut() {
            Some(span) if span.style == style => span.content.to_mut().push(ch),
            _ => spans.push(Span::styled(ch.to_string(), style)),
        }
    }
}

/// Exact column width for lines composed of printable ASCII (optionally preceded by a
/// fixed 6-column TUI line marker), or `None` when full grapheme width measurement is required.
fn fast_printable_ascii_width(line: &Line<'_>) -> Option<usize> {
    let mut total = 0usize;
    for (idx, span) in line.spans.iter().enumerate() {
        let text = span.content.as_ref();
        if text.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
            total += text.len();
        } else if idx == 0 && matches!(text, "    │ " | "    • " | "    ▎ ") {
            total += 6;
        } else {
            return None;
        }
    }
    Some(total)
}

fn cells_width(cells: &[StyledGrapheme<'_>]) -> usize {
    cells
        .iter()
        .map(|cell| usize::from(cell.symbol.cell_width()))
        .sum()
}

fn grapheme_row_to_line(row: &[StyledGrapheme<'_>]) -> Line<'static> {
    let runs = row.chunk_by(|a, b| a.style == b.style);
    let spans = runs.map(|run| {
        let text: String = run.iter().map(|cell| cell.symbol).collect();
        Span::styled(text, run[0].style)
    });
    Line::from_iter(spans)
}

/// Splits `line` into rows of `width` columns between words, or inside a word that is longer than
/// a row. The text starts after the first of several spans and the blanks there, and the other rows
/// are indented by as much, but by no more than half of a row.
pub(super) fn wrap_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    if fast_printable_ascii_width(&line).is_some_and(|cols| cols <= width) {
        return vec![line];
    }
    // As ratatui does: the width of a whole text can differ, such as in Arabic.
    let cells: Vec<_> = line.styled_graphemes(Style::default()).collect();
    if cells_width(&cells) <= width {
        return vec![line];
    }
    let marker = match line.spans.as_slice() {
        [marker, _, ..] => marker.styled_graphemes(Style::default()).count(),
        _ => 0,
    };
    let blanks = cells[marker..]
        .iter()
        .take_while(|c| c.is_whitespace())
        .count();
    let (margin, text) = cells.split_at(marker + blanks);
    let indent = cells_width(margin).min(width / 2);
    let blank = StyledGrapheme::new(" ", cells[0].style);
    let (mut rows, mut row, mut used) = (Vec::new(), margin.to_vec(), cells_width(margin));
    let mut gap: &[StyledGrapheme<'_>] = &[];
    for word in text.chunk_by(|a, b| a.is_whitespace() == b.is_whitespace()) {
        if word[0].is_whitespace() {
            gap = word;
            continue;
        }
        let fits = used + cells_width(gap) + cells_width(word) <= width;
        if fits {
            row.extend_from_slice(gap);
            used += cells_width(gap);
        }
        for (at, cell) in word.iter().enumerate() {
            let cell_columns = usize::from(cell.symbol.cell_width());
            if (!fits && at == 0 || used + cell_columns > width) && used > indent {
                rows.push(std::mem::replace(&mut row, vec![blank.clone(); indent]));
                used = indent;
            }
            row.push(cell.clone());
            used += cell_columns;
        }
    }
    rows.push(row);
    rows.iter().map(|r| grapheme_row_to_line(r)).collect()
}

pub(in crate::tui) fn parse_markdown_numbered_marker(line: &str) -> Option<(&str, &str)> {
    let digits = line
        .char_indices()
        .take_while(|(_, ch)| ch.is_ascii_digit())
        .last()
        .map(|(idx, ch)| idx + ch.len_utf8())
        .unwrap_or(0);
    if digits == 0 {
        return None;
    }
    let rest = &line[digits..];
    if let Some(tail) = rest.strip_prefix(". ") {
        return Some((&line[..digits + 1], tail));
    }
    if let Some(tail) = rest.strip_prefix(") ") {
        return Some((&line[..digits + 1], tail));
    }
    None
}

fn ascii_lower_lang_bytes<'a>(lang: &str, buf: &'a mut [u8; 16]) -> Option<&'a [u8]> {
    let trimmed = lang.trim().as_bytes();
    if trimmed.len() > buf.len() {
        return None;
    }
    for (dst, &src) in buf.iter_mut().zip(trimmed) {
        *dst = src.to_ascii_lowercase();
    }
    Some(&buf[..trimmed.len()])
}

const RUST_KEYWORDS: &[&str] = &[
    "fn", "let", "mut", "pub", "impl", "struct", "enum", "match", "if", "else", "for", "while",
    "loop", "return", "async", "await", "use", "mod", "trait", "where",
];
const PYTHON_KEYWORDS: &[&str] = &[
    "def", "class", "if", "elif", "else", "for", "while", "return", "import", "from", "with", "as",
    "try", "except", "finally", "lambda", "yield", "async", "await",
];
const JS_TS_KEYWORDS: &[&str] = &[
    "function", "const", "let", "var", "if", "else", "for", "while", "return", "class", "import",
    "export", "await", "async", "switch", "case", "break", "new",
];
const SHELL_KEYWORDS: &[&str] = &[
    "if", "then", "else", "fi", "for", "do", "done", "case", "esac", "function", "echo", "export",
];
const GO_KEYWORDS: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "map",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "type",
    "var",
    "nil",
    "true",
    "false",
];
const SQL_KEYWORDS: &[&str] = &[
    "select", "from", "where", "and", "or", "not", "in", "is", "null", "as", "by", "group",
    "order", "limit", "offset", "insert", "into", "values", "update", "set", "delete", "create",
    "table", "drop", "alter", "add", "column", "primary", "key", "foreign", "join", "left",
    "right", "inner", "outer", "on",
];
const YAML_KEYWORDS: &[&str] = &["true", "false", "null", "yes", "no", "on", "off"];

pub(in crate::tui) fn keyword_set_for_lang(lang: &str) -> &'static [&'static str] {
    let mut buf = [0u8; 16];
    let Some(key) = ascii_lower_lang_bytes(lang, &mut buf) else {
        return &[];
    };
    match key {
        b"rust" | b"rs" => RUST_KEYWORDS,
        b"python" | b"py" => PYTHON_KEYWORDS,
        b"javascript" | b"js" | b"jsx" | b"typescript" | b"ts" | b"tsx" => JS_TS_KEYWORDS,
        b"bash" | b"sh" | b"shell" | b"zsh" => SHELL_KEYWORDS,
        b"go" => GO_KEYWORDS,
        b"sql" => SQL_KEYWORDS,
        b"yaml" | b"yml" => YAML_KEYWORDS,
        _ => &[],
    }
}

/// What starts a line that is only a comment.
fn comment_marker_for_lang(lang: &str) -> Option<&'static str> {
    let mut buf = [0u8; 16];
    let key = ascii_lower_lang_bytes(lang, &mut buf)?;
    match key {
        b"rust" | b"rs" | b"javascript" | b"js" | b"jsx" | b"typescript" | b"ts" | b"tsx"
        | b"go" => Some("//"),
        b"python" | b"py" | b"bash" | b"sh" | b"shell" | b"zsh" | b"yaml" | b"yml" => Some("#"),
        b"sql" => Some("--"),
        _ => None,
    }
}

const PRINTABLE_ASCII: &str = " !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~";
const ASCII_SPACES: &str = "                                ";

struct CodeHighlightStyles {
    default: Style,
    keyword: Style,
    string: Style,
    number: Style,
    punctuation: Style,
}

impl CodeHighlightStyles {
    fn new(colors: &crate::theme::RatatuiColors) -> Self {
        Self {
            default: Style::default()
                .fg(colors.status_bar_text)
                .bg(colors.background),
            keyword: Style::default()
                .fg(colors.accent)
                .bg(colors.background)
                .add_modifier(Modifier::BOLD),
            string: Style::default()
                .fg(colors.status_bar_warn)
                .bg(colors.background),
            number: Style::default()
                .fg(colors.status_bar_good)
                .bg(colors.background),
            punctuation: Style::default()
                .fg(colors.status_bar_dim)
                .bg(colors.background),
        }
    }
}

fn ascii_byte_span(byte: u8, style: Style) -> Span<'static> {
    if (0x20..=0x7e).contains(&byte) {
        let idx = usize::from(byte - 0x20);
        Span::styled(&PRINTABLE_ASCII[idx..idx + 1], style)
    } else {
        Span::styled(char::from(byte).to_string(), style)
    }
}

fn ascii_space_span(run_len: usize, slice: &str, style: Style) -> Span<'static> {
    if run_len <= ASCII_SPACES.len() {
        Span::styled(&ASCII_SPACES[..run_len], style)
    } else {
        Span::styled(slice.to_string(), style)
    }
}

fn is_code_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn scan_quoted_end(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut idx = start + 1;
    while idx < bytes.len() {
        let byte = bytes[idx];
        idx += 1;
        if byte == quote {
            break;
        }
    }
    idx
}

fn code_token_span(
    tok: &str,
    keywords: &[&'static str],
    styles: &CodeHighlightStyles,
) -> Span<'static> {
    if let Some(&kw) = keywords.iter().find(|kw| kw.eq_ignore_ascii_case(tok)) {
        return if tok == kw {
            Span::styled(kw, styles.keyword)
        } else {
            Span::styled(tok.to_string(), styles.keyword)
        };
    }
    let style = if tok.bytes().all(|byte| byte.is_ascii_digit()) {
        styles.number
    } else {
        styles.default
    };
    if tok.len() == 1 {
        ascii_byte_span(tok.as_bytes()[0], style)
    } else {
        Span::styled(tok.to_string(), style)
    }
}

fn push_non_ascii_code_char(
    spans: &mut Vec<Span<'static>>,
    rest: &str,
    styles: &CodeHighlightStyles,
) -> usize {
    let ch = rest.chars().next().expect("non-empty UTF-8 slice");
    let len = ch.len_utf8();
    let style = if ch.is_whitespace() {
        styles.default
    } else {
        styles.punctuation
    };
    spans.push(Span::styled(rest[..len].to_string(), style));
    len
}

fn advance_code_token(
    spans: &mut Vec<Span<'static>>,
    line: &str,
    idx: usize,
    keywords: &[&'static str],
    styles: &CodeHighlightStyles,
) -> usize {
    let bytes = line.as_bytes();
    let byte = bytes[idx];
    if byte == b'"' || byte == b'\'' {
        let end = scan_quoted_end(bytes, idx, byte);
        spans.push(Span::styled(line[idx..end].to_string(), styles.string));
        return end;
    }
    if is_code_ident_byte(byte) {
        let mut end = idx + 1;
        while end < bytes.len() && is_code_ident_byte(bytes[end]) {
            end += 1;
        }
        spans.push(code_token_span(&line[idx..end], keywords, styles));
        return end;
    }
    if byte == b' ' {
        let mut end = idx + 1;
        while end < bytes.len() && bytes[end] == b' ' {
            end += 1;
        }
        spans.push(ascii_space_span(end - idx, &line[idx..end], styles.default));
        return end;
    }
    if byte < 0x80 {
        let style = if byte.is_ascii_whitespace() {
            styles.default
        } else {
            styles.punctuation
        };
        spans.push(ascii_byte_span(byte, style));
        return idx + 1;
    }
    idx + push_non_ascii_code_char(spans, &line[idx..], styles)
}

pub(super) fn render_highlighted_code_line(
    line: &str,
    lang: &str,
    colors: &crate::theme::RatatuiColors,
) -> Line<'static> {
    let styles = CodeHighlightStyles::new(colors);
    let mut spans: Vec<Span<'static>> = Vec::with_capacity(((line.len() / 2) + 2).min(64));
    spans.push(Span::styled("    │ ", styles.punctuation));
    if comment_marker_for_lang(lang).is_some_and(|marker| line.trim_start().starts_with(marker)) {
        spans.push(Span::styled(
            line.to_string(),
            styles.punctuation.add_modifier(Modifier::ITALIC),
        ));
        return Line::from(spans);
    }
    let keywords = keyword_set_for_lang(lang);
    let mut idx = 0usize;
    while idx < line.len() {
        idx = advance_code_token(&mut spans, line, idx, keywords, &styles);
    }
    Line::from(spans)
}

/// The cells of a line that looks like a table row by itself, as at least 2 have text.
pub(in crate::tui) fn parse_table_cells(line: &str) -> Option<Vec<String>> {
    let cells = table_cells(line);
    let filled = cells.iter().filter(|cell| !cell.is_empty()).count();
    (filled >= 2).then_some(cells)
}

/// The cells of a table row, with the blank ones.
pub(super) fn table_cells(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let bordered = trimmed.starts_with('|');
    let mut word = String::new();
    let mut in_address = false;
    let mut cells: Vec<String> = trimmed
        .split(|ch: char| {
            // `\|` is a sign in a cell. So is a `|` in an address, unless the row has borders.
            let splits = ch == '|' && !word.ends_with('\\') && (bordered || !in_address);
            if splits || ch.is_whitespace() {
                word.clear();
                in_address = false;
            } else {
                word.push(ch);
                let end = word.as_bytes().last_chunk::<4>();
                in_address |= word.ends_with("://")
                    || end.is_some_and(|end| end.eq_ignore_ascii_case(b"www."));
            }
            splits
        })
        .map(|cell| cell.trim().replace("\\|", "|"))
        .collect();
    // Outside the borders there is no cell.
    if bordered {
        cells.remove(0);
    }
    if cells.last().is_some_and(String::is_empty) {
        cells.pop();
    }
    cells
}

#[derive(Clone, Copy)]
struct FastHasher {
    state: u64,
}

impl FastHasher {
    const SEED: u64 = 0x9e37_79b9_7f4a_7c15;
    const MULTIPLIER: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn new() -> Self {
        Self { state: Self::SEED }
    }

    #[inline]
    fn mix_u64(&mut self, word: u64) {
        self.state = (self.state.rotate_left(5) ^ word).wrapping_mul(Self::MULTIPLIER);
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        self.mix_u64(bytes.len() as u64);
        let (chunks, rem) = bytes.as_chunks::<8>();
        for &chunk in chunks {
            self.mix_u64(u64::from_le_bytes(chunk));
        }
        if !rem.is_empty() {
            let mut tail = [0u8; 8];
            tail[..rem.len()].copy_from_slice(rem);
            self.mix_u64(u64::from_le_bytes(tail));
        }
    }

    #[inline]
    fn write_opt_str(&mut self, value: Option<&str>) {
        match value {
            Some(text) => {
                self.mix_u64(1);
                self.write_bytes(text.as_bytes());
            }
            None => self.mix_u64(0),
        }
    }

    #[inline]
    fn finish(self) -> u64 {
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

fn hash_expanded_tool_cards(hasher: &mut FastHasher, expanded: &HashSet<String>) {
    hasher.mix_u64(expanded.len() as u64);
    if expanded.is_empty() {
        return;
    }
    if expanded.len() == 1 {
        if let Some(key) = expanded.iter().next() {
            hasher.write_bytes(key.as_bytes());
        }
        return;
    }
    let mut keys: Vec<&str> = expanded.iter().map(String::as_str).collect();
    keys.sort_unstable();
    for key in keys {
        hasher.write_bytes(key.as_bytes());
    }
}

pub(in crate::tui) fn message_fingerprint(msg: &hermes_core::Message) -> u64 {
    let mut hasher = FastHasher::new();
    let role_tag = match msg.role {
        hermes_core::MessageRole::System => 1,
        hermes_core::MessageRole::User => 2,
        hermes_core::MessageRole::Assistant => 3,
        hermes_core::MessageRole::Tool => 4,
    };
    hasher.mix_u64(role_tag);
    hasher.write_opt_str(msg.content.as_deref());
    hasher.write_opt_str(msg.tool_call_id.as_deref());
    hasher.write_opt_str(msg.reasoning_content.as_deref());
    match msg.tool_calls.as_ref() {
        Some(calls) => {
            hasher.mix_u64(1);
            hasher.mix_u64(calls.len() as u64);
            for tc in calls {
                hasher.write_bytes(tc.id.as_bytes());
                hasher.write_bytes(tc.function.name.as_bytes());
                hasher.write_bytes(tc.function.arguments.as_bytes());
            }
        }
        None => hasher.mix_u64(0),
    }
    hasher.finish()
}

pub(super) fn history_style_fingerprint(state: &TuiState, width: u16) -> u64 {
    let mut hasher = FastHasher::new();
    hasher.mix_u64(u64::from(width));
    hasher.mix_u64(u64::from(state.show_timestamps));
    let density_tag = match state.view_density {
        ViewDensity::Compact => 1,
        ViewDensity::Detailed => 2,
    };
    hasher.mix_u64(density_tag);
    hash_expanded_tool_cards(&mut hasher, &state.expanded_tool_cards);
    hasher.finish()
}

pub(super) fn history_fingerprint_for_app(app: &App, history_style_fp: u64) -> (u64, usize) {
    let mut hasher = FastHasher::new();
    hasher.mix_u64(history_style_fp);
    let mut count = 0usize;
    app.for_each_transcript_message(|msg| {
        hasher.mix_u64(message_fingerprint(msg));
        count += 1;
    });
    hasher.mix_u64(count as u64);
    (hasher.finish(), count)
}

impl std::hash::Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        FastHasher::finish(*self)
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.write_bytes(bytes);
    }
}

pub(super) fn stream_buffer_fingerprint(stream_buffer: &str) -> u64 {
    let mut hasher = FastHasher::new();
    hasher.write_bytes(stream_buffer.as_bytes());
    hasher.finish()
}

pub(super) fn stream_render_style_fingerprint(
    styles: &crate::theme::ResolvedStyles,
    colors: &crate::theme::RatatuiColors,
    width: u16,
    has_history_lines: bool,
    strict_gate: bool,
) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = FastHasher::new();
    hasher.mix_u64(u64::from(width));
    hasher.mix_u64(u64::from(has_history_lines));
    hasher.mix_u64(u64::from(strict_gate));
    styles.assistant_label.hash(&mut hasher);
    styles.assistant_response.hash(&mut hasher);
    colors.background.hash(&mut hasher);
    colors.foreground.hash(&mut hasher);
    colors.accent.hash(&mut hasher);
    colors.status_bar_text.hash(&mut hasher);
    colors.status_bar_strong.hash(&mut hasher);
    colors.status_bar_dim.hash(&mut hasher);
    colors.status_bar_good.hash(&mut hasher);
    colors.status_bar_warn.hash(&mut hasher);
    Hasher::finish(&hasher)
}

#[cfg(test)]
pub(in crate::tui) fn transcript_fingerprint(
    messages: &[hermes_core::Message],
    state: &TuiState,
    width: u16,
) -> u64 {
    let mut hasher = FastHasher::new();
    hasher.mix_u64(history_style_fingerprint(state, width));
    hasher.mix_u64(stream_buffer_fingerprint(&state.stream_buffer));
    for msg in messages {
        hasher.mix_u64(message_fingerprint(msg));
    }
    hasher.mix_u64(messages.len() as u64);
    hasher.finish()
}

#[cfg(test)]
pub(in crate::tui) fn count_renderable_messages(messages: &[hermes_core::Message]) -> usize {
    messages
        .iter()
        .filter(|msg| !matches!(msg.role, hermes_core::MessageRole::System))
        .count()
}

const SCAFFOLD_EXACT_PREFIXES: &[&str] = &[
    "->functions.",
    "<tool_use",
    "</tool_use",
    "<assistant(",
    "</assistant(",
];
const SCAFFOLD_LT_NEEDLES: &[&[u8]] = &[
    b"<tool_use>",
    b"</tool_use>",
    b"<tool_call",
    b"</tool_call",
    b"<arguments>",
    b"</arguments>",
    b"<name>",
    b"</name>",
    b"<argument name=",
    b"</argument>",
];
const SCAFFOLD_AMP_NEEDLES: &[&[u8]] = &[
    b"&lt;tool_use",
    b"&lt;/tool_use",
    b"&lt;tool_call",
    b"&lt;/tool_call",
];
const SCAFFOLD_ESC_NEEDLES: &[&[u8]] = &[
    b"\\u003ctool_use",
    b"\\u003c/tool_use",
    b"\\u003ctool_call",
    b"\\u003c/tool_call",
];
const SCAFFOLD_TO_NEEDLES: &[&[u8]] = &[b"to=functions.", b"to=tools.", b"to=memory."];
const SCAFFOLD_INVOKE_NEEDLES: &[&[u8]] = &[b"invoke_result", b"invokn_result"];

#[inline]
fn any_ascii_ci_prefix(slice: &[u8], needles: &[&[u8]]) -> bool {
    needles.iter().any(|needle| {
        slice
            .get(..needle.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(needle))
    })
}

pub(in crate::tui) fn looks_like_internal_scaffold_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    if SCAFFOLD_EXACT_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return true;
    }
    let bytes = trimmed.as_bytes();
    for (idx, &byte) in bytes.iter().enumerate() {
        let matched = match byte {
            b'<' => any_ascii_ci_prefix(&bytes[idx..], SCAFFOLD_LT_NEEDLES),
            b'&' => any_ascii_ci_prefix(&bytes[idx..], SCAFFOLD_AMP_NEEDLES),
            b'\\' => any_ascii_ci_prefix(&bytes[idx..], SCAFFOLD_ESC_NEEDLES),
            b'=' => idx >= 2 && any_ascii_ci_prefix(&bytes[idx - 2..], SCAFFOLD_TO_NEEDLES),
            b'_' => idx >= 6 && any_ascii_ci_prefix(&bytes[idx - 6..], SCAFFOLD_INVOKE_NEEDLES),
            _ => false,
        };
        if matched {
            return true;
        }
    }
    false
}

pub(in crate::tui) fn strict_default_language_output_enabled() -> bool {
    match std::env::var("HERMES_TUI_STRICT_DEFAULT_LANGUAGE") {
        Ok(raw) => !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        Err(_) => false,
    }
}

pub(in crate::tui) fn sanitize_line_to_default_language_ascii(
    line: &str,
    compact_ws: bool,
) -> Option<String> {
    let leading_len = line.len().saturating_sub(line.trim_start().len());
    let leading = &line[..leading_len];
    let mut body = String::new();
    let mut prev_space = false;
    for ch in line[leading_len..].chars() {
        if ch.is_ascii_graphic() {
            body.push(ch);
            prev_space = false;
            continue;
        }

        if ch.is_ascii_whitespace() {
            if compact_ws {
                if !prev_space {
                    body.push(' ');
                    prev_space = true;
                }
            } else {
                body.push(' ');
                prev_space = true;
            }
            continue;
        }

        if !prev_space {
            body.push(' ');
            prev_space = true;
        }
    }
    let body = if compact_ws {
        body.trim().to_string()
    } else {
        body.trim_end().to_string()
    };
    if body.trim().is_empty() {
        return None;
    }
    let ascii_letters = body.chars().filter(|c| c.is_ascii_alphabetic()).count();
    let ascii_graphics = body.chars().filter(|c| c.is_ascii_graphic()).count();
    if ascii_graphics > 0 && ascii_letters == 0 {
        let symbolic_ratio = body.chars().filter(|c| !c.is_ascii_alphanumeric()).count() as f64
            / ascii_graphics as f64;
        if symbolic_ratio > 0.85 {
            return None;
        }
    }
    let lower = body.to_ascii_lowercase();
    if lower.contains("<tool_call")
        || lower.contains("</tool_call")
        || lower.contains("<tool_use>")
        || lower.contains("</tool_use>")
    {
        return None;
    }
    Some(format!("{leading}{body}"))
}
