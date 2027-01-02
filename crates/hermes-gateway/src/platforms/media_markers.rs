// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Linear-time parser for `MEDIA:<path>` output markers and `[[audio_as_voice]]` directives.
//!
//! Strips optional Markdown emphasis/quote wrappers (`**MEDIA:/x.pdf**`, `_MEDIA:/x.pdf_`,
//! `` `MEDIA:/x.pdf` ``, `MEDIA:**/x.pdf**`), handles quoted and spaced Unicode paths, preserves
//! underscore suffixes after extensions (`report.pdf_backup`), separates multiple `MEDIA:`
//! markers on the same line and stops before the closing bracket of a surrounding container, so
//! brackets in a filename stay intact. Text without a marker or directive is returned unchanged,
//! and so is everything in a fenced code block.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::{Captures, Regex};

use super::MediaMarkerRef;
use crate::markdown_split::{code_range_at, fenced_code_ranges};

const VOICE_DIRECTIVE: &str = "[[audio_as_voice]]";
const MEDIA_PREFIX: &str = "MEDIA:";
const MAX_WRAPPER_LEN: usize = 3;

static BLANK_LINES_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\r?\n(?:[ \t]*\r?\n)+").expect("valid regex"));

enum DelimitedPayload {
    NotDelimited,
    Empty,
    Matched(String, usize),
}

fn is_wrapper_byte(b: u8) -> bool {
    matches!(b, b'`' | b'"' | b'\'' | b'*' | b'_')
}

fn is_quote_byte(b: u8) -> bool {
    matches!(b, b'`' | b'"' | b'\'')
}

/// Punctuation that means nothing once the marker or image it surrounded is gone.
pub(super) fn is_marker_residue(c: char) -> bool {
    c.is_whitespace() || "`\"'*_,.;-()[]{}".contains(c)
}

/// The kind of bracket `b` is, and whether it opens.
fn bracket(b: u8) -> Option<(usize, bool)> {
    match b {
        b'(' => Some((0, true)),
        b')' => Some((0, false)),
        b'[' => Some((1, true)),
        b']' => Some((1, false)),
        b'{' => Some((2, true)),
        b'}' => Some((2, false)),
        _ => None,
    }
}

/// Updates `open`, the count of each kind of bracket left open on the current line.
fn count_open_brackets(text: &str, open: &mut [usize; 3]) {
    for b in text.bytes() {
        match bracket(b) {
            Some((kind, true)) => open[kind] += 1,
            Some((kind, false)) => open[kind] = open[kind].saturating_sub(1),
            None if matches!(b, b'\r' | b'\n') => *open = [0; 3],
            None => {}
        }
    }
}

/// Whether punctuation after `path` can end it: `a.png` is whole, `Smith` in `Smith; Jones.pdf`
/// is not. An empty path always ends.
fn is_path_end(path: &str) -> bool {
    let stem = path.trim_end_matches(|c: char| c.is_ascii_alphanumeric());
    path.is_empty()
        || (stem.ends_with('.') && path[stem.len()..].bytes().any(|b| b.is_ascii_alphabetic()))
}

fn find_line_end(s: &str, start: usize) -> usize {
    s[start..]
        .find(['\r', '\n'])
        .map_or(s.len(), |offset| start + offset)
}

fn leading_wrapper_start(s: &str, floor: usize, media_pos: usize) -> usize {
    let wrap_len = s[floor..media_pos]
        .bytes()
        .rev()
        .take(MAX_WRAPPER_LEN)
        .take_while(|&b| is_wrapper_byte(b))
        .count();
    let start = media_pos - wrap_len;
    if s[floor..start]
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric)
    {
        media_pos
    } else {
        start
    }
}

fn is_underscore_close_boundary(tail: &str) -> bool {
    let mut chars = tail.chars();
    match chars.next() {
        None => true,
        Some('.') => !chars.next().is_some_and(char::is_alphanumeric),
        Some(c) => {
            !c.is_alphanumeric()
                && !matches!(c, '_' | '/' | '\\' | '-' | '(' | '[' | '{' | '&' | '+')
        }
    }
}

/// Finds the apostrophe that closes a single-quoted path. One inside a word (`Ryan's file.png`)
/// closes nothing. Of the rest, the last one after a whole filename closes, because an earlier one
/// may only look like it follows an extension (`01.Livin' on a Prayer.mp3`). With none, the first
/// one after a word closes. The search stops where another quotation opens (`'a.png' and 'b.png'`).
fn find_closing_apostrophe(slice: &str) -> Option<usize> {
    let path_start = slice.len() - slice.trim_start_matches(['\'', ' ', '\t']).len();
    let mut after_file = None;
    let mut after_word = None;
    for (pos, _) in slice.match_indices('\'').filter(|&(pos, _)| pos > 0) {
        let next = slice[pos + 1..].chars().next();
        let closes = !next.is_some_and(char::is_alphanumeric);
        let path = slice.get(path_start..pos);
        if closes && path.is_none() {
            return Some(pos); // An empty quotation.
        }
        let before = &slice[..pos];
        // After a whole filename, any punctuation before the quote opens another quotation.
        let follows_opener = if after_file.is_some() {
            !before.ends_with(char::is_alphanumeric)
        } else {
            after_word.is_some()
                && before.ends_with([' ', '\t', '(', '[', '{', ',', ':', '=', '"', '`', '*'])
        };
        if follows_opener && next.is_some_and(|c| !c.is_whitespace()) {
            break;
        }
        if closes && path.is_some_and(is_path_end) {
            after_file = Some(pos);
        } else if closes && after_word.is_none() {
            after_word = Some(pos);
        }
    }
    after_file.or(after_word)
}

fn find_closing_wrapper(slice: &str, closing: &str) -> Option<usize> {
    let target = closing.as_bytes();
    if target.is_empty() {
        return None;
    }
    if closing == "'" {
        return find_closing_apostrophe(slice);
    }
    let is_boundary: fn(&str) -> bool = if target.iter().all(|&b| b == b'_') {
        is_underscore_close_boundary
    } else {
        |_| true
    };
    slice
        .as_bytes()
        .get(1..)?
        .windows(target.len())
        .enumerate()
        .find_map(|(idx, window)| {
            let pos = idx + 1;
            let after = pos + target.len();
            (window == target && is_boundary(&slice[after..])).then_some(pos)
        })
}

fn find_unbalanced_closer(slice: &str, open_before: &[usize; 3]) -> Option<usize> {
    let mut open = [0_usize; 3];
    for (idx, b) in slice.bytes().enumerate() {
        match bracket(b) {
            Some((kind, true)) => open[kind] += 1,
            Some((kind, false)) if open[kind] > 0 => open[kind] -= 1,
            Some((kind, false)) if open_before[kind] > 0 || is_path_end(&slice[..idx]) => {
                return Some(idx);
            }
            _ => {}
        }
    }
    None
}

fn find_statement_semicolon(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b';'
            && bytes
                .get(idx + 1)
                .is_none_or(|next| matches!(next, b' ' | b'\t'))
            && is_path_end(&slice[..idx])
        {
            return Some(idx);
        }
    }
    None
}

fn parse_quoted_payload(
    s: &str,
    leading: &str,
    payload_start: usize,
    line_end: usize,
) -> DelimitedPayload {
    let quote = s.as_bytes()[payload_start];
    if !is_quote_byte(quote) {
        return DelimitedPayload::NotDelimited;
    }
    let closing_quote = &s[payload_start..=payload_start];
    // Stopping at the next marker keeps repeated unclosed quotes from rescanning the line.
    let rest = &s[payload_start..line_end];
    let span = rest
        .split_once(MEDIA_PREFIX)
        .map_or(rest, |(before, _)| before);
    let Some(rel_close) = find_closing_wrapper(span, closing_quote) else {
        return DelimitedPayload::NotDelimited;
    };
    let close_pos = payload_start + rel_close;
    let path = s[payload_start + 1..close_pos].trim().to_string();
    if path.is_empty() {
        return DelimitedPayload::Empty;
    }
    let closing: String = leading.chars().rev().collect();
    let mut end = close_pos + 1;
    if s[end..line_end].starts_with(&closing) {
        end += closing.len();
    }
    if s.as_bytes().get(end) == Some(&b',')
        && s.as_bytes()
            .get(end + 1)
            .is_none_or(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
    {
        end += 1;
    }
    DelimitedPayload::Matched(path, end)
}

fn parse_inner_emphasis(s: &str, payload_start: usize, span_end: usize) -> DelimitedPayload {
    let slice = &s[payload_start..span_end];
    let Some(&first) = slice.as_bytes().first() else {
        return DelimitedPayload::NotDelimited;
    };
    if !matches!(first, b'*' | b'_') {
        return DelimitedPayload::NotDelimited;
    }
    let wrap_len = slice
        .bytes()
        .take(MAX_WRAPPER_LEN)
        .take_while(|&b| b == first)
        .count();
    let wrapper = &slice[..wrap_len];
    let inner_start = payload_start + wrap_len;
    let Some(rel_close) = find_closing_wrapper(&s[inner_start..span_end], wrapper) else {
        return DelimitedPayload::NotDelimited;
    };
    let path = s[inner_start..inner_start + rel_close].trim().to_string();
    if path.is_empty() {
        DelimitedPayload::Empty
    } else {
        DelimitedPayload::Matched(path, inner_start + rel_close + wrap_len)
    }
}

fn unquoted_span_end(
    s: &str,
    leading: &str,
    payload_start: usize,
    line_end: usize,
    open_before: &[usize; 3],
) -> (usize, Option<usize>) {
    let mut span_end = line_end;
    if let Some(rel_next) = s[payload_start..span_end].find(MEDIA_PREFIX) {
        let next_media = payload_start + rel_next;
        span_end = leading_wrapper_start(s, payload_start, next_media);
    }
    let closing: String = leading.chars().rev().collect();
    if let Some(rel_close) = find_closing_wrapper(&s[payload_start..span_end], &closing) {
        let close_pos = payload_start + rel_close;
        return (close_pos, Some(close_pos + closing.len()));
    }
    if let Some(closer) = find_unbalanced_closer(&s[payload_start..span_end], open_before) {
        span_end = payload_start + closer;
    }
    if let Some(semi) = find_statement_semicolon(&s[payload_start..span_end]) {
        span_end = payload_start + semi;
    }
    (span_end, None)
}

fn trim_unquoted_path(
    s: &str,
    leading: &str,
    payload_start: usize,
    span_end: usize,
    explicit_consumed: Option<usize>,
) -> Option<(String, usize)> {
    let without_ws = s[payload_start..span_end].trim_end_matches([' ', '\t']);
    let consumed_end = explicit_consumed.unwrap_or(payload_start + without_ws.len());
    let trim_underscores = leading.contains('_');
    let path = without_ws
        .trim_end_matches(|c| {
            matches!(c, ',' | '.' | '`' | '"' | '\'' | '*') || (c == '_' && trim_underscores)
        })
        .trim_start_matches(['`', '"', '\''])
        .trim()
        .to_string();
    (!path.is_empty()).then_some((path, consumed_end))
}

fn parse_marker_payload(
    s: &str,
    leading: &str,
    payload_start: usize,
    line_end: usize,
    open_before: &[usize; 3],
) -> Option<(String, usize)> {
    if payload_start == line_end {
        return None;
    }
    match parse_quoted_payload(s, leading, payload_start, line_end) {
        DelimitedPayload::Matched(path, end) => return Some((path, end)),
        DelimitedPayload::Empty => return None,
        DelimitedPayload::NotDelimited => {}
    }
    let (span_end, explicit_consumed) =
        unquoted_span_end(s, leading, payload_start, line_end, open_before);
    if leading.is_empty() {
        match parse_inner_emphasis(s, payload_start, span_end) {
            DelimitedPayload::Matched(path, end) => return Some((path, end)),
            DelimitedPayload::Empty => return None,
            DelimitedPayload::NotDelimited => {}
        }
    }
    trim_unquoted_path(s, leading, payload_start, span_end, explicit_consumed)
}

/// Leaves at most one blank line between paragraphs, so a removed marker or image leaves no hole.
/// Code blocks keep theirs.
pub(super) fn collapse_blank_lines(text: &str) -> Cow<'_, str> {
    let code = fenced_code_ranges(text);
    BLANK_LINES_RE.replace_all(text, |caps: &Captures| {
        let blank = caps.get_match();
        if code_range_at(&code, blank.start()).is_some() {
            blank.as_str().to_string()
        } else {
            "\n\n".to_string()
        }
    })
}

/// Removes the voice directives outside code, and says whether there was one.
fn strip_voice_directives(text: &str) -> (Cow<'_, str>, bool) {
    let code = fenced_code_ranges(text);
    let mut stripped = String::new();
    let mut copied = 0;
    for (pos, directive) in text.match_indices(VOICE_DIRECTIVE) {
        if code_range_at(&code, pos).is_none() {
            stripped.push_str(&text[copied..pos]);
            copied = pos + directive.len();
        }
    }
    if copied == 0 {
        return (Cow::Borrowed(text), false);
    }
    stripped.push_str(&text[copied..]);
    (Cow::Owned(stripped), true)
}

fn tidy_remaining_text(cleaned: &str, marker_removed: bool) -> String {
    let normalised = collapse_blank_lines(cleaned);
    let remaining = normalised.trim();
    if marker_removed && remaining.chars().all(is_marker_residue) {
        return String::new();
    }
    remaining.to_string()
}

/// Extracts `MEDIA:<path>` markers and `[[audio_as_voice]]` directives from `text`.
pub(super) fn extract_media_markers(text: &str) -> (String, Vec<MediaMarkerRef>) {
    let (without_voice, as_voice) = strip_voice_directives(text);
    let code = fenced_code_ranges(&without_voice);
    let mut cleaned = String::with_capacity(without_voice.len());
    let mut media = Vec::new();
    let mut cursor = 0;
    let mut line_end = 0;
    let mut open = [0; 3];

    while let Some(rel_pos) = without_voice[cursor..].find(MEDIA_PREFIX) {
        let media_pos = cursor + rel_pos;
        if let Some(block) = code_range_at(&code, media_pos) {
            cleaned.push_str(&without_voice[cursor..block.end]);
            cursor = block.end;
            continue;
        }
        let wrap_start = leading_wrapper_start(&without_voice, cursor, media_pos);
        let leading = &without_voice[wrap_start..media_pos];
        let after_prefix = media_pos.saturating_add(MEDIA_PREFIX.len());
        let hspace = without_voice[after_prefix..]
            .bytes()
            .take_while(|&b| matches!(b, b' ' | b'\t'))
            .count();
        let payload_start = after_prefix + hspace;
        if media_pos >= line_end {
            line_end = find_line_end(&without_voice, payload_start);
        }
        count_open_brackets(&without_voice[cursor..wrap_start], &mut open);

        if let Some((path, consumed_end)) =
            parse_marker_payload(&without_voice, leading, payload_start, line_end, &open)
        {
            cleaned.push_str(&without_voice[cursor..wrap_start]);
            media.push(MediaMarkerRef { path, as_voice });
            cursor = consumed_end.max(after_prefix);
        } else {
            cleaned.push_str(&without_voice[cursor..after_prefix]);
            cursor = after_prefix;
        }
    }

    cleaned.push_str(&without_voice[cursor..]);
    if media.is_empty() && !as_voice {
        return (cleaned, media);
    }
    (tidy_remaining_text(&cleaned, !media.is_empty()), media)
}

#[cfg(test)]
#[path = "media_markers_tests.rs"]
mod tests;
