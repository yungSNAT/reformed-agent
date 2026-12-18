//! Unit tests for `names_missing_model` and `parse_context_limit_from_error`.

use super::tests::assert_all;
use super::{names_missing_model, parse_context_limit_from_error, ErrorCategory, RetryStrategy};

#[test]
fn detects_missing_models_with_quoted_unquoted_and_phrase_wordings() {
    let cases = [
        (
            "HTTP 400: model 'Inkling-2-Mini-UD-IQ3_XXS' not found (type: invalid_request_error)",
            "Inkling-2-Mini-UD-IQ3_XXS",
        ),
        (
            r#"Error code: 404 - model "llama3.1-8b" not found, try pulling it first"#,
            "llama3.1-8b",
        ),
        ("model `claude-unknown` was not found", "claude-unknown"),
        ("model: 'qwen2.5-72b' is not found", "qwen2.5-72b"),
        ("HTTP 404: model llama3.1:8b not found", "llama3.1:8b"),
        ("The model `gpt-99` does not exist", "gpt-99"),
        ("400: 'bad/model' is not a valid model ID", "bad/model"),
        ("400: bad/model is not a valid model", "bad/model"),
        ("bad/model is not a valid model", "bad/model"),
        ("400: this is not a valid model", "is not a valid model"),
        ("is not a valid model", "is not a valid model"),
        ("'' is not a valid model", "is not a valid model"),
        ("bad\n' is not a valid model", "is not a valid model"),
        ("error: model_not_found: claude-9", "claude-9"),
        ("error: model_not_found", "model_not_found"),
        ("404 model not found: foo/bar", "foo/bar"),
        ("404 model not found in catalog", "model not found"),
        ("no such model: gpt-unknown", "gpt-unknown"),
        ("no such model", "no such model"),
        ("invalid model 'mixtral-99'", "mixtral-99"),
        ("model was not found", "model was not found"),
        (
            "HTTP 404: No endpoints found that support tool use.",
            "no endpoints found that support tool use",
        ),
    ];
    for (message, expected) in cases {
        assert_eq!(
            names_missing_model(message).as_deref(),
            Some(expected),
            "{message}"
        );
        assert_all(
            &[message],
            ErrorCategory::ModelNotFound,
            RetryStrategy::UseFallbackModel,
        );
    }
}

#[test]
fn rejects_non_model_not_found_and_malformed_model_wordings() {
    use ErrorCategory::{InvalidRequest, ModelOverloaded, Unknown};
    use RetryStrategy::{NoRetry, RetryOnce, UseFallbackModel};

    let cases = [
        (
            "HTTP 400: tool 'browser_click' not found",
            InvalidRequest,
            NoRetry,
        ),
        ("HTTP 400: model '' not found", InvalidRequest, NoRetry),
        (
            "HTTP 400: model 'broken\nquote' not found",
            InvalidRequest,
            NoRetry,
        ),
        ("HTTP 400: model 'unterminated", InvalidRequest, NoRetry),
        ("HTTP 400: model , not found", InvalidRequest, NoRetry),
        (
            "HTTP 400: model response not found",
            InvalidRequest,
            NoRetry,
        ),
        (
            "model 'gpt-4' is overloaded",
            ModelOverloaded,
            UseFallbackModel,
        ),
        (
            "model llama3.1:8b is overloaded",
            ModelOverloaded,
            UseFallbackModel,
        ),
        (
            "HTTP 404: file 'notes.md' does not exist",
            Unknown,
            RetryOnce,
        ),
        ("HTTP 404 Not Found", Unknown, RetryOnce),
        ("remodel 'house' not found", Unknown, RetryOnce),
    ];
    for (message, expected_cat, expected_strat) in cases {
        assert_eq!(
            names_missing_model(message),
            None,
            "false positive for: {message}"
        );
        assert_all(&[message], expected_cat, expected_strat);
    }
}

#[test]
fn parses_general_context_limits_and_rejects_usage_and_byte_bounds() {
    let cases: &[(&str, Option<u64>)] = &[
        ("Maximum context length is 128000 tokens", Some(128_000)),
        ("CONTEXT WINDOW: 65536", Some(65_536)),
        ("500 token context, 32768 token context", Some(32_768)),
        ("limit: 1024", Some(1_024)),
        ("limit: 10000000", Some(10_000_000)),
        ("limit: 1023", None),
        ("limit: 10000001", None),
        ("limit: 1023, context length is 4096", Some(4_096)),
        ("max_model_len=100, maximum model length is 131072", Some(131_072)),
        ("context window 18446744073709551616", None),
        ("unexpected response", None),
        ("Prompt is too long: 250000 tokens > 200000 maximum", Some(200_000)),
        ("a > b; 100 > 500 maximum; 250000 tokens > 200000 maximum", Some(200_000)),
        ("200000 maximum", Some(200_000)),
        ("input token count is 32825 but model only supports up to 32768", Some(32_768)),
        ("model supports streaming; supports up to five; supports up to 500; supports up to 32768", Some(32_768)),
        ("Current context length is 36000 tokens.", None),
        ("current limit is 4096", None),
        ("Current context length is 36000 tokens. Maximum context length is 32768 tokens.", Some(32_768)),
        ("Request size exceeds the limit of 5000000 bytes", None),
        ("model only supports up to 5000000 bytes", None),
    ];
    for (message, expected) in cases {
        assert_eq!(
            parse_context_limit_from_error(message),
            *expected,
            "{message}"
        );
    }
}

#[test]
fn parses_quota_mixed_context_limits_while_rejecting_tpm_rpm_and_output_caps() {
    let cases: &[(&str, Option<u64>)] = &[
        ("Request too large on tokens per minute: Limit 6000, Requested 36000. Reduce context and retry.", None),
        ("Request too large on (TPM): Limit 6000, Requested 36000. Prompt is too long: 36000 tokens > 6000 maximum.", None),
        ("Prompt is too long: 36000 tokens > 6000 maximum. Request too large on tokens/min: Limit 6000.", None),
        ("Request too large on output tokens: Limit 6000. Maximum context length is 65536 tokens.", Some(65_536)),
        ("Tokens per minute. Current context length is 36000 tokens. Maximum context length is 32768 tokens.", Some(32_768)),
        ("Prompt is too long: max_model_len=32768. Reduce context or output tokens.", Some(32_768)),
        ("tokens /min: Limit 6000. Reduce context.", None),
        ("Request too large on tokens per minute. Current context window is 36000. Context limit: 32768.", Some(32_768)),
        ("TPM: Exceeded context limit. Context limit: 32768.", Some(32_768)),
        ("TPM: Context window exceeded. Context window: 32768.", Some(32_768)),
        ("TPM: Current context window is 36000.", None),
        ("Prompt is too long: model context window is 32768 tokens. Reduce output tokens.", Some(32_768)),
        ("Error: Context window: 32768. TPM: 6000.", Some(32_768)),
        ("Prompt is too long: 36000 tokens > 6000 maximum TPM. Context window: 32768.", Some(32_768)),
        ("Prompt is too long: 36000 tokens > 6000 maximum tokens per minute.", None),
        ("Prompt is too long: 36000 tokens > 6000 maximum output tokens.", None),
        ("Prompt is too long: 36000 tokens > 32768 maximum. TPM: 6000.", Some(32_768)),
        ("Prompt is too long: 36000 tokens > 32768 maximum context length. Reduce output tokens.", Some(32_768)),
        ("TPM: 36000 tokens > 6000 maximum. Reduce context.", None),
        ("TPM: current context window is 36000. Maximum context window: 32768.", Some(32_768)),
        ("Output limit 6000. Current context length is 36000 tokens.", None),
        ("output limits: Max 8192 tokens", None),
        ("max_output_tokens limit is 16384", None),
        ("max_completion_tokens exceeds 8192", None),
        ("RPM limit 5000 exceeded. Reduce context.", None),
        ("requests/min: Limit 5000. Reduce context.", None),
        ("Rate limit: 3000 requests per minute (RPM). Maximum context window is 128000.", Some(128_000)),
        ("Prompt is too long; 36000 tokens > 32768 maximum. TPM: 6000.", None),
        ("Prompt is too long: 36000 tokens = 32768 maximum. TPM: 6000.", None),
    ];
    for (message, expected) in cases {
        assert_eq!(
            parse_context_limit_from_error(message),
            *expected,
            "{message}"
        );
    }
}
