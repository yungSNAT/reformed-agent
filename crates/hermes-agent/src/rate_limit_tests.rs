use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use reqwest::header::{HeaderMap, HeaderValue};

use super::*;

fn fixed_clock() -> (Instant, SystemTime, u128) {
    let ts: Timestamp = "2026-12-18T12:34:00Z"
        .parse()
        .expect("valid fixed timestamp");
    (Instant::now(), SystemTime::from(ts), ts.as_second() as u128)
}

fn headers_from(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for &(name, value) in pairs {
        map.append(name, HeaderValue::from_static(value));
    }
    map
}

#[test]
fn test_new_tracker_and_basic_state_transitions() {
    let tracker = RateLimitTracker::new();
    let t0 = Instant::now();
    assert!(tracker.should_wait().is_none());
    assert!(tracker.remaining().is_none());

    {
        let mut state = tracker.state.lock().expect("lock");
        state.remaining = Some(0);
        state.reset_at = t0.checked_add(Duration::from_secs(5));
    }
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(5)));
    assert_eq!(tracker.should_wait_at(t0 + Duration::from_secs(5)), None);

    {
        let mut state = tracker.state.lock().expect("lock");
        state.remaining = Some(10);
    }
    assert!(tracker.should_wait_at(t0).is_none());

    tracker.reset();
    assert!(tracker.remaining().is_none());
    assert!(tracker.should_wait_at(t0).is_none());
}

#[test]
fn test_retry_after_precedence_and_exhausted_default_backoff() {
    let tracker = RateLimitTracker::default();
    let (t0, sys0, _) = fixed_clock();

    let exhausted = headers_from(&[("x-ratelimit-remaining", "0")]);
    tracker.update_from_headers_at(&exhausted, t0, sys0);
    assert_eq!(tracker.remaining(), Some(0));
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(1)));

    let retry = headers_from(&[("x-ratelimit-remaining", "5"), ("retry-after", "3")]);
    tracker.update_from_headers_at(&retry, t0, sys0);
    assert_eq!(tracker.remaining(), Some(5));
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(3)));
    assert_eq!(tracker.should_wait_at(t0 + Duration::from_secs(4)), None);
}

#[test]
fn test_public_live_clock_wrappers() {
    let tracker = RateLimitTracker::new();
    let active = headers_from(&[
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset", "2"),
        ("x-ratelimit-reset-requests", "5s"),
    ]);
    tracker.update_from_headers(&active);
    let wait = tracker.should_wait().expect("active reset wait");
    assert!(wait <= Duration::from_secs(5));

    let expired = headers_from(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "0")]);
    tracker.update_from_headers(&expired);
    assert!(tracker.should_wait().is_none());
}

#[test]
fn test_parse_duration_string_valid_and_compound() {
    let cases = [
        ("5", Duration::from_secs(5)),
        ("1.5", Duration::from_millis(1_500)),
        ("0.005", Duration::from_millis(5)),
        ("100ns", Duration::from_nanos(100)),
        ("250us", Duration::from_micros(250)),
        ("250\u{00b5}s", Duration::from_micros(250)),
        ("250\u{03bc}s", Duration::from_micros(250)),
        ("200ms", Duration::from_millis(200)),
        ("500ms", Duration::from_millis(500)),
        ("1s", Duration::from_secs(1)),
        ("1.5s", Duration::from_millis(1_500)),
        ("2m", Duration::from_secs(120)),
        ("1m30s", Duration::from_secs(90)),
        ("2h5m10s", Duration::from_secs(7_510)),
        ("1h2m3.5s", Duration::from_millis(3_723_500)),
        ("1d2h", Duration::from_secs(93_600)),
        (" 1s500ms250us100ns ", Duration::new(1, 500_250_100)),
    ];
    for (input, expected) in cases {
        assert_eq!(
            parse_duration_string(input),
            Some(expected),
            "input={input}"
        );
    }
}

#[test]
fn test_parse_duration_string_rejects_malformed_and_overflow() {
    let invalid = [
        "",
        "   ",
        "-1",
        "-1s",
        "-0",
        "+5s",
        "NaN",
        "NaNs",
        "inf",
        "-inf",
        "infinity",
        "s",
        "ms",
        ".",
        ".5s",
        "1.s",
        "1.2.3s",
        "1m30",
        "1m 30s",
        "1m-30s",
        "1m1m",
        "10us20\u{00b5}s",
        "1e5s",
        "1sfoo",
        "1w",
        "99999999999999999999s",
        "9999999999999999999999999999999999999999s",
        "18446744073709551615s1s",
    ];
    for input in invalid {
        assert_eq!(parse_duration_string(input), None, "input={input}");
    }
}

#[test]
fn test_unix_epoch_units_relative_seconds_and_saturation() {
    let (_, sys0, now_secs) = fixed_clock();
    let cases = [
        ("10".to_string(), Duration::from_secs(10)),
        ("0.25".to_string(), Duration::from_millis(250)),
        ("999999999".to_string(), MAX_RESET_WAIT),
        ("1000000000".to_string(), Duration::ZERO),
        (format!("{}", now_secs + 42), Duration::from_secs(42)),
        (
            format!("{}.5", now_secs + 10),
            Duration::from_millis(10_500),
        ),
        (
            format!("{}", (now_secs + 42) * 1_000 + 250),
            Duration::from_millis(42_250),
        ),
        (
            format!("{}", (now_secs + 42) * 1_000_000 + 250_000),
            Duration::from_millis(42_250),
        ),
        (
            format!("{}", (now_secs + 42) * 1_000_000_000 + 250_000_000),
            Duration::from_millis(42_250),
        ),
        ("1500000000".to_string(), Duration::ZERO),
        ("1500000000000".to_string(), Duration::ZERO),
        ("4000000000".to_string(), MAX_RESET_WAIT),
        ("1000000000000000000000".to_string(), MAX_RESET_WAIT),
        (
            "9999999999999999999999999999999999999999".to_string(),
            MAX_RESET_WAIT,
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(
            parse_reset_value_at(&input, sys0),
            Some(expected),
            "{input}"
        );
    }
}

#[test]
fn test_iso8601_and_rfc9110_http_date_parsing() {
    let (_, sys0, _) = fixed_clock();
    let valid = [
        ("2026-12-18T12:34:56Z", Duration::from_secs(56)),
        ("2026-12-18T12:34:56z", Duration::from_secs(56)),
        ("2026-12-18 12:34:56Z", Duration::from_secs(56)),
        ("2026-12-18T12:34:56.250Z", Duration::from_millis(56_250)),
        ("2026-12-18T14:34:56+02:00", Duration::from_secs(56)),
        ("2026-12-18T07:34:56-05:00", Duration::from_secs(56)),
        ("Fri, 18 Dec 2026 12:34:56 GMT", Duration::from_secs(56)),
        ("Friday, 18-Dec-26 12:34:56 GMT", Duration::from_secs(56)),
        ("Fri Dec 18 12:34:56 2026", Duration::from_secs(56)),
        ("Sun Nov  6 08:49:37 1994", Duration::ZERO),
        ("2026-12-18T12:00:00Z", Duration::ZERO),
        ("Fri, 18 Dec 2026 12:00:00 GMT", Duration::ZERO),
        ("2099-01-01T00:00:00Z", MAX_RESET_WAIT),
        ("Thu, 01 Jan 2099 00:00:00 GMT", MAX_RESET_WAIT),
    ];
    for (input, expected) in valid {
        assert_eq!(parse_reset_value_at(input, sys0), Some(expected), "{input}");
        assert_eq!(parse_retry_after_at(input, sys0), Some(expected), "{input}");
    }
}

#[test]
fn test_invalid_timestamps_and_retry_after_bounds() {
    let (_, sys0, _) = fixed_clock();
    let invalid = [
        "",
        "2026-12-18T12:34:56",
        "2026-13-45T99:99:99Z",
        "Mon, 18 Dec 2026 12:34:56 GMT",
        "Fri, 32 Dec 2026 12:34:56 GMT",
        "not-a-date",
        "NaN",
        "inf",
        "-inf",
        "-5",
    ];
    for input in invalid {
        assert_eq!(parse_reset_value_at(input, sys0), None, "reset={input}");
        assert_eq!(parse_retry_after_at(input, sys0), None, "retry={input}");
    }
    let valid_retry = [
        ("0.005", Duration::from_millis(5)),
        ("1m30s", Duration::from_secs(90)),
        ("1500000000", MAX_RESET_WAIT),
        ("9999999999999999999999999999999999999999", MAX_RESET_WAIT),
    ];
    for (input, expected) in valid_retry {
        assert_eq!(parse_retry_after_at(input, sys0), Some(expected), "{input}");
    }
}

#[test]
fn test_paired_x_ratelimit_buckets_ignore_unexhausted_resets() {
    let tracker = RateLimitTracker::new();
    let (t0, sys0, _) = fixed_clock();

    let req_exhausted = headers_from(&[
        ("x-ratelimit-remaining-requests", "0"),
        ("x-ratelimit-reset-requests", "500ms"),
        ("x-ratelimit-remaining-tokens", "40000"),
        ("x-ratelimit-reset-tokens", "1m30s"),
    ]);
    tracker.update_from_headers_at(&req_exhausted, t0, sys0);
    assert_eq!(tracker.remaining(), Some(0));
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_millis(500)));

    let both_exhausted = headers_from(&[
        ("x-ratelimit-remaining-requests", "0"),
        ("x-ratelimit-reset-requests", "5s"),
        ("x-ratelimit-remaining-tokens", "0"),
        ("x-ratelimit-reset-tokens", "1m30s"),
    ]);
    tracker.update_from_headers_at(&both_exhausted, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(90)));

    let fallback_generic = headers_from(&[
        ("x-ratelimit-remaining-requests", "0"),
        ("x-ratelimit-remaining-tokens", "40000"),
        ("x-ratelimit-reset-tokens", "1m30s"),
        ("x-ratelimit-reset", "12"),
    ]);
    tracker.update_from_headers_at(&fallback_generic, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(12)));
}

#[test]
fn test_paired_anthropic_buckets_and_unified_window_status() {
    let tracker = RateLimitTracker::new();
    let (t0, sys0, _) = fixed_clock();

    let per_minute_only = headers_from(&[
        ("anthropic-ratelimit-requests-remaining", "0"),
        ("anthropic-ratelimit-requests-reset", "2026-12-18T12:34:05Z"),
        ("anthropic-ratelimit-tokens-remaining", "50000"),
        ("anthropic-ratelimit-tokens-reset", "2026-12-18T12:35:00Z"),
        ("anthropic-ratelimit-unified-7d-status", "allowed"),
        (
            "anthropic-ratelimit-unified-7d-reset",
            "2026-12-25T12:34:00Z",
        ),
    ]);
    tracker.update_from_headers_at(&per_minute_only, t0, sys0);
    assert_eq!(tracker.remaining(), Some(0));
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(5)));

    let unified_rejected = headers_from(&[
        ("anthropic-ratelimit-requests-remaining", "50"),
        ("anthropic-ratelimit-requests-reset", "2026-12-18T12:34:05Z"),
        ("anthropic-ratelimit-unified-7d-status", "rejected"),
        (
            "anthropic-ratelimit-unified-7d-reset",
            "2026-12-20T12:34:00Z",
        ),
    ]);
    tracker.update_from_headers_at(&unified_rejected, t0, sys0);
    assert_eq!(tracker.remaining(), Some(0));
    assert_eq!(
        tracker.should_wait_at(t0),
        Some(Duration::from_secs(2 * 86_400))
    );

    let unified_allowed = headers_from(&[
        ("anthropic-ratelimit-unified-7d-status", "allowed"),
        (
            "anthropic-ratelimit-unified-7d-reset",
            "2026-12-25T12:34:00Z",
        ),
    ]);
    tracker.update_from_headers_at(&unified_allowed, t0, sys0);
    assert_eq!(tracker.remaining(), None);
    assert_eq!(tracker.should_wait_at(t0), None);
}

#[test]
fn test_generic_and_statusless_unified_resets_ignore_unexhausted_buckets() {
    let tracker = RateLimitTracker::new();
    let (t0, sys0, _) = fixed_clock();

    let generic_only = headers_from(&[
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset", "2"),
        ("x-ratelimit-remaining-tokens", "40000"),
        ("x-ratelimit-reset-tokens", "1m30s"),
        (
            "anthropic-ratelimit-unified-7d-reset",
            "2026-12-25T12:34:00Z",
        ),
    ]);
    tracker.update_from_headers_at(&generic_only, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(2)));

    let without_unified_status = headers_from(&[
        ("anthropic-ratelimit-requests-remaining", "0"),
        ("anthropic-ratelimit-requests-reset", "2026-12-18T12:34:05Z"),
        (
            "anthropic-ratelimit-unified-7d-reset",
            "2026-12-25T12:34:00Z",
        ),
    ]);
    tracker.update_from_headers_at(&without_unified_status, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(5)));
}

#[test]
fn test_stale_reset_cleared_for_exhausted_without_reset_and_bucket_switch() {
    let tracker = RateLimitTracker::new();
    let (t0, sys0, _) = fixed_clock();

    let first = headers_from(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "2")]);
    tracker.update_from_headers_at(&first, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(2)));

    let t5 = t0 + Duration::from_secs(5);
    let second = headers_from(&[("x-ratelimit-remaining", "0")]);
    tracker.update_from_headers_at(&second, t5, sys0 + Duration::from_secs(5));
    assert_eq!(tracker.should_wait_at(t5), Some(Duration::from_secs(1)));

    let tokens_exhausted = headers_from(&[
        ("x-ratelimit-remaining-tokens", "0"),
        ("x-ratelimit-reset-tokens", "60s"),
    ]);
    tracker.update_from_headers_at(&tokens_exhausted, t5, sys0);
    assert_eq!(tracker.should_wait_at(t5), Some(Duration::from_secs(60)));

    let switched = headers_from(&[
        ("x-ratelimit-remaining-tokens", "50000"),
        ("x-ratelimit-reset-tokens", "60s"),
        ("x-ratelimit-remaining-requests", "0"),
    ]);
    tracker.update_from_headers_at(&switched, t5 + Duration::from_secs(1), sys0);
    assert_eq!(
        tracker.should_wait_at(t5 + Duration::from_secs(1)),
        Some(Duration::from_secs(1))
    );
}

#[test]
fn test_malformed_headers_preserve_valid_state_and_reset_only_updates() {
    let tracker = RateLimitTracker::new();
    let (t0, sys0, _) = fixed_clock();

    let valid = headers_from(&[
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-tokens", "30s"),
        ("retry-after", "Fri, 18 Dec 2026 12:34:45 GMT"),
    ]);
    tracker.update_from_headers_at(&valid, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(45)));

    let mut malformed = headers_from(&[
        ("x-ratelimit-remaining", "-1"),
        ("x-ratelimit-reset", "NaN"),
        ("x-ratelimit-reset-requests", "-inf"),
        ("x-ratelimit-reset-tokens", "1m1m"),
        ("anthropic-ratelimit-requests-reset", "garbage"),
        ("retry-after", "inf"),
    ]);
    malformed.append(
        "retry-after",
        HeaderValue::from_bytes(&[0xff, 0xfe]).expect("non-utf8 header"),
    );
    tracker.update_from_headers_at(&malformed, t0, sys0);
    assert_eq!(tracker.remaining(), Some(0));
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(45)));

    let reset_only = headers_from(&[("x-ratelimit-reset", "10"), ("retry-after", "0")]);
    tracker.update_from_headers_at(&reset_only, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(10)));

    let malformed_reset_on_active =
        headers_from(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "NaN")]);
    tracker.update_from_headers_at(&malformed_reset_on_active, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(10)));

    let t20 = t0 + Duration::from_secs(20);
    tracker.update_from_headers_at(&malformed_reset_on_active, t20, sys0);
    assert_eq!(tracker.should_wait_at(t20), Some(Duration::from_secs(1)));
}

#[test]
fn test_mixed_valid_and_malformed_headers_and_edge_clocks() {
    let tracker = RateLimitTracker::new();
    let (t0, sys0, _) = fixed_clock();

    let mixed = headers_from(&[
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-requests", "2s"),
        ("x-ratelimit-reset-tokens", "NaN"),
        ("retry-after", "inf"),
        ("retry-after", "12"),
    ]);
    tracker.update_from_headers_at(&mixed, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(12)));

    let short_reset = headers_from(&[
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-requests", "-5s"),
        ("x-ratelimit-reset-tokens", "4s"),
        ("retry-after", "0"),
    ]);
    tracker.update_from_headers_at(&short_reset, t0, sys0);
    assert_eq!(tracker.should_wait_at(t0), Some(Duration::from_secs(4)));

    assert!(classify_header("anthropic-ratelimit-reset").is_none());
    assert!(classify_header("anthropic-ratelimit--reset").is_none());
    assert!(classify_header("anthropic-ratelimit-unified-7d-reset").is_some());

    let pre_epoch = UNIX_EPOCH
        .checked_sub(Duration::from_secs(10))
        .unwrap_or(UNIX_EPOCH);
    assert_eq!(
        parse_reset_value_at("1000000005", pre_epoch),
        Some(MAX_RESET_WAIT)
    );
}
