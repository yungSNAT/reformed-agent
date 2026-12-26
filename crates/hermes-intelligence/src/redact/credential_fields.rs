// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Structured credential-field redaction for JSON/repr objects, uppercase
//! environment assignments, password assignments, and lowercase YAML/TOML/INI
//! configuration lines.
//!
//! All scanners run in strict linear time without backtracking or panicking.

#[path = "credential_keys.rs"]
mod credential_keys;

pub(super) use credential_keys::is_credential_key;
#[cfg(test)]
use credential_keys::split_key_words;
use credential_keys::{
    has_word, is_code_expression, is_dotted_code_ref, is_non_secret_value, is_numeric_literal,
    is_skip_value, is_uppercase_env_key, is_word_byte,
};

const MAX_KEY_BYTES: usize = 128;
const MAX_JSON_ESCAPE_SLASHES: usize = 7;

fn take_while_end(bytes: &[u8], start: usize, pred: fn(&u8) -> bool) -> usize {
    start + bytes[start..].iter().take_while(|&&b| pred(&b)).count()
}

fn is_hspace(b: &u8) -> bool {
    b" \t".contains(b)
}

pub(super) fn mask_token(value: &str) -> String {
    let count = value.chars().count();
    if count < 18 {
        return "***".to_string();
    }
    let head: String = value.chars().take(6).collect();
    let tail: String = value.chars().skip(count - 4).collect();
    format!("{head}...{tail}")
}

fn mask_scalar(value: &str) -> String {
    // Retaining only part of an escape or doubled quote can invalidate an enclosing scalar.
    if value.contains('\\')
        || value.contains("''")
        || is_numeric_literal(value)
        || value.as_bytes().iter().any(u8::is_ascii_whitespace)
    {
        "***".to_string()
    } else {
        mask_token(value)
    }
}

/// Cheap ASCII keyword gate for uppercase `KEY=value` environment assignments.
pub(super) fn may_have_assignment_key(text: &str) -> bool {
    let has_kw = "KEY|TOKEN|SECRET|PASS|CREDENTIAL|AUTH"
        .split('|')
        .any(|w| text.contains(w));
    text.contains('=') && (!text.is_ascii() || has_kw)
}

/// Cheap ASCII keyword gate for `password`/`passwd`/`pwd` assignments.
pub(super) fn may_have_password_key(text: &str) -> bool {
    text.contains(['=', ':'])
        && (!text.is_ascii() || {
            let lower = text.to_ascii_lowercase();
            lower.contains("pass") || lower.contains("pwd")
        })
}

fn scan_key_end(bytes: &[u8], start: usize) -> usize {
    let end = bytes.len().min(start + MAX_KEY_BYTES);
    take_while_end(&bytes[..end], start, |b| {
        b.is_ascii_alphanumeric() || b"_.-".contains(b)
    })
}

/// Finds the byte offset immediately after the matching closing quote at escape
/// depth `esc_len`, optionally stopping at newlines.
fn find_closing_quote(
    bytes: &[u8],
    body_start: usize,
    delim: u8,
    esc_len: usize,
    allow_newline: bool,
) -> Option<usize> {
    let (period, mut slashes) = (2 * (esc_len + 1), 0usize);
    for (offset, &b) in bytes[body_start..].iter().enumerate() {
        if !allow_newline && b == b'\n' {
            return None;
        }
        if b == b'\\' {
            slashes += 1;
            continue;
        }
        if b == delim && slashes >= esc_len && (slashes - esc_len).is_multiple_of(period) {
            return Some(body_start + offset + 1);
        }
        slashes = 0;
    }
    None
}

fn skip_unicode_hspace(text: &str, start: usize) -> usize {
    let rest = &text[start..];
    let offset = rest
        .char_indices()
        .find(|&(_, ch)| !ch.is_whitespace() || matches!(ch, '\n' | '\r'))
        .map_or(rest.len(), |(idx, _)| idx);
    start + offset
}

fn parse_assign_sep(text: &str, pos: usize) -> Option<(u8, usize)> {
    let bytes = text.as_bytes();
    let sep_pos = skip_unicode_hspace(text, pos);
    let (&sep, next) = (bytes.get(sep_pos)?, bytes.get(sep_pos + 1));
    let bad_colon = sep == b':'
        && (next.is_some_and(|b| b":=".contains(b)) || text[sep_pos..].starts_with("://"));
    let bad_eq = sep == b'=' && next.is_some_and(|b| b"=>".contains(b));
    (b":=".contains(&sep) && !bad_colon && !bad_eq)
        .then(|| (sep, skip_unicode_hspace(text, sep_pos + 1)))
}

struct JsonKeyHeader {
    key_quote: u8,
    close_slashes: usize,
    val_start: usize,
}

fn parse_json_key_header(
    text: &str,
    quote_pos: usize,
    open_slashes: usize,
) -> Option<JsonKeyHeader> {
    let bytes = text.as_bytes();
    let (key_quote, key_start) = (bytes[quote_pos], quote_pos + 1);
    let key_end = scan_key_end(bytes, key_start);
    let close_q = take_while_end(bytes, key_end, |b| *b == b'\\');
    let close_slashes = close_q - key_end;
    if key_end == key_start
        || close_slashes > open_slashes
        || close_slashes > MAX_JSON_ESCAPE_SLASHES
        || bytes.get(close_q) != Some(&key_quote)
        || !is_credential_key(&text[key_start..key_end])
    {
        return None;
    }
    let sep_pos = take_while_end(bytes, close_q + 1, u8::is_ascii_whitespace);
    (bytes.get(sep_pos) == Some(&b':')).then(|| JsonKeyHeader {
        key_quote,
        close_slashes,
        val_start: take_while_end(bytes, sep_pos + 1, u8::is_ascii_whitespace),
    })
}

fn try_redact_json_quoted(text: &str, hdr: &JsonKeyHeader) -> Option<(usize, String)> {
    let (bytes, quote_pos) = (text.as_bytes(), hdr.val_start + hdr.close_slashes);
    let &val_quote = bytes.get(quote_pos)?;
    if !b"\"'".contains(&val_quote) || !bytes[hdr.val_start..quote_pos].iter().all(|&b| b == b'\\')
    {
        return None;
    }
    let close_end = find_closing_quote(bytes, quote_pos + 1, val_quote, hdr.close_slashes, false)?;
    let inner = &text[quote_pos + 1..close_end - 1 - hdr.close_slashes];
    if is_skip_value(inner, hdr.key_quote == b'"' && val_quote == b'"') {
        return None;
    }
    let (esc, q) = (&text[hdr.val_start..quote_pos], val_quote as char);
    Some((close_end, format!("{esc}{q}{}{esc}{q}", mask_scalar(inner))))
}

fn try_redact_json_bare(text: &str, hdr: &JsonKeyHeader) -> Option<(usize, String)> {
    let bytes = text.as_bytes();
    let end = take_while_end(bytes, hdr.val_start, |b| {
        b.is_ascii_alphanumeric() || b"_.+-/=".contains(b)
    });
    let raw = &text[hdr.val_start..end];
    let skip = raw.is_empty() || bytes.get(end) == Some(&b'(') || is_non_secret_value(raw);
    if skip || is_dotted_code_ref(raw) {
        return None;
    }
    let (esc, q) = ("\\".repeat(hdr.close_slashes), hdr.key_quote as char);
    Some((end, format!("{esc}{q}***{esc}{q}")))
}

fn match_json_field(text: &str, pos: usize, open_slashes: usize) -> Option<(usize, usize, String)> {
    let hdr = parse_json_key_header(text, pos, open_slashes)?;
    let (end, masked) =
        try_redact_json_quoted(text, &hdr).or_else(|| try_redact_json_bare(text, &hdr))?;
    Some((hdr.val_start, end, masked))
}

fn finish_scan(text: &str, mut out: String, copied: usize) -> String {
    if copied == 0 {
        return text.to_string();
    }
    out.push_str(&text[copied..]);
    out
}

fn may_have_json_field(text: &str) -> bool {
    text.contains(':') && text.contains(['"', '\''])
}

/// Masks quoted and bare numeric/scalar credential fields in JSON, escaped
/// JSON, and single-quoted object representations.
pub(super) fn redact_json_fields(text: &str) -> String {
    if !may_have_json_field(text) {
        return text.to_string();
    }
    let (mut out, mut copied, mut slashes) = (String::with_capacity(text.len()), 0, 0);
    for (i, byte) in text.bytes().enumerate() {
        if i < copied {
            continue;
        }
        if byte == b'\\' {
            slashes += 1;
            continue;
        }
        let open = std::mem::take(&mut slashes);
        let hit = b"\"'"
            .contains(&byte)
            .then(|| match_json_field(text, i, open))
            .flatten();
        if let Some((start, end, masked)) = hit {
            out.push_str(&text[copied..start]);
            out.push_str(&masked);
            copied = end;
        }
    }
    finish_scan(text, out, copied)
}

fn scan_env_value(bytes: &[u8], val_start: usize) -> Option<(usize, usize, usize)> {
    let &first = bytes.get(val_start)?;
    let start = if b"\"'".contains(&first) {
        if let Some(close_end) = find_closing_quote(bytes, val_start + 1, first, 0, false) {
            return Some((val_start + 1, close_end - 1, close_end));
        }
        val_start + 1
    } else {
        val_start
    };
    let mut escaped = false;
    let end = bytes[start..]
        .iter()
        .position(|&b| {
            let delimiter = b.is_ascii_whitespace() || (!escaped && b"\"'".contains(&b));
            escaped = !escaped && b == b'\\';
            delimiter
        })
        .map_or(bytes.len(), |offset| start + offset);
    (end > start).then_some((start, end, end))
}

#[derive(Debug, PartialEq, Eq)]
enum WordMatch {
    Replace(usize, usize, String),
    Skip(usize),
}

type WordMatcher = fn(&str, usize) -> Option<WordMatch>;

fn scan_word_replacements(text: &str, matcher: WordMatcher) -> String {
    let bytes = text.as_bytes();
    let (mut out, mut copied, mut cursor) = (String::with_capacity(text.len()), 0usize, 0usize);
    for i in 0..bytes.len() {
        if i < cursor {
            continue;
        }
        let at_start = is_word_byte(&bytes[i]) && (i == 0 || !is_word_byte(&bytes[i - 1]));
        match at_start.then(|| matcher(text, i)).flatten() {
            Some(WordMatch::Replace(start, end, repl)) => {
                out.push_str(&text[copied..start]);
                out.push_str(&repl);
                copied = end;
                cursor = end;
            }
            Some(WordMatch::Skip(end)) => {
                cursor = end;
            }
            None => {}
        }
    }
    finish_scan(text, out, copied)
}

fn match_env_assign(text: &str, start: usize) -> Option<WordMatch> {
    let bytes = text.as_bytes();
    let key_end = take_while_end(bytes, start, |b| {
        b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_'
    });
    if bytes.get(key_end).is_some_and(is_word_byte) || !is_uppercase_env_key(&text[start..key_end])
    {
        return None;
    }
    let (b'=', val_start) = parse_assign_sep(text, key_end)? else {
        return None;
    };
    let (inner_s, inner_e, total_e) = scan_env_value(bytes, val_start)?;
    let inner = &text[inner_s..inner_e];
    let quoted = b"\"'".contains(&bytes[inner_s - 1]);
    if is_skip_value(inner, quoted) {
        return Some(WordMatch::Skip(total_e));
    }
    let masked = mask_scalar(inner);
    Some(WordMatch::Replace(
        inner_s,
        total_e,
        format!("{masked}{}", &text[inner_e..total_e]),
    ))
}

/// Masks uppercase `ENV_VAR=value` credential assignments.
pub(super) fn redact_env_assignments(text: &str) -> String {
    if !may_have_assignment_key(text) {
        return text.to_string();
    }
    scan_word_replacements(text, match_env_assign)
}

fn scan_password_quoted(bytes: &[u8], val_start: usize) -> Option<(usize, usize, usize)> {
    let close_end = match *bytes.get(val_start)? {
        b'"' => find_closing_quote(bytes, val_start + 1, b'"', 0, true)?,
        b'\'' => find_closing_single_quote(bytes, val_start + 1, true)?,
        _ => return None,
    };
    Some((val_start + 1, close_end - 1, close_end))
}

fn match_password_assign(text: &str, start: usize) -> Option<WordMatch> {
    let bytes = text.as_bytes();
    let key_end = take_while_end(bytes, start, u8::is_ascii_alphabetic);
    let lower = text[start..key_end].to_ascii_lowercase();
    if !has_word("password|passwd|pwd", &lower) || bytes.get(key_end).is_some_and(is_word_byte) {
        return None;
    }
    let (sep, val_start) = parse_assign_sep(text, key_end)?;
    let prefix = text[..start].trim_end_matches([' ', '\t']);
    let prefix = prefix
        .strip_suffix('-')
        .unwrap_or(prefix)
        .trim_end_matches([' ', '\t']);
    let (inner_s, inner_e, total_e) = if let Some(span) = scan_password_quoted(bytes, val_start) {
        span
    } else if !b"\"'#".contains(bytes.get(val_start)?)
        && (prefix.is_empty() || prefix.ends_with(['\n', '\r']))
    {
        let line = text[val_start..].split(['\n', '\r']).next()?;
        let end = val_start + plain_scalar(line).len();
        (val_start, end, end)
    } else {
        scan_env_value(bytes, val_start)?
    };
    let inner = &text[inner_s..inner_e];
    if (sep == b'=' && inner_s == val_start && inner.contains('&')) || inner.chars().count() < 4 {
        return None;
    }
    if is_non_secret_value(inner) {
        return Some(WordMatch::Skip(total_e));
    }
    Some(WordMatch::Replace(
        start,
        total_e,
        "[REDACTED_PASSWORD]".to_string(),
    ))
}

/// Masks `password`/`passwd`/`pwd` assignments with `[REDACTED_PASSWORD]`.
pub(super) fn redact_password_assignments(text: &str) -> String {
    if !may_have_password_key(text) {
        return text.to_string();
    }
    scan_word_replacements(text, match_password_assign)
}

fn strip_config_prefix(body: &str) -> Option<usize> {
    let bytes = body.as_bytes();
    let pos = take_while_end(bytes, 0, is_hspace);
    let rest = &body[pos..];
    if rest.is_empty() || rest.starts_with('#') || rest.starts_with("//") {
        return None;
    }
    let after = ["- ", "-\t", "export ", "export\t"]
        .iter()
        .find_map(|p| rest.starts_with(p).then_some(pos + p.len()));
    let next = after.map_or(pos, |idx| take_while_end(bytes, idx, is_hspace));
    (next < bytes.len()).then_some(next)
}

fn parse_config_key(body: &str, start: usize) -> Option<(&str, usize, bool)> {
    let bytes = body.as_bytes();
    if b"\"'".contains(&bytes[start]) {
        let close = find_closing_quote(bytes, start + 1, bytes[start], 0, false)?;
        return Some((&body[start + 1..close - 1], close, true));
    }
    (bytes[start].is_ascii_alphabetic() || bytes[start] == b'_').then(|| {
        let end = scan_key_end(bytes, start);
        (&body[start..end], end, false)
    })
}

fn parse_config_assign(body: &str) -> Option<(u8, usize)> {
    let (key, after_key, quoted) = parse_config_key(body, strip_config_prefix(body)?)?;
    let (sep, val_start) = parse_assign_sep(body, after_key)?;
    let block = body[val_start..].starts_with(['|', '>']);
    let skip = (quoted && sep != b'=' && !block) || (sep == b'=' && is_uppercase_env_key(key));
    (!skip && is_credential_key(key)).then_some((sep, val_start))
}

fn find_closing_single_quote(
    bytes: &[u8],
    body_start: usize,
    allow_newline: bool,
) -> Option<usize> {
    let mut iter = bytes.iter().enumerate().skip(body_start);
    while let Some((idx, &byte)) = iter.next() {
        match byte {
            b'\n' if !allow_newline => return None,
            b'\'' if bytes.get(idx + 1) == Some(&b'\'') => {
                let _ = iter.next();
            }
            b'\'' => return Some(idx + 1),
            _ => {}
        }
    }
    None
}

fn config_quoted_span(body: &str, val_start: usize, quote: u8) -> Option<(usize, usize)> {
    let close = if quote == b'\'' {
        find_closing_single_quote(body.as_bytes(), val_start + 1, false)?
    } else {
        find_closing_quote(body.as_bytes(), val_start + 1, quote, 0, false)?
    };
    let tail = body[close..].trim_start_matches([' ', '\t']);
    let ok = tail.is_empty() || tail.as_bytes().first().is_some_and(|b| b"#,;".contains(b));
    ok.then_some((val_start + 1, close - 1))
}

fn plain_scalar(rest: &str) -> &str {
    let bytes = rest.as_bytes();
    let cut = bytes
        .windows(2)
        .position(|w| is_hspace(&w[0]) && w[1] == b'#');
    rest[..cut.unwrap_or(rest.len())].trim_end_matches([' ', '\t'])
}

fn config_unquoted_span(body: &str, val_start: usize, sep: u8) -> Option<(usize, usize)> {
    let val = plain_scalar(&body[val_start..]);
    let ok =
        !val.is_empty() && (sep == b'=' || !val.as_bytes().iter().any(u8::is_ascii_whitespace));
    (ok && !is_code_expression(val, sep)).then_some((val_start, val_start + val.len()))
}

fn redact_config_line(line: &str, block: &mut Option<usize>) -> Option<String> {
    let body = line.trim_end_matches(['\r', '\n']);
    if let Some(indent) = *block {
        let content = body.trim_start_matches([' ', '\t']);
        if content.is_empty() {
            return None;
        }
        let depth = body.len() - content.len();
        if depth > indent {
            return Some(format!("{}***{}", &body[..depth], &line[body.len()..]));
        }
        *block = None;
    }
    let (sep, val_start) = parse_config_assign(body)?;
    let &first = body.as_bytes().get(val_start)?;
    if sep == b':' && matches!(first, b'|' | b'>') {
        *block = strip_config_prefix(body);
        return None;
    }
    let (s, e) = if b"#{[|>".contains(&first) {
        return None;
    } else if b"\"'".contains(&first) {
        config_quoted_span(body, val_start, first)?
    } else {
        config_unquoted_span(body, val_start, sep)?
    };
    let inner = &body[s..e];
    if is_non_secret_value(inner) {
        return None;
    }
    let (masked, end) = (mask_scalar(inner), &line[body.len()..]);
    Some(format!("{}{masked}{}{end}", &body[..s], &body[e..]))
}

/// Masks lowercase and mixed-case YAML, TOML, and INI credential assignments
/// (`api_key: ...`, `client_secret: ...`, `private_key: ...`, etc.).
pub(super) fn redact_config_assignments(text: &str) -> String {
    if !text.contains([':', '=']) {
        return text.to_string();
    }
    let mut block = None;
    text.split_inclusive('\n')
        .map(|line| redact_config_line(line, &mut block).unwrap_or_else(|| line.to_string()))
        .collect()
}

#[cfg(test)]
#[path = "credential_field_boundaries.rs"]
mod boundaries;
