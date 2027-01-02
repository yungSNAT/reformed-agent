// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Safe inline Markdown parser (`**strong**`, `*em*`, `` `code` ``, `[label](url)`).

use std::collections::HashMap;

use super::InlineNode;
use super::url::sanitize_url;

/// Strategy for matching `(` to `)` without building an eager map over unrelated parentheses.
enum ParenMatcher {
    /// Scan forward on demand with zero allocations while parentheses stay balanced.
    Scan,
    /// An unclosed `(` had no `)` anywhere after it, so no later `(` can close either.
    Exhausted,
    /// An unclosed `(` had `)` bytes after it; exact match table for that remaining suffix.
    SuffixMap(HashMap<usize, usize>),
}

/// Monotonic failure/position cursors so unclosed delimiters never cause `O(n^2)` rescans.
struct Cursors {
    next_rbracket: Option<usize>,
    rbracket_exhausted: bool,
    paren_matcher: ParenMatcher,
    single_star_eof: bool,
    double_star_eof: bool,
}

impl Cursors {
    fn new() -> Self {
        Self {
            next_rbracket: None,
            rbracket_exhausted: false,
            paren_matcher: ParenMatcher::Scan,
            single_star_eof: false,
            double_star_eof: false,
        }
    }

    fn matching_paren(&mut self, input: &str, open_paren: usize) -> Option<usize> {
        match &self.paren_matcher {
            ParenMatcher::Exhausted => None,
            ParenMatcher::SuffixMap(matches) => matches.get(&open_paren).copied(),
            ParenMatcher::Scan => {
                let (matched, saw_close) = scan_matching_paren(input.as_bytes(), open_paren);
                if matched.is_some() {
                    return matched;
                }
                self.paren_matcher = if saw_close {
                    ParenMatcher::SuffixMap(build_paren_map(input.as_bytes(), open_paren))
                } else {
                    ParenMatcher::Exhausted
                };
                None
            }
        }
    }

    fn find_rbracket(&mut self, input: &str, from: usize) -> Option<usize> {
        if self.rbracket_exhausted {
            return None;
        }
        if let Some(at) = self.next_rbracket
            && at >= from
        {
            return Some(at);
        }
        match input[from..].find(']') {
            Some(rel) => {
                let abs = from + rel;
                self.next_rbracket = Some(abs);
                Some(abs)
            }
            None => {
                self.rbracket_exhausted = true;
                None
            }
        }
    }
}

fn scan_matching_paren(bytes: &[u8], open_paren: usize) -> (Option<usize>, bool) {
    let mut depth = 0usize;
    let mut saw_close = false;
    for (offset, &byte) in bytes[open_paren..].iter().enumerate() {
        match byte {
            b'(' => depth += 1,
            b')' => {
                saw_close = true;
                depth -= 1;
                if depth == 0 {
                    return (Some(open_paren + offset), true);
                }
            }
            _ => {}
        }
    }
    (None, saw_close)
}

fn build_paren_map(bytes: &[u8], from: usize) -> HashMap<usize, usize> {
    let mut stack = Vec::new();
    let mut map = HashMap::new();
    for (offset, &byte) in bytes[from..].iter().enumerate() {
        match byte {
            b'(' => stack.push(from + offset),
            b')' => {
                let open = stack.pop().expect("unclosed opener keeps stack non-empty");
                map.insert(open, from + offset);
            }
            _ => {}
        }
    }
    map
}

/// Parses inline Markdown constructs whilst keeping raw HTML as literal text.
pub(super) fn parse_inline(input: &str) -> Vec<InlineNode> {
    let bytes = input.as_bytes();
    let mut nodes = Vec::new();
    let mut cursors = Cursors::new();
    let mut pos = 0;

    while pos < bytes.len() {
        let plain_len = bytes[pos..]
            .iter()
            .position(|&byte| matches!(byte, b'`' | b'*' | b'['))
            .unwrap_or(bytes.len() - pos);
        if plain_len > 0 {
            push_text_str(&mut nodes, &input[pos..pos + plain_len]);
            pos += plain_len;
            if pos >= bytes.len() {
                break;
            }
        }
        if let Some((node, consumed)) = try_parse_special(input, pos, &mut cursors) {
            push_node(&mut nodes, node);
            pos += consumed;
        } else {
            push_text_str(&mut nodes, &input[pos..pos + 1]);
            pos += 1;
        }
    }
    nodes
}

fn try_parse_special(
    input: &str,
    pos: usize,
    cursors: &mut Cursors,
) -> Option<(InlineNode, usize)> {
    let rest = &input[pos..];
    // Caller stops only on ASCII trigger bytes: '`', '*', or '['.
    match rest.as_bytes()[0] {
        b'`' => parse_code_span(rest),
        b'*' if rest.as_bytes().get(1) == Some(&b'*') => {
            parse_delimited(rest, "**", &mut cursors.double_star_eof, |children| {
                InlineNode::Strong { children }
            })
        }
        b'*' => parse_delimited(rest, "*", &mut cursors.single_star_eof, |children| {
            InlineNode::Emphasis { children }
        }),
        _ => parse_link(input, pos, cursors),
    }
}

fn parse_code_span(rest: &str) -> Option<(InlineNode, usize)> {
    let after_open = &rest[1..];
    let close = after_open.find('`')?;
    if close == 0 {
        return None;
    }
    let node = InlineNode::Code {
        text: after_open[..close].to_owned(),
    };
    Some((node, close + 2))
}

fn parse_delimited<F>(
    rest: &str,
    marker: &str,
    eof_flag: &mut bool,
    build: F,
) -> Option<(InlineNode, usize)>
where
    F: FnOnce(Vec<InlineNode>) -> InlineNode,
{
    if *eof_flag {
        return None;
    }
    let mlen = marker.len();
    let body = &rest[mlen..];
    let end = find_closing_marker(body, marker, eof_flag)?;
    let children = parse_inline(&body[..end]);
    Some((build(children), mlen + end + mlen))
}

/// Finds the end of the emphasis that starts at `body`. As in `CommonMark`, a marker cannot open
/// before white space or close after it, so multiplication signs and wildcards stay as text.
fn find_closing_marker(body: &str, marker: &str, eof_flag: &mut bool) -> Option<usize> {
    if body.starts_with(marker) || body.starts_with(char::is_whitespace) {
        return None;
    }
    let want_pair = marker.len() == 2;
    let bytes = body.as_bytes();
    let mut offset = 0;
    while let Some(rel) = body[offset..].find('*') {
        let at = offset + rel;
        let pair = bytes.get(at + 1) == Some(&b'*');
        offset = at + if pair { 2 } else { 1 };
        // Bold text inside italic text has its own markers, and the reverse.
        if pair != want_pair {
            continue;
        }
        if !body[..at].ends_with(char::is_whitespace) {
            return Some(at);
        }
        // This marker opens a later emphasis, which the next closing marker belongs to.
        if !body[at + marker.len()..].starts_with(char::is_whitespace) {
            return None;
        }
    }
    *eof_flag = true;
    None
}

fn parse_link(input: &str, pos: usize, cursors: &mut Cursors) -> Option<(InlineNode, usize)> {
    let label_start = pos + 1;
    let close_bracket = cursors.find_rbracket(input, label_start)?;
    let open_paren = close_bracket + 1;
    if input.as_bytes().get(open_paren) != Some(&b'(') {
        return None;
    }
    let close_paren = cursors.matching_paren(input, open_paren)?;
    let label = &input[label_start..close_bracket];
    let dest = &input[open_paren + 1..close_paren];
    let consumed = close_paren + 1 - pos;

    let node = match sanitize_url(dest) {
        Some(href) => InlineNode::Link {
            href,
            children: parse_inline(label),
        },
        None => InlineNode::Text {
            text: label.to_owned(),
        },
    };
    Some((node, consumed))
}

fn push_node(nodes: &mut Vec<InlineNode>, node: InlineNode) {
    match (nodes.last_mut(), node) {
        (Some(InlineNode::Text { text: existing }), InlineNode::Text { text }) => {
            existing.push_str(&text);
        }
        (_, other) => nodes.push(other),
    }
}

fn push_text_str(nodes: &mut Vec<InlineNode>, value: &str) {
    if let Some(InlineNode::Text { text }) = nodes.last_mut() {
        text.push_str(value);
    } else {
        nodes.push(InlineNode::Text {
            text: value.to_owned(),
        });
    }
}
