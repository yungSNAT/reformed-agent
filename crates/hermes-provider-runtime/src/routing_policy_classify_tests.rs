use super::*;

#[test]
fn classify_provider_failure_distinguishes_request_too_large_from_context_window() {
    for (status, msg) in [
        (Some(413), "Request Entity Too Large"),
        (Some(413), "maximum context length exceeded"),
        (None, "Payload too large: exceeds 10MB body limit"),
        (Some(400), "Request body exceeds maximum allowed size"),
        (None, "HTTP 413: content too large"),
        (
            None,
            "request_too_large: payload exceeds limit for token input",
        ),
        (None, "request exceeds the maximum size"),
    ] {
        let kind = classify_provider_failure(status, msg);
        assert_eq!(kind, ProviderFailureKind::RequestTooLarge, "msg={msg}");
        assert!(!should_shrink_context_window(&kind));
    }

    for (status, msg) in [
        (
            Some(400),
            "This model's maximum context length is 128000 tokens",
        ),
        (
            Some(400),
            "prompt is too long: 210000 tokens > 200000 maximum",
        ),
        (None, "error: context_length_exceeded"),
        (None, "token limit exceeded for completion request"),
        (None, "input is too long for model context window"),
    ] {
        let kind = classify_provider_failure(status, msg);
        assert_eq!(
            kind,
            ProviderFailureKind::ContextWindowExceeded,
            "msg={msg}"
        );
        assert!(should_shrink_context_window(&kind));
    }
}

#[test]
fn classify_provider_failure_detects_quota_exhaustion_and_other() {
    for (status, msg) in [
        (Some(429), ""),
        (Some(429), "Rate limit reached for tokens per minute"),
        (
            Some(402),
            "You exceeded your current quota, check billing details",
        ),
        (None, "insufficient_quota: billing quota exhausted"),
        (Some(403), "RESOURCE_EXHAUSTED: too many requests"),
    ] {
        let kind = classify_provider_failure(status, msg);
        assert_eq!(kind, ProviderFailureKind::QuotaExhaustion, "msg={msg}");
        assert!(!should_shrink_context_window(&kind));
    }

    for (status, msg) in [
        (Some(500), "internal server error"),
        (Some(500), "model overloaded"),
        (Some(503), "upstream service temporarily unavailable"),
        (None, "file /tmp/report.txt does not exist"),
        (Some(400), "PDF input is not supported for model gpt-99"),
        (
            Some(400),
            "Reasoning effort is not supported for model o3-mini",
        ),
        (None, "remodel: foo not found"),
    ] {
        let kind = classify_provider_failure(status, msg);
        assert_eq!(kind, ProviderFailureKind::Other, "msg={msg}");
        assert!(!should_shrink_context_window(&kind));
    }
}

#[test]
fn provider_failure_kind_round_trips_serde() {
    for kind in [
        ProviderFailureKind::QuotaExhaustion,
        ProviderFailureKind::ContextWindowExceeded,
        ProviderFailureKind::RequestTooLarge,
        ProviderFailureKind::ModelNotFound {
            model_id: Some("openai/gpt-99".into()),
        },
        ProviderFailureKind::ModelNotFound { model_id: None },
        ProviderFailureKind::Other,
    ] {
        let decoded: ProviderFailureKind =
            serde_json::from_str(&serde_json::to_string(&kind).expect("ser")).expect("de");
        assert_eq!(decoded, kind);
    }
}

fn assert_model_not_found_cases(cases: &[(Option<u16>, &str, Option<&str>)]) {
    for &(status, msg, expected_id) in cases {
        let kind = classify_provider_failure(status, msg);
        assert_eq!(
            kind,
            ProviderFailureKind::ModelNotFound {
                model_id: expected_id.map(str::to_owned),
            },
            "msg={msg}"
        );
        assert!(!should_shrink_context_window(&kind));
    }
}

#[test]
fn classify_provider_failure_extracts_model_not_found_ids() {
    let escaped =
        r#"{"code":"model_not_found","message":"Model \"anthropic/claude-99\" not found"}"#;
    let gemini = "models/gemini-99-pro is not found for API version v1beta";
    assert_model_not_found_cases(&[
        (
            Some(404),
            "The model `gpt-99` does not exist",
            Some("gpt-99"),
        ),
        (
            None,
            "The model 'openai/gpt-9.5' does not exist",
            Some("openai/gpt-9.5"),
        ),
        (
            Some(404),
            r#"{"error":{"message":"model: claude-99-sonnet"}}"#,
            Some("claude-99-sonnet"),
        ),
        (None, escaped, Some("anthropic/claude-99")),
        (Some(404), gemini, Some("gemini-99-pro")),
        (
            None,
            r#"model "llama99:8b" not found, try pulling it first"#,
            Some("llama99:8b"),
        ),
        (
            Some(400),
            "Invalid model id: foo/bar-1.0.",
            Some("foo/bar-1.0"),
        ),
        (
            Some(404),
            "model_id: gpt-6-mini not found",
            Some("gpt-6-mini"),
        ),
        (Some(404), "model gpt-99 not found", Some("gpt-99")),
        (Some(404), "model: mistral not found", Some("mistral")),
        (
            Some(404),
            r#"{"model":"gpt-99","error":"not found"}"#,
            Some("gpt-99"),
        ),
    ]);
}

#[test]
fn classify_provider_failure_ignores_ambiguous_model_not_found_text() {
    assert_model_not_found_cases(&[
        (Some(404), "404 Not Found", None),
        (None, "model not found", None),
        (Some(404), "The model you requested does not exist", None),
        (Some(404), "Model deployment not found", None),
        (Some(404), "model '---' does not exist", None),
        (Some(404), "remodel: foo not found", None),
        (None, r#"{"error":"invalid model","code":404}"#, None),
        (Some(404), "model '' does not exist", None),
        (Some(404), "model \"caf\u{00e9}-\u{1f680}\" not found", None),
    ]);
}
