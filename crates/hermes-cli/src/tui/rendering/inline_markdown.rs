// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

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
        || text
            .get(..4)
            .is_some_and(|start| names_address(&start.iter().collect::<String>()));
    if !starts_address {
        return 0;
    }
    text.iter()
        .take_while(|ch| !ch.is_whitespace() && !"<>`".contains(**ch))
        .count()
}

/// Whether `text` has an address in it.
pub(super) fn names_address(text: &str) -> bool {
    text.contains("://") || text.to_ascii_lowercase().contains("www.")
}

/// A character of an address as shown: a hidden one could pass for another address.
fn address_char(ch: char) -> char {
    let hidden = ch.width().is_none()
        || matches!(ch, '\u{ad}' | '\u{2800}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}'
            | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e0fff}');
    if hidden {
        char::REPLACEMENT_CHARACTER
    } else {
        ch
    }
}

/// Where an escaped sign, code, a link or an address starts, its length; elsewhere 0. The signs
/// in them are not emphasis.
fn whole_runs(chars: &[char]) -> Vec<usize> {
    let mut runs = vec![0; chars.len()];
    let mut in_windows_path = false;
    let mut at = 0usize;
    while at < chars.len() {
        let rest = &chars[at..];
        let before = at.checked_sub(1).map(|before| chars[before]);
        in_windows_path =
            !rest[0].is_whitespace() && (in_windows_path || starts_windows_path(before, rest));
        runs[at] = if rest[0] == '\\'
            && !in_windows_path
            && rest.get(1).is_some_and(|next| ESCAPABLE.contains(*next))
        {
            2
        } else if rest[0] == '`' {
            let (fence, code_len) = code_span(rest);
            let Some(code_len) = code_len else {
                at += fence;
                continue;
            };
            fence + code_len + fence
        } else if let Some((.., len)) = markdown_link(before, rest) {
            len
        } else if before.is_some_and(|ch| ch.is_ascii_alphanumeric()) {
            0
        } else {
            address_len(rest)
        };
        at += runs[at].max(1);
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
    let mut shown: Vec<(char, Style)> = Vec::with_capacity(chars.len());
    // Open emphasis: where its end marker starts, the marker's length and the style around it.
    let mut open: Vec<(usize, usize, Style)> = Vec::new();
    let mut style = base;
    let mut at = 0usize;
    while at < chars.len() {
        if let Some((_, len, outer)) = open.pop_if(|(end, ..)| *end == at) {
            style = outer;
            at += len;
            continue;
        }
        let limit = open.last().map_or(chars.len(), |(end, ..)| *end);
        let rest = &chars[at..limit];
        let before = at.checked_sub(1).map(|before| chars[before]);
        if let (['\\', sign, ..], 2) = (rest, whole[at]) {
            shown.push((*sign, style));
            at += 2;
            continue;
        }
        if rest[0] == '`' {
            let (fence, code_len) = code_span(rest);
            match code_len {
                Some(len) => {
                    let code = &rest[fence..fence + len];
                    let has_address = names_address(&code.iter().collect::<String>());
                    shown.extend(code.iter().map(|ch| {
                        let ch = if has_address { address_char(*ch) } else { *ch };
                        (ch, code_style)
                    }));
                    at += fence + len + fence;
                }
                None => {
                    shown.extend(std::iter::repeat_n(('`', style), fence));
                    at += fence;
                }
            }
            continue;
        }
        if let Some((label, address, len)) = markdown_link(before, rest) {
            let label = inline_markdown_chars(&label, style, code_style);
            let label_text: String = label.iter().map(|(ch, _)| ch).collect();
            let label_text = label_text.trim();
            // A label that is itself an address could name a different place, so it goes.
            let names_it = !label_text.is_empty()
                && label_text != address
                && !label_text.contains("://")
                && !label_text.to_ascii_lowercase().starts_with("www.");
            if names_it {
                shown.extend(
                    label
                        .iter()
                        .map(|(ch, style)| (*ch, style.add_modifier(Modifier::UNDERLINED))),
                );
                shown.extend([(' ', style), ('(', style)]);
            }
            shown.extend(address.chars().map(|ch| (ch, style)));
            if names_it {
                shown.push((')', style));
            }
            at += len;
            continue;
        }
        if whole[at] > 0 {
            // Emphasis around the address may end inside its run.
            let len = whole[at].min(rest.len());
            let address = rest[..len].iter().enumerate().filter(|(at, ch)| {
                let next = rest[..len].get(at + 1);
                !(**ch == '\\' && next.is_some_and(|next| ESCAPABLE.contains(*next)))
            });
            shown.extend(address.map(|(_, ch)| (address_char(*ch), style)));
            at += len;
            continue;
        }
        let emphasis = [
            ("***", Modifier::BOLD.union(Modifier::ITALIC)),
            ("**", Modifier::BOLD),
            ("__", Modifier::BOLD),
            ("~~", Modifier::CROSSED_OUT),
            ("*", Modifier::ITALIC),
            ("_", Modifier::ITALIC),
        ]
        .into_iter()
        .find_map(|(marker, look)| {
            Some((
                emphasis_end(before, rest, &whole[at..], marker)?,
                marker.len(),
                look,
            ))
        });
        if let Some((end, len, look)) = emphasis {
            open.push((at + end, len, style));
            style = style.add_modifier(look);
            at += len;
            continue;
        }
        // The rest of a marker that opens nothing does not open anything either.
        let same = if "*_~".contains(rest[0]) {
            rest.iter().take_while(|ch| **ch == rest[0]).count()
        } else {
            1
        };
        shown.extend(std::iter::repeat_n((rest[0], style), same));
        at += same;
    }
    // Direction overrides could redraw a link's address in another order.
    shown.retain(|(ch, _)| !is_direction_override(*ch));
    shown
}

/// Whether a character changes the order in which a terminal draws the ones around it.
fn is_direction_override(ch: char) -> bool {
    matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Whether emphasis can open with `marker` between these 2 characters. Names, file patterns and
/// sums have the same signs.
fn opens_emphasis(before: Option<char>, marker: &str, first: char) -> bool {
    let single = marker.len() == 1;
    // `a*b`, `f(x)*y` and `C:\*`, and for `_` also `a/__init__.py`, `x@_y_` and any alphabet.
    let joined = before.is_some_and(|ch| {
        ch.is_ascii_alphanumeric()
            || ")]}\\".contains(ch)
            || marker.starts_with('_') && (ch.is_alphanumeric() || "/@.-=".contains(ch))
    });
    // `*.rs`, `*/5`, `*:80`, `*-*-*` and `count(*)`.
    let pattern = single && "./:-".contains(first) || ",;)]}|".contains(first);
    // `src/**/x`, `a.*, b.*` and `'*'`, but not `("**'x'**")`.
    let enclosed = before.is_some_and(|ch| ch.is_ascii_graphic() && !"([{*_~".contains(ch))
        && first.is_ascii_punctuation()
        && !"*_~`[<".contains(first);
    !(first.is_whitespace() || single && marker.starts_with(first) || joined || pattern || enclosed)
}

/// Where the marker that closes the emphasis opened at the start of `text` begins. `whole` has
/// the `whole_runs` from there on.
fn emphasis_end(
    before: Option<char>,
    text: &[char],
    whole: &[usize],
    marker: &str,
) -> Option<usize> {
    const LONGEST: usize = 1_000;
    let sign = marker.chars().next()?;
    let len = marker.len();
    let first = *text.get(len)?;
    if text[..len].iter().any(|ch| *ch != sign) || !opens_emphasis(before, marker, first) {
        return None;
    }
    let in_word = |ch: &char| ch.is_ascii_alphanumeric() || sign == '_' && ch.is_alphanumeric();
    let mut at = len;
    while at + len <= text.len().min(LONGEST) {
        if whole[at] > 0 {
            at += marker_free_len(&text[at..text.len().min(at + whole[at])], marker);
            continue;
        }
        let last = text[at - 1];
        let after = &text[at + len..];
        let closes = at > len
            && text[at..at + len].iter().all(|ch| *ch == sign)
            && !last.is_whitespace()
            && !(len == 1 && last == sign)
            && after.first().is_none_or(|ch| *ch != sign && !in_word(ch));
        if closes {
            let is_name = if sign == '_' {
                // `__init__`, `__init__.py` and `_x_@y` are names.
                let mut inside = text[len..at].iter();
                len == 2 && inside.all(|ch| matches!(ch, 'a'..='z' | '0'..='9' | '_'))
                    || after.first().is_some_and(|ch| "/@".contains(*ch))
                    || after
                        .iter()
                        .take(LONGEST)
                        .take_while(|ch| !ch.is_whitespace())
                        .any(in_word)
            } else {
                // `**/x/**` and `/*x*/` are patterns.
                sign == '*'
                    && (before == Some('/') || first == '/')
                    && (last == '/' || after.first() == Some(&'/'))
            };
            return (!is_name).then_some(at);
        }
        at += 1;
    }
    None
}

/// How much of a run of `whole_runs` cannot hold the end of emphasis. `**` after an address ends
/// the emphasis around it, unless the address has the same marker in it.
fn marker_free_len(run: &[char], marker: &str) -> usize {
    if matches!(run[0], '\\' | '`' | '[' | '!') {
        return run.len();
    }
    let body = run
        .iter()
        .rposition(|ch| ch.is_ascii_alphanumeric())
        .map_or(run.len(), |last| last + 1);
    if run[..body].iter().collect::<String>().contains(marker) {
        run.len()
    } else {
        body
    }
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
    let target = target.trim();
    let (address, title) = match target.strip_prefix('<') {
        Some(target) => target.split_once('>')?,
        None => target
            .split_once(char::is_whitespace)
            .unwrap_or((target, "")),
    };
    let title = title.trim_start();
    let is_code = before.is_some_and(|ch| ch.is_ascii_alphanumeric() || "_)]".contains(ch))
        && !names_address(address);
    if address.is_empty() || is_code || !(title.is_empty() || title.starts_with(['"', '\''])) {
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

/// `hard_wrap_segments` for styled characters, with `margin` before each line.
pub(super) fn wrap_inline_markdown(
    margin: Span<'static>,
    chars: &[(char, Style)],
    width: usize,
) -> Vec<Line<'static>> {
    let text: String = chars.iter().map(|(ch, _)| ch).collect();
    let mut rest = chars.iter();
    hard_wrap_segments(&text, width)
        .iter()
        .map(|segment| {
            let mut spans = vec![margin.clone()];
            // Wrapping only drops blanks or turns them into spaces.
            let styled = segment.chars().filter_map(|ch| {
                rest.find(|(from, _)| *from == ch || (ch == ' ' && from.is_whitespace()))
                    .map(|(_, style)| (ch, *style))
            });
            push_inline_spans(&mut spans, styled);
            Line::from(spans)
        })
        .collect()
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

pub(in crate::tui) fn keyword_set_for_lang(lang: &str) -> &'static [&'static str] {
    match lang.trim().to_ascii_lowercase().as_str() {
        "rust" | "rs" => &[
            "fn", "let", "mut", "pub", "impl", "struct", "enum", "match", "if", "else", "for",
            "while", "loop", "return", "async", "await", "use", "mod", "trait", "where",
        ],
        "python" | "py" => &[
            "def", "class", "if", "elif", "else", "for", "while", "return", "import", "from",
            "with", "as", "try", "except", "finally", "lambda", "yield", "async", "await",
        ],
        "javascript" | "js" | "jsx" | "typescript" | "ts" | "tsx" => &[
            "function", "const", "let", "var", "if", "else", "for", "while", "return", "class",
            "import", "export", "await", "async", "switch", "case", "break", "new",
        ],
        "json" => &[],
        "bash" | "sh" | "shell" | "zsh" => &[
            "if", "then", "else", "fi", "for", "do", "done", "case", "esac", "function", "echo",
            "export",
        ],
        "go" => &[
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
        ],
        "sql" => &[
            "select", "from", "where", "and", "or", "not", "in", "is", "null", "as", "by", "group",
            "order", "limit", "offset", "insert", "into", "values", "update", "set", "delete",
            "create", "table", "drop", "alter", "add", "column", "primary", "key", "foreign",
            "join", "left", "right", "inner", "outer", "on",
        ],
        "yaml" | "yml" => &["true", "false", "null", "yes", "no", "on", "off"],
        _ => &[],
    }
}

/// What starts a line that is only a comment.
fn comment_marker_for_lang(lang: &str) -> Option<&'static str> {
    match lang.trim().to_ascii_lowercase().as_str() {
        "rust" | "rs" | "javascript" | "js" | "jsx" | "typescript" | "ts" | "tsx" | "go" => {
            Some("//")
        }
        "python" | "py" | "bash" | "sh" | "shell" | "zsh" | "yaml" | "yml" => Some("#"),
        "sql" => Some("--"),
        _ => None,
    }
}

pub(super) fn render_highlighted_code_line(
    line: &str,
    lang: &str,
    colors: &crate::theme::RatatuiColors,
) -> Line<'static> {
    let default_style = Style::default()
        .fg(colors.status_bar_text)
        .bg(colors.background);
    let keyword_style = Style::default()
        .fg(colors.accent)
        .bg(colors.background)
        .add_modifier(Modifier::BOLD);
    let string_style = Style::default()
        .fg(colors.status_bar_warn)
        .bg(colors.background);
    let number_style = Style::default()
        .fg(colors.status_bar_good)
        .bg(colors.background);
    let punctuation_style = Style::default()
        .fg(colors.status_bar_dim)
        .bg(colors.background);
    let mut spans: Vec<Span<'static>> = vec![Span::styled(
        "    │ ",
        Style::default()
            .fg(colors.status_bar_dim)
            .bg(colors.background),
    )];
    if comment_marker_for_lang(lang).is_some_and(|marker| line.trim_start().starts_with(marker)) {
        spans.push(Span::styled(
            line.to_string(),
            punctuation_style.add_modifier(Modifier::ITALIC),
        ));
        return Line::from(spans);
    }
    let keywords = keyword_set_for_lang(lang);
    let mut token = String::new();
    let mut in_string = false;
    let mut quote_char = '\0';
    let flush_token =
        |spans: &mut Vec<Span<'static>>, token: &mut String, style: Style, keywords: &[&str]| {
            if token.is_empty() {
                return;
            }
            let tok = std::mem::take(token);
            let tok_style = if keywords.iter().any(|kw| kw.eq_ignore_ascii_case(&tok)) {
                style
            } else if tok.chars().all(|ch| ch.is_ascii_digit()) {
                number_style
            } else {
                default_style
            };
            spans.push(Span::styled(tok, tok_style));
        };

    for ch in line.chars() {
        if in_string {
            token.push(ch);
            if ch == quote_char {
                spans.push(Span::styled(std::mem::take(&mut token), string_style));
                in_string = false;
                quote_char = '\0';
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            flush_token(&mut spans, &mut token, keyword_style, keywords);
            in_string = true;
            quote_char = ch;
            token.push(ch);
            continue;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            token.push(ch);
            continue;
        }
        flush_token(&mut spans, &mut token, keyword_style, keywords);
        if ch.is_whitespace() {
            spans.push(Span::styled(ch.to_string(), default_style));
        } else {
            spans.push(Span::styled(ch.to_string(), punctuation_style));
        }
    }
    if in_string {
        spans.push(Span::styled(token, string_style));
    } else {
        flush_token(&mut spans, &mut token, keyword_style, keywords);
    }
    Line::from(spans)
}

pub(in crate::tui) fn parse_table_cells(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') {
        return None;
    }
    let bordered = trimmed.starts_with('|');
    let mut word = String::new();
    let mut in_address = false;
    let cells: Vec<String> = trimmed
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
        .map(str::trim)
        .filter(|cell| !cell.is_empty())
        .map(|cell| cell.replace("\\|", "|"))
        .collect();
    if cells.len() < 2 {
        return None;
    }
    Some(cells)
}

pub(in crate::tui) fn content_width_for_table_row(cells: usize, min_per_cell: usize) -> usize {
    cells.saturating_mul(min_per_cell).max(8)
}

pub(in crate::tui) fn message_fingerprint(msg: &hermes_core::Message) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    let role_tag = match msg.role {
        hermes_core::MessageRole::System => "system",
        hermes_core::MessageRole::User => "user",
        hermes_core::MessageRole::Assistant => "assistant",
        hermes_core::MessageRole::Tool => "tool",
    };
    role_tag.hash(&mut hasher);
    msg.content.hash(&mut hasher);
    msg.tool_call_id.hash(&mut hasher);
    msg.reasoning_content.hash(&mut hasher);
    if let Some(calls) = msg.tool_calls.as_ref() {
        for tc in calls {
            tc.id.hash(&mut hasher);
            tc.function.name.hash(&mut hasher);
            tc.function.arguments.hash(&mut hasher);
        }
    }
    hasher.finish()
}

pub(in crate::tui) fn transcript_fingerprint(
    messages: &[hermes_core::Message],
    state: &TuiState,
    width: u16,
) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    width.hash(&mut hasher);
    state.stream_buffer.hash(&mut hasher);
    state.show_timestamps.hash(&mut hasher);
    state.view_density.hash(&mut hasher);
    let mut expanded = state.expanded_tool_cards.iter().collect::<Vec<_>>();
    expanded.sort();
    for key in expanded {
        key.hash(&mut hasher);
    }
    for msg in messages {
        message_fingerprint(msg).hash(&mut hasher);
    }
    hasher.finish()
}

pub(super) fn transcript_message_fingerprints(messages: &[hermes_core::Message]) -> Vec<u64> {
    messages.iter().map(message_fingerprint).collect()
}

pub(in crate::tui) fn count_renderable_messages(messages: &[hermes_core::Message]) -> usize {
    messages
        .iter()
        .filter(|msg| !matches!(msg.role, hermes_core::MessageRole::System))
        .count()
}

pub(in crate::tui) fn looks_like_internal_scaffold_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    let lowered = trimmed.to_ascii_lowercase();
    trimmed.starts_with("to=functions.")
        || trimmed.starts_with("to=tools.")
        || trimmed.starts_with("to=memory.")
        || trimmed.starts_with("->functions.")
        || trimmed.contains(" to=functions.")
        || trimmed.starts_with("<tool_call")
        || trimmed.starts_with("</tool_call")
        || trimmed.starts_with("<tool_use")
        || trimmed.starts_with("</tool_use")
        || trimmed.starts_with("<name>")
        || trimmed.starts_with("</name>")
        || trimmed.starts_with("<arguments>")
        || trimmed.starts_with("</arguments>")
        || trimmed.starts_with("<assistant(")
        || trimmed.starts_with("</assistant(")
        || trimmed.contains("(INVOKN_RESULT")
        || lowered.contains("<tool_use>")
        || lowered.contains("</tool_use>")
        || lowered.contains("<tool_call")
        || lowered.contains("</tool_call")
        || lowered.contains("<arguments>")
        || lowered.contains("</arguments>")
        || lowered.contains("<name>")
        || lowered.contains("</name>")
        || lowered.contains("<argument name=")
        || lowered.contains("</argument>")
        || lowered.contains("&lt;tool_use")
        || lowered.contains("&lt;/tool_use")
        || lowered.contains("&lt;tool_call")
        || lowered.contains("&lt;/tool_call")
        || lowered.contains("\\u003ctool_use")
        || lowered.contains("\\u003c/tool_use")
        || lowered.contains("\\u003ctool_call")
        || lowered.contains("\\u003c/tool_call")
        || lowered.contains("invoke_result")
        || lowered.contains("invokn_result")
        || lowered.contains("to=functions.")
        || lowered.contains("to=tools.")
        || lowered.contains("to=memory.")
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
