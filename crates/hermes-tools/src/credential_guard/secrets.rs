// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Content secret pattern detection for [`super::CredentialGuard`].

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

const SECRET_PATTERN_SPECS: &[(&str, &str)] = &[
    (
        "Private key",
        r"(?i)-----BEGIN (?:RSA |EC |DSA )?PRIVATE KEY-----",
    ),
    ("API key (sk-)", r"\bsk-[a-zA-Z0-9]{20,}\b"),
    ("API key (sk_live)", r"\bsk_live_[a-zA-Z0-9]{20,}\b"),
    ("GitHub token", r"\bgh[ps]_[a-zA-Z0-9]{36,}\b"),
    ("AWS access key", r"\bAKIA[0-9A-Z]{16}\b"),
    ("AWS secret key", r"(?i)aws_secret_access_key\s*=\s*\S+"),
    ("Google API key", r"\bAIza[0-9A-Za-z\-_]{35}\b"),
    ("Slack token", r"\bxox[bpras]-[0-9a-zA-Z\-]{10,}\b"),
    ("Telegram bot token", r"\b\d{8,12}:[A-Za-z0-9_-]{30,}\b"),
    ("Stripe key", r"\b[rk]k_live_[0-9a-zA-Z]{24,}\b"),
    (
        "JWT token",
        r"\beyJ[A-Za-z0-9-_]+\.eyJ[A-Za-z0-9-_]+\.[A-Za-z0-9-_]+\b",
    ),
    (
        "Password assignment",
        r"(?i)(?:password|passwd|pwd)\s*[:=]\s*\S+",
    ),
    (
        "Generic secret assignment",
        r"(?i)(?:secret|token|api_key|apikey|access_key)\s*[:=]\s*\S{8,}",
    ),
];

static SECRET_PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    SECRET_PATTERN_SPECS
        .iter()
        .map(|&(name, pattern)| (name, Regex::new(pattern).unwrap()))
        .collect()
});

/// Detect secrets in content. Returns the name of the first detected pattern, or None.
pub fn detect_secrets(content: &str) -> Option<&'static str> {
    for (name, regex) in SECRET_PATTERNS.iter() {
        if regex.is_match(content) {
            return Some(name);
        }
    }
    None
}

/// Detect secrets introduced or changed in `after` compared to `before`, so
/// pre-existing matches elsewhere in a file cannot mask a newly completed one.
pub fn detect_added_secret(before: &str, after: &str) -> Option<&'static str> {
    let mut before_counts: HashMap<(&'static str, &str), usize> = HashMap::new();
    for (name, regex) in SECRET_PATTERNS.iter() {
        for matched in regex.find_iter(before) {
            *before_counts.entry((*name, matched.as_str())).or_insert(0) += 1;
        }
    }
    for (name, regex) in SECRET_PATTERNS.iter() {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for matched in regex.find_iter(after) {
            let text = matched.as_str();
            let count = seen.entry(text).or_insert(0);
            *count += 1;
            let prev = before_counts.get(&(*name, text)).copied().unwrap_or(0);
            if *count > prev {
                return Some(name);
            }
        }
    }
    None
}
