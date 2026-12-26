// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Provider messages that name a missing model and similar messages that do not.

use super::tests::assert_all;
use super::{names_missing_model, ErrorCategory, RetryStrategy};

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
            "OpenRouter catalog did not include model",
            "openrouter catalog did not include model",
        ),
        ("model busy, model old-v2 not found", "old-v2"),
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
        (
            "HTTP 404: OpenRouter catalog endpoint not found",
            Unknown,
            RetryOnce,
        ),
        ("remodel 'house' not found", Unknown, RetryOnce),
        ("model'id' not found", Unknown, RetryOnce),
        ("model_not_foundish", Unknown, RetryOnce),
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
