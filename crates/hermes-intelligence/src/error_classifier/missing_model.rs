//! Detection of provider errors stating the requested model is unavailable,
//! plus shared ASCII word and token scanning primitives for `error_classifier`.
//!
//! Aligns with upstream `NousResearch/hermes-agent` `#171870`: handles quoted
//! and unquoted model identifiers between `"model"` and `"not found"`,
//! standard missing-model phrases, and OpenRouter 404 tool-use endpoint errors.

/// Byte-size unit suffixes for whole-token matching across classifier modules.
pub(super) const BYTE_UNITS: &[&str] = &["bytes", "byte", "kib", "mib", "gib", "kb", "mb", "gb"];

/// Qualifiers identifying a current usage count rather than a model capacity.
const USAGE_QUALIFIERS: &[&str] = &["current", "your", "used", "actual", "requested", "input"];

/// Phrases that may be followed by a missing model identifier.
const SUFFIX_ID_PHRASES: &[&str] = &[
    "model not found",
    "model_not_found",
    "no such model",
    "invalid model",
    "unknown model",
    "unsupported model",
];

/// Phrases indicating a missing or unavailable model without an adjacent ID.
const STANDALONE_PHRASES: &[&str] = &[
    "model was not found",
    "model is not found",
    "model does not exist",
    "no endpoints found that support tool use",
    "openrouter catalog",
    "model is no longer free",
];

/// Missing-model suffixes valid after `model <id>`.
const AFTER_MODEL_SUFFIXES: &[&str] = &[
    "not found",
    "was not found",
    "is not found",
    "does not exist",
    "is not a valid model",
    "is no longer free",
];

/// Common English words that must not be extracted as an unquoted model ID.
const NON_MODEL_WORDS: &[&str] = &[
    "a",
    "an",
    "available",
    "check",
    "config",
    "does",
    "endpoint",
    "endpoints",
    "error",
    "file",
    "for",
    "found",
    "given",
    "id",
    "in",
    "input",
    "is",
    "it",
    "message",
    "model",
    "name",
    "not",
    "on",
    "output",
    "parameter",
    "parameters",
    "path",
    "please",
    "prompt",
    "provider",
    "requested",
    "response",
    "selected",
    "server",
    "specified",
    "that",
    "the",
    "this",
    "tool",
    "try",
    "was",
];

/// Return the missing model identifier or matched diagnostic phrase if
/// `message` reports that the requested model is not served by the endpoint.
#[must_use]
pub fn names_missing_model(message: &str) -> Option<String> {
    let lower = message.to_ascii_lowercase();
    find_model_between_words(message, &lower)
        .or_else(|| find_not_valid_model(message, &lower))
        .or_else(|| find_suffix_id_phrase(message, &lower))
        .or_else(|| find_standalone_phrase(&lower))
}

fn find_model_between_words(message: &str, lower: &str) -> Option<String> {
    let mut start = 0;
    while let Some(idx) = find_next_word(lower, "model", start) {
        if let Some(id) = match_after_model_keyword(message, lower, idx + "model".len()) {
            return Some(id);
        }
        start = idx + 1;
    }
    None
}

fn match_after_model_keyword(message: &str, lower: &str, after_model: usize) -> Option<String> {
    let pos = skip_model_separator(lower.as_bytes(), after_model)?;
    if let Some((id, after_quote)) = extract_quoted_token(message, pos) {
        return has_missing_suffix(lower, after_quote).then_some(id);
    }
    let (token, after_token) = extract_unquoted_token(message, pos)?;
    let token_lower = token.to_ascii_lowercase();
    if !is_plausible_model_id(&token_lower) {
        return None;
    }
    has_missing_suffix(lower, after_token).then(|| token.to_string())
}

fn find_not_valid_model(message: &str, lower: &str) -> Option<String> {
    let phrase = "is not a valid model";
    let idx = find_next_word(lower, phrase, 0)?;
    Some(extract_id_before(message, idx).unwrap_or_else(|| phrase.to_string()))
}

fn find_suffix_id_phrase(message: &str, lower: &str) -> Option<String> {
    for &phrase in SUFFIX_ID_PHRASES {
        if let Some(idx) = find_next_word(lower, phrase, 0) {
            let after = idx + phrase.len();
            return Some(extract_id_after(message, after).unwrap_or_else(|| phrase.to_string()));
        }
    }
    None
}

fn find_standalone_phrase(lower: &str) -> Option<String> {
    STANDALONE_PHRASES
        .iter()
        .find(|&&phrase| find_next_word(lower, phrase, 0).is_some())
        .map(|&phrase| phrase.to_string())
}

fn skip_model_separator(bytes: &[u8], mut pos: usize) -> Option<usize> {
    let start = pos;
    if bytes.get(pos) == Some(&b':') {
        pos += 1;
    }
    pos = skip_spaces(bytes, pos);
    (pos > start).then_some(pos)
}

fn has_missing_suffix(lower: &str, pos: usize) -> bool {
    consume_any_word(lower, pos, AFTER_MODEL_SUFFIXES).is_some()
}

fn extract_quoted_token(message: &str, pos: usize) -> Option<(String, usize)> {
    let bytes = message.as_bytes();
    let quote = *bytes.get(pos)?;
    if !matches!(quote, b'\'' | b'"' | b'`') {
        return None;
    }
    let inner_start = pos + 1;
    let rest = message.get(inner_start..)?;
    let close_rel = rest.find(|ch: char| ch == char::from(quote) || ch == '\n')?;
    if bytes.get(inner_start + close_rel) != Some(&quote) {
        return None;
    }
    let raw = rest.get(..close_rel)?.trim();
    (!raw.is_empty()).then(|| (raw.to_string(), inner_start + close_rel + 1))
}

fn extract_unquoted_token(message: &str, pos: usize) -> Option<(&str, usize)> {
    let rest = message.get(pos..)?;
    let len = rest
        .find(|ch: char| {
            ch.is_ascii_whitespace() || matches!(ch, ',' | ';' | ')' | ']' | '}' | '"' | '\'' | '`')
        })
        .unwrap_or(rest.len());
    let trimmed = rest.get(..len)?.trim_end_matches(['.', ':']);
    (!trimmed.is_empty()).then_some((trimmed, pos + len))
}

fn extract_id_after(message: &str, mut pos: usize) -> Option<String> {
    let bytes = message.as_bytes();
    while matches!(bytes.get(pos), Some(b' ' | b'\t' | b':' | b'=' | b'-')) {
        pos += 1;
    }
    if let Some((quoted, _)) = extract_quoted_token(message, pos) {
        return Some(quoted);
    }
    let (token, _) = extract_unquoted_token(message, pos)?;
    let lower = token.to_ascii_lowercase();
    is_plausible_model_id(&lower).then(|| token.to_string())
}

fn extract_id_before(message: &str, phrase_start: usize) -> Option<String> {
    let prefix = message.get(..phrase_start)?.trim_end_matches([' ', '\t']);
    let last = *prefix.as_bytes().last()?;
    if matches!(last, b'\'' | b'"' | b'`') {
        return extract_quoted_before(prefix, last);
    }
    let token = prefix
        .rsplit_once(|ch: char| ch.is_ascii_whitespace() || matches!(ch, '(' | '[' | '{'))
        .map_or(prefix, |(_, tail)| tail)
        .trim_start_matches([':', '=']);
    let lower = token.to_ascii_lowercase();
    is_plausible_model_id(&lower).then(|| token.to_string())
}

fn extract_quoted_before(prefix: &str, quote: u8) -> Option<String> {
    let without_close = prefix.get(..prefix.len() - 1)?;
    let open = without_close.rfind(|ch: char| ch == char::from(quote) || ch == '\n')?;
    if without_close.as_bytes().get(open) != Some(&quote) {
        return None;
    }
    let candidate = without_close.get(open + 1..)?.trim();
    (!candidate.is_empty()).then(|| candidate.to_string())
}

fn is_plausible_model_id(token_lower: &str) -> bool {
    !token_lower.is_empty()
        && !NON_MODEL_WORDS.contains(&token_lower)
        && token_lower.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':' | b'@' | b'+')
        })
}

// ---------------------------------------------------------------------------
// Shared ASCII scanning primitives
// ---------------------------------------------------------------------------

pub(super) fn find_next_word(haystack: &str, needle: &str, mut start: usize) -> Option<usize> {
    let bytes = haystack.as_bytes();
    while let Some(rel) = haystack.get(start..).and_then(|s| s.find(needle)) {
        let idx = start + rel;
        let end = idx + needle.len();
        if has_word_boundary_before(bytes, idx) && has_word_boundary_after(bytes, end) {
            return Some(idx);
        }
        start = idx + 1;
    }
    None
}

pub(super) fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub(super) fn has_word_boundary_before(bytes: &[u8], idx: usize) -> bool {
    idx.checked_sub(1)
        .and_then(|prev| bytes.get(prev))
        .is_none_or(|&b| !is_word_char(b))
}

pub(super) fn has_word_boundary_after(bytes: &[u8], idx: usize) -> bool {
    bytes.get(idx).is_none_or(|&b| !is_word_char(b))
}

pub(super) fn skip_spaces(bytes: &[u8], mut pos: usize) -> usize {
    while matches!(bytes.get(pos), Some(b' ' | b'\t')) {
        pos += 1;
    }
    pos
}

pub(super) fn consume_optional_word(lower: &str, pos: usize, word: &str) -> usize {
    consume_any_word(lower, pos, &[word]).unwrap_or(pos)
}

pub(super) fn consume_optional_connector(lower: &str, pos: usize) -> usize {
    let after = consume_any_word(lower, pos, &["is", "of"]).unwrap_or(pos);
    let cur = skip_spaces(lower.as_bytes(), after);
    if lower.as_bytes().get(cur) == Some(&b':') {
        cur + 1
    } else {
        after
    }
}

pub(super) fn consume_any_word(lower: &str, pos: usize, words: &[&str]) -> Option<usize> {
    let start = skip_spaces(lower.as_bytes(), pos);
    let tail = lower.get(start..)?;
    let bytes = lower.as_bytes();
    for &word in words {
        if tail.starts_with(word) && has_word_boundary_after(bytes, start + word.len()) {
            return Some(start + word.len());
        }
    }
    None
}

pub(super) fn take_ascii_digits(lower: &str, start: usize) -> Option<(&str, usize)> {
    let bytes = lower.as_bytes();
    let mut end = start;
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    (end > start)
        .then(|| lower.get(start..end).map(|digits| (digits, end)))
        .flatten()
}

pub(super) fn preceded_by_usage_qualifier(lower: &str, idx: usize) -> bool {
    let before = lower.get(..idx).unwrap_or("").trim_end_matches([' ', '\t']);
    let last_word = before
        .rsplit(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .next()
        .unwrap_or("");
    USAGE_QUALIFIERS.contains(&last_word)
}

pub(super) fn skip_colon_or_spaces(bytes: &[u8], pos: usize) -> Option<usize> {
    if bytes.get(pos) == Some(&b':') {
        return Some(skip_spaces(bytes, pos + 1));
    }
    let next = skip_spaces(bytes, pos);
    (next > pos).then_some(next)
}

pub(super) fn consume_optional_number(lower: &str, pos: usize) -> usize {
    let bytes = lower.as_bytes();
    let mut cur = skip_spaces(bytes, pos);
    if bytes.get(cur) == Some(&b':') {
        cur = skip_spaces(bytes, cur + 1);
    }
    take_ascii_digits(lower, cur).map_or(pos, |(_, end)| end)
}

pub(super) fn skip_decimal_number(bytes: &[u8], mut pos: usize) -> usize {
    while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
        pos += 1;
    }
    if bytes.get(pos) == Some(&b'.') && bytes.get(pos + 1).is_some_and(u8::is_ascii_digit) {
        pos += 1;
        while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
    }
    pos
}

pub(super) fn skip_comma_number(bytes: &[u8], mut pos: usize) -> usize {
    while bytes
        .get(pos)
        .is_some_and(|b| b.is_ascii_digit() || *b == b',')
    {
        pos += 1;
    }
    pos
}
