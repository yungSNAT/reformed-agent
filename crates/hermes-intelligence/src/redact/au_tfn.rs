// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Australian Tax File Number (TFN) redaction using the ATO modulo-11 check digit.

use regex::Regex;
use std::sync::LazyLock;

use super::PHONE_RE;

const WEIGHTS_9: [u32; 9] = [1, 4, 3, 7, 5, 8, 6, 9, 10];
const WEIGHTS_8: [u32; 8] = [10, 7, 8, 4, 6, 3, 5, 1];

/// A cue starts a word, follows `_` or a literal `\n`, `\r` or `\t`, or is a
/// camelCase part. The gaps are bounded so that matching stays linear: up to
/// 128 separators after the cue, which covers aligned columns, and up to 2
/// between digits. `]` is not a separator, so `[REDACTED_TFN]` is never a cue.
static AU_TFN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:(?:^|[\W_]|\\[nrt])t|(?-i:[a-z\d]T))",
        r"(?:fns?(?:[\s_-]{0,3}(?:numbers?|no\.?))?",
        r"|ax[\s_-]*file[\s_-]*(?:numbers?|no\.?))",
        r#"(?:[\s:=#"'`*|>()/\\_\u2013\u2014-]|\\[nrt]){0,128}"#,
        r"([0-9](?:[ \t-]{0,2}[0-9]){7,8})\b",
    ))
    .expect("valid AU TFN regex")
});

/// Digits with up to 2 phone separators between them, so a phone match that
/// starts inside a run also ends inside it.
static DIGIT_RUN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d(?:[-.\s()+]{0,2}\d)*").expect("valid digit run regex"));

/// Returns `true` when `candidate` contains 8 or 9 ASCII digits (not all zero)
/// satisfying the ATO modulo-11 checksum.
pub(super) fn is_valid_au_tfn(candidate: &str) -> bool {
    let digits: Vec<u32> = candidate
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(|b| u32::from(b - b'0'))
        .collect();
    let weights: &[u32] = match digits.len() {
        8 => &WEIGHTS_8,
        9 => &WEIGHTS_9,
        _ => return false,
    };
    if digits.iter().all(|&d| d == 0) {
        return false;
    }
    let sum: u32 = digits
        .iter()
        .zip(weights)
        .map(|(digit, weight)| digit * weight)
        .sum();
    sum.is_multiple_of(11)
}

/// Returns the TFN that starts `candidate`: all of it, or its first 8 digits
/// when the candidate also took in a separate digit after them.
fn leading_tfn(candidate: &str) -> Option<&str> {
    if is_valid_au_tfn(candidate) {
        return Some(candidate);
    }
    let last_digit = candidate.len() - 1;
    let head = candidate[..last_digit].trim_end_matches([' ', '\t', '-']);
    (head.len() < last_digit && is_valid_au_tfn(head)).then_some(head)
}

/// Returns `true` when the phone or IP address step would mask digits on both
/// sides of the end of the TFN, which is the first `tfn_len` bytes of `run`.
fn is_masked_across(run: &str, tfn_len: usize) -> bool {
    let decimal = run[tfn_len..].strip_prefix('.');
    decimal.is_some_and(|rest| rest.starts_with(char::is_numeric))
        || PHONE_RE.find(run).is_some_and(|m| m.start() < tfn_len)
}

/// Redacts cue-prefixed Australian TFNs that pass the ATO modulo-11 checksum.
///
/// Taking the TFN away can leave too few digits for the later phone and IP
/// address steps, so the digits that they would have masked are masked here.
pub(super) fn redact_au_tfns(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for caps in AU_TFN_RE.captures_iter(text) {
        let Some((start, tfn)) = caps
            .get(1)
            .and_then(|m| Some((m.start(), leading_tfn(m.as_str())?)))
        else {
            continue;
        };
        out.push_str(&text[copied..start]);
        out.push_str("[REDACTED_TFN]");
        copied = start + tfn.len();

        let run = DIGIT_RUN_RE
            .find(&text[start..])
            .map_or(tfn, |m| m.as_str());
        if is_masked_across(run, tfn.len()) {
            let tail = &run[tfn.len()..];
            let digits = tail.trim_start_matches(|c: char| c.is_whitespace() || "-.".contains(c));
            out.push_str(&tail[..tail.len() - digits.len()]);
            out.push_str("[REDACTED_PHONE]");
            copied = start + run.len();
        }
    }
    out.push_str(&text[copied..]);
    out
}
