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
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, b) in decoded.bytes().enumerate() {
        match b {
            b'[' => depth += 1,
            b']' => depth = depth.saturating_sub(1),
            b'?' if depth == 0 => start = idx + 1,
            _ => {}
        }
    }
    decoded[start..]
        .split(['[', ']'])
        .any(|part| set.iter().any(|entry| entry.eq_ignore_ascii_case(part)))
}

fn is_param_key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'%' | b'[' | b']')
}

fn is_key_value_segment(after_semi: &[u8]) -> bool {
    let seg = match after_semi.iter().position(|&b| matches!(b, b'&' | b';')) {
        Some(end) => &after_semi[..end],
        None => after_semi,
    };
    let Some(eq) = seg.iter().position(|&b| b == b'=') else {
        return false;
    };
    eq > 0
        && seg[..eq].iter().all(|&b| is_param_key_byte(b))
        && seg[eq..].iter().any(|&b| b != b'=')
}

fn separator_len(rest: &[u8]) -> usize {
    if rest.len() >= 5 && rest[..5].eq_ignore_ascii_case(b"&amp;") {
        5
    } else if matches!(rest.first(), Some(b'&'))
        || (matches!(rest.first(), Some(b';')) && is_key_value_segment(&rest[1..]))
    {
        1
    } else {
        0
    }
}

fn push_pair(out: &mut String, mut pair: &str, sensitive_keys: &[&str]) {
    loop {
        let Some((key, value)) = pair.split_once('=') else {
            out.push_str(pair);
            return;
        };
        if is_sensitive_key(key, sensitive_keys) {
            out.push_str(key);
            out.push_str("=***");
            return;
        }
        out.push_str(key);
        out.push('=');
        match value.split_once('?') {
            Some((prefix, rest)) => {
                out.push_str(prefix);
                out.push('?');
                pair = rest;
            }
            None => {
                out.push_str(value);
                return;
            }
        }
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
                out.push_str(&redact_query_string(fragment.as_str(), sensitive_keys));
            }
            out
        })
        .into_owned()
}
