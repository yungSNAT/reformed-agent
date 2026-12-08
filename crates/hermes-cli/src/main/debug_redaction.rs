//! Strict redaction for `hermes debug share`. The report leaves the machine for a
//! public paste, so on top of the shared redaction it scrubs shapes ordinary tool
//! output leaves alone: secret URL parameters in any spelling or encoding, URL
//! userinfo, auth headers, secret CLI flags and secret-named config keys.

use hermes_cli::mcp_config::is_secret_url_param;
use regex::Regex;
use std::sync::LazyLock;

const REDACTED: &str = "[REDACTED]";

const SECRET_HEADERS: &str = "authorization|proxy-authorization|cookie|set-cookie|x-hermes-session-token|x-api-key|x-goog-api-key|api-key|apikey|x-api-token|x-auth-token|x-access-token";
// Any words may lead the credential word (`--github-token`, `--client-secret`),
// and a plural counts too.
const SECRET_FLAG: &str = r"--(?:[A-Za-z0-9]+[-_])*(?:(?:api|access|account|private|secret)?key|password|passwd|passphrase|pass|pat|cookie|authorization|credential|token|secret|bearer)s?";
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
    Regex::new(r#"(?i)\b(Bearer|Basic)([ \t]+)(?:(?P<q>\\*['"])|([^\s"',}\]]+))"#).unwrap()
});
static WORD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[A-Z]?[a-z]{1,19}|[A-Z]{1,19})$").unwrap());

// Each keeps capture group 1 and redacts the rest of the match.
static PREFIX_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let (h, f, q) = (SECRET_HEADERS, SECRET_FLAG, QUOTE);
    [
        format!(r#"(?i)({q}?(?:{h}){q}?[ \t]*[:=][ \t]*)(?P<q>\\*['"])"#),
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
            r#"(?i)(['"]--header['"]\s*,\s*['"](?:{h})['"]\s*,\s*(?:['"](?:Bearer|Basic|Digest)['"]\s*,\s*)?)(?P<q>\\*['"])"#
        ),
        format!(r#"(?i)(['"]{f}['"]\s*,\s*)(?P<q>\\*['"])"#),
        // A quote left open masks to the end of its line.
        format!(
            r#"(?i)({f}(?:[ \t]*=[ \t]*|[ \t]+))(?:(?P<q>\\*['"])|(?:{MASKED}|[^\s,}}\]'"])+)"#
        ),
        format!(
            r#"(?i)(--header[ \t]+(?:{h})[ \t]+)(?:(?P<q>\\*['"])|{SCHEME}(?:{MASKED}|[^\s,}}\]])+)"#
        ),
        // A URL parameter the URL pass already masked ends at its separator, so the
        // parameters after it (`&page=2`) stay and are still scanned.
        format!(
            r#"(?i)(\b(?:[A-Za-z0-9_.-]*(?:(?:api|access|account|private|secret)[_-]?key|[_-]key|token|secret|password|passwd|passphrase|credentials?|secret[_-]?(?:value|input)|key[_-]?material|cookie|authorization|bearer)|(?:[A-Za-z0-9_.-]*[_.-])?(?:pass|pat)){q}?[ \t]*[:=][ \t]*)(?:(?P<q>\\*['"])|(?P<masked>(?:\*\*\*|{MASKED})[&#;])|(?:{MASKED}|[^\s,}}\]'"])+)"#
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
        text = apply_prefix_pattern(&text, re);
    }
    redact_free_bearer(&text)
}

/// Scans a quoted value opened at `open_start..open_end` (`\\*"` or `\\*'`) at
/// arbitrary JSON escape depth `k = open.len() - 1`. A closing quote has
/// `n >= k` contiguous backslashes with `(n - k) % (2 * (k + 1)) == 0`.
/// Returns `(end_byte, closed)`; unclosed quotes stop at the line end.
fn scan_quoted_value(text: &str, open_start: usize, open_end: usize) -> (usize, bool) {
    let open = &text.as_bytes()[open_start..open_end];
    let delim = open[open.len() - 1];
    let k = open.len() - 1;
    let period = 2 * (k + 1);
    let rest = &text.as_bytes()[open_end..];
    let mut slashes = 0usize;
    for (idx, &b) in rest.iter().enumerate() {
        if b == b'\n' {
            return (open_end + idx, false);
        }
        if b == b'\\' {
            slashes += 1;
            continue;
        }
        if b == delim && slashes >= k && (slashes - k).is_multiple_of(period) {
            return (open_end + idx + 1, true);
        }
        slashes = 0;
    }
    (text.len(), false)
}

fn apply_prefix_pattern(text: &str, re: &Regex) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    while let Some(c) = re.captures_at(text, pos) {
        let whole = c.get(0).unwrap();
        if c.name("masked").is_some() {
            out.push_str(&text[pos..whole.end()]);
            pos = whole.end();
            continue;
        }
        let prefix = c.get(1).unwrap();
        out.push_str(&text[pos..prefix.end()]);
        if let Some(open) = c.name("q") {
            let (end, closed) = scan_quoted_value(text, open.start(), open.end());
            let q = if closed { open.as_str() } else { "" };
            out.push_str(q);
            out.push_str(REDACTED);
            out.push_str(q);
            pos = end;
        } else {
            out.push_str(REDACTED);
            pos = whole.end();
        }
    }
    out.push_str(&text[pos..]);
    out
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
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    while let Some(c) = FREE_BEARER_RE.captures_at(text, pos) {
        let whole = c.get(0).unwrap();
        let (end, quote, token) = match c.name("q") {
            Some(open) => {
                let (end, closed) = scan_quoted_value(text, open.start(), open.end());
                let inner_end = if closed {
                    end - open.as_str().len()
                } else {
                    end
                };
                let q = if closed { open.as_str() } else { "" };
                (end, q, &text[open.end()..inner_end])
            }
            None => (whole.end(), "", &c[4]),
        };
        let lower = token.to_ascii_lowercase();
        let keep = token.starts_with("[REDACTED")
            || token.chars().count() < 8
            || AUTH_PARAMS.iter().any(|param| lower.starts_with(param))
            || (c[1].eq_ignore_ascii_case("basic")
                && WORD_RE.is_match(token.trim_end_matches('.')));
        out.push_str(&text[pos..whole.start()]);
        if keep {
            out.push_str(&text[whole.start()..end]);
        } else {
            out.push_str(&c[1]);
            out.push_str(&c[2]);
            out.push_str(quote);
            out.push_str(REDACTED);
            out.push_str(quote);
        }
        pos = end;
    }
    out.push_str(&text[pos..]);
    out
}

#[cfg(test)]
#[path = "debug_redaction/tests.rs"]
mod tests;
