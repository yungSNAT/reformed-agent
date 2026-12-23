//! Australian Tax File Number (TFN) redaction using the ATO modulo-11 check digit.

use regex::{Captures, Regex};
use std::sync::LazyLock;

const WEIGHTS_9: [u32; 9] = [1, 4, 3, 7, 5, 8, 6, 9, 10];
const WEIGHTS_8: [u32; 8] = [10, 7, 8, 4, 6, 3, 5, 1];

/// Both gaps are bounded so that matching stays linear: up to 128 separators
/// after the cue, which covers aligned columns, and up to 2 between digits.
static AU_TFN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)(\b(?:tfn\b|tax[\s_-]*file[\s_-]*(?:number\b|no\b\.?))[\s:=#"'\\-]{0,128})"#,
        r"([0-9](?:[ \t-]{0,2}[0-9]){7,8})\b",
    ))
    .expect("valid AU TFN regex")
});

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

/// Redacts an 8-digit TFN when the candidate also took in a separate digit after it.
fn redact_split_tfn(cue: &str, candidate: &str) -> Option<String> {
    let last_digit = candidate.len() - 1;
    let head = candidate[..last_digit].trim_end_matches([' ', '\t', '-']);
    let tail = &candidate[head.len()..];
    (head.len() < last_digit && is_valid_au_tfn(head)).then(|| format!("{cue}[REDACTED_TFN]{tail}"))
}

/// Redacts cue-prefixed Australian TFNs that pass the ATO modulo-11 checksum.
pub(super) fn redact_au_tfns(text: &str) -> String {
    AU_TFN_RE
        .replace_all(text, |caps: &Captures<'_>| {
            let (cue, candidate) = (&caps[1], &caps[2]);
            if is_valid_au_tfn(candidate) {
                format!("{cue}[REDACTED_TFN]")
            } else {
                redact_split_tfn(cue, candidate).unwrap_or_else(|| caps[0].to_string())
            }
        })
        .into_owned()
}
