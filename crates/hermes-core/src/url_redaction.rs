// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Web addresses in a form that is safe to print or log.

use url::{Position, Url};

const INVALID_URL: &str = "<invalid-url>";

fn http_url(raw: &str) -> Option<Url> {
    Url::parse(raw)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
}

/// Scheme, host and port of an HTTP(S) address; anything else becomes `<invalid-url>`.
///
/// The user part, path, query and fragment can all hold a token.
pub fn redact_url_origin(raw: &str) -> String {
    http_url(raw).map_or_else(
        || INVALID_URL.to_owned(),
        |url| url.origin().ascii_serialization(),
    )
}

/// [`redact_url_origin`] for an address that callers append a path to.
///
/// `/<redacted>` marks a hidden path, query or fragment, so that the result is not mistaken for
/// the address in use.
pub fn redact_base_url(raw: &str) -> String {
    let base = raw.trim().trim_end_matches('/');
    let origin = redact_url_origin(base);
    match http_url(base) {
        Some(url) if &url[Position::BeforePath..] != "/" => format!("{origin}/<redacted>"),
        _ => origin,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_userinfo(scheme: &str, rest: &str) -> String {
        [scheme, "://acct:sample@", rest].concat()
    }

    #[test]
    fn origin_keeps_only_scheme_host_and_port() {
        for (raw, origin) in [
            (
                with_userinfo("https", "hook.example.com:8443/hooks/token?key=xyz#frag"),
                "https://hook.example.com:8443",
            ),
            (
                with_userinfo("http", "[::1]:8080/token?key=xyz"),
                "http://[::1]:8080",
            ),
            (
                "https://hook.example.com:443/token".to_owned(),
                "https://hook.example.com",
            ),
            (
                "HTTP://Hook.example.com/token".to_owned(),
                "http://hook.example.com",
            ),
        ] {
            assert_eq!(redact_url_origin(&raw), origin, "{raw}");
        }
    }

    #[test]
    fn other_addresses_are_replaced_whole() {
        for raw in [
            "",
            "hook.example.com/token",
            "acct:sample@hook.example.com/token",
            "https://bad host/token",
            "https://hook.example.com:99999/token",
            "http://[",
            "file:///token",
            "ftp://ftp.example.com/token",
            "custom://token",
        ] {
            assert_eq!(redact_url_origin(raw), "<invalid-url>", "{raw}");
            assert_eq!(redact_base_url(raw), "<invalid-url>", "{raw}");
        }
    }

    #[test]
    fn base_marks_what_it_hides() {
        for plain in ["https://mem.example.com", " https://mem.example.com// "] {
            assert_eq!(redact_base_url(plain), "https://mem.example.com");
        }
        assert_eq!(
            redact_base_url(&with_userinfo("https", "mem.example.com")),
            "https://mem.example.com"
        );
        for hidden in [
            "https://mem.example.com/tenant/token/",
            "https://mem.example.com?key=token",
            "https://mem.example.com/#token",
        ] {
            assert_eq!(
                redact_base_url(hidden),
                "https://mem.example.com/<redacted>",
                "{hidden}"
            );
        }
    }
}
