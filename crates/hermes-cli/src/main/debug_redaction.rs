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
const QUOTED: &str = r#"("(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|\\"(?:[^"\\\n]|\\\\\\"|\\\\\\\\|\\[^"\n])*\\"|\\{2,}"[^"\n]*?\\{2,}")"#;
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
            r#"(?i)(\b(?:set-)?cookie\b[ \t]*[:=][ \t]*)(?:(?P<masked>\*\*\*(?:[&#; \t]|$))|[^\r\n}}\]]+)"#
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
mod tests {
    use super::redact_debug_report;

    fn redacted_without(input: &str, secrets: &[&str]) -> String {
        let out = redact_debug_report(input);
        for secret in secrets {
            assert!(!out.contains(secret), "a secret leaked: {out}");
        }
        out
    }

    // Upstream 9d71fb5: Webapp tickets, session tokens and the session header.
    #[test]
    fn redacts_webapp_tickets_and_session_token_header() {
        let log = [
            "ws dial failed wss://host.invalid/api/ws?ticket=canaryTicketQzx&ws_ticket=canaryWsTicketQzx",
            "auth redirect https://host.invalid/?session_token=canarySessTokQzx&next=%2Fapi%2Fws%3Fticket%3DcanaryEncTicketQzx",
            "nested https://host.invalid/?r=x%2526ws_ticket%253DcanaryDblWsQzx",
            "X-Hermes-Session-Token: canaryHdrBareQzx",
            r#"headers={"X-Hermes-Session-Token": "canaryHdrJsonQzx"}"#,
        ]
        .join("\n");
        let out = redacted_without(
            &log,
            &[
                "canaryTicketQzx",
                "canaryWsTicketQzx",
                "canarySessTokQzx",
                "canaryEncTicketQzx",
                "canaryDblWsQzx",
                "canaryHdrBareQzx",
                "canaryHdrJsonQzx",
            ],
        );
        assert!(out.contains("ws dial failed"));
        assert!(out.contains("%3Fticket%3D%2A%2A%2A"));
        assert!(out.contains("%2526ws_ticket%253D%252A%252A%252A"));
        assert!(out.contains(r#""X-Hermes-Session-Token": "[REDACTED]""#));
    }

    #[test]
    fn redacts_url_params_userinfo_and_secret_config_keys() {
        let text = [
            "GET https://api.example.test/items?pageToken=pageTokenQzx&page=2&api_key_value=keyValueQzx",
            "clone https://deploy:userinfoPassQzx@git.example.com/repo",
            "open https://ci.example.test/x%3Fflag then %3FapiKey=encodedRawEqQzx",
            "model.max_tokens: 4096",
            "{'api_key': 'opaqueBoundaryKeyABC123456789'}",
            "export OPENAI_API_KEY=envKeyQzxLongEnoughValue",
        ]
        .join("\n");
        let out = redacted_without(
            &text,
            &[
                "pageTokenQzx",
                "keyValueQzx",
                "deploy",
                "userinfoPassQzx",
                "encodedRawEqQzx",
                "opaqueBoundaryKey",
                "envKey",
            ],
        );
        assert!(out.contains("?pageToken=***&page=2&api_key_value=***"));
        assert!(out.contains("//***:***@git.example.com/repo"));
        assert!(out.contains("x%3Fflag then"));
        assert!(out.contains("model.max_tokens: 4096"));
        assert!(out.contains("{'api_key': '[REDACTED]'}"));
    }

    #[test]
    fn redacts_auth_headers_and_secret_cli_flags() {
        let text = [
            "curl --header Authorization Bearer argvBearerSecretQzx",
            "['--header', 'X-API-Key', 'argvHeaderSecretQzx']",
            "['--token', 'quotedFlagSecretQzx']",
            "run --api-key=equalsFlagSecretQzx --verbose",
            "run --client-secret operandSecretQzx",
            "Cookie: sid=cookieOneQzx; prefs=cookieTwoQzx",
            "proxy-authorization: Basic proxySecretQzx",
        ]
        .join("\n");
        let out = redacted_without(
            &text,
            &[
                "argvBearerSecretQzx",
                "argvHeaderSecretQzx",
                "quotedFlagSecretQzx",
                "equalsFlagSecretQzx",
                "operandSecretQzx",
                "cookieOneQzx",
                "cookieTwoQzx",
                "proxySecretQzx",
            ],
        );
        assert!(out.contains("--api-key=[REDACTED] --verbose"));
        assert!(out.contains("['--header', 'X-API-Key', '[REDACTED]']"));
    }

    #[test]
    fn redacts_free_text_bearer_but_keeps_challenges_and_prose() {
        let text = [
            "rejected Bearer freeTextBearerQzx==x",
            r#"WWW-Authenticate: Bearer realm="api", error="invalid_token""#,
            "Basic authentication is documented",
            "see Bearer docs",
        ]
        .join("\n");
        let out = redacted_without(&text, &["freeTextBearerQzx"]);
        assert!(out.contains("rejected Bearer [REDACTED]"));
        assert!(out.contains(r#"Bearer realm="api""#));
        assert!(out.contains("Basic authentication is documented"));
        assert!(out.contains("see Bearer docs"));
    }

    #[test]
    fn redacts_the_credential_after_any_authorization_scheme() {
        let text = [
            "Authorization: Token 0123456789abcdef0123",
            "Authorization: Key keyIdQzx:keySecretQzx",
            "Authorization: Bot botTokenQzx",
            "Authorization: SSWS sswsTokenQzx",
            "Authorization: Api-Key apiKeyQzx",
        ]
        .join("\n");
        let out = redacted_without(
            &text,
            &[
                "0123456789",
                "abcdef0123",
                "keyIdQzx",
                "keySecretQzx",
                "botTokenQzx",
                "sswsTokenQzx",
                "apiKeyQzx",
            ],
        );
        assert_eq!(out.matches("Authorization: [REDACTED]").count(), 5, "{out}");
    }

    #[test]
    fn redacts_more_secret_flags_and_whole_quoted_flag_values() {
        let text = [
            "--session-token abc",
            "--access-key abc",
            "--passphrase abc",
            "--bearer abc",
            "--github-token abc",
            r#"--password "two words""#,
            r#"--token "openQuoteQzx left open"#,
        ]
        .join("\n");
        let out = redacted_without(&text, &["abc", "two", "words", "openQuoteQzx", "left open"]);
        assert!(out.contains(r#"--password "[REDACTED]""#), "{out}");
    }

    #[test]
    fn redacts_escaped_json_in_log_lines() {
        let text = [
            r#"{\"api_key\": \"abc123secret\"}"#,
            r#"\"token\": \"abc\""#,
        ]
        .join("\n");
        let out = redacted_without(&text, &["abc"]);
        assert!(out.contains(r#"{\"api_key\": \"[REDACTED]\"}"#), "{out}");
        assert!(out.contains(r#"\"token\": \"[REDACTED]\""#), "{out}");
    }

    #[test]
    fn redacts_json_escaped_at_any_depth() {
        let out = redacted_without(
            r#"\\\"api_key\\\": \\\"abc123secret\\\""#,
            &["abc123secret"],
        );
        assert_eq!(out, r#"\\\"api_key\\\": \\\"[REDACTED]\\\""#);
    }

    #[test]
    fn redacts_userinfo_holding_an_at_sign_and_array_query_names() {
        let text = [
            "clone https://user:p@ss@host/repo",
            "GET https://host.invalid/cb?access_token[]=arrayParamQzx",
        ]
        .join("\n");
        let out = redacted_without(&text, &["user:", "p@ss", "ss@host", "arrayParamQzx"]);
        assert!(out.contains("//***:***@host/repo"), "{out}");
        assert!(out.contains("?access_token[]=***"), "{out}");
    }

    #[test]
    fn redacts_keys_shaped_like_systemd_units() {
        // Built from parts so no scanner reads the fixture as a real token.
        let jwt = ["eyJhbGci", "OiJIUzI1NiJ9.", "eyJzdWIi", "OiIxMjM0NTY3ODkwIn0.", "c2lnbmF0dXJlUXp4"].concat();
        let text = [
            "key sk-proj-AbCdEfGhIjKlMnOpQrStUv@x.service failed".to_string(),
            format!("token {jwt}@x.service"),
            "pwd: hunter2@x.service".to_string(),
            "mail ops@example.com".to_string(),
        ]
        .join("\n");
        let out = redact_debug_report(&text);
        assert_eq!(
            out,
            [
                "key [REDACTED_EMAIL] failed",
                "token [REDACTED_EMAIL]",
                "[REDACTED_PASSWORD]",
                "mail [REDACTED_EMAIL]",
            ]
            .join("\n")
        );
    }

    #[test]
    fn redacts_url_params_encoded_at_any_depth_but_keeps_benign_ones() {
        let text = [
            "https://host.invalid/?r=x%25253Ftoken%25253DcanaryLeakQzx",
            "https://host.invalid/?r=x%2525253F%25252574oken%2525253DcanaryDeepQzx",
            "https://host.invalid/?r=x%25253Fpage%25253D2&b=%2525",
            "https://host.invalid/?token%3DcanaryMixQzx&page=2",
            "https://host.invalid/?token=a%26bCanaryQzx&page=2",
            "https://host.invalid/?r=x%3Ftoken%3DcanaryStopQzx&page=2",
            "https://host.invalid/?r=x%3Fpage%3D2&token%3DcanaryNextQzx",
        ]
        .join("\n");
        let out = redacted_without(
            &text,
            &[
                "canaryLeakQzx",
                "canaryDeepQzx",
                "canaryMixQzx",
                "bCanaryQzx",
                "canaryStopQzx",
                "canaryNextQzx",
            ],
        );
        assert_eq!(
            out,
            [
                "https://host.invalid/?r=x%25253Ftoken%25253D%25252A%25252A%25252A",
                "https://host.invalid/?r=x%2525253F%25252574oken%2525253D%2525252A%2525252A%2525252A",
                "https://host.invalid/?r=x%25253Fpage%25253D2&b=%2525",
                "https://host.invalid/?token%3D%2A%2A%2A&page=2",
                "https://host.invalid/?token=***&page=2",
                "https://host.invalid/?r=x%3Ftoken%3D%2A%2A%2A&page=2",
                "https://host.invalid/?r=x%3Fpage%3D2&token%3D%2A%2A%2A",
            ]
            .join("\n")
        );
    }

    #[test]
    fn redacts_escaped_quotes_extra_keywords_cookies_and_free_bearer_edges() {
        let text = [
            r#"{"api_key": "abc\"canaryEscQzx"}"#,
            r#"{'api_key': 'abc\'canarySingleQzx'}"#,
            r#"{\"api_key\": \"abc\\\"canaryNestedQzx\"}"#,
            "--pat canaryPatQzx --cookie canaryCookieQzx --authorization canaryAuthQzx --signing-key canarySignKeyQzx",
            "passphrase: canaryPhraseQzx",
            "db_pass=canaryPassQzx github_pat=canaryGhPatQzx session_cookie=canarySessCookieQzx proxy_authorization=canaryProxyAuthQzx signing_key=canaryCfgKeyQzx account_key=canaryAcctKeyQzx",
            "bypass=keep compat=keep monkey=keep",
            "Cookie: a = canaryCookOneQzx; b = canaryCookTwoQzx",
            "Set-Cookie: sid=canarySetOneQzx; Expires=Wed, 21 Oct 2025 07:28:00 GMT; tok=canarySetTwoQzx",
            "Cookie:\nkeepAfterEmptyCookie",
            "Bearer canaryPart!canaryTailQzx",
            "Basic user:p@canaryBasicQzx",
            r#"Bearer "canaryQuotedTokQzx""#,
            r#"Bearer \"canaryEscQuotedTokQzx\""#,
            "Bearer\nkeepAfterNewlineWord",
            "Basic authentication.",
            r#"{"api_key": "truncatedSecretQzx"#,
            r#"api_key="openQuoteSecretQzx more"#,
            r#"{"api_key": \"truncatedEscSecretQzx"#,
            r#"curl --header Authorization "Bearer canaryHdrQuotedQzx""#,
            r#"curl --header Authorization "Bearer canaryHdrOpenQzx"#,
            "Authorization: Bearer\nkeepAfterSchemeNewline",
            "GET https://host.invalid/?cookie=canaryUrlCookQzx&page=2 HTTP/1.1",
            "GET https://host.invalid/?x-api-key=canaryUrlApiQzx&page=2 HTTP/1.1",
        ]
        .join("\n");
        let out = redacted_without(
            &text,
            &[
                "canaryEscQzx",
                "canarySingleQzx",
                "canaryNestedQzx",
                "canaryPatQzx",
                "canaryCookieQzx",
                "canaryAuthQzx",
                "canarySignKeyQzx",
                "canaryPhraseQzx",
                "canaryPassQzx",
                "canaryGhPatQzx",
                "canarySessCookieQzx",
                "canaryProxyAuthQzx",
                "canaryCfgKeyQzx",
                "canaryAcctKeyQzx",
                "canaryCookOneQzx",
                "canaryCookTwoQzx",
                "canarySetOneQzx",
                "canarySetTwoQzx",
                "canaryTailQzx",
                "canaryBasicQzx",
                "canaryQuotedTokQzx",
                "canaryEscQuotedTokQzx",
                "truncatedSecretQzx",
                "openQuoteSecretQzx",
                "truncatedEscSecretQzx",
                "canaryHdrQuotedQzx",
                "canaryHdrOpenQzx",
                "canaryUrlCookQzx",
                "canaryUrlApiQzx",
            ],
        );
        assert!(out.contains(r#"{"api_key": "[REDACTED]"}"#), "{out}");
        assert!(out.contains("{'api_key': '[REDACTED]'}"), "{out}");
        assert!(out.contains(r#"{\"api_key\": \"[REDACTED]\"}"#), "{out}");
        assert!(out.contains("bypass=keep compat=keep monkey=keep"), "{out}");
        assert!(out.contains("Cookie: [REDACTED]"), "{out}");
        assert!(out.contains("Set-Cookie: [REDACTED]"), "{out}");
        assert!(out.contains("keepAfterEmptyCookie"), "{out}");
        assert!(out.contains("Bearer [REDACTED]"), "{out}");
        assert!(out.contains("Basic [REDACTED]"), "{out}");
        assert!(out.contains(r#"Bearer "[REDACTED]""#), "{out}");
        assert!(out.contains(r#"Bearer \"[REDACTED]\""#), "{out}");
        assert!(out.contains("keepAfterNewlineWord"), "{out}");
        assert!(out.contains("Basic authentication."), "{out}");
        assert!(
            out.contains(r#"curl --header Authorization "[REDACTED]""#),
            "{out}"
        );
        assert!(out.contains("keepAfterSchemeNewline"), "{out}");
        assert!(
            out.contains("GET https://host.invalid/?cookie=***&page=2 HTTP/1.1"),
            "{out}"
        );
        assert!(
            out.contains("GET https://host.invalid/?x-api-key=***&page=2 HTTP/1.1"),
            "{out}"
        );
        // Redaction must be idempotent on already-masked Bearer/Basic placeholders.
        assert_eq!(redact_debug_report(&out), out);
        assert_eq!(
            redact_debug_report("Bearer [REDACTED] Basic [REDACTED] Bearer [REDACTED_TOKEN]"),
            "Bearer [REDACTED] Basic [REDACTED] Bearer [REDACTED_TOKEN]"
        );
        // Asymmetric escaped-quote runs must never panic on byte-slice boundaries.
        assert_eq!(redact_debug_report(r#"Bearer \\\"\\""#), r#"Bearer \\\"\\""#);
        assert_eq!(redact_debug_report(r#"Bearer \\\"é\\""#), r#"Bearer \\\"é\\""#);
    }

    #[tokio::test]
    async fn share_debug_report_saves_only_the_redacted_report() {
        let dir = tempfile::tempdir().unwrap();
        let report = "## Recent Logs\nX-Hermes-Session-Token: shareCanaryQzx\n";
        crate::share_debug_report(
            dir.path(),
            report.to_string(),
            2,
            true,
            crate::debug_paste_upload_request,
        )
        .await
        .unwrap();
        let saved: String = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        assert!(saved.contains("X-Hermes-Session-Token: [REDACTED]"));
        assert!(!saved.contains("shareCanaryQzx"));
    }
}
