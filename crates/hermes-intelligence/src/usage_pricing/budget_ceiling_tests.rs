use super::budget_ceiling::{
    BudgetDecision, CeilingError, CeilingPolicy, CostCeilingGuard, UsdBudgetCeiling,
};
use super::CanonicalUsage;

#[test]
fn ceiling_policy_validates_bounds_and_rejects_non_finite_values() {
    for bad_max in [
        0.0,
        -0.01,
        -10.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        let err =
            CeilingPolicy::new(bad_max, 0.8, true).expect_err("invalid max_usd must be rejected");
        assert_eq!(err, CeilingError::InvalidMaxUsd, "max_usd={bad_max:?}");
        assert!(err.to_string().contains("max_usd"));
    }

    for bad_warn in [
        0.0,
        -0.1,
        1.0001,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        let err = CeilingPolicy::new(10.0, bad_warn, false)
            .expect_err("invalid warn_ratio must be rejected");
        assert_eq!(
            err,
            CeilingError::InvalidWarnRatio,
            "warn_ratio={bad_warn:?}"
        );
        assert!(err.to_string().contains("warn_ratio"));
    }

    let policy = CeilingPolicy::new(25.0, 1.0, true).expect("valid policy at upper warn_ratio");
    assert_eq!(policy.max_usd(), 25.0);
    assert_eq!(policy.warn_ratio(), 1.0);
    assert!(policy.fail_closed_on_unknown());
}

#[test]
fn launch_gate_transitions_allowed_warning_and_exceeded() {
    let policy = CeilingPolicy::new(10.0, 0.8, true).expect("valid policy");
    let mut guard: CostCeilingGuard = UsdBudgetCeiling::new(policy);
    assert_eq!(guard.policy(), policy);
    assert_eq!(guard.spent_usd(), 0.0);
    assert_eq!(guard.remaining_usd(), 10.0);

    let initial = guard.check_launch_gate();
    assert!(!initial.is_blocked());
    assert_eq!(
        initial,
        BudgetDecision::Allowed {
            spent_usd: 0.0,
            remaining_usd: 10.0,
        }
    );

    let warn = guard
        .record_estimated_cost(8.0)
        .expect("8.0 USD should trigger warning at 0.8 ratio");
    assert!(!warn.is_blocked());
    assert_eq!(
        warn,
        BudgetDecision::Warning {
            spent_usd: 8.0,
            remaining_usd: 2.0,
            ratio: 0.8,
        }
    );

    let hit_exact = guard
        .record_estimated_cost(2.0)
        .expect("reaching max_usd should trigger exceeded");
    assert!(hit_exact.is_blocked());
    assert_eq!(
        hit_exact,
        BudgetDecision::Exceeded {
            spent_usd: 10.0,
            max_usd: 10.0,
        }
    );
    assert_eq!(guard.remaining_usd(), 0.0);
}

#[test]
fn launch_gate_zero_cost_and_reset_restore_headroom() {
    let policy = CeilingPolicy::new(10.0, 0.8, true).expect("valid policy");
    let mut guard = UsdBudgetCeiling::new(policy);

    let zero_step = guard
        .record_estimated_cost(-0.0)
        .expect("zero cost should succeed");
    assert!(!zero_step.is_blocked());
    assert_eq!(guard.spent_usd(), 0.0);

    let exceeded = guard
        .record_estimated_cost(12.0)
        .expect("over-ceiling spend should record");
    assert!(exceeded.is_blocked());
    assert_eq!(guard.remaining_usd(), 0.0);

    guard.reset();
    assert_eq!(guard.spent_usd(), 0.0);
    assert_eq!(guard.remaining_usd(), 10.0);
    assert!(!guard.check_launch_gate().is_blocked());
}

#[test]
fn record_estimated_cost_rejects_invalid_amounts_and_overflow() {
    let policy = CeilingPolicy::new(100.0, 0.5, false).expect("valid policy");
    let mut ceiling = UsdBudgetCeiling::new(policy);

    for bad_cost in [-0.001, -5.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let err = ceiling
            .record_estimated_cost(bad_cost)
            .expect_err("invalid cost amount must fail");
        assert_eq!(err, CeilingError::InvalidCostAmount, "cost={bad_cost:?}");
        assert!(err.to_string().contains("non-negative"));
    }
    assert_eq!(ceiling.spent_usd(), 0.0);

    let first = ceiling
        .record_estimated_cost(f64::MAX)
        .expect("first finite cost fits");
    assert!(first.is_blocked());
    let overflow = ceiling
        .record_estimated_cost(f64::MAX)
        .expect_err("second f64::MAX must reject overflow");
    assert_eq!(overflow, CeilingError::SpendOverflow);
    assert!(overflow.to_string().contains("overflowed"));
    assert_eq!(ceiling.spent_usd(), f64::MAX);
}

#[test]
fn record_usage_tracks_gemini_helium_and_subscription_routes() {
    let policy = CeilingPolicy::new(10.0, 0.8, true).expect("valid policy");
    let mut ceiling = UsdBudgetCeiling::new(policy);

    let helium_usage = CanonicalUsage {
        input_tokens: 1_000_000,
        output_tokens: 1_000_000,
        cache_read_tokens: 1_000_000,
        request_count: 1,
        ..Default::default()
    };

    let sub_decision = ceiling
        .record_usage("gpt-4o", &helium_usage, Some("openai-codex"), None)
        .expect("subscription route is known at $0.00");
    assert!(!sub_decision.is_blocked());
    assert_eq!(ceiling.spent_usd(), 0.0);

    let first = ceiling
        .record_usage("google/gemini-helium", &helium_usage, Some("vertex"), None)
        .expect("known Gemini Helium usage should succeed");
    match first {
        BudgetDecision::Warning {
            spent_usd,
            remaining_usd,
            ratio,
        } => {
            assert!((spent_usd - 9.075).abs() < 1e-9);
            assert!((remaining_usd - 0.925).abs() < 1e-9);
            assert!((ratio - 0.9075).abs() < 1e-9);
        }
        other => panic!("expected Warning for $9.075 / $10.00, got {other:?}"),
    }

    let second = ceiling
        .record_usage("gemini-4-helium", &helium_usage, Some("gemini"), None)
        .expect("second call exceeds budget");
    assert!(second.is_blocked());
    match second {
        BudgetDecision::Exceeded { spent_usd, max_usd } => {
            assert!((spent_usd - 18.15).abs() < 1e-9);
            assert_eq!(max_usd, 10.0);
        }
        other => panic!("expected Exceeded after second call, got {other:?}"),
    }
    assert_eq!(ceiling.remaining_usd(), 0.0);
}

#[test]
fn record_usage_honors_fail_closed_and_fail_open_unknown_cost_policies() {
    let usage = CanonicalUsage {
        input_tokens: 1_000,
        output_tokens: 500,
        cache_read_tokens: 100,
        request_count: 1,
        ..Default::default()
    };

    let strict_policy = CeilingPolicy::new(5.0, 0.8, true).expect("valid strict policy");
    let mut strict = UsdBudgetCeiling::new(strict_policy);
    let blocked = strict
        .record_usage(" unknown-model ", &usage, Some("unknown"), None)
        .expect("unknown model returns decision");
    assert!(blocked.is_blocked());
    assert_eq!(
        blocked,
        BudgetDecision::UnknownCostBlocked {
            model: "unknown-model".to_string(),
        }
    );

    let unpriced_cache = strict
        .record_usage("gemini-2.5-pro", &usage, Some("google"), None)
        .expect("unpriced cache rate returns decision");
    assert!(unpriced_cache.is_blocked());
    assert_eq!(
        unpriced_cache,
        BudgetDecision::UnknownCostBlocked {
            model: "gemini-2.5-pro".to_string(),
        }
    );

    let permissive_policy = CeilingPolicy::new(5.0, 0.8, false).expect("valid permissive policy");
    let mut permissive = UsdBudgetCeiling::new(permissive_policy);
    let allowed = permissive
        .record_usage("unknown-model", &usage, Some("unknown"), None)
        .expect("fail-open allows unknown model");
    assert!(!allowed.is_blocked());
    assert_eq!(permissive.spent_usd(), 0.0);

    let _ = permissive
        .record_estimated_cost(5.0)
        .expect("exhaust permissive budget");
    let still_exceeded = permissive
        .record_usage("unknown-model", &usage, Some("unknown"), None)
        .expect("fail-open still enforces already-exceeded ceiling");
    assert!(still_exceeded.is_blocked());
}
