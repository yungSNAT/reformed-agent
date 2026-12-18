//! Error classifier — maps LLM API errors to categories and recommends retry strategies.
//!
//! Requirement 16.2

use serde::{Deserialize, Serialize};

use hermes_core::AgentError;

mod byte_size;
mod context_limit;
mod missing_model;

pub use context_limit::parse_context_limit_from_error;
pub use missing_model::names_missing_model;

/// SSL/TLS alert substrings treated as transient transport timeouts.
const SSL_TRANSIENT_PHRASES: &[&str] = &[
    "bad record mac",
    "ssl alert",
    "tls alert",
    "ssl handshake failure",
    "tlsv1 alert",
    "sslv3 alert",
    "bad_record_mac",
    "ssl_alert",
    "tls_alert",
    "tls_alert_internal_error",
    "[ssl:",
];

/// Rate-limit phrases for non-413 API error messages.
const RATE_LIMIT_PHRASES: &[&str] = &["rate_limit", "rate limit", "too many requests"];

/// Authentication failure phrases for API error messages.
const AUTH_PHRASES: &[&str] = &["authentication", "invalid api key", "unauthorized"];

/// Model-overload phrases for API error messages.
const OVERLOADED_PHRASES: &[&str] = &["overloaded", "capacity", "service unavailable"];

// ---------------------------------------------------------------------------
// ErrorCategory
// ---------------------------------------------------------------------------

/// Classified error categories for LLM API failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCategory {
    /// Rate limit exceeded; `retry_after_secs` is a hint from the API.
    RateLimit { retry_after_secs: Option<u64> },

    /// Authentication failed (bad API key, etc.).
    AuthFailed,

    /// The request context exceeds the model's context window.
    ContextTooLong,

    /// The serialized request body exceeds a provider byte-size limit.
    PayloadTooLarge,

    /// An inline image attachment exceeds a per-image byte or dimension limit.
    ImageTooLarge,

    /// The provider response exceeded a response-size or output-token cap.
    ResponseTooLarge,

    /// The requested model is missing, invalid, or unsupported on the endpoint.
    ModelNotFound,

    /// Server-side error with an HTTP status code.
    ServerError { status_code: u16 },

    /// Network connectivity issue.
    NetworkError,

    /// The request was malformed or invalid.
    InvalidRequest,

    /// The model is temporarily overloaded.
    ModelOverloaded,

    /// The request timed out.
    Timeout,

    /// An uncategorised error.
    Unknown,
}

// ---------------------------------------------------------------------------
// RetryStrategy
// ---------------------------------------------------------------------------

/// Recommended retry strategy for a given error category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RetryStrategy {
    /// Retry with exponential back-off.
    RetryWithBackoff {
        max_retries: u32,
        base_delay_secs: u64,
    },
    /// Retry once immediately.
    RetryOnce,
    /// Do not retry.
    NoRetry,
    /// Switch to a fallback model and retry.
    UseFallbackModel,
    /// Shrink inline images and compact the request payload, then retry.
    ReducePayloadAndRetry,
    /// Shrink oversized inline image parts and retry without compressing history.
    ShrinkImagesAndRetry,
}

// ---------------------------------------------------------------------------
// ErrorClassifier
// ---------------------------------------------------------------------------

/// Classifies LLM API errors into categories and recommends retry strategies.
#[derive(Debug, Clone, Default)]
pub struct ErrorClassifier;

impl ErrorClassifier {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Classify an `AgentError` into an `ErrorCategory`.
    #[must_use]
    pub fn classify(&self, error: &AgentError) -> ErrorCategory {
        match error {
            AgentError::LlmApi(msg) => classify_llm_api_message(msg),
            AgentError::Gateway(msg) => classify_gateway_message(msg),
            AgentError::RateLimited { retry_after_secs } => ErrorCategory::RateLimit {
                retry_after_secs: *retry_after_secs,
            },
            other => classify_structured_error(other),
        }
    }

    /// Recommend a retry strategy for a given error category.
    #[must_use]
    pub fn recommend_strategy(&self, category: &ErrorCategory) -> RetryStrategy {
        match category {
            ErrorCategory::RateLimit { retry_after_secs } => RetryStrategy::RetryWithBackoff {
                max_retries: 3,
                base_delay_secs: retry_after_secs.unwrap_or(5),
            },
            ErrorCategory::AuthFailed
            | ErrorCategory::InvalidRequest
            | ErrorCategory::ResponseTooLarge => RetryStrategy::NoRetry,
            ErrorCategory::ContextTooLong
            | ErrorCategory::ModelOverloaded
            | ErrorCategory::ModelNotFound => RetryStrategy::UseFallbackModel,
            ErrorCategory::PayloadTooLarge => RetryStrategy::ReducePayloadAndRetry,
            ErrorCategory::ImageTooLarge => RetryStrategy::ShrinkImagesAndRetry,
            ErrorCategory::ServerError { status_code } => {
                recommend_server_error_strategy(*status_code)
            }
            ErrorCategory::NetworkError => RetryStrategy::RetryWithBackoff {
                max_retries: 3,
                base_delay_secs: 1,
            },
            ErrorCategory::Timeout | ErrorCategory::Unknown => RetryStrategy::RetryOnce,
        }
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn classify_structured_error(error: &AgentError) -> ErrorCategory {
    match error {
        AgentError::ContextTooLong => ErrorCategory::ContextTooLong,
        AgentError::AuthFailed(_) => ErrorCategory::AuthFailed,
        AgentError::Timeout(_) => ErrorCategory::Timeout,
        AgentError::Config(_) => ErrorCategory::InvalidRequest,
        AgentError::Io(_) => ErrorCategory::NetworkError,
        _ => ErrorCategory::Unknown,
    }
}

fn recommend_server_error_strategy(status_code: u16) -> RetryStrategy {
    if matches!(status_code, 500 | 502 | 503) {
        RetryStrategy::RetryWithBackoff {
            max_retries: 2,
            base_delay_secs: 2,
        }
    } else {
        RetryStrategy::NoRetry
    }
}

/// Heuristically classify an LLM API error message string.
fn classify_llm_api_message(msg: &str) -> ErrorCategory {
    let lower = msg.to_ascii_lowercase();
    if byte_size::has_http_status(&lower, "413") {
        return byte_size::classify_413(&lower);
    }
    if is_rate_limit(&lower) {
        return ErrorCategory::RateLimit {
            retry_after_secs: None,
        };
    }
    if is_auth_failed(&lower) {
        return ErrorCategory::AuthFailed;
    }
    if missing_model::names_missing_model(msg).is_some() {
        return ErrorCategory::ModelNotFound;
    }
    if let Some(category) = classify_size_or_context(&lower) {
        return category;
    }
    classify_transport_or_status(&lower)
}

fn classify_size_or_context(lower: &str) -> Option<ErrorCategory> {
    let (masked, has_response_cap) = byte_size::mask_response_size_complaints(lower);
    if byte_size::is_image_too_large(&masked) {
        return Some(ErrorCategory::ImageTooLarge);
    }
    if byte_size::is_request_payload_too_large(&masked) {
        return Some(ErrorCategory::PayloadTooLarge);
    }
    if byte_size::is_context_too_long(&masked) {
        return Some(ErrorCategory::ContextTooLong);
    }
    has_response_cap.then_some(ErrorCategory::ResponseTooLarge)
}

fn classify_transport_or_status(lower: &str) -> ErrorCategory {
    if is_model_overloaded(lower) {
        ErrorCategory::ModelOverloaded
    } else if is_timeout(lower) {
        ErrorCategory::Timeout
    } else if is_invalid_request(lower) {
        ErrorCategory::InvalidRequest
    } else {
        classify_server_error(lower).unwrap_or(ErrorCategory::Unknown)
    }
}

fn classify_server_error(lower: &str) -> Option<ErrorCategory> {
    if byte_size::has_http_status(lower, "500") || lower.contains("internal server") {
        Some(ErrorCategory::ServerError { status_code: 500 })
    } else if byte_size::has_http_status(lower, "502") || lower.contains("bad gateway") {
        Some(ErrorCategory::ServerError { status_code: 502 })
    } else {
        None
    }
}

fn is_rate_limit(lower: &str) -> bool {
    RATE_LIMIT_PHRASES.iter().any(|p| lower.contains(p)) || byte_size::has_http_status(lower, "429")
}

fn is_auth_failed(lower: &str) -> bool {
    AUTH_PHRASES.iter().any(|p| lower.contains(p)) || byte_size::has_http_status(lower, "401")
}

fn is_model_overloaded(lower: &str) -> bool {
    OVERLOADED_PHRASES.iter().any(|p| lower.contains(p)) || byte_size::has_http_status(lower, "503")
}

fn is_timeout(lower: &str) -> bool {
    SSL_TRANSIENT_PHRASES.iter().any(|p| lower.contains(p))
        || lower.contains("timeout")
        || lower.contains("timed out")
}

fn is_invalid_request(lower: &str) -> bool {
    lower.contains("invalid")
        || lower.contains("bad request")
        || byte_size::has_http_status(lower, "400")
}

/// Heuristically classify a gateway error message string.
fn classify_gateway_message(msg: &str) -> ErrorCategory {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("connection") || lower.contains("network") || lower.contains("dns") {
        ErrorCategory::NetworkError
    } else if lower.contains("timeout") || lower.contains("timed out") {
        ErrorCategory::Timeout
    } else {
        ErrorCategory::Unknown
    }
}

#[cfg(test)]
mod parser_tests;
#[cfg(test)]
mod tests;
