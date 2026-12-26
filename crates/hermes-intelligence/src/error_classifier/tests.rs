// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Unit tests for `error_classifier`, byte-cap routing, and response-size masking.

use hermes_core::AgentError;

use super::{ErrorCategory, ErrorClassifier, RetryStrategy};

pub(super) fn assert_all(messages: &[&str], category: ErrorCategory, strategy: RetryStrategy) {
    let classifier = ErrorClassifier::new();
    for message in messages {
        let actual_cat = classifier.classify(&AgentError::LlmApi((*message).to_string()));
        assert_eq!(actual_cat, category, "category mismatch for: {message}");
        assert_eq!(
            classifier.recommend_strategy(&actual_cat),
            strategy,
            "strategy mismatch for: {message}"
        );
    }
}

fn backoff(max_retries: u32, base_delay_secs: u64) -> RetryStrategy {
    RetryStrategy::RetryWithBackoff {
        max_retries,
        base_delay_secs,
    }
}

#[test]
fn classifies_provider_messages_and_recommends_retries() {
    use ErrorCategory::{
        AuthFailed, ContextTooLong, InvalidRequest, ModelOverloaded, RateLimit, ServerError,
        Timeout, Unknown,
    };
    use RetryStrategy::{NoRetry, RetryOnce, UseFallbackModel};

    assert_all(&["HTTP 401 Unauthorized"], AuthFailed, NoRetry);
    assert_all(
        &[
            "maximum context exceeded",
            "HTTP 400: context length exceeded",
        ],
        ContextTooLong,
        UseFallbackModel,
    );
    assert_all(
        &["400 bad request", "bad request", "HTTP 400"],
        InvalidRequest,
        NoRetry,
    );
    assert_all(
        &["model at capacity", "The model is overloaded", "HTTP 503"],
        ModelOverloaded,
        UseFallbackModel,
    );
    assert_all(
        &[
            "500 internal server error",
            "HTTP 500",
            "Internal server error",
        ],
        ServerError { status_code: 500 },
        backoff(2, 2),
    );
    assert_all(
        &["502 bad gateway", "HTTP 502", "Bad gateway"],
        ServerError { status_code: 502 },
        backoff(2, 2),
    );
    assert_all(
        &["rate_limit exceeded", "HTTP 429 slow down"],
        RateLimit {
            retry_after_secs: None,
        },
        backoff(3, 5),
    );
    assert_all(
        &[
            "[SSL: BAD_RECORD_MAC] sslv3 alert bad record mac (_ssl.c:2580)",
            "ERR_SSL_SSL/TLS_ALERT_BAD_RECORD_MAC during stream",
            "server timed out",
            "read timeout",
        ],
        Timeout,
        RetryOnce,
    );
    assert_all(&["unexpected provider response"], Unknown, RetryOnce);
}

#[test]
fn recommends_fallback_and_custom_backoff_strategies() {
    let classifier = ErrorClassifier::new();
    assert_eq!(
        classifier.recommend_strategy(&ErrorCategory::ServerError { status_code: 504 }),
        RetryStrategy::NoRetry
    );
    assert_eq!(
        classifier.recommend_strategy(&ErrorCategory::RateLimit {
            retry_after_secs: Some(10),
        }),
        backoff(3, 10)
    );
}

#[test]
fn classifies_structured_agent_errors() {
    use ErrorCategory::{
        AuthFailed, ContextTooLong, InvalidRequest, NetworkError, RateLimit, Timeout,
    };
    use RetryStrategy::{NoRetry, RetryOnce, UseFallbackModel};

    let classifier = ErrorClassifier::new();
    let cases = [
        (
            AgentError::AuthFailed("bad key".into()),
            AuthFailed,
            NoRetry,
        ),
        (AgentError::ContextTooLong, ContextTooLong, UseFallbackModel),
        (AgentError::Timeout("deadline".into()), Timeout, RetryOnce),
        (
            AgentError::RateLimited {
                retry_after_secs: Some(12),
            },
            RateLimit {
                retry_after_secs: Some(12),
            },
            backoff(3, 12),
        ),
        (AgentError::Config("bad".into()), InvalidRequest, NoRetry),
        (AgentError::Io("reset".into()), NetworkError, backoff(3, 1)),
    ];
    for (err, expected_cat, expected_strat) in cases {
        let cat = classifier.classify(&err);
        assert_eq!(cat, expected_cat, "variant mismatch for {err:?}");
        assert_eq!(
            classifier.recommend_strategy(&cat),
            expected_strat,
            "strategy for {err:?}"
        );
    }
}

#[test]
fn classifies_unknown_agent_error_variants() {
    let classifier = ErrorClassifier::new();
    for err in [
        AgentError::ToolExecution("err".into()),
        AgentError::MaxTurnsExceeded,
        AgentError::InvalidToolCall("x".into()),
        AgentError::Interrupted { message: None },
    ] {
        let cat = classifier.classify(&err);
        assert_eq!(cat, ErrorCategory::Unknown, "unknown variant for {err:?}");
        assert_eq!(
            classifier.recommend_strategy(&cat),
            RetryStrategy::RetryOnce
        );
    }
}

#[test]
fn classifies_gateway_diagnostics() {
    use ErrorCategory::{NetworkError, Timeout, Unknown};
    use RetryStrategy::RetryOnce;

    let classifier = ErrorClassifier::new();
    for (msg, expected_cat, expected_strat) in [
        ("DNS lookup failed", NetworkError, backoff(3, 1)),
        ("network unavailable", NetworkError, backoff(3, 1)),
        ("connection lost", NetworkError, backoff(3, 1)),
        ("request timed out", Timeout, RetryOnce),
        ("unexpected gateway response", Unknown, RetryOnce),
    ] {
        let cat = classifier.classify(&AgentError::Gateway(msg.into()));
        assert_eq!(cat, expected_cat, "gateway category for {msg}");
        assert_eq!(
            classifier.recommend_strategy(&cat),
            expected_strat,
            "gateway strategy for {msg}"
        );
    }
}

#[test]
fn response_size_and_output_limits_do_not_trigger_request_compression() {
    use ErrorCategory::{ContextTooLong, InvalidRequest, PayloadTooLarge, ResponseTooLarge};
    use RetryStrategy::{NoRetry, UseFallbackModel};

    let response_only = [
        "Response payload too large",
        "HTTP 400: Response payload too large",
        "Response size exceeds the limit of 8000 bytes",
        "Response body is larger than the maximum allowed size",
        "Response: body size exceeds 50331648 bytes",
        "Response content-length exceeds 50331648 bytes",
        "Response content-length exceeds the limit of 50331648 bytes",
        "Response content-length 50331649 exceeds 50331648 bytes",
        "Response content-length: 50331649 exceeds the limit of 50331648 bytes",
        "Response  decoded body exceeds 50331648 bytes",
        "HTTP 400: Output token limit of 8192 exceeded",
        "Response exceeded model output limit of 16384 tokens",
        "HTTP 400: max_output_tokens exceeds model limit of 16384",
        "HTTP 400: max_completion_tokens (16384) > 8192",
        "HTTP 400: max_output_tokens: 16384 > 8192",
        "HTTP 400: max_output_tokens must be <= 8192",
        "HTTP 400: max_output_tokens must be < 8192",
        "HTTP 400: max_output_tokens must be less than or equal to 8192",
        "HTTP 400: max_completion_tokens must be at most 8192",
        "HTTP 400: max_output_tokens <= 8192",
        "HTTP 400: max_output_tokens cannot exceed 8192",
        "HTTP 400: max_output_tokens is too large",
        "HTTP 400: output token limit reached",
    ];
    assert_all(&response_only, ResponseTooLarge, NoRetry);
    assert_all(
        &[
            "Output limit 6000",
            "Output limit 6000.",
            "Output limit 6000. Current context length is 36000 tokens.",
        ],
        ResponseTooLarge,
        NoRetry,
    );
    for message in response_only {
        let with_prompt = format!("{message}; prompt is too long");
        let with_body = format!("{message}; request body too large");
        assert_all(&[&with_prompt], ContextTooLong, UseFallbackModel);
        assert_all(&[&with_body], PayloadTooLarge, NoRetry);
    }
    assert_all(
        &[
            "HTTP 400: invalid response body json",
            "HTTP 400: invalid type for max_output_tokens",
            "HTTP 400: max_output_tokens must be > 0",
            "HTTP 400: max_completion_tokens must be greater than 0",
            "HTTP 400: max_completion_tokens > 0",
            "HTTP 400: max_output_tokens is 512; field width must be > 0",
            "HTTP 400: max_output_tokens (missing value)",
        ],
        InvalidRequest,
        NoRetry,
    );
}

#[test]
fn request_history_response_caps_remain_payload_too_large() {
    assert_all(
        &[
            "HTTP 400: MCP tool response payload too large",
            "HTTP 400: function response size exceeds the limit",
            "HTTP 400: function_response.response payload exceeds the limit of 1048576 bytes",
            "HTTP 400: The request/response size exceeds the limit",
            "HTTP 400: request and response size exceeds the limit",
            "HTTP 400: request or response size exceeds the limit",
        ],
        ErrorCategory::PayloadTooLarge,
        RetryStrategy::NoRetry,
    );
}

#[test]
fn explicit_status_labels_are_not_host_ports() {
    assert_all(
        &[
            "status:401",
            "status_code:401",
            "code:401",
            "HTTP:401",
            "HTTP/2 401",
            "upstream error:401",
            "HTTP 401, try again",
            "401. Please sign in",
            "401 token has expired",
            "HTTP 401 token invalid",
        ],
        ErrorCategory::AuthFailed,
        RetryStrategy::NoRetry,
    );
    assert_all(
        &["status:429", "status:429, request req-500-a"],
        ErrorCategory::RateLimit {
            retry_after_secs: None,
        },
        backoff(3, 5),
    );
}

#[test]
fn embedded_status_does_not_override_authentication() {
    assert_all(
        &[
            "HTTP 401: req-413-abc",
            "HTTP 401: req-413",
            "code=401 model-413-test",
        ],
        ErrorCategory::AuthFailed,
        RetryStrategy::NoRetry,
    );
    assert_all(
        &[
            "host.example:413",
            "host-status:401",
            "https://host:429/path",
            "https://status:401/api",
            "413-example",
        ],
        ErrorCategory::Unknown,
        RetryStrategy::RetryOnce,
    );
}

#[test]
fn status_tokens_exclude_identifiers_decimal_counts_and_ports() {
    for invalid in ["", "41", "4xx", "4130"] {
        assert!(!super::has_http_status("http 4130", invalid));
    }
    assert!(super::has_http_status("503-service unavailable", "503"));
    assert!(super::has_http_status(
        "403-forbidden: permission denied",
        "403"
    ));
    assert!(!super::has_http_status("403-forbidden-abc12", "403"));
    assert!(!super::has_http_status("401-unauthorized-abc12", "401"));
    for id in [
        "503-service unavailablex",
        "req-503-service unavailable",
        "503-abc12",
    ] {
        assert!(!super::has_http_status(id, "503"), "{id}");
    }
    assert_all(
        &[
            "model_413 rejected",
            "modèle413é rejected",
            "request req_401abc declined",
            "validation at [::1]:429",
            "host.internal:503/v1",
            "schema 1.413.2 rejected",
            "found 1,413 items",
            "version 413.5 unavailable",
            "usage 413 tokens",
            "usage 401 token",
            "401 token budget",
        ],
        ErrorCategory::Unknown,
        RetryStrategy::RetryOnce,
    );
    assert_all(
        &["req_413, HTTP 401", "host:413 reported status=401"],
        ErrorCategory::AuthFailed,
        RetryStrategy::NoRetry,
    );
}

#[test]
fn explicit_response_only_caps_override_the_413_default() {
    assert_all(
        &[
            "HTTP 413: Response payload too large",
            "HTTP 413: Response content-length exceeds 50331648 bytes",
            "HTTP 413: Output token limit of 8192 exceeded",
            "HTTP 413: Output token limit: 8192 exceeded",
        ],
        ErrorCategory::ResponseTooLarge,
        RetryStrategy::NoRetry,
    );
    assert_all(
        &["HTTP 413: Response payload too large; prompt is too long"],
        ErrorCategory::ContextTooLong,
        RetryStrategy::UseFallbackModel,
    );
    assert_all(
        &["HTTP 413: Response payload too large; request body too large"],
        ErrorCategory::PayloadTooLarge,
        RetryStrategy::NoRetry,
    );
}

#[test]
fn http_413_routes_payload_byte_caps_and_image_caps() {
    assert_all(
        &[
            "HTTP 413: Request too large; max_completion_tokens: 4096",
            "HTTP 413: max_output_tokens: 4096; request too large",
            "HTTP 413: request too large; output token limit: 4096",
            "HTTP 413: request too large; output limit: 4096",
            "output limit: 4096; HTTP 413: request too large",
            "output limit 4096. HTTP 413: request too large",
            "HTTP 413: request too large; trim tokens and try again",
            "HTTP 413: request too large; max_output_tokens: 4096 tokens",
            "HTTP 413 Request Entity Too Large",
            r#"413 {"type":"error","error":{"type":"request_too_large","message":"Request exceeds the maximum size"}}"#,
            r#"Error code: 413 - {"error": "request too large", "max_tokens": 4096}"#,
            "413 Request body too large (25MB > 20MB). Reduce images or tokens.",
            "413 Request too large. Max body size is 20MB (about 1,000,000 tokens).",
            "413 Request Entity Too Large. Tip: large images use ~1600 tokens; reduce image size.",
            "413 Request Entity Too Large. Please reduce the size and try again in a few minutes.",
        ],
        ErrorCategory::PayloadTooLarge,
        RetryStrategy::NoRetry,
    );
    assert_all(
        &["HTTP 413: image exceeds 5MB maximum"],
        ErrorCategory::ImageTooLarge,
        RetryStrategy::NoRetry,
    );
}

#[test]
fn http_413_routes_token_caps_and_rate_limits() {
    assert_all(
        &[
            "HTTP 413: prompt is too long: 250000 tokens > 200000 maximum",
            "HTTP 413: Request too large for model `llama-3.3-70b` on tokens per minute (TPM): Limit 6000, Requested 7934 (code: rate_limit_exceeded)",
            "413 Request too large (TPM): Limit 6000, Requested 7934",
            "413 Request body too large. Max size: 8k tokens.",
            "413 Payload size exceeds the token limit of 8192",
        ],
        ErrorCategory::ContextTooLong,
        RetryStrategy::UseFallbackModel,
    );
    assert_all(
        &["HTTP 413: Rate limit exceeded: too many requests, try again in 20s"],
        ErrorCategory::RateLimit {
            retry_after_secs: None,
        },
        backoff(3, 5),
    );
}

#[test]
fn hosted_400_and_statusless_byte_caps_and_image_caps() {
    assert_all(
        &[
            "HTTP 400: RequestSize(bytes): 34021227, Limit(bytes): 33554432",
            "HTTP 400: RequestSize(bytes) 34021227, Limit(bytes) 33554432",
            "HTTP 400: The message size (30037042 bytes) exceeds 30.000MB limit.",
            "HTTP 400: The message size exceeds 30MB limit.",
            "HTTP 400: Request exceeds the maximum size",
            "HTTP 400: Request exceeds the maximum size of 20 MB",
            "HTTP 400: Request exceeds the maximum size of the window",
            "Request exceeds the maximum size",
            "HTTP 400: request body too large, must be less than 20MB",
            "HTTP 400: Request size exceeds the limit of 10485760",
            "HTTP 400: decoded body exceeds 50331648 bytes",
            "HTTP 400: request body exceeds 20971520 bytes",
            "HTTP 400: Please make sure your payload is below 26214400 bytes in size.",
            "HTTP 400: request content-length exceeds 20971520 bytes",
        ],
        ErrorCategory::PayloadTooLarge,
        RetryStrategy::NoRetry,
    );
    assert_all(
        &[
            "HTTP 400: image exceeds 5 MB maximum",
            "HTTP 400: image too large for provider",
            "HTTP 400: image size exceeds 10MB limit",
            "HTTP 400: image dimensions exceed max allowed size: 8000",
            "HTTP 400: String value length (28049408) exceeds the maximum allowed (28000000, from StreamReadConstraints.getMaxStringLength())",
        ],
        ErrorCategory::ImageTooLarge,
        RetryStrategy::NoRetry,
    );
}

#[test]
fn hosted_400_token_caps_and_non_body_validation_errors() {
    assert_all(
        &[
            "HTTP 400: request exceeds the maximum size allowed for max_tokens",
            "HTTP 400: request exceeds the maximum size of 8000 tokens",
            "HTTP 400: Request body too large for gpt-4.1 model. Max size: 8000 tokens.",
        ],
        ErrorCategory::ContextTooLong,
        RetryStrategy::UseFallbackModel,
    );
    assert_all(
        &[
            "HTTP 400: RequestSize(bytes): 413 bytes, Limit(bytes): 33554432",
            "HTTP 400: RequestSize(bytes): 1000 only",
            "HTTP 400: RequestSize(bytes): 512, Limit(bytes): 512",
            "HTTP 400: The message size exceeds MB",
            "HTTP 400: The message size exceeds 30.MB",
            "HTTP 400: input included 128 tokens",
            "HTTP 400: temperature exceeds bounds, 128 tokens used",
            "HTTP 400: Request exceeds the maximum size of 5000 characters",
            "HTTP 400: Request exceeds the maximum size of 5000characters",
            "HTTP 400: request body exceeds limit without unit",
            "HTTP 400: The message size exceeds 8000 items",
            "HTTP 400: The message size (unclosed exceeds 30MB",
            "HTTP 400: The message size is invalid and exceeds threshold",
            "HTTP 400: metadata length exceeds maximum allowed",
            "HTTP 400: Invalid request body: temperature exceeds maximum allowed value",
            "HTTP 400: tools[0].description content length exceeds maximum allowed",
            "HTTP 400: invalid_request_error: content length exceeds maximum",
            "HTTP 400: request size parameter page_size exceeds the maximum of 100",
        ],
        ErrorCategory::InvalidRequest,
        RetryStrategy::NoRetry,
    );
}
