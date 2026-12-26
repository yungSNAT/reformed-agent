// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Regression tests for extended Slack, AWS/GitLab/webhook prefixes and Australian TFN redaction.

use super::{au_tfn, redact_sensitive_text, IPV4_RE, PHONE_RE};

fn assert_redacted_token(token: &str, expected: &str, secret_middle: &str) {
    let out = redact_sensitive_text(token);
    assert_eq!(out, expected);
    assert!(!out.contains(secret_middle), "leaked middle in {out}");
    assert_eq!(redact_sensitive_text(&out), out, "not idempotent: {out}");
}

#[test]
fn redacts_slack_aws_gitlab_and_webhook_tokens() {
    let body = format!("{}MIDDLE1234", "a".repeat(6));
    let cases = [
        (format!("xoxb-{body}"), "xoxb-a...1234"),
        (format!("xoxp-{body}"), "xoxp-a...1234"),
        (format!("xoxa-{body}"), "xoxa-a...1234"),
        (format!("xoxr-{body}"), "xoxr-a...1234"),
        (format!("xoxs-{body}"), "xoxs-a...1234"),
        (format!("xoxe.xoxb-{body}"), "xoxe.x...1234"),
        (format!("xoxe.xoxp-{body}"), "xoxe.x...1234"),
        (format!("xoxe.xapp-{body}"), "xoxe.x...1234"),
        (format!("xoxe-1-{body}"), "xoxe-1...1234"),
        (format!("xoxc-{body}"), "xoxc-a...1234"),
        (
            format!("{}-1-{}-1700000000-MIDDLE1234", "xapp", "A00000"),
            "xapp-1...1234",
        ),
        (format!("ASIA{}MIDDLEWXYZ", "0".repeat(6)), "ASIA00...WXYZ"),
        (format!("glpat-{body}"), "glpat-...1234"),
        (format!("whsec_{body}"), "whsec_...1234"),
    ];
    for (token, expected) in cases {
        assert_redacted_token(&token, expected, "MIDDLE");
    }
}

#[test]
fn redacts_webhook_secrets_with_base64_symbols() {
    let secret = format!("whsec_{}MIDDLE+/==", "a".repeat(6));
    assert_redacted_token(&secret, "whsec_...+/==", "MIDDLE");
}

#[test]
fn redacts_xoxd_cookies_with_raw_and_percent_encoded_base64() {
    let plain = format!("xoxd-{}MIDDLE1234", "a".repeat(6));
    assert_redacted_token(&plain, "xoxd-a...1234", "MIDDLE");

    let raw_b64 = format!("xoxd-{}MIDDLE+/==", "b".repeat(6));
    assert_redacted_token(&raw_b64, "xoxd-b...+/==", "MIDDLE");

    let encoded_b64 = format!("xoxd-{}MIDDLE%2B%2F%3D%3D", "c".repeat(6));
    assert_redacted_token(&encoded_b64, "xoxd-c...D%3D", "MIDDLE");

    let cookie = format!("Cookie: d={encoded_b64}; session=visible");
    let out = redact_sensitive_text(&cookie);
    assert_eq!(out, "Cookie: d=xoxd-c...D%3D; session=visible");
    assert_eq!(redact_sensitive_text(&out), out);
}

#[test]
fn enforces_prefix_length_boundaries() {
    let nine = "a".repeat(9);
    let ten = "a".repeat(10);
    for prefix in ["xoxe-", "xoxc-", "xoxd-", "xapp-1-", "glpat-"] {
        let too_short = format!("{prefix}{nine}");
        assert_eq!(redact_sensitive_text(&too_short), too_short);

        let min_match = format!("{prefix}{ten}");
        assert_eq!(redact_sensitive_text(&min_match), "***", "{min_match}");
    }

    let xoxe_nested_short = format!("xoxe.xoxb-{nine}");
    assert_eq!(redact_sensitive_text(&xoxe_nested_short), xoxe_nested_short);
    let xoxe_nested_min = format!("xoxe.xoxb-{ten}");
    assert_eq!(redact_sensitive_text(&xoxe_nested_min), "xoxe.***");

    let fifteen = "B".repeat(15);
    let sixteen = format!("{}WXYZ", "B".repeat(12));
    for (prefix, expected) in [("ASIA", "ASIABB...WXYZ"), ("whsec_", "whsec_...WXYZ")] {
        let too_short = format!("{prefix}{fifteen}");
        assert_eq!(redact_sensitive_text(&too_short), too_short);

        let min_match = format!("{prefix}{sixteen}");
        assert_eq!(redact_sensitive_text(&min_match), expected, "{min_match}");
    }
}

#[test]
fn short_tokens_after_the_rotation_marker_show_no_characters() {
    let cases = [
        ("xoxe.xoxb-aaaaaabcde12".to_string(), "xoxe.***"),
        (format!("xoxe.xoxp-{}", "a".repeat(12)), "xoxe.***"),
        (format!("xoxe.xoxp-{}", "a".repeat(13)), "xoxe.x...aaaa"),
        (format!("xoxe.xapp-1-{}", "a".repeat(10)), "xoxe.***"),
    ];
    for (token, expected) in cases {
        let out = redact_sensitive_text(&token);
        assert_eq!(out, expected);
        assert_eq!(redact_sensitive_text(&out), out, "not idempotent: {out}");
    }
}

#[test]
fn redacts_tokens_after_literal_escapes_in_json_source() {
    let body = format!("{}MIDDLE1234", "a".repeat(6));
    let cases = [
        (format!("xoxb-{body}"), "xoxb-a...1234"),
        (format!("xoxe-1-{body}"), "xoxe-1...1234"),
        (format!("xoxe.xoxp-{body}"), "xoxe.x...1234"),
        (format!("xoxd-{body}"), "xoxd-a...1234"),
        (format!("xapp-1-{body}"), "xapp-1...1234"),
        (format!("ASIA{}MIDDLEWXYZ", "0".repeat(6)), "ASIA00...WXYZ"),
        (format!("glpat-{body}"), "glpat-...1234"),
        (format!("whsec_{body}"), "whsec_...1234"),
    ];
    for (token, expected) in cases {
        for escape in [r"\n", r"\r", r"\t"] {
            let json = format!(r#"{{"content":"Details:{escape}{token}"}}"#);
            let out = redact_sensitive_text(&json);
            assert_eq!(
                out,
                format!(r#"{{"content":"Details:{escape}{expected}"}}"#)
            );
            assert_eq!(redact_sensitive_text(&out), out, "not idempotent: {out}");
        }
    }
}

#[test]
fn masks_sixteen_capitals_after_asia_because_real_key_ids_can_have_no_digit() {
    let out = redact_sensitive_text(format!("ASIA{}", "PACIFICOPERATION"));
    assert_eq!(out, "ASIAPA...TION");
    assert_eq!(redact_sensitive_text(&out), out);
}

#[test]
fn ignores_left_boundary_and_lookalike_negatives() {
    let tail = "a".repeat(16);
    let unchanged = [
        format!("myxoxe-1-{tail}"),
        format!("fxapp-1-{tail}"),
        format!("myASIA{}", "A".repeat(16)),
        format!("myglpat-{tail}"),
        format!("mywhsec_{tail}"),
        format!("xoxz-{tail}"),
        format!("xapp-abc-{tail}"),
        format!("xoxe.foo-{tail}"),
        format!("xoxb-{}", "a".repeat(5)),
        "ASIAPACIFICDATACENTER".to_string(),
        "ASIAPACIFICREGION2026".to_string(),
    ];
    for text in unchanged {
        assert_eq!(redact_sensitive_text(&text), text);
    }
}

#[test]
fn redacts_tokens_in_json_and_env_assignments_idempotently() {
    let slack_token = format!("xoxe.xoxb-{}SECRET9999", "d".repeat(6));
    let json = format!(r#"{{"token": "{slack_token}"}}"#);
    let json_out = redact_sensitive_text(&json);
    assert_eq!(json_out, r#"{"token": "***"}"#);
    assert!(!json_out.contains("SECRET9999"));
    assert_eq!(redact_sensitive_text(&json_out), json_out);

    let env = format!("SLACK_TOKEN={slack_token}");
    let env_out = redact_sensitive_text(&env);
    assert_eq!(env_out, "SLACK_TOKEN=***");
    assert!(!env_out.contains("SECRET9999"));
    assert_eq!(redact_sensitive_text(&env_out), env_out);
}

#[test]
fn validates_au_tfn_checksums() {
    // 123456782: weighted sum mod 11 = 253 % 11 = 0 (9-digit, no zero).
    // 12345677:  weighted sum mod 11 = 154 % 11 = 0 (8-digit, no zero).
    assert!(au_tfn::is_valid_au_tfn("123456782"));
    assert!(au_tfn::is_valid_au_tfn("12345677"));
    assert!(!au_tfn::is_valid_au_tfn("123456783"));
    assert!(!au_tfn::is_valid_au_tfn("12345678"));
    assert!(!au_tfn::is_valid_au_tfn("000000000"));
    assert!(!au_tfn::is_valid_au_tfn("00000000"));
    assert!(!au_tfn::is_valid_au_tfn("1234567"));
    assert!(!au_tfn::is_valid_au_tfn("1234567820"));
}

#[test]
fn redacts_cue_prefixed_au_tfns() {
    let redacted = [
        ("TFN: 123456782", "TFN: [REDACTED_TFN]"),
        ("tfn = 123 456 782", "tfn = [REDACTED_TFN]"),
        (
            "Tax File Number 123-456-782",
            "Tax File Number [REDACTED_TFN]",
        ),
        ("tax_file_no. #123456782", "tax_file_no. #[REDACTED_TFN]"),
        ("TFN: 12345677", "TFN: [REDACTED_TFN]"),
        ("TFN: 12 345 677", "TFN: [REDACTED_TFN]"),
        ("TFN: 123-456-77", "TFN: [REDACTED_TFN]"),
        ("TFN: 123 456 782.", "TFN: [REDACTED_TFN]."),
    ];
    for (input, expected) in redacted {
        let out = redact_sensitive_text(input);
        assert_eq!(out, expected, "input={input}");
        assert_eq!(redact_sensitive_text(&out), out, "not idempotent: {out}");
    }
}

#[test]
fn redacts_au_tfns_across_newlines_json_and_card_numbers() {
    let cases = [
        (
            "TFN: 12345677\n1. Gross income",
            "TFN: [REDACTED_TFN]\n1. Gross income",
        ),
        (
            "TFN: 12345677 1 dependant",
            "TFN: [REDACTED_TFN] 1 dependant",
        ),
        ("TFN: 12345677\t1", "TFN: [REDACTED_TFN]\t1"),
        ("TFN: 12345677-1", "TFN: [REDACTED_TFN]-1"),
        (
            "TFN: 12345677\n4. Deductions",
            "TFN: [REDACTED_TFN]\n4. Deductions",
        ),
        (r#"{"tfn": "123456782"}"#, r#"{"tfn": "[REDACTED_TFN]"}"#),
        (
            r#"{"tax_file_number": "123 456 782"}"#,
            r#"{"tax_file_number": "[REDACTED_TFN]"}"#,
        ),
        (r#"TFN="123456782""#, r#"TFN="[REDACTED_TFN]""#),
        ("TFN: 1234 5677 1234 5678", "TFN: [REDACTED_CC]"),
    ];
    for (input, expected) in cases {
        let out = redact_sensitive_text(input);
        assert_eq!(out, expected, "input={input}");
        assert_eq!(redact_sensitive_text(&out), out, "not idempotent: {out}");
    }
}

#[test]
fn redacts_au_tfns_with_wide_separators() {
    let cases = [
        (
            r#"{"tfn":        "123456782"}"#.to_string(),
            r#"{"tfn":        "[REDACTED_TFN]"}"#.to_string(),
        ),
        (
            r#"{\"tfn\": \"123456782\"}"#.to_string(),
            r#"{\"tfn\": \"[REDACTED_TFN]\"}"#.to_string(),
        ),
        (
            format!("TFN{}123456782", " \t".repeat(64)),
            format!("TFN{}[REDACTED_TFN]", " \t".repeat(64)),
        ),
        ("TFN: 123  456  782".into(), "TFN: [REDACTED_TFN]".into()),
        ("TFN: 123\t\t456--782".into(), "TFN: [REDACTED_TFN]".into()),
        (
            "TFN: 12345677  1 dependant".into(),
            "TFN: [REDACTED_TFN]  1 dependant".into(),
        ),
    ];
    for (input, expected) in cases {
        let out = redact_sensitive_text(&input);
        assert_eq!(out, expected, "input={input}");
        assert_eq!(redact_sensitive_text(&out), out, "not idempotent: {out}");
    }
}

#[test]
fn redacts_au_tfns_in_common_cue_layouts() {
    let layouts = [
        "**TFN:** {}",
        "**TFN**: {}",
        "| TFN | {} |",
        "<tfn>{}</tfn>",
        "`TFN`: {}",
        "TFN \u{2013} {}",
        "TFN \u{2014} {}",
        "TFN/{}",
        "Tax File Number (TFN): {}",
        "TFN ({})",
        "TFNs: {}",
        "Tax file numbers: {}",
        "TFN{}",
        "TFN No. {}",
        "TFN number: {}",
        "tfn_{}",
        "tfn_number: {}",
        "employee_tfn: {}",
        "employee_tfn_number={}",
        "employeeTfn: {}",
        "employeeTFN: {}",
        "tfnNumber: {}",
        "employeeTaxFileNumber: {}",
        r#"{"content":"Details:\nTFN: {}"}"#,
        r#"{"content":"Details:\r\n\ttfn: {}"}"#,
        r#"{"content":"TFN:\n{}"}"#,
    ];
    for layout in layouts {
        for tfn in ["123456782", "123 456 782", "12345677"] {
            let input = layout.replace("{}", tfn);
            let expected = layout.replace("{}", "[REDACTED_TFN]");
            let out = redact_sensitive_text(&input);
            assert_eq!(out, expected, "input={input}");
            assert_eq!(redact_sensitive_text(&out), out, "not idempotent: {out}");
        }
    }
}

#[test]
fn redacts_au_tfns_after_emails() {
    assert_eq!(
        redact_sensitive_text("user+TFN-123456782@example.com"),
        "[REDACTED_EMAIL]"
    );
}

/// The phone and IP address steps alone, as they were before the TFN step.
fn without_tfn_step(input: &str) -> String {
    let phones = PHONE_RE.replace_all(input, "[REDACTED_PHONE]");
    IPV4_RE.replace_all(&phones, "[REDACTED_IP]").into_owned()
}

#[test]
fn digits_after_an_au_tfn_stay_masked() {
    // Input, output without the TFN step, output now.
    let cases = [
        (
            "TFN: 123456782\n0412 345 678",
            "TFN: [REDACTED_PHONE] 345 678",
            "TFN: [REDACTED_TFN]\n[REDACTED_PHONE]",
        ),
        (
            "TFN: 123456782 555 1234",
            "TFN: 123[REDACTED_PHONE]",
            "TFN: [REDACTED_TFN] [REDACTED_PHONE]",
        ),
        (
            "TFN: 123 456 782 1234",
            "TFN: [REDACTED_PHONE]",
            "TFN: [REDACTED_TFN] [REDACTED_PHONE]",
        ),
        (
            "TFN: 123456782 0412345678",
            "TFN: [REDACTED_PHONE]345678",
            "TFN: [REDACTED_TFN] [REDACTED_PHONE]",
        ),
        (
            "TFN: 12345677 1234, then 0412345678",
            "TFN: [REDACTED_PHONE], then [REDACTED_PHONE]",
            "TFN: [REDACTED_TFN] [REDACTED_PHONE], then [REDACTED_PHONE]",
        ),
        (
            "TFN: 123 456 782.1.2.3",
            "TFN: 123 456 [REDACTED_IP]",
            "TFN: [REDACTED_TFN].[REDACTED_PHONE]",
        ),
        (
            "(TFN 123456782) 555 1234",
            "(TFN 123[REDACTED_PHONE]",
            "(TFN [REDACTED_TFN][REDACTED_PHONE]",
        ),
        (
            "TFN: 123456782+1 555 123 4567 12",
            "TFN: 123456782[REDACTED_PHONE] 12",
            "TFN: [REDACTED_TFN][REDACTED_PHONE] 12",
        ),
    ];
    for (input, before, expected) in cases {
        assert_eq!(without_tfn_step(input), before, "input={input}");
        let out = redact_sensitive_text(input);
        assert_eq!(out, expected, "input={input}");
        let has_run = out
            .split(|c: char| !c.is_ascii_digit())
            .any(|run| run.len() >= 4);
        assert!(!has_run, "4 digits together in {out}");
        assert_eq!(redact_sensitive_text(&out), out, "not idempotent: {out}");
    }
}

#[test]
fn phone_masking_is_unchanged_without_an_au_tfn() {
    let inputs = [
        "Call 0412345678 or 555-123-4567",
        "123456782\n0412 345 678",
        "TFN: 123456783 555 1234",
        "TFN: 123456783\n0412 345 678",
    ];
    for input in inputs {
        assert_eq!(
            redact_sensitive_text(input),
            without_tfn_step(input),
            "input={input}"
        );
    }
}

#[test]
fn preserves_invalid_and_uncued_au_tfn_candidates() {
    let unchanged = [
        "TFN: 123456783",
        "TFN: 123456770",
        "TFN: 12345678",
        "TFN: 12345678 9",
        "TFN: 000000000",
        "TFN: 00000000",
        "ref 123456782",
        "ref 12345677",
        "TFN: 1234567",
        "TFN: 1234567820",
        "TFN: 123456782a",
        "TFN: 123   456   782",
        "mytfn: 123456782",
        "mytfn_number: 123456782",
        "syntax file number 123456782",
        "tax_file_note 123456782",
        "TFNote 123456782",
        "TFN is 123456782",
        "[REDACTED_TFN] 123456782",
    ];
    for input in unchanged {
        assert_eq!(au_tfn::redact_au_tfns(input), input, "tfn input={input}");
        if input != "TFN: 1234567820" {
            assert_eq!(redact_sensitive_text(input), input, "input={input}");
        } else {
            assert_eq!(redact_sensitive_text(input), "TFN: [REDACTED_PHONE]");
        }
    }
}
