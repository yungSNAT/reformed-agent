// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Sanitisation and bounded truncation of non-success MCP HTTP response bodies.
//!
//! Invisible/control characters and credentials are removed from the full
//! decoded body before truncating to [`HTTP_REJECTION_BODY_MAX_CHARS`], so a
//! secret value straddling the truncation boundary cannot lose its closing
//! delimiter and leak its prefix into tool errors or logs.

/// Maximum number of Unicode scalar values retained from an HTTP rejection body.
pub(super) const HTTP_REJECTION_BODY_MAX_CHARS: usize = 300;

/// Sanitises invisible/control characters, redacts credentials (including bare
/// `Bearer` tokens) and truncates the result to [`HTTP_REJECTION_BODY_MAX_CHARS`].
pub(super) fn sanitize_http_rejection_body(body: &str) -> String {
    let cleaned = crate::boundary::sanitize_model_text(body);
    let pre_masked = mask_bare_bearer_tokens(&cleaned);
    let redacted = hermes_tools::redact_sensitive_text(pre_masked);
    let bearer_masked = mask_bare_bearer_tokens(&redacted);
    truncate_chars(&bearer_masked, HTTP_REJECTION_BODY_MAX_CHARS)
}

fn is_bearer_token_terminator(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(byte, b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'>')
}

fn find_bearer_mask_span(rest: &str) -> Option<(usize, usize)> {
    if !rest
        .as_bytes()
        .get(..6)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"bearer"))
    {
        return None;
    }
    let after_keyword = &rest[6..];
    let after_ws = after_keyword.trim_start_matches(|ch: char| ch.is_ascii_whitespace());
    if after_ws.len() == after_keyword.len() {
        return None;
    }
    let (base_len, tail) = match after_ws.strip_prefix("[REDACTED]") {
        Some(after_redacted) => ("[REDACTED]".len(), after_redacted),
        None => (0, after_ws),
    };
    let token_len = base_len
        + tail
            .bytes()
            .position(is_bearer_token_terminator)
            .unwrap_or(tail.len());
    if token_len == 0 {
        return None;
    }
    let prefix_len = rest.len() - after_ws.len();
    Some((prefix_len, prefix_len + token_len))
}

fn mask_bare_bearer_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_word = false;
    let mut skip_until = 0;

    for (i, ch) in text.char_indices() {
        if i < skip_until {
            continue;
        }
        if !prev_word {
            if let Some((prefix_len, span_len)) = find_bearer_mask_span(&text[i..]) {
                out.push_str(&text[i..i + prefix_len]);
                out.push_str("[REDACTED]");
                skip_until = i + span_len;
                continue;
            }
        }
        out.push(ch);
        prev_word = ch.is_ascii_alphanumeric() || ch == '_';
    }
    out
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => text[..byte_idx].to_string(),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_bare_bearer_tokens_including_utf8_and_zero_width() {
        let sample = ["sample", "tok", "123"].join("-");
        let sneaky = ["sneaky", "tok", "999"].join("-");
        assert_eq!(
            sanitize_http_rejection_body(&format!("rejected Bearer {sample}")),
            "rejected Bearer [REDACTED]"
        );
        assert_eq!(
            sanitize_http_rejection_body(&format!("Bearer  {sample}")),
            "Bearer  [REDACTED]"
        );
        assert_eq!(
            sanitize_http_rejection_body(&format!(
                r#"{{"detail":"bad bearer	{sample}","ok":false}}"#
            )),
            r#"{"detail":"bad bearer	[REDACTED]","ok":false}"#
        );
        assert_eq!(
            sanitize_http_rejection_body(&format!("Authorization: Bearer {sample}")),
            "Authorization: Bearer [REDACTED]"
        );
        assert_eq!(
            sanitize_http_rejection_body(&format!(
                "caf\u{00e9} Bearer \u{0441}\u{0435}\u{043a}\u{0440}\u{0435}\u{0442}-{sample} done"
            )),
            "caf\u{00e9} Bearer [REDACTED] done"
        );
        // Zero-width space embedded inside Bearer must not evade masking.
        assert_eq!(
            sanitize_http_rejection_body(&format!("Be\u{200B}arer {sneaky}")),
            "Bearer [REDACTED]"
        );
    }

    #[test]
    fn masks_numeric_substring_and_newline_separated_bearer_tokens() {
        let numeric_bearer = ["ab", "1234567890123", "defghijklm"].join("");
        assert_eq!(
            sanitize_http_rejection_body(&format!("Bearer {numeric_bearer}")),
            "Bearer [REDACTED]"
        );
        let sample = ["sample", "tok", "123"].join("-");
        assert_eq!(
            sanitize_http_rejection_body(&format!("Bearer\n{sample}")),
            "Bearer\n[REDACTED]"
        );
        assert_eq!(
            sanitize_http_rejection_body(&format!("Bearer\r\n{sample}")),
            "Bearer\r\n[REDACTED]"
        );
        let spoof_suffix = ["my", "secret", "suffix", "123"].join("");
        assert_eq!(
            sanitize_http_rejection_body(&format!("Bearer [REDACTED]{spoof_suffix} done")),
            "Bearer [REDACTED] done"
        );
        assert_eq!(
            sanitize_http_rejection_body(r#"["Bearer [REDACTED]"]"#),
            r#"["Bearer [REDACTED]"]"#
        );
    }

    #[test]
    fn preserves_non_bearer_word_and_delimiter_boundaries() {
        assert_eq!(
            sanitize_http_rejection_body("tokenbearer literal_value"),
            "tokenbearer literal_value"
        );
        assert_eq!(
            sanitize_http_rejection_body("code_bearer literal_value"),
            "code_bearer literal_value"
        );
        assert_eq!(sanitize_http_rejection_body("BearerToken"), "BearerToken");
        assert_eq!(sanitize_http_rejection_body("Bearer"), "Bearer");
        assert_eq!(sanitize_http_rejection_body("Bearer "), "Bearer ");
        assert_eq!(
            sanitize_http_rejection_body("Bearer \"quoted\""),
            "Bearer \"quoted\""
        );
    }

    #[test]
    fn redacts_secret_straddling_300_char_cut_before_truncating() {
        let token = "0123456789abcdef".repeat(20);
        let body = format!(
            r#"{{"error": "{}", "access_token": "{}"}}"#,
            "x".repeat(200),
            token
        );
        let sanitized = sanitize_http_rejection_body(&body);
        assert!(sanitized.chars().count() <= HTTP_REJECTION_BODY_MAX_CHARS);
        assert!(!sanitized.contains(&token[40..80]));
        assert!(!sanitized.contains(&token));
        assert!(sanitized.contains("\"access_token\": \"012345...cdef\""));
    }

    #[test]
    fn truncates_plain_long_body_on_utf8_char_boundary_and_redacts_url_secrets() {
        let long_unicode = "\u{00e9}".repeat(350);
        let truncated = sanitize_http_rejection_body(&long_unicode);
        assert_eq!(truncated.chars().count(), HTTP_REJECTION_BODY_MAX_CHARS);
        assert_eq!(truncated, "\u{00e9}".repeat(300));

        let exact = "a".repeat(HTTP_REJECTION_BODY_MAX_CHARS);
        assert_eq!(sanitize_http_rejection_body(&exact), exact);

        let pw = ["super", "sec", "ret"].join("");
        let api_key = ["mysec", "retkey", "123"].join("");
        let with_url =
            format!("failed at https://alice:{pw}@mcp.example.com/rpc?api_key={api_key}\u{202E}");
        let sanitized = sanitize_http_rejection_body(&with_url);
        assert!(!sanitized.contains(&pw));
        assert!(!sanitized.contains(&api_key));
        assert!(!sanitized.contains('\u{202E}'));
        assert!(sanitized.contains("api_key=***"));
    }
}
