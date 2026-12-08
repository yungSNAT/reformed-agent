//! Strict redaction for `hermes debug share`. The report leaves the machine for a
//! public paste, so on top of the shared redaction it scrubs shapes ordinary tool
//! output leaves alone: secret URL parameters in any spelling or encoding, URL
//! userinfo, auth headers, secret CLI flags and secret-named config keys.

use hermes_cli::mcp_config::is_secret_url_param;
use regex::{Captures, Regex};
use std::sync::LazyLock;

const REDACTED: &str = "[REDACTED]";

const SECRET_HEADERS: &str = "authorization|proxy-authorization|cookie|set-cookie|x-hermes-session-token|x-api-key|x-goog-api-key|api-key|apikey|x-api-token|x-auth-token|x-access-token";
// Any words may lead the credential word (`--github-token`, `--client-secret`),
// and a plural counts too.
const SECRET_FLAG: &str = r"--(?:[A-Za-z0-9]+[-_])*(?:(?:api|access|account|private|secret)?key|password|passwd|passphrase|pass|pat|cookie|authorization|credential|token|secret|bearer)s?";
// Capture group 2: a quoted value, which stays quoted once redacted. Escaped
// quotes inside raw strings (`\"`, `\'`) and JSON strings logged inside another
// string (`\"abc\"`, `\\\"abc\\\"`) stay inside the value.
const QUOTED: &str = r#"("(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|\\"(?:[^"\\\n]|\\\\\\"|\\\\\\\\|\\[^"\n])*\\"|\\{3}"(?:[^"\\\n]|\\{8}|\\{4,}"|\\{1,7}[^"\n])*\\{3}"|\\{2,}"[^"\n]*?\\{2,}")"#;
// A quote around a key, escaped at any depth or not.
const QUOTE: &str = r#"(?:\\*['"])"#;
// The shared redactor can mask part of a value (`[REDACTED_PHONE]abcdef`), which
// is still all one value.
const MASKED: &str = r"\[REDACTED(?:_[A-Z]+)?\]";
// `***` is a scheme the shared redactor masked.
const SCHEME: &str = r"(?:(?:Bearer|Basic|Digest)[ \t]+|\*\*\*[ \t]+)?";

// RFC 6750 challenges carry auth-params after `Bearer`, not a token.
const AUTH_PARAMS: &[&str] = &[
    "realm=",
    "scope=",
    "error=",
    "error_description=",
    "error_uri=",
];

static URL_USERINFO_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"//[^/\s?#"]+@"#).unwrap());
// Raw or percent-encoded URL separators (`?`, `#`, `&`, `;`) at any encoding depth.
static URL_SEP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[?#&;]|%(?:25)*(?:3f|23|26|3b)").unwrap());
static ENCODED_EQ_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)%(?:25)*3d|=").unwrap());
static FREE_BEARER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)\b(Bearer|Basic)([ \t]+)(?:{QUOTED}|([^\s"',}}\]]+))"#
    ))
    .unwrap()
});
static WORD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[A-Z]?[a-z]{1,19}|[A-Z]{1,19})$").unwrap());

// Each keeps capture group 1 and redacts the rest of the match.
static PREFIX_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let (h, f, q) = (SECRET_HEADERS, SECRET_FLAG, QUOTE);
    [
        format!(r#"(?i)({q}?(?:{h}){q}?[ \t]*[:=][ \t]*){QUOTED}"#),
        // Cookie headers may hold spaces around `=` or commas in `Expires=`.
        format!(
            r#"(?i)(\b(?:set-)?cookie\b[ \t]*[:=][ \t]*)(?:(?P<masked>\*\*\*(?:[&#; \t]|$))|(?:{MASKED}|[^\r\n}}\]])+)"#
        ),
        // Any scheme word may lead an authorization credential (`Token`, `Bot`,
        // `SSWS`, `Key <id>:<secret>`).
        format!(
            r#"(?i)(\b(?:proxy-)?authorization\b[ \t]*[:=][ \t]*)[A-Za-z][\w.+-]*[ \t]+(?:{MASKED}|[^\s,}}\]])+"#
        ),
        format!(
            r#"(?i)(\b(?:{h})\b[ \t]*[:=][ \t]*)(?:(?P<masked>(?:\*\*\*|{MASKED})[&#;])|['"]{MASKED}['"]|{SCHEME}(?:;[ \t]+|{MASKED}|[^\s,}}\]])+)"#
        ),
        format!(
            r#"(?i)(['"]--header['"]\s*,\s*['"](?:{h})['"]\s*,\s*(?:['"](?:Bearer|Basic|Digest)['"]\s*,\s*)?){QUOTED}"#
        ),
        format!(r#"(?i)(['"]{f}['"]\s*,\s*){QUOTED}"#),
        // A quote left open masks to the end of its line.
        format!(
            r#"(?i)({f}(?:[ \t]*=[ \t]*|[ \t]+))(?:{QUOTED}|\\*['"][^\n]*|(?:{MASKED}|[^\s,}}\]'"])+)"#
        ),
        format!(
            r#"(?i)(--header[ \t]+(?:{h})[ \t]+)(?:{QUOTED}|\\*['"][^\n]*|{SCHEME}(?:{MASKED}|[^\s,}}\]])+)"#
        ),
        // A URL parameter the URL pass already masked ends at its separator, so the
        // parameters after it (`&page=2`) stay and are still scanned.
        format!(
            r#"(?i)(\b(?:[A-Za-z0-9_.-]*(?:(?:api|access|account|private|secret)[_-]?key|[_-]key|token|secret|password|passwd|passphrase|credentials?|secret[_-]?(?:value|input)|key[_-]?material|cookie|authorization|bearer)|(?:[A-Za-z0-9_.-]*[_.-])?(?:pass|pat)){q}?[ \t]*[:=][ \t]*)(?:{QUOTED}|\\*['"][^\n]*|(?P<masked>(?:\*\*\*|{MASKED})[&#;])|(?:{MASKED}|[^\s,}}\]'"])+)"#
        ),
    ]
    .iter()
    .map(|pattern| Regex::new(pattern).unwrap())
    .collect()
});

/// Redact a debug report for saving, printing or upload. When unsure, it redacts.
pub(crate) fn redact_debug_report(report: &str) -> String {
    // systemd template units (`hermes-gateway@user.service`) are masked as
    // addresses too: putting them back let keys shaped like one through.
    let text = hermes_intelligence::redact_sensitive_text(report);
    let text = URL_USERINFO_RE
        .replace_all(&text, "//***:***@")
        .into_owned();
    let mut text = redact_url_params(&text);
    for re in PREFIX_PATTERNS.iter() {
        text = re
            .replace_all(&text, |c: &Captures| {
                if c.name("masked").is_some() {
                    return c[0].to_string();
                }
                // `"`, `'` or `\"`: the value up to its opening quote.
                let quote = c.get(2).map_or("", |m| {
                    let value = m.as_str();
                    &value[..=value.find(['"', '\'']).unwrap_or(0)]
                });
                format!("{}{quote}{REDACTED}{quote}", &c[1])
            })
            .into_owned();
    }
    redact_free_bearer(&text)
}

fn encoding_depth(token: &str) -> usize {
    if token.len() == 1 {
        0
    } else {
        (token.len() - 3) / 2 + 1
    }
}

/// Raw and percent-encoded URL parameters (`?token=…`, `?token%3D…`, `%3Fticket%3D…`),
/// each running to the next separator at the same or shallower encoding depth,
/// whitespace, quote or angle bracket.
fn redact_url_params(text: &str) -> String {
    let seps: Vec<_> = URL_SEP_RE.find_iter(text).collect();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (i, sep) in seps.iter().enumerate() {
        if sep.start() < copied {
            continue;
        }
        let next_sep = seps.get(i + 1).map_or(text.len(), |next| next.start());
        let key_window = &text[sep.end()..next_sep];
        let key_window = &key_window[..key_window
            .find(|c: char| c.is_whitespace() || "\"'<>".contains(c))
            .unwrap_or(key_window.len())];
        let Some(eq) = ENCODED_EQ_RE.find(key_window).filter(|eq| {
            let key = &key_window[..eq.start()];
            !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.~+%[]-".contains(&b))
                && is_secret_url_param(key)
        }) else {
            continue;
        };
        let max_depth = encoding_depth(sep.as_str()).max(encoding_depth(eq.as_str()));
        let val_bound = seps[i + 1..]
            .iter()
            .find(|next| encoding_depth(next.as_str()) <= max_depth)
            .map_or(text.len(), |next| next.start());
        let val = &text[sep.end() + eq.end()..val_bound];
        let val_len = val
            .find(|c: char| c.is_whitespace() || "\"'<>".contains(c))
            .unwrap_or(val.len());
        // `%3D` masks as `%2A`, `%253D` as `%252A`, a raw `=` as `*`.
        let star = match eq.as_str() {
            "=" => "*".to_string(),
            encoded => format!("{}2A", &encoded[..encoded.len() - 2]),
        };
        out.push_str(&text[copied..sep.end() + eq.end()]);
        out.push_str(&star.repeat(3));
        copied = sep.end() + eq.end() + val_len;
    }
    out.push_str(&text[copied..]);
    out
}

/// `Bearer`/`Basic` credentials in free text. A short run, a challenge's auth-params
/// and `Basic <word>` prose stay.
fn redact_free_bearer(text: &str) -> String {
    FREE_BEARER_RE
        .replace_all(text, |c: &Captures| {
            let (quote, token) = match c.get(3) {
                Some(quoted) => {
                    let value = quoted.as_str();
                    let quote = &value[..=value.find(['"', '\'']).unwrap_or(0)];
                    let inner = value
                        .strip_prefix(quote)
                        .unwrap_or(value)
                        .strip_suffix(['"', '\''])
                        .unwrap_or("")
                        .trim_end_matches('\\');
                    (quote, inner)
                }
                None => ("", &c[4]),
            };
            let lower = token.to_ascii_lowercase();
            let keep = token.starts_with("[REDACTED")
                || token.chars().count() < 8
                || AUTH_PARAMS.iter().any(|param| lower.starts_with(param))
                || (c[1].eq_ignore_ascii_case("basic")
                    && WORD_RE.is_match(token.trim_end_matches('.')));
            match keep {
                true => c[0].to_string(),
                false => format!("{}{}{quote}{REDACTED}{quote}", &c[1], &c[2]),
            }
        })
        .into_owned()
}

#[cfg(test)]
#[path = "debug_redaction/tests.rs"]
mod tests;
