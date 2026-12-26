// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Byte-cap routing and response-size masking for LLM API error messages.
//!
//! Aligns with upstream `NousResearch/hermes-agent` `#171802` and `#171261`.

use super::missing_model::{
    consume_any_word, consume_optional_number, consume_optional_word, has_word_boundary_after,
    has_word_boundary_before, preceded_by_usage_qualifier, skip_colon_or_spaces, skip_comma_number,
    skip_decimal_number, skip_spaces, take_ascii_digits, word_indices, BYTE_UNITS,
};
use super::ErrorCategory;

/// Prefixes where a `response` cap still belongs to request history or a shared cap.
const EXCLUDED_RESPONSE_PREFIXES: &[&str] = &[
    "tool ",
    "function ",
    "function_response.",
    "request/",
    "request and ",
    "request or ",
];

/// Subjects following `response` in a response-size error.
const RESPONSE_SUBJECTS: &[&str] = &[
    "content-length",
    "content length",
    "payload",
    "body",
    "size",
];

/// Overflow suffixes valid after a response-size subject.
const RESPONSE_OVERFLOW_SUFFIXES: &[&str] = &[
    "exceeds the limit",
    "exceed the limit",
    "exceeded the limit",
    "exceeds",
    "exceeded",
    "exceed",
    "too large",
    "too big",
    "larger than",
];

/// Output-token-cap labels masked before request-size and context checks.
const OUTPUT_TOKEN_CAP_PHRASES: &[&str] = &[
    "max_output_tokens",
    "max output tokens",
    "maximum output tokens",
    "max_completion_tokens",
    "max completion tokens",
    "maximum completion tokens",
    "output token limit",
    "output tokens limit",
    "response token limit",
    "response tokens limit",
    "model output limit",
    "output limits",
    "output limit",
];

const OUTPUT_LIMIT_REFUSALS: &[&str] = &[
    "reached",
    "must not exceed",
    "cannot exceed",
    "must be less than",
    "must be at most",
];

/// Literal request-body byte-cap phrases (excluding bare `error code: 413`).
const PAYLOAD_LITERAL_PHRASES: &[&str] = &[
    "request entity too large",
    "payload too large",
    "request_too_large",
    "request exceeds the maximum size",
];

/// Per-image byte, dimension, tile-patch, or base64-string limit phrases.
const IMAGE_TOO_LARGE_PHRASES: &[&str] = &[
    "image exceeds",
    "image too large",
    "image_too_large",
    "image size exceeds",
    "image size is too large",
    "image size too large",
    "image size is too big",
    "image size too big",
    "image size limit",
    "image size must be",
    "max image size",
    "maximum image size",
    "image dimensions exceed",
    "dimensions exceed max allowed size",
    "max allowed size: 8000",
    "media exceeds",
    "media too large",
    "patches after processing",
    "streamreadconstraints.getmaxstringlength",
];

/// Explicit context-window overflow phrases.
const CONTEXT_OVERFLOW_PHRASES: &[&str] = &[
    "context_length_exceeded",
    "context length",
    "context window",
    "maximum context",
    "token limit",
    "prompt is too long",
    "input is too long",
    "too many tokens",
    "max_model_len",
    "maximum model length",
    "reduce the length",
    "maximum size allowed for max_tokens",
];

/// Rate-limit phrases used on 413 classification paths.
const RATE_LIMIT_PHRASES: &[&str] = &[
    "rate_limit",
    "rate limit",
    "too many requests",
    "try again in",
];

/// Match a standalone HTTP status in lowercased provider text. Ignore identifiers,
/// decimal and grouped numbers, ports and byte or token counts.
#[must_use]
pub fn has_http_status(lower: &str, code: &str) -> bool {
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    lower.match_indices(code).any(|(start, _)| {
        let end = start + code.len();
        let mut left = lower[..start].chars().rev();
        let mut right = lower[end..].chars();
        let (before, after) = (left.next(), right.next());
        let (prev, next) = (left.next(), right.next());
        let in_number = (matches!(before, Some('.' | ','))
            && prev.is_some_and(|c| c.is_ascii_digit()))
            || (matches!(after, Some('.' | ',')) && next.is_some_and(|c| c.is_ascii_digit()));
        let in_id = (before == Some('-') && word(prev))
            || (after == Some('-') && word(next) && !has_reason_phrase(code, &lower[end + 1..]));
        let is_port = before == Some(':')
            && (word(prev) || prev == Some(']'))
            && !["status:", "status_code:", "code:", "http:", "error:"]
                .iter()
                .any(|label| {
                    lower[..start].strip_suffix(label).is_some_and(|prefix| {
                        prefix.is_empty() || prefix.ends_with(char::is_whitespace)
                    })
                });
        !(word(before)
            || word(after)
            || in_number
            || in_id
            || is_port
            || starts_with_unit_word(lower, end, code))
    })
}

fn has_reason_phrase(code: &str, suffix: &str) -> bool {
    reqwest::StatusCode::from_bytes(code.as_bytes())
        .ok()
        .and_then(|status| status.canonical_reason())
        .is_some_and(|reason| {
            suffix
                .get(..reason.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(reason))
                && has_word_boundary_after(suffix.as_bytes(), reason.len())
                && suffix.as_bytes().get(reason.len()) != Some(&b'-')
        })
}

/// Mask response-size and output-token-limit complaints in `lower`.
///
/// Returns `(masked_text, has_response_cap)` where `has_response_cap` is `true`
/// when a response-size overflow or output-token cap was detected.
pub(crate) fn mask_response_size_complaints(lower: &str) -> (String, bool) {
    let (after_response, response_cap) = mask_response_subjects(lower);
    let (after_output, output_cap) = mask_output_token_caps(after_response);
    (after_output, response_cap || output_cap)
}

/// Classify an HTTP 413 error by what the refusal actually caps.
pub(crate) fn classify_413(lower: &str) -> ErrorCategory {
    if is_image_too_large(lower) {
        return ErrorCategory::ImageTooLarge;
    }
    let has_byte_cap = has_byte_quantity(lower)
        || has_request_size_bytes_overflow(lower)
        || (has_payload_literal(lower) && !has_non_byte_max_size(lower));
    if has_byte_cap {
        return ErrorCategory::PayloadTooLarge;
    }
    if has_token_cap_signal(lower) {
        return ErrorCategory::ContextTooLong;
    }
    if RATE_LIMIT_PHRASES.iter().any(|p| lower.contains(p)) {
        return ErrorCategory::RateLimit {
            retry_after_secs: None,
        };
    }
    ErrorCategory::PayloadTooLarge
}

/// Return `true` when `lower` reports a per-image byte or dimension limit.
pub(crate) fn is_image_too_large(lower: &str) -> bool {
    IMAGE_TOO_LARGE_PHRASES.iter().any(|p| lower.contains(p))
}

/// Return `true` when `masked` reports a request-body byte-size limit.
pub(crate) fn is_request_payload_too_large(masked: &str) -> bool {
    if has_request_size_bytes_overflow(masked) {
        return true;
    }
    let literal_match = has_payload_literal(masked)
        && !has_token_cap_signal(masked)
        && !has_non_byte_max_size(masked);
    literal_match || is_byte_size_limit_message(masked)
}

/// Return `true` when `masked` reports a context-window or input-token limit.
pub(crate) fn is_context_too_long(masked: &str) -> bool {
    if CONTEXT_OVERFLOW_PHRASES
        .iter()
        .any(|p| has_unqualified_context_phrase(masked, p))
    {
        return true;
    }
    has_token_cap_signal(masked) && has_request_token_overflow_subject(masked)
}

// ---------------------------------------------------------------------------
// Response-size & output-token masking (#171802)
// ---------------------------------------------------------------------------

fn mask_response_subjects(lower: &str) -> (String, bool) {
    let mut out = String::with_capacity(lower.len());
    let mut cursor = 0;
    let mut has_cap = false;

    for idx in word_indices(lower, "response") {
        if let Some((span_end, overflow)) = match_response_span(lower, idx) {
            out.push_str(lower.get(cursor..idx).unwrap_or(""));
            out.push(' ');
            has_cap |= overflow;
            cursor = span_end;
        }
    }
    out.push_str(lower.get(cursor..).unwrap_or(""));
    (out, has_cap)
}

fn match_response_span(lower: &str, idx: usize) -> Option<(usize, bool)> {
    let prefix = lower.get(..idx).unwrap_or("");
    if EXCLUDED_RESPONSE_PREFIXES
        .iter()
        .any(|exc| prefix.ends_with(exc))
    {
        return None;
    }
    let pos = skip_colon_or_spaces(lower.as_bytes(), idx + "response".len())?;
    let pos = consume_optional_word(lower, pos, "decoded");
    let pos = consume_any_word(lower, pos, RESPONSE_SUBJECTS)?;
    let pos = consume_optional_word(lower, pos, "size");
    let pos = consume_optional_word(lower, pos, "is");
    let pos = consume_optional_number(lower, pos);
    match consume_any_word(lower, pos, RESPONSE_OVERFLOW_SUFFIXES) {
        Some(end) => Some((end, true)),
        None => Some((pos, false)),
    }
}

fn mask_output_token_caps(mut current: String) -> (String, bool) {
    let mut refused = false;
    for &phrase in OUTPUT_TOKEN_CAP_PHRASES {
        let mut out = String::new();
        let mut cursor = 0;
        for idx in word_indices(&current, phrase) {
            let end = consume_output_value_tail(&current, idx + phrase.len());
            // Hide metadata from request-token matching. Only a refusal attached
            // to this field can override the default handling of a 413.
            refused |= output_limit_refused(&current, idx, phrase, end);
            out.push_str(&current[cursor..idx]);
            out.push(' ');
            cursor = end;
        }
        if !out.is_empty() {
            out.push_str(&current[cursor..]);
            current = out;
        }
    }
    (current, refused)
}

fn output_limit_refused(text: &str, idx: usize, phrase: &str, end: usize) -> bool {
    let before = text[..idx].trim_end();
    let after = text[end..].trim_start();
    let value = text[idx + phrase.len()..end].trim();
    let has_value = value.bytes().any(|b| b.is_ascii_digit());
    matches!(
        before.split_ascii_whitespace().next_back(),
        Some("exceeded" | "reached")
    ) || consume_any_word(after, 0, RESPONSE_OVERFLOW_SUFFIXES).is_some()
        || consume_any_word(after, 0, OUTPUT_LIMIT_REFUSALS).is_some()
        || after.starts_with("must be <")
        || after.starts_with("<=")
        || (has_value && after.starts_with('>'))
        || (before.is_empty()
            && phrase == "output limit"
            && has_value
            && (matches!(after, "" | ".") || after.starts_with(". current context ")))
}

fn consume_output_value_tail(text: &str, mut pos: usize) -> usize {
    pos = consume_any_word(text, pos, &["is", "of"]).unwrap_or(pos);
    let start = skip_spaces(text.as_bytes(), pos);
    if text.as_bytes().get(start) == Some(&b'(') {
        let end = consume_optional_number(text, start + 1);
        if text.as_bytes().get(end) == Some(&b')') {
            return end + 1;
        }
    }
    let after_num = consume_optional_number(text, pos);
    if after_num == pos {
        return pos;
    }
    consume_any_word(text, after_num, &["tokens", "token"]).unwrap_or(after_num)
}

// ---------------------------------------------------------------------------
// Byte-cap & 413/400 helpers (#171261)
// ---------------------------------------------------------------------------

fn has_payload_literal(lower: &str) -> bool {
    PAYLOAD_LITERAL_PHRASES.iter().any(|p| lower.contains(p))
}

fn has_byte_overflow_verb(lower: &str) -> bool {
    lower.contains("exceed")
        || lower.contains("too large")
        || lower.contains("too big")
        || lower.contains("payload is below")
}

fn has_byte_quantity(lower: &str) -> bool {
    scan_numbers(lower, skip_decimal_number, |end| {
        consume_any_word(lower, end, BYTE_UNITS).is_some()
    })
}

fn has_numeric_token_count(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    scan_numbers(lower, skip_comma_number, |mut end| {
        if matches!(bytes.get(end), Some(b'k' | b'm')) {
            end += 1;
        }
        consume_any_word(lower, end, &["tokens", "token"]).is_some()
    })
}

fn scan_numbers(
    lower: &str,
    skip_num: fn(&[u8], usize) -> usize,
    predicate: impl Fn(usize) -> bool,
) -> bool {
    let bytes = lower.as_bytes();
    let mut end = 0;
    for (pos, byte) in bytes.iter().enumerate() {
        if pos >= end && byte.is_ascii_digit() && has_word_boundary_before(bytes, pos) {
            end = skip_num(bytes, pos);
            if predicate(end) {
                return true;
            }
        }
    }
    false
}

fn has_request_size_bytes_overflow(lower: &str) -> bool {
    let Some(req) = extract_labeled_bytes_count(lower, "requestsize(bytes)") else {
        return false;
    };
    let Some(limit) = extract_labeled_bytes_count(lower, "limit(bytes)") else {
        return false;
    };
    req > limit
}

fn extract_labeled_bytes_count(lower: &str, label: &str) -> Option<u64> {
    let idx = lower.find(label)?;
    let bytes = lower.as_bytes();
    let mut pos = skip_spaces(bytes, idx + label.len());
    if matches!(bytes.get(pos), Some(b':' | b'=')) {
        pos = skip_spaces(bytes, pos + 1);
    }
    let (digits, _) = take_ascii_digits(lower, pos)?;
    digits.parse::<u64>().ok()
}

fn has_token_cap_signal(lower: &str) -> bool {
    const PHRASES: &[&str] = &[
        "(tpm)",
        "tokens per minute",
        "token per minute",
        "tokens/min",
        "token/min",
        "tokens /min",
        "tokens / min",
        "token limit",
        "tokens limit",
        "too many tokens",
        "prompt is too long",
        "context length",
        "context size",
        "maximum context",
    ];
    PHRASES.iter().any(|p| lower.contains(p)) || has_numeric_token_count(lower)
}

fn has_non_byte_max_size(lower: &str) -> bool {
    word_indices(lower, "maximum size allowed for")
        .next()
        .is_some()
        || word_indices(lower, "maximum size of")
            .any(|idx| has_non_byte_unit_after(lower, idx + "maximum size of".len()))
}

fn has_non_byte_unit_after(lower: &str, start: usize) -> bool {
    let num_start = skip_spaces(lower.as_bytes(), start);
    let Some((_, after_num)) = take_ascii_digits(lower, num_start) else {
        return false;
    };
    let unit_start = skip_spaces(lower.as_bytes(), after_num);
    let is_alpha = lower
        .as_bytes()
        .get(unit_start)
        .is_some_and(u8::is_ascii_alphabetic);
    is_alpha && consume_any_word(lower, unit_start, BYTE_UNITS).is_none()
}

fn is_byte_size_limit_message(lower: &str) -> bool {
    if !has_byte_overflow_verb(lower) || has_token_cap_signal(lower) {
        return false;
    }
    if has_byte_size_subject(lower) {
        return true;
    }
    let has_content_length = lower.contains("content length") || lower.contains("content-length");
    has_content_length && has_request_or_byte_word(lower)
}

fn has_byte_size_subject(lower: &str) -> bool {
    const SIZE_SUBJECTS: &[&str] = &[
        "request size",
        "requestsize",
        "request body size",
        "request payload size",
        "body size",
        "payload size",
        "tool response size",
        "function response size",
        "function_response.response payload",
        "request/response size",
        "request and response size",
        "request or response size",
    ];
    const BODY_SUBJECTS: &[&str] = &["request body", "request payload", "payload"];
    lower.contains("make sure your payload is below")
        || has_body_exceeds_bytes(lower)
        || has_message_size_exceeds_bytes(lower)
        || has_subject_with_verbs(
            lower,
            SIZE_SUBJECTS,
            &["exceeds", "exceeded", "exceed", "too large", "too big"],
        )
        || has_subject_with_verbs(lower, BODY_SUBJECTS, &["too large", "too big"])
}

fn has_subject_with_verbs(lower: &str, subjects: &[&str], verbs: &[&str]) -> bool {
    subjects.iter().any(|&subject| {
        word_indices(lower, subject).any(|idx| {
            let after = consume_optional_word(lower, idx + subject.len(), "is");
            consume_any_word(lower, after, verbs).is_some()
        })
    })
}

fn has_body_exceeds_bytes(lower: &str) -> bool {
    for prefix in ["decoded body exceeds", "request body exceeds"] {
        for idx in word_indices(lower, prefix) {
            let after = skip_spaces(lower.as_bytes(), idx + prefix.len());
            if take_ascii_digits(lower, after).is_some_and(|(_, num_end)| {
                consume_any_word(lower, num_end, &["bytes", "byte"]).is_some()
            }) {
                return true;
            }
        }
    }
    false
}

fn has_message_size_exceeds_bytes(lower: &str) -> bool {
    word_indices(lower, "the message size")
        .any(|idx| message_size_exceeds_bytes_at(lower, idx + "the message size".len()).is_some())
}

fn message_size_exceeds_bytes_at(lower: &str, start: usize) -> Option<()> {
    let bytes = lower.as_bytes();
    let mut pos = skip_spaces(bytes, start);
    if bytes.get(pos) == Some(&b'(') {
        pos = skip_spaces(bytes, pos + lower.get(pos..)?.find(')')? + 1);
    }
    pos = consume_optional_word(lower, pos, "is");
    let after_verb = consume_any_word(lower, pos, &["exceeds", "exceeded", "exceed"])?;
    let num_start = skip_spaces(bytes, after_verb);
    let num_end = skip_decimal_number(bytes, num_start);
    (num_end > num_start && consume_any_word(lower, num_end, BYTE_UNITS).is_some()).then_some(())
}

fn has_request_or_byte_word(lower: &str) -> bool {
    lower
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|tok| matches!(tok, "request" | "requestsize" | "byte" | "bytes"))
}

fn has_unqualified_context_phrase(masked: &str, phrase: &str) -> bool {
    if !matches!(phrase, "context length" | "context window") {
        return masked.contains(phrase);
    }
    word_indices(masked, phrase).any(|idx| !preceded_by_usage_qualifier(masked, idx))
}

fn has_request_token_overflow_subject(masked: &str) -> bool {
    const SUBJECTS: &[&str] = &["request", "prompt", "input", "body", "payload", "max size"];
    SUBJECTS.iter().any(|s| masked.contains(s)) && has_byte_overflow_verb(masked)
}

fn starts_with_unit_word(lower: &str, pos: usize, code: &str) -> bool {
    if matches!(code, "401" | "403")
        && consume_any_word(
            lower,
            pos,
            &[
                "token expired",
                "token has expired",
                "token revoked",
                "token invalid",
            ],
        )
        .is_some()
    {
        return false;
    }
    consume_any_word(lower, pos, BYTE_UNITS).is_some()
        || consume_any_word(lower, pos, &["tokens", "token"]).is_some()
}
