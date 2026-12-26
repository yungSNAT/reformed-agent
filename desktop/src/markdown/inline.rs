//! Safe inline Markdown parser (`**strong**`, `*em*`, `` `code` ``, `[label](url)`).

use std::collections::HashMap;

use super::InlineNode;
use super::url::sanitize_url;

/// Monotonic failure/position cursors so unclosed delimiters never cause `O(n^2)` rescans.
struct Cursors {
    next_tick: Option<usize>,
    tick_exhausted: bool,
    next_rbracket: Option<usize>,
    rbracket_exhausted: bool,
    paren_matches: Option<HashMap<usize, usize>>,
    single_star_eof: bool,
    double_star_eof: bool,
}

impl Cursors {
    fn new() -> Self {
        Self {
            next_tick: None,
            tick_exhausted: false,
            next_rbracket: None,
            rbracket_exhausted: false,
            paren_matches: None,
            single_star_eof: false,
            double_star_eof: false,
        }
    }

    fn matching_paren(&mut self, input: &str, open_paren: usize) -> Option<usize> {
        let matches = self.paren_matches.get_or_insert_with(|| {
            let mut stack = Vec::new();
            let mut map = HashMap::new();
            for (idx, byte) in input.bytes().enumerate() {
                match byte {
                    b'(' => stack.push(idx),
                    b')' => {
                        if let Some(open) = stack.pop() {
                            map.insert(open, idx);
                        }
                    }
                    _ => {}
                }
            }
            map
        });
        matches.get(&open_paren).copied()
    }

    fn find_tick(&mut self, input: &str, from: usize) -> Option<usize> {
        if self.tick_exhausted {
            return None;
        }
        if let Some(at) = self.next_tick
            && at >= from
        {
            return Some(at);
        }
        match input[from..].find('`') {
            Some(rel) => {
                let abs = from + rel;
                self.next_tick = Some(abs);
                Some(abs)
            }
            None => {
                self.tick_exhausted = true;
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

/// Parses inline Markdown constructs whilst keeping raw HTML as literal text.
pub(super) fn parse_inline(input: &str) -> Vec<InlineNode> {
    let mut nodes = Vec::new();
    let mut cursors = Cursors::new();
    let mut pos = 0;

    while pos < input.len() {
        let rest = &input[pos..];
        if let Some((node, consumed)) = try_parse_special(input, pos, rest, &mut cursors) {
            push_node(&mut nodes, node);
            pos += consumed;
        } else {
            let ch = rest
                .chars()
                .next()
                .expect("pos is strictly below input.len()");
            push_text_char(&mut nodes, ch);
            pos += ch.len_utf8();
        }
    }
    nodes
}

fn try_parse_special(
    input: &str,
    pos: usize,
    rest: &str,
    cursors: &mut Cursors,
) -> Option<(InlineNode, usize)> {
    if rest.starts_with('`') {
        return parse_code_span(input, pos, cursors);
    }
    if rest.starts_with("**") {
        return parse_delimited(rest, "**", &mut cursors.double_star_eof, |children| {
            InlineNode::Strong { children }
        });
    }
    if rest.starts_with('*') {
        return parse_delimited(rest, "*", &mut cursors.single_star_eof, |children| {
            InlineNode::Emphasis { children }
        });
    }
    if rest.starts_with('[') {
        return parse_link(input, pos, cursors);
    }
    None
}

fn parse_code_span(input: &str, pos: usize, cursors: &mut Cursors) -> Option<(InlineNode, usize)> {
    let body_start = pos + 1;
    let close = cursors.find_tick(input, body_start)?;
    if close == body_start {
        return None;
    }
    let node = InlineNode::Code {
        text: input[body_start..close].to_owned(),
    };
    Some((node, close - pos + 1))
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
    let mut stars = body.match_indices('*');
    while let Some((at, _)) = stars.next() {
        let pair = body[at..].starts_with("**");
        if pair {
            stars.next();
        }
        // Bold text inside italic text has its own markers, and the reverse.
        if pair != (marker == "**") {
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
    if let InlineNode::Text { text } = node {
        push_text_str(nodes, &text);
    } else {
        nodes.push(node);
    }
}

fn push_text_char(nodes: &mut Vec<InlineNode>, ch: char) {
    if let Some(InlineNode::Text { text }) = nodes.last_mut() {
        text.push(ch);
    } else {
        nodes.push(InlineNode::Text {
            text: ch.to_string(),
        });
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
