use std::time::{Duration, Instant};

use reqwest::header::HeaderMap;

use super::super::super::RateLimitTracker;
use super::super::{resolve_exhausted_deadline, ResetCandidate};
use super::{fixed_clock, headers_from, secs};

#[test]
fn test_tracker_expired_and_malformed_bucket_fallthrough() {
    let tracker = RateLimitTracker::new();
    let (t0, sys0, _) = fixed_clock();
    let body_45s = Some(r#"{"error":{"retry_after":45}}"#);

    let expired_scoped = headers_from(&[
        ("x-ratelimit-remaining-requests", "0"),
        ("x-ratelimit-reset-requests", "2026-12-18T12:00:00Z"),
        ("x-ratelimit-reset", "12"),
    ]);
    tracker.update_from_response_at(&expired_scoped, body_45s, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(secs(12)));

    let expired_generic = headers_from(&[
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset", "2026-12-18T12:00:00Z"),
    ]);
    tracker.reset();
    tracker.update_from_response_at(&expired_generic, body_45s, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(secs(45)));

    let malformed_fresh = headers_from(&[
        ("x-ratelimit-remaining-requests", "0"),
        ("x-ratelimit-reset-requests", "NaN"),
        ("x-ratelimit-reset", "14"),
    ]);
    tracker.reset();
    tracker.update_from_response_at(&malformed_fresh, body_45s, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(secs(14)));
}

#[test]
fn test_tracker_retry_after_fallback_mixed_buckets_and_live_wrapper() {
    let tracker = RateLimitTracker::new();
    let (t0, sys0, _) = fixed_clock();
    let body_45s = Some(r#"{"error":{"retry_after":45}}"#);

    let expired_ra_standalone = headers_from(&[
        ("retry-after", "Fri, 18 Dec 2026 12:00:00 GMT"),
        ("x-ratelimit-reset", "22"),
    ]);
    tracker.update_from_response_at(&expired_ra_standalone, None, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(secs(22)));

    tracker.reset();
    tracker.update_from_response_at(&HeaderMap::new(), body_45s, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(secs(45)));

    let mixed_exhausted = headers_from(&[
        ("x-ratelimit-remaining-requests", "0"),
        ("x-ratelimit-reset-requests", "0"),
        ("x-ratelimit-remaining-tokens", "0"),
    ]);
    tracker.reset();
    tracker.update_from_response_at(&mixed_exhausted, None, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(secs(1)));

    tracker.reset();
    tracker.update_from_headers_and_body(&HeaderMap::new(), Some(r#"{"retry_after":5}"#));
    let wait = tracker.should_wait().expect("body wait active");
    assert!(wait <= secs(5));
}

#[test]
fn test_tracker_body_wait_applies_after_stale_exhausted_reset() {
    let tracker = RateLimitTracker::new();
    let (t0, sys0, _) = fixed_clock();
    let exhausted = headers_from(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "5")]);
    tracker.update_from_response_at(&exhausted, None, t0, sys0);

    let (t1, sys1) = (t0 + secs(10), sys0 + secs(10));
    tracker.update_from_response_at(&HeaderMap::new(), Some(r#"{"retry_after":45}"#), t1, sys1);
    assert_eq!(tracker.should_wait_at(t1), Some(secs(45)));
}

#[test]
fn test_resolve_exhausted_deadline_direct_edge_cases() {
    let t0 = Instant::now();
    let expired_sibling = ResetCandidate {
        wait: Some(Duration::ZERO),
        saw_raw: true,
    };
    let absent = ResetCandidate::default();
    assert_eq!(
        resolve_exhausted_deadline(absent, expired_sibling, None, None, t0),
        Some(t0)
    );
    assert_eq!(
        resolve_exhausted_deadline(absent, expired_sibling, Some(secs(9)), None, t0),
        t0.checked_add(secs(9))
    );
}
