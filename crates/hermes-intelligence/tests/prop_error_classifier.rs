// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Bounded invariant coverage: error classifier consistency
//! **Validates: Requirement 16.2**
//!
//! For every AgentError variant, classify produces a valid ErrorCategory and
//! recommend_strategy returns a valid RetryStrategy.

use hermes_core::AgentError;
use hermes_intelligence::error_classifier::names_missing_model;
use hermes_intelligence::{ErrorCategory, ErrorClassifier, RetryStrategy};

fn agent_error_cases() -> Vec<AgentError> {
    vec![
        AgentError::LlmApi("api unavailable".to_string()),
        AgentError::LlmApi(
            "HTTP 400: Response content-length 50331649 exceeds 50331648 bytes".to_string(),
        ),
        AgentError::LlmApi(
            "HTTP 400: RequestSize(bytes): 34021227, Limit(bytes): 33554432".to_string(),
        ),
        AgentError::LlmApi("HTTP 400: image exceeds 5MB maximum".to_string()),
        AgentError::LlmApi("HTTP 400: model 'Inkling-2-Mini' not found".to_string()),
        AgentError::ToolExecution("tool failed".to_string()),
        AgentError::Config("bad config".to_string()),
        AgentError::Gateway("gateway failed".to_string()),
        AgentError::Timeout("deadline exceeded".to_string()),
        AgentError::MaxTurnsExceeded,
        AgentError::InvalidToolCall("missing arguments".to_string()),
        AgentError::ContextTooLong,
        AgentError::RateLimited {
            retry_after_secs: None,
        },
        AgentError::RateLimited {
            retry_after_secs: Some(30),
        },
        AgentError::AuthFailed("bad token".to_string()),
        AgentError::Io("disk error".to_string()),
        AgentError::Interrupted { message: None },
        AgentError::Interrupted {
            message: Some("user cancelled".to_string()),
        },
    ]
}

#[test]
fn classify_produces_valid_category_and_strategy() {
    let classifier = ErrorClassifier::new();

    for error in agent_error_cases() {
        let category = classifier.classify(&error);
        let strategy = classifier.recommend_strategy(&category);

        if matches!(error, AgentError::AuthFailed(_)) {
            assert_eq!(
                &category,
                &ErrorCategory::AuthFailed,
                "AuthFailed error should classify as AuthFailed"
            );
        }

        if category == ErrorCategory::AuthFailed || category == ErrorCategory::ResponseTooLarge {
            assert_eq!(
                strategy,
                RetryStrategy::NoRetry,
                "{category:?} should always map to NoRetry"
            );
        }

        if category == ErrorCategory::ModelNotFound {
            assert_eq!(
                strategy,
                RetryStrategy::UseFallbackModel,
                "ModelNotFound should always map to UseFallbackModel"
            );
        }
    }
}

#[test]
fn context_too_long_uses_fallback() {
    let classifier = ErrorClassifier::new();
    let error = AgentError::ContextTooLong;
    let category = classifier.classify(&error);
    let strategy = classifier.recommend_strategy(&category);

    assert_eq!(category, ErrorCategory::ContextTooLong);
    assert_eq!(strategy, RetryStrategy::UseFallbackModel);
}

#[test]
fn new_categories_map_to_expected_strategies() {
    let classifier = ErrorClassifier::new();
    let strategy_pairs = [
        (ErrorCategory::PayloadTooLarge, RetryStrategy::NoRetry),
        (ErrorCategory::ImageTooLarge, RetryStrategy::NoRetry),
        (ErrorCategory::ResponseTooLarge, RetryStrategy::NoRetry),
        (
            ErrorCategory::ModelNotFound,
            RetryStrategy::UseFallbackModel,
        ),
    ];
    for (category, expected) in strategy_pairs {
        assert_eq!(
            classifier.recommend_strategy(&category),
            expected,
            "unexpected strategy for {category:?}"
        );
    }
}

#[test]
fn missing_model_detector_and_classifier_agree() {
    let classifier = ErrorClassifier::new();
    for sample in [
        "HTTP 400: model 'missing-local' not found",
        "HTTP 404: No endpoints found that support tool use.",
    ] {
        assert!(
            names_missing_model(sample).is_some(),
            "missing model detector should match: {sample}"
        );
        assert_eq!(
            classifier.classify(&AgentError::LlmApi(sample.to_string())),
            ErrorCategory::ModelNotFound,
            "classifier should agree with missing model detector for: {sample}"
        );
    }
}
