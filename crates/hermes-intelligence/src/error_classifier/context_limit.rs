//! Quota-guarded context-window capacity extraction from provider error messages.
//!
//! Aligns with upstream `NousResearch/hermes-agent` `#171568`: extracts explicit
//! model context-window capacity while rejecting throughput quotas (TPM/RPM/tokens
//! per minute), output-token caps (`max_output_tokens`, `max_completion_tokens`),
//! byte caps, and current-usage counts.

use super::missing_model::{
    consume_any_word, consume_optional_connector, consume_optional_word, find_next_word,
    has_word_boundary_after, has_word_boundary_before, is_word_char, preceded_by_usage_qualifier,
    skip_spaces, take_ascii_digits, BYTE_UNITS,
};

const MIN_CONTEXT_WINDOW: u64 = 1024;
const MAX_CONTEXT_WINDOW: u64 = 10_000_000;

/// Throughput-quota and output-cap phrases that activate strict capacity parsing.
const QUOTA_OR_OUTPUT_PHRASES: &[&str] = &[
    "tpm",
    "rpm",
    "output limit",
    "output limits",
    "output token",
    "output tokens",
    "max_output_tokens",
    "max output tokens",
    "max_completion_tokens",
    "max completion tokens",
    "tokens per minute",
    "token per minute",
    "requests per minute",
    "request per minute",
];

/// Extract an explicit model context-window capacity from an API error message.
///
/// Rejects throughput quotas (TPM/RPM/tokens per minute), output-token caps
/// (`max_output_tokens`, `max_completion_tokens`), byte caps, and current-usage
/// counts unless an explicit model context-window capacity is also named.
#[must_use]
pub fn parse_context_limit_from_error(message: &str) -> Option<u64> {
    let lower = message.to_ascii_lowercase();
    if let Some(limit) = parse_model_len_limit(&lower) {
        return Some(limit);
    }
    if has_quota_or_output_cap_guard(&lower) {
        parse_strict_context_limit(&lower)
    } else {
        parse_general_context_limit(&lower)
    }
}

fn parse_model_len_limit(lower: &str) -> Option<u64> {
    for label in ["max_model_len", "maximum model length"] {
        let mut scan = 0;
        while let Some(idx) = find_next_word(lower, label, scan) {
            let pos = consume_optional_word(lower, idx + label.len(), "is");
            if let Some(limit) = parse_value_after_punct(lower, pos, b":=(") {
                return Some(limit);
            }
            scan = idx + 1;
        }
    }
    None
}

fn has_quota_or_output_cap_guard(lower: &str) -> bool {
    QUOTA_OR_OUTPUT_PHRASES
        .iter()
        .any(|p| find_next_word(lower, p, 0).is_some())
        || has_per_minute_slash(lower)
}

fn has_per_minute_slash(lower: &str) -> bool {
    for unit in ["tokens", "token", "requests", "request"] {
        let mut scan = 0;
        while let Some(idx) = find_next_word(lower, unit, scan) {
            let pos = skip_spaces(lower.as_bytes(), idx + unit.len());
            if lower.as_bytes().get(pos) == Some(&b'/')
                && consume_any_word(lower, pos + 1, &["minute", "min"]).is_some()
            {
                return true;
            }
            scan = idx + 1;
        }
    }
    false
}

fn parse_strict_context_limit(lower: &str) -> Option<u64> {
    parse_max_context_label(lower)
        .or_else(|| parse_context_limit_label(lower))
        .or_else(|| parse_clause_context_window(lower))
        .or_else(|| parse_prompt_too_long_cap(lower, false))
        .or_else(|| parse_prompt_too_long_cap(lower, true))
}

fn parse_max_context_label(lower: &str) -> Option<u64> {
    for prefix in ["maximum context", "max context"] {
        let mut scan = 0;
        while let Some(idx) = find_next_word(lower, prefix, scan) {
            let pos = consume_any_word(
                lower,
                idx + prefix.len(),
                &["length", "size", "window", "limit"],
            )
            .unwrap_or(idx + prefix.len());
            if let Some(limit) = parse_labeled_value(lower, pos) {
                return Some(limit);
            }
            scan = idx + 1;
        }
    }
    None
}

fn parse_context_limit_label(lower: &str) -> Option<u64> {
    let mut scan = 0;
    while let Some(idx) = find_next_word(lower, "context limit", scan) {
        if let Some(limit) = parse_labeled_value(lower, idx + "context limit".len()) {
            return Some(limit);
        }
        scan = idx + 1;
    }
    None
}

fn parse_clause_context_window(lower: &str) -> Option<u64> {
    let mut scan = 0;
    while let Some(idx) = find_next_word(lower, "context window", scan) {
        let before = lower.get(..idx).unwrap_or("").trim_end_matches([' ', '\t']);
        let before = before
            .strip_suffix("model")
            .filter(|p| p.as_bytes().last().is_none_or(|&b| !is_word_char(b)))
            .map_or(before, |p| p.trim_end_matches([' ', '\t']));
        let at_clause_start = before.is_empty() || before.ends_with(['.', ':', ';', ',', '\n']);
        if at_clause_start {
            if let Some(limit) = parse_labeled_value(lower, idx + "context window".len()) {
                return Some(limit);
            }
        }
        scan = idx + 1;
    }
    None
}

fn parse_prompt_too_long_cap(lower: &str, allow_bare_max: bool) -> Option<u64> {
    for prefix in ["prompt is too long", "prompt too long"] {
        let mut scan = 0;
        while let Some(idx) = find_next_word(lower, prefix, scan) {
            if let Some(limit) = match_prompt_cap_at(lower, idx, idx + prefix.len(), allow_bare_max)
            {
                return Some(limit);
            }
            scan = idx + 1;
        }
    }
    None
}

fn match_prompt_cap_at(
    lower: &str,
    span_start: usize,
    after_prefix: usize,
    allow_bare_max: bool,
) -> Option<u64> {
    let (limit_str, after_limit) = parse_prompt_comparison(lower, after_prefix)?;
    let end = match_prompt_cap_label(lower, after_limit, allow_bare_max)?;
    if !at_clause_end(lower.as_bytes(), end) {
        return None;
    }
    if allow_bare_max && number_echoed_outside(lower, limit_str, span_start, end) {
        return None;
    }
    parse_plausible_window(limit_str)
}

fn parse_prompt_comparison(lower: &str, after_prefix: usize) -> Option<(&str, usize)> {
    let bytes = lower.as_bytes();
    let colon = skip_spaces(bytes, after_prefix);
    if bytes.get(colon) != Some(&b':') {
        return None;
    }
    let (_, after_prompt_num) = take_ascii_digits(lower, skip_spaces(bytes, colon + 1))?;
    let gt = skip_spaces(
        bytes,
        consume_any_word(lower, after_prompt_num, &["tokens", "token"])?,
    );
    if bytes.get(gt) != Some(&b'>') {
        return None;
    }
    take_ascii_digits(lower, skip_spaces(bytes, gt + 1))
}

fn match_prompt_cap_label(lower: &str, after_limit: usize, allow_bare_max: bool) -> Option<usize> {
    if !allow_bare_max {
        let pos = consume_any_word(lower, after_limit, &["maximum context", "max context"])?;
        return Some(
            consume_any_word(lower, pos, &["length", "size", "window", "limit"]).unwrap_or(pos),
        );
    }
    consume_any_word(lower, after_limit, &["maximum", "max"])
}

fn number_echoed_outside(lower: &str, digits: &str, span_start: usize, span_end: usize) -> bool {
    let before = lower.get(..span_start).unwrap_or("");
    let after = lower.get(span_end..).unwrap_or("");
    find_next_word(before, digits, 0).is_some() || find_next_word(after, digits, 0).is_some()
}

fn parse_general_context_limit(lower: &str) -> Option<u64> {
    parse_max_or_limit_value(lower)
        .or_else(|| parse_context_noun_value(lower))
        .or_else(|| parse_number_before_labels(lower, true, &["context", "limit"]))
        .or_else(|| parse_gt_limit(lower))
        .or_else(|| parse_number_before_labels(lower, false, &["maximum", "max"]))
        .or_else(|| parse_supports_up_to(lower))
}

fn parse_max_or_limit_value(lower: &str) -> Option<u64> {
    for keyword in ["maximum", "max", "limit"] {
        let mut scan = 0;
        while let Some(idx) = find_next_word(lower, keyword, scan) {
            if !preceded_by_usage_qualifier(lower, idx) {
                let mut pos = consume_optional_word(lower, idx + keyword.len(), "context");
                pos = consume_any_word(lower, pos, &["length", "size", "window"]).unwrap_or(pos);
                if let Some(limit) = parse_labeled_value(lower, pos) {
                    return Some(limit);
                }
            }
            scan = idx + 1;
        }
    }
    None
}

fn parse_context_noun_value(lower: &str) -> Option<u64> {
    for phrase in ["context length", "context size", "context window"] {
        let mut scan = 0;
        while let Some(idx) = find_next_word(lower, phrase, scan) {
            if !preceded_by_usage_qualifier(lower, idx) {
                if let Some(limit) = parse_labeled_value(lower, idx + phrase.len()) {
                    return Some(limit);
                }
            }
            scan = idx + 1;
        }
    }
    None
}

fn parse_number_before_labels(lower: &str, allow_token_word: bool, labels: &[&str]) -> Option<u64> {
    let bytes = lower.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        if bytes[pos].is_ascii_digit() && has_word_boundary_before(bytes, pos) {
            let (digits, after_num) = take_ascii_digits(lower, pos)?;
            let check_pos = if allow_token_word {
                consume_any_word(lower, after_num, &["tokens", "token"]).unwrap_or(after_num)
            } else {
                after_num
            };
            if consume_any_word(lower, check_pos, labels).is_some() {
                if let Some(limit) = parse_plausible_window(digits) {
                    return Some(limit);
                }
            }
            pos = after_num;
        } else {
            pos += 1;
        }
    }
    None
}

fn parse_gt_limit(lower: &str) -> Option<u64> {
    let mut scan = 0;
    while let Some(rel) = lower.get(scan..).and_then(|s| s.find('>')) {
        if let Some(limit) = match_gt_limit_at(lower, scan + rel + 1) {
            return Some(limit);
        }
        scan = scan + rel + 1;
    }
    None
}

fn match_gt_limit_at(lower: &str, start: usize) -> Option<u64> {
    let pos = skip_spaces(lower.as_bytes(), start);
    let (digits, after_num) = take_ascii_digits(lower, pos)?;
    consume_any_word(
        lower,
        after_num,
        &["maximum", "max", "limit", "tokens", "token"],
    )?;
    parse_plausible_window(digits)
}

fn parse_supports_up_to(lower: &str) -> Option<u64> {
    for verb in ["supports", "support"] {
        let mut scan = 0;
        while let Some(idx) = find_next_word(lower, verb, scan) {
            if let Some(limit) = match_supports_up_to_at(lower, idx + verb.len()) {
                return Some(limit);
            }
            scan = idx + 1;
        }
    }
    None
}

fn match_supports_up_to_at(lower: &str, start: usize) -> Option<u64> {
    let pos = consume_optional_word(lower, start, "only");
    let after_up_to = consume_any_word(lower, pos, &["up to"])?;
    let (digits, after_num) = take_ascii_digits(lower, skip_spaces(lower.as_bytes(), after_up_to))?;
    if consume_any_word(lower, after_num, BYTE_UNITS).is_some() {
        return None;
    }
    parse_plausible_window(digits)
}

fn parse_labeled_value(lower: &str, pos: usize) -> Option<u64> {
    let pos = consume_optional_connector(lower, pos);
    parse_value_after_punct(lower, pos, b":=")
}

fn parse_value_after_punct(lower: &str, pos: usize, punct: &[u8]) -> Option<u64> {
    let bytes = lower.as_bytes();
    let mut cur = skip_spaces(bytes, pos);
    if bytes.get(cur).is_some_and(|b| punct.contains(b)) {
        cur = skip_spaces(bytes, cur + 1);
    }
    let (digits, after_num) = take_ascii_digits(lower, cur)?;
    if !has_word_boundary_after(bytes, after_num)
        || consume_any_word(lower, after_num, BYTE_UNITS).is_some()
    {
        return None;
    }
    parse_plausible_window(digits)
}

fn parse_plausible_window(digits: &str) -> Option<u64> {
    if digits.len() < 4 {
        return None;
    }
    let value: u64 = digits.parse().ok()?;
    (MIN_CONTEXT_WINDOW..=MAX_CONTEXT_WINDOW)
        .contains(&value)
        .then_some(value)
}

fn at_clause_end(bytes: &[u8], pos: usize) -> bool {
    bytes
        .get(skip_spaces(bytes, pos))
        .is_none_or(|b| matches!(b, b'.' | b';' | b',' | b'\n'))
}
