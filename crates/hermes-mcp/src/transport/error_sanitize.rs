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
    let redacted = hermes_tools::redact_sensitive_text(cleaned);
    let bearer_masked = mask_bare_bearer_tokens(&redacted);
    truncate_chars(&bearer_masked, HTTP_REJECTION_BODY_MAX_CHARS)
}

fn is_word_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_bearer_token_terminator(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(byte, b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'>')
}

fn mask_bare_bearer_tokens(text: &str) -> String {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        if i + 6 <= len
            && bytes[i..i + 6].eq_ignore_ascii_case(b"bearer")
            && (i == 0 || !is_word_char(bytes[i - 1]))
        {
            let mut ws = i + 6;
            while ws < len && matches!(bytes[ws], b' ' | b'\t') {
                ws += 1;
            }
            if ws > i + 6 && ws < len && !is_bearer_token_terminator(bytes[ws]) {
                let mut end = ws;
                while end < len && !is_bearer_token_terminator(bytes[end]) {
                    end += 1;
                }
                out.push_str(&text[i..ws]);
                out.push_str("[REDACTED]");
                i = end;
                continue;
            }
        }
        let ch = text[i..].chars().next().expect("i < text.len()");
        out.push(ch);
        i += ch.len_utf8();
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
    fn masks_bare_bearer_tokens_and_preserves_word_boundaries_and_utf8() {
        let sample = ["sample", "tok", "123"].join("-");
        let sneaky = ["sneaky", "tok", "999"].join("-");
        assert_eq!(
            sanitize_http_rejection_body(&format!("rejected Bearer {sample}")),
            "rejected Bearer [REDACTED]"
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
            sanitize_http_rejection_body("tokenbearer literal_value"),
            "tokenbearer literal_value"
        );
        assert_eq!(
            sanitize_http_rejection_body("code_bearer literal_value"),
            "code_bearer literal_value"
        );
        assert_eq!(sanitize_http_rejection_body("Bearer "), "Bearer ");
        assert_eq!(
            sanitize_http_rejection_body("Bearer \"quoted\""),
            "Bearer \"quoted\""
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
