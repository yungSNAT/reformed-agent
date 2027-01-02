// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::{LazyLock, Mutex};

use super::*;

static TEST_CREDITS_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

fn valid_headers() -> Vec<(&'static str, &'static str)> {
    vec![
        ("x-nous-credits-version", "1"),
        ("x-nous-credits-remaining-micros", "12000000"),
        ("x-nous-credits-remaining-usd", "12.00"),
        ("x-nous-credits-subscription-micros", "5000000"),
        ("x-nous-credits-subscription-usd", "5.00"),
        ("x-nous-credits-subscription-limit-micros", "10000000"),
        ("x-nous-credits-subscription-limit-usd", "10.00"),
        ("x-nous-credits-rollover-micros", "1000000"),
        ("x-nous-credits-purchased-micros", "6000000"),
        ("x-nous-credits-purchased-usd", "6.00"),
        ("x-nous-credits-denominator-kind", "subscription_cap"),
        ("x-nous-credits-paid-access", "true"),
        ("x-nous-credits-as-of-ms", "1710000000000"),
        ("x-nous-tool-pool-micros", "250000"),
        ("x-nous-tool-pool-gated-off", "false"),
    ]
}

#[test]
fn parse_valid_nous_credits_headers() {
    let state = parse_nous_credits_headers(valid_headers()).expect("credits state");
    assert_eq!(state.remaining_micros, 12_000_000);
    assert_eq!(state.subscription_micros, 5_000_000);
    assert_eq!(state.subscription_limit_micros, Some(10_000_000));
    assert_eq!(state.used_fraction(), Some(0.5));
    assert_eq!(state.tool_pool_micros, 250_000);
    assert!(!state.tool_pool_gated_off);
}

#[test]
fn parse_rejects_bool_traps_and_bad_money() {
    let mut headers = valid_headers();
    headers.retain(|(key, _)| *key != "x-nous-credits-paid-access");
    headers.push(("x-nous-credits-paid-access", "1"));
    assert!(parse_nous_credits_headers(headers).is_none());

    let mut headers = valid_headers();
    headers.retain(|(key, _)| *key != "x-nous-credits-remaining-usd");
    headers.push(("x-nous-credits-remaining-usd", "12"));
    assert!(parse_nous_credits_headers(headers).is_none());
}

#[test]
fn parse_allows_subscription_debt_only() {
    let mut headers = valid_headers();
    headers.retain(|(key, _)| *key != "x-nous-credits-subscription-micros");
    headers.push(("x-nous-credits-subscription-micros", "-1000000"));
    assert!(parse_nous_credits_headers(headers).is_some());

    let mut headers = valid_headers();
    headers.retain(|(key, _)| *key != "x-nous-credits-remaining-micros");
    headers.push(("x-nous-credits-remaining-micros", "-1"));
    assert!(parse_nous_credits_headers(headers).is_none());
}

#[test]
fn half_subscription_limit_pair_is_ignored() {
    let mut headers = valid_headers();
    headers.retain(|(key, _)| *key != "x-nous-credits-subscription-limit-usd");
    let state = parse_nous_credits_headers(headers).expect("credits state");
    assert_eq!(state.subscription_limit_micros, None);
    assert_eq!(state.used_fraction(), None);
}

#[test]
fn capture_and_render_last_state() {
    let _guard = TEST_CREDITS_LOCK.lock().unwrap();
    clear_last_nous_credits_state();
    capture_nous_credits_from_pairs(valid_headers()).expect("captured");
    let lines = render_last_nous_credits_lines();
    assert!(lines.iter().any(|line| line == "Nous credits"));
    assert!(lines.iter().any(|line| line.contains("50% remaining")));
    assert_eq!(
        last_nous_credits_notice_line().as_deref(),
        Some("credits: 50% used - run /usage")
    );
    clear_last_nous_credits_state();
}

#[test]
fn notice_line_prefers_depleted_over_usage_band() {
    let mut state = parse_nous_credits_headers(valid_headers()).expect("credits state");
    state.subscription_micros = 500_000;
    assert_eq!(
        nous_credits_notice_line(&state).as_deref(),
        Some("credits: 90% used - run /usage")
    );
    state.paid_access = false;
    assert_eq!(
        nous_credits_notice_line(&state).as_deref(),
        Some("credits: depleted - run /usage")
    );
}

#[test]
fn usage_notice_yields_until_band_changes() {
    let _guard = TEST_CREDITS_LOCK.lock().unwrap();
    clear_last_nous_credits_state();
    capture_nous_credits_from_pairs(valid_headers()).expect("captured");
    assert_eq!(
        last_nous_credits_notice_line().as_deref(),
        Some("credits: 50% used - run /usage")
    );

    assert!(yield_current_nous_credits_flash_notice());
    assert_eq!(last_nous_credits_notice_line(), None);

    capture_nous_credits_from_pairs(valid_headers()).expect("captured");
    assert_eq!(last_nous_credits_notice_line(), None);

    let mut headers = valid_headers();
    headers.retain(|(key, _)| *key != "x-nous-credits-subscription-micros");
    headers.push(("x-nous-credits-subscription-micros", "2000000"));
    headers.retain(|(key, _)| *key != "x-nous-credits-subscription-usd");
    headers.push(("x-nous-credits-subscription-usd", "2.00"));
    capture_nous_credits_from_pairs(headers).expect("captured");
    assert_eq!(
        last_nous_credits_notice_line().as_deref(),
        Some("credits: 75% used - run /usage")
    );
    clear_last_nous_credits_state();
}

#[test]
fn grant_spent_notice_yields_but_depleted_stays_sticky() {
    let _guard = TEST_CREDITS_LOCK.lock().unwrap();
    clear_last_nous_credits_state();
    let mut headers = valid_headers();
    headers.retain(|(key, _)| *key != "x-nous-credits-subscription-micros");
    headers.push(("x-nous-credits-subscription-micros", "0"));
    headers.retain(|(key, _)| *key != "x-nous-credits-subscription-usd");
    headers.push(("x-nous-credits-subscription-usd", "0.00"));
    headers.retain(|(key, _)| *key != "x-nous-credits-purchased-micros");
    headers.push(("x-nous-credits-purchased-micros", "990000000"));
    headers.retain(|(key, _)| *key != "x-nous-credits-purchased-usd");
    headers.push(("x-nous-credits-purchased-usd", "990.00"));

    capture_nous_credits_from_pairs(headers.clone()).expect("captured");
    assert_eq!(
        last_nous_credits_notice_line().as_deref(),
        Some("credits: grant spent - 990.00 top-up left")
    );
    assert!(yield_current_nous_credits_flash_notice());
    assert_eq!(last_nous_credits_notice_line(), None);
    capture_nous_credits_from_pairs(headers.clone()).expect("captured");
    assert_eq!(last_nous_credits_notice_line(), None);

    headers.retain(|(key, _)| *key != "x-nous-credits-paid-access");
    headers.push(("x-nous-credits-paid-access", "false"));
    headers.push(("x-nous-credits-disabled-reason", "out_of_credits"));
    capture_nous_credits_from_pairs(headers).expect("captured");
    assert_eq!(
        last_nous_credits_notice_line().as_deref(),
        Some("credits: depleted - run /usage")
    );
    assert!(!yield_current_nous_credits_flash_notice());
    assert_eq!(
        last_nous_credits_notice_line().as_deref(),
        Some("credits: depleted - run /usage")
    );
    clear_last_nous_credits_state();
}

#[test]
fn rejects_unsupported_or_invalid_header_fields() {
    for (key, value) in [
        ("x-nous-credits-version", "2"),
        ("x-nous-credits-denominator-kind", "unrecognised"),
        ("x-nous-credits-remaining-micros", "1.5"),
        ("x-nous-credits-subscription-micros", "not-int"),
        ("x-nous-credits-rollover-micros", "-2"),
        ("x-nous-credits-purchased-micros", "-3"),
        ("x-nous-credits-subscription-usd", "bad"),
        ("x-nous-credits-purchased-usd", "bad"),
        ("x-nous-credits-subscription-limit-usd", "invalid"),
        ("x-nous-credits-subscription-limit-micros", "bad"),
        ("x-nous-tool-pool-micros", "-1"),
        ("x-nous-tool-pool-gated-off", "yes"),
        ("x-nous-credits-as-of-ms", "nan"),
    ] {
        let headers =
            valid_headers()
                .into_iter()
                .map(|pair| if pair.0 == key { (key, value) } else { pair });
        assert!(parse_nous_credits_headers(headers).is_none(), "{key}");
    }
}

#[test]
fn renders_usage_with_optional_amounts_and_access_reason_missing() {
    let headers = valid_headers().into_iter().filter(|(key, _)| {
        !matches!(
            *key,
            "x-nous-credits-remaining-usd"
                | "x-nous-credits-subscription-usd"
                | "x-nous-credits-purchased-usd"
                | "x-nous-tool-pool-micros"
                | "x-nous-tool-pool-gated-off"
                | "x-nous-credits-as-of-ms"
        )
    });
    let mut state = parse_nous_credits_headers(headers).expect("credits state");
    assert_eq!(state.as_of_ms, None);
    assert_eq!(state.tool_pool_micros, 0);
    assert!(!state.tool_pool_gated_off);
    assert!(!render_nous_credits_lines(&state)
        .iter()
        .any(|line| line.starts_with("Tool pool:")));
    state.paid_access = false;
    state.tool_pool_gated_off = true;
    let lines = render_nous_credits_lines(&state);
    for expected in [
        "Subscription: 50% remaining (50% used)",
        "Total usable: 12000000 micros",
        "Tool pool: 0 micros (gated off)",
        "Status: access depleted - paid access paused",
    ] {
        assert!(lines.iter().any(|line| line == expected), "{lines:?}");
    }
    assert!(!lines.iter().any(|line| line.starts_with("Top-up credits:")));

    state.subscription_limit_micros = Some(0);
    assert_eq!(state.used_fraction(), None);
    assert!(!render_nous_credits_lines(&state)
        .iter()
        .any(|line| line.starts_with("Subscription:")));
}

#[test]
fn grant_spent_notice_can_render_a_purchase_in_micros() {
    let mut state = parse_nous_credits_headers(valid_headers()).unwrap();
    state.subscription_micros = 0;
    state.purchased_usd.clear();
    assert_eq!(
        nous_credits_notice_line(&state).as_deref(),
        Some("credits: grant spent - 6000000 micros top-up left")
    );
}

#[test]
fn low_usage_and_empty_state_have_no_flash_notice() {
    let _guard = TEST_CREDITS_LOCK.lock().unwrap();
    clear_last_nous_credits_state();
    assert!(render_last_nous_credits_lines().is_empty());
    assert!(!yield_current_nous_credits_flash_notice());
    let headers = valid_headers().into_iter().map(|(key, value)| {
        if key == "x-nous-credits-subscription-micros" {
            (key, "7500000")
        } else {
            (key, value)
        }
    });
    capture_nous_credits_from_pairs(headers).expect("captured");
    assert_eq!(last_nous_credits_notice_line(), None);
    assert!(!yield_current_nous_credits_flash_notice());
    clear_last_nous_credits_state();
}

#[test]
fn poisoned_flash_notice_state_falls_back_to_visible_notices() {
    let _serial = TEST_CREDITS_LOCK.lock().unwrap();
    clear_last_nous_credits_state();
    let flash = YIELDED_FLASH_NOTICES
        .get()
        .expect("initialised flash notices");
    let poison = std::panic::catch_unwind(|| {
        let _guard = flash.lock().unwrap();
        panic!("fixture panic while holding the flash notice lock");
    });

    let captured = capture_nous_credits_from_pairs(valid_headers());
    let notice = last_nous_credits_notice_line();
    let yielded = yield_current_nous_credits_flash_notice();
    flash.clear_poison();
    clear_last_nous_credits_state();

    assert!(poison.is_err());
    assert!(captured.is_some());
    assert_eq!(notice.as_deref(), Some("credits: 50% used - run /usage"));
    assert!(!yielded);
}

#[test]
fn case_mixed_padded_duplicate_and_unknown_nous_headers_preserve_parity() {
    // Non-Nous headers return None immediately without matching.
    assert!(parse_nous_credits_headers([
        ("content-type", "application/json"),
        ("x-nous", "too-short"),
        ("date", "Fri, 01 Jan 2027 00:00:00 GMT"),
    ])
    .is_none());

    let mut headers: Vec<(String, String)> = vec![
        ("x-nous-credits-version".into(), "invalid".into()),
        ("x-nous-other-header".into(), "ignored".into()),
        ("x-nous-credits-unknown".into(), "ignored".into()),
        (
            "x-nous-credits-header-name-longer-than-25-bytes".into(),
            "ignored".into(),
        ),
        ("x-nous-tool-pool-unknown".into(), "ignored".into()),
        ("  X-Nous-Credits-Disabled-Reason  ".into(), "temp".into()),
        ("x-nous-credits-disabled-reason".into(), "   ".into()),
    ];
    for (k, v) in valid_headers() {
        let mixed = if k.ends_with("denominator-kind") {
            (format!("  {}  ", k.to_ascii_uppercase()), "  none  ".into())
        } else if k.ends_with("remaining-usd") {
            (format!(" {k} "), "  -12.50  ".into())
        } else {
            (
                format!("  {}  ", k.to_ascii_uppercase()),
                format!("  {v}  "),
            )
        };
        headers.push(mixed);
    }
    let state = parse_nous_credits_headers(headers).expect("case-mixed headers");
    assert_eq!(state.denominator_kind, "none");
    assert_eq!(state.remaining_usd, "-12.50");
    assert_eq!(state.disabled_reason, None);
    assert_eq!(state.tool_pool_micros, 250_000);
}

#[test]
fn valid_usd_and_half_pair_edges_match_exact_contract() {
    for good in ["0.00", "-0.00", "12.34", "-987654.32"] {
        assert!(valid_usd(good), "expected valid: {good}");
    }
    for bad in [
        "", "1", "12", ".00", "-.00", "1.0", "1.000", "+1.00", "--1.00", "1a.00", "12.3a",
        "12..00", "12.00\n",
    ] {
        assert!(!valid_usd(bad), "expected invalid: {bad}");
    }

    // Half-pair with invalid micros but missing usd is ignored; missing micros with valid usd too.
    let mut invalid_micros_only = valid_headers();
    invalid_micros_only.retain(|(k, _)| *k != "x-nous-credits-subscription-limit-usd");
    invalid_micros_only.push(("x-nous-credits-subscription-limit-micros", "bad"));
    let state = parse_nous_credits_headers(invalid_micros_only).expect("half-pair ignored");
    assert_eq!(state.subscription_limit_micros, None);
    assert_eq!(state.subscription_limit_usd, None);

    let mut usd_only = valid_headers();
    usd_only.retain(|(k, _)| *k != "x-nous-credits-subscription-limit-micros");
    usd_only.push(("x-nous-credits-remaining-usd", ""));
    let state = parse_nous_credits_headers(usd_only).expect("usd-only half-pair ignored");
    assert_eq!(state.subscription_limit_micros, None);
    assert_eq!(state.subscription_limit_usd, None);
    assert_eq!(state.remaining_usd, "");
}
