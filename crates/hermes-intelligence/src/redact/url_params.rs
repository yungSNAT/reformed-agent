// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! URL query, fragment and form parameter redaction helpers.

use regex::Regex;
use std::sync::LazyLock;

static URL_WITH_PARAMS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(https?|wss?|ftp)://([^\s/?#]+)([^\s?#]*)(?:\?([^\s#]*)(?:#(\S*))?|#(\S+))"#,
    )
    .unwrap()
});

/// Decodes percent-encoding to a fixed point in O(n) time (`%5B`, `%255B`, etc.).
fn decode_percent_fixed_point(input: &str) -> String {
    let mut out = Vec::with_capacity(input.len());
    for &b in input.as_bytes() {
        out.push(b);
        while out.len() >= 3 && out[out.len() - 3] == b'%' {
            let len = out.len();
            let (Some(hi), Some(lo)) = (
                (out[len - 2] as char).to_digit(16),
                (out[len - 1] as char).to_digit(16),
            ) else {
                break;
            };
            out.truncate(len - 3);
            out.push(((hi * 16) + lo) as u8);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn is_sensitive_key(key: &str, set: &[&str]) -> bool {
    let decoded = decode_percent_fixed_point(key);
    decoded
        .split(['[', ']'])
        .any(|part| set.iter().any(|entry| entry.eq_ignore_ascii_case(part)))
}

fn is_param_key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'%' | b'[' | b']')
}

fn next_segment_has_eq(after_semi: &[u8]) -> bool {
    for (idx, &b) in after_semi.iter().enumerate() {
        if b == b'=' {
            return idx > 0 && after_semi.get(idx + 1) != Some(&b'=');
        }
        if !is_param_key_byte(b) {
            return false;
        }
    }
    false
}

fn separator_len(rest: &[u8]) -> usize {
    if rest.len() >= 5 && rest[..5].eq_ignore_ascii_case(b"&amp;") {
        5
    } else if matches!(rest.first(), Some(b'&'))
        || (matches!(rest.first(), Some(b';')) && next_segment_has_eq(&rest[1..]))
    {
        1
    } else {
        0
    }
}

fn push_pair(out: &mut String, pair: &str, sensitive_keys: &[&str]) {
    match pair.split_once('=') {
        Some((key, _value)) if is_sensitive_key(key, sensitive_keys) => {
            out.push_str(key);
            out.push_str("=***");
        }
        _ => out.push_str(pair),
    }
}

pub(super) fn redact_query_string(query: &str, sensitive_keys: &[&str]) -> String {
    let bytes = query.as_bytes();
    let mut out = String::with_capacity(query.len());
    let mut start = 0;
    let mut skip_until = 0;
    for idx in 0..bytes.len() {
        if idx < skip_until {
            continue;
        }
        let sep = separator_len(&bytes[idx..]);
        if sep > 0 {
            push_pair(&mut out, &query[start..idx], sensitive_keys);
            out.push_str(&query[idx..idx + sep]);
            start = idx + sep;
            skip_until = start;
        }
    }
    push_pair(&mut out, &query[start..], sensitive_keys);
    out
}

pub(super) fn redact_fragment(fragment: &str, sensitive_keys: &[&str]) -> String {
    if let Some((prefix, query)) = fragment.split_once('?') {
        let redacted_prefix = redact_query_string(prefix, sensitive_keys);
        if redacted_prefix != prefix {
            redact_query_string(fragment, sensitive_keys)
        } else {
            format!("{prefix}?{}", redact_query_string(query, sensitive_keys))
        }
    } else {
        redact_query_string(fragment, sensitive_keys)
    }
}

pub(super) fn redact_url_params(text: &str, sensitive_keys: &[&str]) -> String {
    URL_WITH_PARAMS_RE
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let mut out = format!("{}://{}{}", &caps[1], &caps[2], &caps[3]);
            if let Some(query) = caps.get(4) {
                out.push('?');
                out.push_str(&redact_query_string(query.as_str(), sensitive_keys));
            }
            if let Some(fragment) = caps.get(5).or_else(|| caps.get(6)) {
                out.push('#');
                out.push_str(&redact_fragment(fragment.as_str(), sensitive_keys));
            }
            out
        })
        .into_owned()
}
