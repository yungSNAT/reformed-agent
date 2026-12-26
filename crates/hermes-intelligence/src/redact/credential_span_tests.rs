// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::redact_sensitive_text;

fn assert_idempotent_redaction(cases: &[(&str, &str)]) {
    for &(input, expected) in cases {
        let once = redact_sensitive_text(input);
        assert_eq!(once, expected, "first pass mismatch for {input:?}");
        assert_eq!(
            redact_sensitive_text(&once),
            expected,
            "second pass mismatch for {input:?}"
        );
    }
}

#[test]
fn desktop_gateway_env_span_markers_normalize_to_stars() {
    assert_idempotent_redaction(&[
        ("ok MY_TOKEN=\"[REDACTED]", "ok MY_TOKEN=\"***"),
        ("MY_TOKEN=\"[REDACTED]\"\n", "MY_TOKEN=\"***\"\n"),
        ("id;MY_TOKEN=\"[REDACTED]\"\n", "id;MY_TOKEN=\"***\"\n"),
        (
            "MY_TOKEN=\"[REDACTED]\": \"[REDACTED]\"\n",
            "MY_TOKEN=\"***\": \"[REDACTED]\"\n",
        ),
        (
            "PASSWORD=\"[REDACTED]\": \"[REDACTED]\"\n",
            "PASSWORD=\"***\": \"[REDACTED]\"\n",
        ),
        (
            "pre MY_TOKEN=\"[REDACTED]\"\nx\n",
            "pre MY_TOKEN=\"***\"\nx\n",
        ),
        ("MY_TOKEN=\"[REDACTED]", "MY_TOKEN=\"***"),
        ("id MY_TOKEN=\"[REDACTED]", "id MY_TOKEN=\"***"),
        ("echo \"TOKEN=\"[REDACTED]\"\n", "echo \"TOKEN=\"***\"\n"),
        ("echo 'TOKEN='[REDACTED]'\n", "echo 'TOKEN='***'\n"),
    ]);
}

#[test]
fn desktop_gateway_json_and_preserved_span_markers_match_contract() {
    assert_idempotent_redaction(&[
        (
            "=\"x\" \"token\": \"[REDACTED]\" \"secret\": \"[REDACTED]\", \"after\": 1\n",
            "=\"x\" \"token\": \"***\" \"secret\": \"***\", \"after\": 1\n",
        ),
        (
            "[REDACTED PRIVATE KEY]\n\"password\": \"[REDACTED]\"\n",
            "[REDACTED PRIVATE KEY]\n\"password\": \"***\"\n",
        ),
        (
            r#"{"client_secret": "[REDACTED]"}"#,
            r#"{"client_secret": "***"}"#,
        ),
        (
            "{'password': '[REDACTED]'}\n",
            "{'password': '[REDACTED]'}\n",
        ),
        (
            "api_key = \"[REDACTED]\" ok\n",
            "api_key = \"[REDACTED]\" ok\n",
        ),
        ("id \"[REDACTED]", "id \"[REDACTED]"),
    ]);
}
