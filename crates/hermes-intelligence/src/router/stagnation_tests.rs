//! Deterministic unit tests for `StagnationTracker`.

use super::circuit_breaker::{
    fnv1a_64, StagnationConfig, StagnationKind, StagnationTracker, StagnationVerdict,
};

#[test]
fn stagnation_detects_exact_repeat_and_resets_on_progress() {
    let mut tracker = StagnationTracker::default();
    assert_eq!(tracker.config(), StagnationConfig::default());
    assert_eq!(tracker.window_len(), 0);
    assert_eq!(tracker.recovery_cycles(), 0);
    assert_eq!(fnv1a_64("alpha"), fnv1a_64("alpha"));
    assert_ne!(fnv1a_64("alpha"), fnv1a_64("beta"));

    let initial_verdicts = [
        tracker.record_step("read_file", "path=a.rs", "err: enoent", false),
        tracker.record_step("READ_FILE", "path=a.rs", "err: enoent", false),
    ];
    assert_eq!(initial_verdicts, [StagnationVerdict::Progressing; 2]);
    assert_eq!(
        tracker.record_step("read_file", " path=a.rs ", " err: enoent ", false),
        StagnationVerdict::Stagnating {
            streak: 3,
            kind: StagnationKind::ExactRepeat,
        }
    );
    assert_eq!(tracker.window_len(), 3);

    assert_eq!(
        tracker.record_step("write_file", "path=a.rs", "ok", true),
        StagnationVerdict::Progressing
    );
    assert_eq!(tracker.window_len(), 0);
    assert_eq!(
        tracker.record_step("read_file", "path=a.rs", "err: enoent", false),
        StagnationVerdict::Progressing
    );
}

#[test]
fn stagnation_detects_rotating_arguments_with_window_eviction() {
    let mut tracker = StagnationTracker::new(StagnationConfig {
        window_size: 4,
        repeat_threshold: 3,
        rotating_threshold: 3,
        max_recovery_cycles: 2,
    });

    let warmup = [
        ("search", "offset=0", "0 matches"),
        ("status", "verbose=true", "idle"),
        ("search", "offset=10", "0 matches"),
    ];
    for (tool, args, outcome) in warmup {
        assert_eq!(
            tracker.record_step(tool, args, outcome, false),
            StagnationVerdict::Progressing
        );
    }

    assert_eq!(
        tracker.record_step("search", "offset=20", "0 matches", false),
        StagnationVerdict::Stagnating {
            streak: 3,
            kind: StagnationKind::RotatingArguments,
        }
    );

    for idx in 0..3 {
        let args = format!("step={idx}");
        let outcome = format!("distinct-{idx}");
        assert_eq!(
            tracker.record_step("other", &args, &outcome, false),
            StagnationVerdict::Progressing
        );
    }
    assert_eq!(tracker.window_len(), 4);
}

#[test]
fn stagnation_cyclic_recovery_cap_terminates_deterministically() {
    let mut tracker = StagnationTracker::new(StagnationConfig {
        window_size: 1,
        repeat_threshold: 0,
        rotating_threshold: 1,
        max_recovery_cycles: 2,
    });
    assert_eq!(tracker.config().repeat_threshold, 2);
    assert_eq!(tracker.config().rotating_threshold, 2);
    assert_eq!(tracker.config().window_size, 2);

    assert_eq!(
        tracker.record_step("grep", "q=foo", "empty", false),
        StagnationVerdict::Progressing
    );
    assert_eq!(
        tracker.record_recovery_cycle(),
        StagnationVerdict::Progressing
    );
    assert_eq!(tracker.window_len(), 0);
    assert_eq!(tracker.recovery_cycles(), 1);

    assert_eq!(
        tracker.record_recovery_cycle(),
        StagnationVerdict::Exhausted { cycles: 2 }
    );
    assert_eq!(
        tracker.record_step("grep", "q=bar", "ok", true),
        StagnationVerdict::Exhausted { cycles: 2 }
    );

    tracker.reset();
    assert_eq!(tracker.recovery_cycles(), 0);
    assert_eq!(tracker.window_len(), 0);
    assert_eq!(
        tracker.record_step("grep", "q=bar", "ok", true),
        StagnationVerdict::Progressing
    );
    let unbounded = StagnationTracker::new(StagnationConfig {
        window_size: usize::MAX,
        ..Default::default()
    });
    assert_eq!(unbounded.window_len(), 0);
}
