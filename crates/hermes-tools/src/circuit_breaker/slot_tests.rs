use super::*;
use serde_json::json;

#[test]
fn half_open_non_owner_success_and_failure_are_ignored() {
    let now = Instant::now();
    let mut slot = Slot {
        state: BreakerState::HalfOpen {
            probe_in_flight: true,
        },
        consecutive_failures: 1,
        generation: 7,
        active_probe_token: Some(42),
        probe_started_at: Some(now),
        last_active: Some(now),
    };
    slot.record_success(7, None);
    slot.record_success(7, Some(99));
    assert_eq!(
        slot.state,
        BreakerState::HalfOpen {
            probe_in_flight: true
        }
    );
    slot.record_failure(1, now, 7, None);
    slot.record_failure(1, now, 7, Some(99));
    assert_eq!(
        slot.state,
        BreakerState::HalfOpen {
            probe_in_flight: true
        }
    );
}

#[test]
fn bound_tools_evicts_closed_idle_slot_at_capacity() {
    let cb = CircuitBreaker::new(CircuitBreakerConfig {
        max_consecutive_tool_failures: 3,
        max_consecutive_global_failures: 0,
        max_identical_calls: 0,
        ..CircuitBreakerConfig::default()
    });
    let base = Instant::now();
    for i in 0..=MAX_TRACKED_KEYS_CAP {
        let name = format!("tool_{i}");
        cb.before_call_at(&name, &json!({}), base)
            .unwrap()
            .complete_success();
    }
    let inner = lock_inner(&cb.inner);
    assert_eq!(inner.tools.len(), MAX_TRACKED_KEYS_CAP);
}

#[test]
fn canonical_params_hash_stops_cleanly_at_zero_and_small_budgets() {
    let h0 = hash::canonical_params_hash(&json!({"a": "xxxx", "b": true}), 0);
    let h_small = hash::canonical_params_hash(
        &json!({"a": "xxxxxx", "b": "yyyyyy", "c": null, "d": false}),
        4,
    );
    assert_ne!(h0, h_small);
}
