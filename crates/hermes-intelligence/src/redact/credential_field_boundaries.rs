// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[test]
fn masking_limits_count_characters() {
    assert_eq!(mask_token("abcdefghijklmnoπq"), "***");
    assert_eq!(mask_token("abcdefghijklmnoπqr"), "abcdef...oπqr");
    assert_eq!(
        redact_password_assignments("pwd=abcd"),
        "[REDACTED_PASSWORD]"
    );
    assert_eq!(redact_password_assignments("pwd=abc"), "pwd=abc");
    assert_eq!(
        redact_password_assignments("before pwd: demo after"),
        "before [REDACTED_PASSWORD] after"
    );
}

#[test]
fn only_complete_placeholders_are_skipped() {
    for value in [
        "{{name",
        "${name",
        "name}",
        "name}}",
        "[REDACTED",
        "text]",
        "$",
        "$bad-name",
        "1x2",
        ".2",
        "2.",
    ] {
        assert!(!is_non_secret_value(value), "{value}");
        assert!(!is_numeric_literal(value), "{value}");
    }
    for value in ["", "***", "{{name}}", "[REDACTED]", "$name"] {
        assert!(is_non_secret_value(value), "{value}");
    }
    assert!(is_numeric_literal("-1.2e3"));
}

#[test]
fn acronym_boundaries_keep_initials_together() {
    assert_eq!(split_key_words("id2FA"), ["id2", "fa"]);
    assert_eq!(split_key_words("myAPIKey"), ["my", "api", "key"]);
    assert_eq!(split_key_words("HTTPServerID"), ["http", "server", "id"]);
    assert!(is_credential_key("myAPIKey"));
}

#[test]
fn escaped_quotes_close_at_the_matching_depth() {
    for input in [r#"{"token":'[REDACTED]'}"#, r#"{'token':"[REDACTED]"}"#] {
        assert_eq!(redact_json_fields(input), input);
    }
    let quoted = r#"{\"token\":\"$example\"}"#;
    assert_eq!(redact_json_fields(quoted), quoted);
    assert_eq!(
        redact_json_fields(r#"{\"token\":\"abcdefghijklmnopqr\"}"#),
        r#"{\"token\":\"abcdef...opqr\"}"#
    );
    assert_eq!(find_closing_quote(br#"a\"b""#, 0, b'"', 0, false), Some(5));
    assert_eq!(find_closing_quote(br#"a\\""#, 0, b'"', 0, false), Some(4));
    assert_eq!(
        find_closing_quote(br#"a\\\"b\""#, 0, b'"', 1, false),
        Some(8)
    );
    assert_eq!(find_closing_quote(b"abc\n\"", 0, b'"', 0, false), None);
    assert_eq!(
        redact_json_fields(r#"{"api_key":"a""token":"b"}"#),
        r#"{"api_key":"***""token":"***"}"#
    );
}

#[test]
fn field_prefilters_require_the_whole_prefix() {
    assert!(!may_have_password_key("password"));
    assert!(!may_have_password_key("value=1"));
    assert_eq!(match_env_assign("HOME=demo", 0), None);
    assert!(!is_uppercase_env_key("HOME"));
    assert!(!is_uppercase_env_key("lower_TOKEN"));
    assert_eq!(scan_env_value(b"'", 0), None);
    assert_eq!(strip_config_prefix("export "), None);
    assert_eq!(strip_config_prefix("-  "), None);
    assert_eq!(
        parse_config_key("_token: demo", 0),
        Some(("_token", 6, false))
    );
    assert_eq!(parse_config_key("!token: demo", 0), None);
    assert_eq!(plain_scalar("two words  # ignored"), "two words");
    for input in ["key: value", r#""token""#, ""] {
        assert!(!may_have_json_field(input));
    }
    assert!(may_have_json_field("'token': 12"));
    assert!(may_have_json_field(r#""token": 12"#));
    for line in ["  # token: value", "// token=x", " "] {
        assert_eq!(strip_config_prefix(line), None);
    }
    assert_eq!(
        parse_config_key(r#""token" = x"#, 0),
        Some(("token", 7, true))
    );
    assert_eq!(redact_config_assignments("token: demo"), "token: ***");
    assert_eq!(redact_config_assignments("token = demo"), "token = ***");
}

#[test]
fn partial_type_annotations_do_not_hide_values_from_redaction() {
    assert!(is_code_expression("Option<String>", b':'));
    for raw in ["left<", "right>"] {
        assert!(!is_code_expression(raw, b':'));
    }
}

#[test]
fn unicode_hspace_nested_placeholders_and_single_quoted_backslashes_are_handled() {
    assert_eq!(
        redact_env_assignments("API_KEY\u{00a0}=canaryValue"),
        "API_KEY\u{00a0}=***"
    );
    assert_eq!(
        redact_env_assignments("API_KEY=\u{00a0}canaryValue"),
        "API_KEY=\u{00a0}***"
    );
    assert_eq!(
        redact_env_assignments("API_KEY\n=canaryValue"),
        "API_KEY\n=canaryValue"
    );
    assert_eq!(
        redact_password_assignments("password\u{00a0}=canaryValue"),
        "[REDACTED_PASSWORD]"
    );

    let nested = format!("{}fallback{}", "TOKEN=${".repeat(1000), "}".repeat(1000));
    assert_eq!(redact_env_assignments(&nested), nested);
    assert_eq!(
        redact_password_assignments("password=${fallback}"),
        "password=${fallback}"
    );
    assert_eq!(
        redact_password_assignments("password=a&password=canaryValue"),
        "password=a&[REDACTED_PASSWORD]"
    );

    assert_eq!(
        redact_config_assignments(r"db_password = 'canary\'"),
        "db_password = '***'"
    );
    assert_eq!(
        redact_config_assignments("db_password: 'it''s-secret'"),
        "db_password: '***'"
    );
    assert_eq!(find_closing_single_quote(b"abc\n'", 0, false), None);
    assert_eq!(find_closing_single_quote(b"unclosed", 0, false), None);
}

#[test]
fn compound_placeholders_are_not_skipped_and_nested_ones_stay_intact() {
    for compound in [
        "${FIRST} password=canaryValue suffix=${LAST}",
        "{{FIRST}} password=canaryValue suffix={{LAST}}",
        "[REDACTED] password=canaryValue suffix=[x]",
        "${name}x",
        "{{name}}x",
        "{{}",
    ] {
        assert!(!is_non_secret_value(compound), "{compound}");
    }
    for nested in [
        "${a:-${b}}",
        "{{a {{b}}}}",
        "{{{{a}}}}",
        "{{{{{a}}}}",
        "[REDACTED_SECRET]",
    ] {
        assert!(is_non_secret_value(nested), "{nested}");
    }

    assert_eq!(
        redact_password_assignments("password=${FIRST} password=canaryValue suffix=${LAST}"),
        "[REDACTED_PASSWORD]"
    );
    assert_eq!(
        redact_password_assignments("password={{FIRST}} password=canaryValue suffix={{LAST}}"),
        "[REDACTED_PASSWORD]"
    );
    assert_eq!(
        redact_password_assignments("password=[REDACTED] password=canaryValue suffix=[x]"),
        "[REDACTED_PASSWORD]"
    );
    assert_eq!(
        redact_env_assignments("TOKEN=\"${FIRST} TOKEN=canaryValue suffix=${LAST}\""),
        "TOKEN=\"***\""
    );
    assert_eq!(
        redact_env_assignments("TOKEN=\"{{FIRST}} TOKEN=canaryValue suffix={{LAST}}\""),
        "TOKEN=\"***\""
    );
    assert_eq!(
        redact_env_assignments("TOKEN=\"[REDACTED] TOKEN=canaryValue suffix=[x]\""),
        "TOKEN=\"***\""
    );
}

#[test]
fn multiline_quoted_passwords_doubled_quote_previews_and_json_depth_bounds() {
    assert_eq!(
        redact_password_assignments("password=\"line1\nline2\""),
        "[REDACTED_PASSWORD]"
    );
    assert_eq!(
        redact_password_assignments("password=\"abc\ndef\""),
        "[REDACTED_PASSWORD]"
    );
    assert_eq!(
        redact_password_assignments("passwd=\"ab\\\"cd\nef\""),
        "[REDACTED_PASSWORD]"
    );
    assert_eq!(
        redact_password_assignments("password: 'hunter2hunter2\ndef'"),
        "[REDACTED_PASSWORD]"
    );
    assert_eq!(
        redact_password_assignments("password: 'abc\ndef'"),
        "[REDACTED_PASSWORD]"
    );
    assert_eq!(
        redact_password_assignments("pwd: 'it''s\nsecret'"),
        "[REDACTED_PASSWORD]"
    );
    assert_eq!(
        redact_password_assignments("password=\"abc\""),
        "password=\"abc\""
    );
    assert_eq!(
        redact_password_assignments("password=\"${DB_PASS}\""),
        "password=\"${DB_PASS}\""
    );
    assert_eq!(
        redact_password_assignments("password=\"unclosed\nother=visible"),
        "[REDACTED_PASSWORD]\nother=visible"
    );

    // Doubled single quotes in long YAML scalars must never be split by previews.
    assert_eq!(
        redact_config_assignments("api_key: 'abcde''abcdefghijklmnop'"),
        "api_key: '***'"
    );

    // JSON escape depth boundary: d = 7 is masked, d = 8 is skipped, and distinct depths stay linear.
    let s7 = "\\".repeat(7);
    assert_eq!(
        redact_json_fields(&format!("{s7}\"token{s7}\":{s7}\"secret{s7}\"")),
        format!("{s7}\"token{s7}\":{s7}\"***{s7}\"")
    );
    let s8 = "\\".repeat(8);
    let too_deep = format!("{s8}\"token{s8}\":{s8}\"secret{s8}\"");
    assert_eq!(redact_json_fields(&too_deep), too_deep);

    let mut adversarial = String::new();
    for d in 128..256 {
        let bs = "\\".repeat(d);
        adversarial.push_str(&bs);
        adversarial.push_str("\"token");
        adversarial.push_str(&bs);
        adversarial.push_str("\":");
        adversarial.push_str(&bs);
        adversarial.push('\'');
    }
    assert_eq!(redact_json_fields(&adversarial), adversarial);
}
