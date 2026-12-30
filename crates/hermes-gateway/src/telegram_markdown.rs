// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Markdown to Telegram MarkdownV2.
//!
//! MarkdownV2 uses other marks than Markdown (`*bold*`, `_italic_`, `~struck~`), rejects a message
//! with an unescaped reserved character, and has no headings. The text that comes out of here
//! always parses: what is not complete Markdown is escaped and shown as it was written.
//!
//! `_` is never a mark. Chat about code is full of `snake_case` and `__init__.py`, and models write
//! emphasis with `*`.

use std::{collections::HashMap, ops::Range};

/// Characters that MarkdownV2 reserves outside code.
const RESERVED: &str = "_*[]()~`>#+-=|{}.!\\";

/// Characters whose backslash escape is Markdown. Other backslashes are text: `C:\.cargo`.
const ESCAPABLE: [char; 8] = ['*', '_', '~', '`', '[', ']', '#', '>'];

/// Link targets that Telegram opens. A link to anything else is shown as it was written, because
/// Telegram would drop the target.
const LINK_SCHEMES: [&str; 3] = ["https://", "http://", "tg://"];

/// Convert Markdown to Telegram MarkdownV2.
pub fn to_telegram_markdown_v2(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut open_fence: Option<Fence> = None;
    for (number, line) in text.split('\n').enumerate() {
        if number > 0 {
            out.push('\n');
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(fence) = &open_fence {
            if fence.is_closed_by(line) {
                out.push_str("```");
                open_fence = None;
            } else {
                push_code(&mut out, fence.without_indent(line));
            }
        } else if let Some(fence) = Fence::opened_by(line) {
            out.push_str("```");
            push_code(&mut out, fence.language);
            open_fence = Some(fence);
        } else {
            render_line(&mut out, line);
        }
    }
    if open_fence.is_some() {
        out.push_str("\n```");
    }
    out
}

#[cfg(any(feature = "telegram", test))]
fn utf16_prefix_byte_budget(text: &str, max_utf16: usize) -> usize {
    let mut units = 0usize;
    for (idx, ch) in text.char_indices() {
        let next = units + ch.len_utf16();
        if next > max_utf16 {
            return idx.max(1);
        }
        units = next;
    }
    text.len()
}

#[cfg(any(feature = "telegram", test))]
fn fits_telegram_chunk(text: &str, max_utf16: usize) -> bool {
    text.encode_utf16().count() <= max_utf16
        && to_telegram_markdown_v2(text).encode_utf16().count() <= max_utf16
}

/// Split Markdown into chunks whose source and MarkdownV2 rendering both fit
/// within `max_utf16` UTF-16 code units (Telegram's 4,096-unit message limit).
#[cfg(any(feature = "telegram", test))]
pub(crate) fn split_telegram_markdown_v2(text: &str, max_utf16: usize) -> Vec<String> {
    if fits_telegram_chunk(text, max_utf16) {
        return vec![text.to_string()];
    }
    let mut out = Vec::new();
    let seed_bytes = utf16_prefix_byte_budget(text, max_utf16);
    let mut queue =
        std::collections::VecDeque::from(crate::markdown_split::split_markdown(text, seed_bytes));
    while let Some(chunk) = queue.pop_front() {
        let char_count = chunk.chars().count();
        if fits_telegram_chunk(&chunk, max_utf16) || char_count <= 1 {
            out.push(chunk);
            continue;
        }
        let half_chars = char_count / 2;
        let parts = crate::markdown_split::split_markdown(&chunk, half_chars);
        assert!(
            parts.iter().all(|part| part.chars().count() < char_count),
            "split_markdown must strictly shrink chunk"
        );
        for part in parts.into_iter().rev() {
            queue.push_front(part);
        }
    }
    out
}

/// Escape `text` so that [`to_telegram_markdown_v2`] shows it exactly as it is.
#[cfg(any(feature = "telegram", test))]
pub(crate) fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if ESCAPABLE.contains(&c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

struct Fence<'a> {
    mark: char,
    width: usize,
    indent: usize,
    language: &'a str,
}

impl<'a> Fence<'a> {
    fn opened_by(line: &'a str) -> Option<Self> {
        let body = line.trim_start();
        let mark = body.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let width = run_width(body, mark);
        let info = &body[width..];
        (width >= 3 && (mark != '`' || !info.contains('`'))).then(|| Self {
            mark,
            width,
            indent: line.len() - body.len(),
            language: info.split_whitespace().next().unwrap_or_default(),
        })
    }

    fn is_closed_by(&self, line: &str) -> bool {
        let body = line.trim();
        body.len() >= self.width && run_width(body, self.mark) == body.len()
    }

    /// `line` without the indentation that it shares with the fence, as in a list item.
    fn without_indent<'b>(&self, line: &'b str) -> &'b str {
        let blank = line.len() - line.trim_start().len();
        &line[line.floor_char_boundary(blank.min(self.indent))..]
    }
}

fn render_line(out: &mut String, line: &str) {
    let mut content = line;
    if line.trim_start().starts_with('>') {
        out.push('>');
        content = line.trim_start();
    }
    // Telegram cannot nest quotes, so `>> text` is one quote.
    while let Some(quoted) = content.strip_prefix('>') {
        content = quoted.strip_prefix(' ').unwrap_or(quoted);
    }
    if let Some(title) = heading_title(content.trim_start()) {
        out.push('*');
        render_inline(out, title, Context::inside_bold());
        out.push('*');
    } else {
        render_inline(out, content, Context::default());
    }
}

fn heading_title(line: &str) -> Option<&str> {
    let level = run_width(line, '#');
    let title = &line[level..];
    ((1..=6).contains(&level) && title.starts_with(char::is_whitespace))
        .then(|| title.trim())
        .filter(|title| !title.is_empty())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Bold,
    Italic,
    Struck,
}

impl Style {
    fn telegram_mark(self) -> char {
        match self {
            Self::Bold => '*',
            Self::Italic => '_',
            Self::Struck => '~',
        }
    }
}

/// What is already open around a piece of text. A style inside itself needs no second mark, and a
/// link inside a link is not allowed.
#[derive(Clone, Copy, Default)]
struct Context {
    depth: [usize; 3],
    in_link: bool,
}

impl Context {
    fn inside_bold() -> Self {
        let mut context = Self::default();
        context.depth[Style::Bold as usize] = 1;
        context
    }

    fn inside_link(self) -> Self {
        Self {
            in_link: true,
            ..self
        }
    }
}

/// A run of `*` or `~` that may open or close emphasis, as in CommonMark.
struct Run {
    mark: char,
    width: usize,
    /// How many of its marks are not part of a pair.
    left: usize,
    can_open: bool,
    can_close: bool,
    closes: Vec<Style>,
    /// Innermost first.
    opens: Vec<Style>,
}

impl Run {
    /// CommonMark's rule of three keeps `**2*3 = 6**` whole.
    fn may_close(&self, opener: &Self) -> bool {
        let ambiguous = opener.can_close || self.can_open;
        let sum_of_three = (opener.width + self.width).is_multiple_of(3);
        self.mark == opener.mark && !(ambiguous && sum_of_three && !self.width.is_multiple_of(3))
    }
}

enum Token<'a> {
    /// Text that is ready to send.
    Ready(String),
    Link {
        label: &'a str,
        target: &'a str,
    },
    /// An index in the list of runs.
    Run(usize),
}

fn render_inline(out: &mut String, text: &str, mut context: Context) {
    let (tokens, mut runs) = tokenize(text, context.in_link);
    pair_runs(&mut runs);
    for token in tokens {
        match token {
            Token::Ready(text) => out.push_str(&text),
            Token::Link { label, target } => {
                out.push('[');
                render_inline(out, label, context.inside_link());
                out.push_str("](");
                for c in target.chars() {
                    if matches!(c, ')' | '\\') {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push(')');
            }
            Token::Run(index) => render_run(out, &runs[index], &mut context.depth),
        }
    }
}

fn render_run(out: &mut String, run: &Run, depth: &mut [usize; 3]) {
    let mut just_closed = None;
    for &style in &run.closes {
        depth[style as usize] -= 1;
        if depth[style as usize] == 0 {
            out.push(style.telegram_mark());
            just_closed = Some(style);
        }
    }
    for _ in 0..run.left {
        push_escaped(out, run.mark);
        just_closed = None;
    }
    for &style in run.opens.iter().rev() {
        if depth[style as usize] == 0 {
            // Telegram reads `__` as underline, so a style that ends and starts again here goes on.
            if just_closed.take() == Some(style) {
                out.pop();
            } else {
                out.push(style.telegram_mark());
            }
        }
        depth[style as usize] += 1;
    }
}

fn new_emphasis_run(text: &str, at: usize, mark: char, width: usize, after: Option<char>) -> Run {
    Run {
        mark,
        width,
        left: width,
        can_open: after.is_some_and(|c| !c.is_whitespace()),
        can_close: text[..at]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace()),
        closes: Vec::new(),
        opens: Vec::new(),
    }
}

fn tokenize(text: &str, in_link: bool) -> (Vec<Token<'_>>, Vec<Run>) {
    let mut tokens = Vec::new();
    let mut runs = Vec::new();
    let mut ready = String::new();
    let mut links = (!in_link).then(|| Links::new(text));
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let prev_len = rest.len();
        let start = text.len() - prev_len;
        let image = c == '!' && rest[1..].starts_with('[');
        let in_address = links.as_ref().is_some_and(|l| l.address.contains(&start));
        if let Some(escaped) = escaped_mark(rest) {
            push_escaped(&mut ready, escaped);
            rest = &rest[2..];
        } else if in_address {
            push_escaped(&mut ready, c);
            rest = &rest[c.len_utf8()..];
        } else if let Some((code, len)) = code_span(rest) {
            ready.push('`');
            push_code(&mut ready, code);
            ready.push('`');
            rest = &rest[len..];
        } else if let Some((label, target, len)) =
            link(text, start + usize::from(image), links.as_mut())
        {
            tokens.push(Token::Ready(std::mem::take(&mut ready)));
            tokens.push(Token::Link { label, target });
            rest = &rest[usize::from(image)..][len..];
        } else if matches!(c, '*' | '~' | '`') {
            let width = run_width(rest, c);
            if c == '*' || (c == '~' && width == 2) {
                let after = rest[width..].chars().next();
                tokens.push(Token::Ready(std::mem::take(&mut ready)));
                tokens.push(Token::Run(runs.len()));
                runs.push(new_emphasis_run(text, start, c, width, after));
            } else {
                for _ in 0..width {
                    push_escaped(&mut ready, c);
                }
            }
            rest = &rest[width..];
        } else {
            push_escaped(&mut ready, c);
            rest = &rest[c.len_utf8()..];
        }
        assert_ne!(rest.len(), prev_len);
    }
    tokens.push(Token::Ready(ready));
    (tokens, runs)
}

/// Pair the runs that open and close emphasis. Runs between a pair stay as text.
fn pair_runs(runs: &mut [Run]) {
    let mut open: Vec<usize> = Vec::new();
    for at in 0..runs.len() {
        let (earlier, rest) = runs.split_at_mut(at);
        let closer = &mut rest[0];
        while closer.can_close && closer.left > 0 {
            let Some(slot) = opener_slot(earlier, &open, closer) else {
                break;
            };
            open.truncate(slot + 1);
            let opener = &mut earlier[open[slot]];
            let (style, width) = match opener.left.min(closer.left) {
                _ if closer.mark == '~' => (Style::Struck, 2),
                1 => (Style::Italic, 1),
                _ => (Style::Bold, 2),
            };
            opener.opens.push(style);
            closer.closes.push(style);
            opener.left -= width;
            closer.left -= width;
            if opener.left == 0 {
                open.pop();
            }
        }
        if closer.can_open && closer.left > 0 {
            open.push(at);
        }
    }
}

/// The place in `open` of the run that `closer` closes: the nearest one, except that `**` reaches
/// past a lone `*` to an earlier `**`, so `**rm *.tmp**` is bold around a star.
fn opener_slot(runs: &[Run], open: &[usize], closer: &Run) -> Option<usize> {
    let nearest = (0..open.len())
        .rev()
        .find(|&slot| closer.may_close(&runs[open[slot]]))?;
    if closer.width != 2 || closer.left != 2 {
        return Some(nearest);
    }
    (0..=nearest)
        .rev()
        .find(|&slot| runs[open[slot]].left >= 2 && closer.may_close(&runs[open[slot]]))
        .or(Some(nearest))
}

fn escaped_mark(text: &str) -> Option<char> {
    text.strip_prefix('\\')?
        .chars()
        .next()
        .filter(|c| ESCAPABLE.contains(c))
}

/// The content of the code span that `text` starts with, and the length of the whole span.
fn code_span(text: &str) -> Option<(&str, usize)> {
    let width = run_width(text, '`');
    if width == 0 {
        return None;
    }
    let mut tail = &text[width..];
    while let Some(rel) = tail.find('`') {
        let after_open = &tail[rel..];
        let ticks = run_width(after_open, '`');
        assert_ne!(ticks, 0);
        if ticks == width {
            let start = text.len() - after_open.len();
            let content = &text[width..start];
            // The spaces in `` `code` `` only keep the ticks apart.
            let content = content
                .strip_prefix(' ')
                .and_then(|content| content.strip_suffix(' '))
                .filter(|content| !content.trim().is_empty())
                .unwrap_or(content);
            return Some((content, start + width));
        }
        tail = &after_open[ticks..];
    }
    None
}

struct Links {
    /// Pairs of brackets.
    square: HashMap<usize, usize>,
    round: HashMap<usize, usize>,
    /// Where the last target that stays visible as text is.
    address: Range<usize>,
}

impl Links {
    fn new(text: &str) -> Self {
        Self {
            square: match_brackets(text, '[', ']'),
            round: match_brackets(text, '(', ')'),
            address: 0..0,
        }
    }
}

/// The label and target of the link that starts at `start` in `text`, and its byte length.
fn link<'a>(
    text: &'a str,
    start: usize,
    links: Option<&mut Links>,
) -> Option<(&'a str, &'a str, usize)> {
    let links = links?;
    let label_end = *links.square.get(&start)?;
    let dest_open = label_end + 1;
    let dest_end = *links.round.get(&dest_open)?;
    let label = &text[start + 1..label_end];
    let destination = &text[dest_open + 1..dest_end];
    let (target, title) = destination
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((destination.trim(), ""));
    let target = target
        .strip_prefix('<')
        .and_then(|target| target.strip_suffix('>'))
        .unwrap_or(target);
    let shown = if label.trim().is_empty() {
        target
    } else {
        label
    };
    let scheme = LINK_SCHEMES.iter().find(|scheme| {
        target.len() > scheme.len()
            && target
                .get(..scheme.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(scheme))
    })?;
    let titled = title.is_empty() || title.trim_start().starts_with(['"', '\'', '(']);
    if !titled {
        return None;
    }
    if *scheme != "tg://" && shown.trim() != target && !telegram_keeps_host(&target[scheme.len()..])
    {
        links.address = dest_open..dest_end;
        return None;
    }
    Some((shown, target, dest_end + 1 - start))
}

/// Whether Telegram keeps a web link to `address` (scheme stripped). When Telegram drops a target,
/// such as `localhost:3000` (no dot and not an IPv6 address), it shows the label alone, so we
/// leave the link unparsed to keep the address visible, unless the label is the address.
fn telegram_keeps_host(address: &str) -> bool {
    let authority = address
        .split(['/', '?', '#', '\\'])
        .next()
        .unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let host = match host_port.rsplit_once(':') {
        Some((name, port)) if !port.contains(']') => {
            if port.parse::<std::num::NonZeroU16>().is_err() {
                return false;
            }
            name
        }
        _ => host_port,
    };
    if let Some(rest) = host.strip_prefix('[') {
        return rest
            .strip_suffix(']')
            .is_some_and(|ip| ip.parse::<std::net::Ipv6Addr>().is_ok());
    }
    !host.contains([']', ':'])
        && !host.contains("..")
        && host.split('.').filter(|label| !label.is_empty()).count() >= 2
}

/// Pair matching unescaped brackets across `text` in one linear pass.
fn match_brackets(text: &str, open: char, close: char) -> HashMap<usize, usize> {
    let mut stack = Vec::new();
    let mut pairs = HashMap::new();
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == open {
            stack.push(at);
        } else if c == close {
            if let Some(start) = stack.pop() {
                pairs.insert(start, at);
            }
        }
    }
    pairs
}

/// How many times `text` repeats `mark` at its start.
fn run_width(text: &str, mark: char) -> usize {
    text.chars().take_while(|&c| c == mark).count()
}

fn push_escaped(out: &mut String, c: char) {
    if RESERVED.contains(c) {
        out.push('\\');
    }
    out.push(c);
}

/// Inside code, MarkdownV2 reserves only the backtick and the backslash.
fn push_code(out: &mut String, code: &str) {
    for c in code.chars() {
        if matches!(c, '`' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
}

#[cfg(test)]
#[path = "telegram_markdown_tests.rs"]
mod tests;
