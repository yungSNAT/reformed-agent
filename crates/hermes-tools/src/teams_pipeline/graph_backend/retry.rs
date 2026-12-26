// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use jiff::fmt::rfc2822::DateTimeParser;
use jiff::{SignedDuration, Timestamp};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::StatusCode;
use std::time::Duration;

/// Refresh cached Microsoft Graph access tokens when fewer than 120 seconds
/// remain before expiry.
pub const DEFAULT_TOKEN_SKEW_SECONDS: i64 = 120;

/// Returns `true` when `expires_at` is strictly more than
/// `DEFAULT_TOKEN_SKEW_SECONDS` ahead of `now`.
pub(super) fn is_token_fresh(expires_at: Timestamp, now: Timestamp) -> bool {
    expires_at > now + SignedDuration::from_secs(DEFAULT_TOKEN_SKEW_SECONDS)
}

/// Default maximum retry attempts after an initial Microsoft Graph failure.
pub const DEFAULT_GRAPH_MAX_RETRIES: usize = 3;

pub(super) const DEFAULT_GRAPH_RETRY_BASE_DELAY: Duration = Duration::from_millis(500);
pub(super) const MAX_GRAPH_BACKOFF_DELAY: Duration = Duration::from_secs(8);
pub(super) const MAX_GRAPH_RETRY_AFTER_DELAY: Duration = Duration::from_secs(60);

pub(super) fn is_retryable_graph_status(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

pub(super) fn is_retryable_transport_error(err: &reqwest::Error) -> bool {
    !err.is_builder()
}

/// Parses an HTTP `Retry-After` header (non-negative seconds or IMF-fixdate /
/// RFC 2822 timestamp) and clamps the delay to `MAX_GRAPH_RETRY_AFTER_DELAY`.
pub(super) fn parse_retry_after_header(headers: &HeaderMap, now: Timestamp) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(seconds) = raw.parse::<f64>() {
        if seconds.is_finite() && seconds >= 0.0 {
            let clamped = seconds.min(MAX_GRAPH_RETRY_AFTER_DELAY.as_secs_f64());
            return Some(Duration::from_secs_f64(clamped));
        }
        return None;
    }
    let target = DateTimeParser::new().parse_timestamp(raw).ok()?;
    let delta = target.duration_since(now);
    if delta.is_negative() {
        return Some(Duration::ZERO);
    }
    Some(delta.unsigned_abs().min(MAX_GRAPH_RETRY_AFTER_DELAY))
}

/// Computes `base_delay * 2^attempt`, capped at `MAX_GRAPH_BACKOFF_DELAY`.
pub(super) fn exponential_backoff(base_delay: Duration, attempt: usize) -> Duration {
    if base_delay.is_zero() {
        return Duration::ZERO;
    }
    u32::try_from(attempt)
        .ok()
        .and_then(|shift| 1_u32.checked_shl(shift))
        .map_or(MAX_GRAPH_BACKOFF_DELAY, |multiplier| {
            base_delay
                .saturating_mul(multiplier)
                .min(MAX_GRAPH_BACKOFF_DELAY)
        })
}

pub(super) fn compute_retry_delay(
    headers: Option<&HeaderMap>,
    attempt: usize,
    base_delay: Duration,
    now: Timestamp,
) -> Duration {
    headers
        .and_then(|map| parse_retry_after_header(map, now))
        .unwrap_or_else(|| exponential_backoff(base_delay, attempt))
}

pub(super) async fn sleep_if_nonzero(delay: Duration) {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
}
