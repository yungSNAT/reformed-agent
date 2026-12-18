//! Deterministic unit tests for `ProviderCircuitBreaker`, `StagnationTracker`,
//! and `SmartModelRouter::select_healthy_model`.

use std::time::{Duration, Instant};

use super::circuit_breaker::{
    fnv1a_64, provider_model_key, AdmissionDecision, CircuitBreakerConfig, CircuitState,
    ProviderCircuitBreaker, StagnationConfig, StagnationKind, StagnationTracker, StagnationVerdict,
};
use super::{ModelCapability, ModelInfo, ModelRequirements, RouterError, SmartModelRouter};

fn small_breaker(
    failure_threshold: u32,
    cooldown_secs: u64,
    max_half_open_probes: u32,
    max_tracked_keys: usize,
) -> ProviderCircuitBreaker {
    ProviderCircuitBreaker::new(CircuitBreakerConfig {
        failure_threshold,
        cooldown: Duration::from_secs(cooldown_secs),
        max_half_open_probes,
        max_tracked_keys,
    })
}

fn chat_requirements() -> ModelRequirements {
    ModelRequirements {
        capabilities: vec![ModelCapability::Chat],
        ..Default::default()
    }
}

#[test]
fn breaker_config_defaults_and_sanitization_bounds() {
    let default_breaker = ProviderCircuitBreaker::default();
    assert!(default_breaker.is_empty(), "new breaker must start empty");
    assert_eq!(default_breaker.len(), 0);
    assert_eq!(default_breaker.config(), CircuitBreakerConfig::default());

    let zeroed = ProviderCircuitBreaker::new(CircuitBreakerConfig {
        failure_threshold: 0,
        cooldown: Duration::MAX,
        max_half_open_probes: 0,
        max_tracked_keys: 0,
    });
    let cfg = zeroed.config();
    assert_eq!(cfg.failure_threshold, 1);
    assert_eq!(cfg.max_half_open_probes, 1);
    assert_eq!(cfg.max_tracked_keys, 1);
    assert_eq!(cfg.cooldown, Duration::from_secs(86_400));

    assert_eq!(provider_model_key(" OpenAI ", " GPT-4o "), "openai/gpt-4o");
    assert_eq!(provider_model_key("   ", "Local-Model"), "local-model");
}

#[test]
fn closed_breaker_opens_at_threshold_and_rejects_with_retry_after() {
    let mut breaker = small_breaker(2, 30, 2, 16);
    let t0 = Instant::now();

    assert_eq!(breaker.state("OpenAI", t0), CircuitState::Closed);
    assert_eq!(breaker.admit("openai", t0), AdmissionDecision::Admitted);
    breaker.record_success("untracked");
    assert!(breaker.is_empty(), "untracked admit/success stays empty");

    assert_eq!(breaker.record_failure(" OpenAI ", t0), CircuitState::Closed);
    assert_eq!(breaker.admit("openai", t0), AdmissionDecision::Admitted);

    let t1 = t0 + Duration::from_secs(5);
    let until = t1 + Duration::from_secs(30);
    assert_eq!(
        breaker.record_failure("openai", t1),
        CircuitState::Open { until }
    );
    assert_eq!(
        breaker.admit("OPENAI", t1 + Duration::from_secs(10)),
        AdmissionDecision::RejectedOpen {
            retry_after: Duration::from_secs(20),
        }
    );
}

#[test]
fn open_transitions_to_half_open_probe_slots_and_recovers_on_success() {
    let mut breaker = small_breaker(1, 30, 2, 16);
    let t0 = Instant::now();
    let t_after = t0 + Duration::from_secs(30);

    assert_eq!(
        breaker.record_failure("openai", t0),
        CircuitState::Open { until: t_after }
    );
    assert_eq!(
        breaker.state("openai", t_after),
        CircuitState::HalfOpen { probes_used: 0 }
    );
    assert_eq!(
        breaker.admit("openai", t_after),
        AdmissionDecision::HalfOpenProbe { probe_index: 0 }
    );
    assert_eq!(
        breaker.state("openai", t_after),
        CircuitState::HalfOpen { probes_used: 1 }
    );
    assert_eq!(
        breaker.admit("openai", t_after),
        AdmissionDecision::HalfOpenProbe { probe_index: 1 }
    );
    assert_eq!(
        breaker.admit("openai", t_after),
        AdmissionDecision::RejectedOpen {
            retry_after: Duration::from_secs(30),
        }
    );

    breaker.record_success("OPENAI");
    assert_eq!(breaker.state("openai", t_after), CircuitState::Closed);
    assert_eq!(
        breaker.admit("openai", t_after),
        AdmissionDecision::Admitted
    );
}

#[test]
fn failure_during_open_cooldown_extends_without_escalating() {
    let mut breaker = small_breaker(1, 20, 2, 16);
    let t0 = Instant::now();

    assert_eq!(
        breaker.record_failure("anthropic/claude", t0),
        CircuitState::Open {
            until: t0 + Duration::from_secs(20),
        }
    );

    let t_mid = t0 + Duration::from_secs(5);
    assert_eq!(
        breaker.record_failure("anthropic/claude", t_mid),
        CircuitState::Open {
            until: t_mid + Duration::from_secs(20),
        }
    );
}

#[test]
fn half_open_probe_sweep_escalates_to_needs_attention_until_reset() {
    let mut breaker = small_breaker(1, 20, 2, 16);
    let t0 = Instant::now();
    breaker.record_failure("anthropic/claude", t0);

    let t_probe1 = t0 + Duration::from_secs(20);
    assert_eq!(
        breaker.admit("anthropic/claude", t_probe1),
        AdmissionDecision::HalfOpenProbe { probe_index: 0 }
    );
    let t_fail1 = t_probe1 + Duration::from_secs(1);
    assert_eq!(
        breaker.record_failure("anthropic/claude", t_fail1),
        CircuitState::Open {
            until: t_fail1 + Duration::from_secs(20),
        }
    );

    let t_probe2 = t_fail1 + Duration::from_secs(20);
    assert_eq!(
        breaker.admit("anthropic/claude", t_probe2),
        AdmissionDecision::HalfOpenProbe { probe_index: 0 }
    );
    assert_eq!(
        breaker.record_failure("anthropic/claude", t_probe2 + Duration::from_secs(1)),
        CircuitState::NeedsAttention { failed_probes: 2 }
    );

    let t_far = t_probe2 + Duration::from_secs(9_999);
    assert_eq!(
        breaker.admit("anthropic/claude", t_far),
        AdmissionDecision::RejectedNeedsAttention { failed_probes: 2 }
    );
    assert_eq!(
        breaker.record_failure("anthropic/claude", t_far),
        CircuitState::NeedsAttention { failed_probes: 2 }
    );

    breaker.reset("ANTHROPIC/CLAUDE");
    assert_eq!(
        breaker.state("anthropic/claude", t_far),
        CircuitState::Closed
    );
    assert_eq!(breaker.len(), 0);
}

#[test]
fn rate_limit_opens_immediately_and_extends_longer_cooldown_only() {
    let mut breaker = small_breaker(3, 30, 2, 16);
    let t0 = Instant::now();

    assert_eq!(
        breaker.record_rate_limit("google/gemini", Duration::from_secs(60), t0),
        CircuitState::Open {
            until: t0 + Duration::from_secs(60),
        }
    );

    let t1 = t0 + Duration::from_secs(10);
    assert_eq!(
        breaker.record_rate_limit("google/gemini", Duration::from_secs(15), t1),
        CircuitState::Open {
            until: t0 + Duration::from_secs(60),
        }
    );
    assert_eq!(
        breaker.record_rate_limit("google/gemini", Duration::from_secs(90), t1),
        CircuitState::Open {
            until: t1 + Duration::from_secs(90),
        }
    );
}

#[test]
fn bounded_capacity_evicts_closed_entries_before_open_entries() {
    let mut breaker = small_breaker(2, 30, 2, 2);
    let t0 = Instant::now();

    breaker.record_failure("tripped", t0);
    breaker.record_failure("tripped", t0);
    breaker.record_failure("healthy", t0);
    breaker.record_success("healthy");
    assert_eq!(breaker.len(), 2);

    breaker.record_rate_limit("third", Duration::from_secs(45), t0);
    assert_eq!(breaker.len(), 2);
    assert!(
        matches!(breaker.state("tripped", t0), CircuitState::Open { .. }),
        "tripped entry must survive while closed entry is available for eviction"
    );
    assert!(
        matches!(breaker.state("third", t0), CircuitState::Open { .. }),
        "newly inserted rate-limited entry must remain tracked"
    );
    assert_eq!(breaker.state("healthy", t0), CircuitState::Closed);

    breaker.record_rate_limit("fourth", Duration::from_secs(45), t0);
    assert_eq!(breaker.len(), 2);
    assert_eq!(breaker.state("tripped", t0), CircuitState::Closed);
    assert!(
        matches!(breaker.state("fourth", t0), CircuitState::Open { .. }),
        "oldest open entry must be evicted when all tracked entries are open"
    );
}

#[test]
fn select_healthy_model_fails_over_recovers_and_reports_all_unavailable() {
    let router = SmartModelRouter::with_default_models();
    let req = chat_requirements();
    let mut breaker = small_breaker(1, 30, 1, 32);
    let t0 = Instant::now();

    let first = router
        .select_healthy_model("hello", &req, &mut breaker, t0)
        .expect("fresh breaker should select cheapest matching model");
    assert_eq!(first.name, "gemini-2.0-flash");

    let gemini_key = provider_model_key(&first.provider, &first.name);
    breaker.record_failure(&gemini_key, t0);
    let second = router
        .select_healthy_model("hello", &req, &mut breaker, t0)
        .expect("tripped model key should fail over to gpt-4o-mini");
    assert_eq!(second.name, "gpt-4o-mini");

    breaker.record_failure("openai", t0);
    let third = router
        .select_healthy_model("hello", &req, &mut breaker, t0)
        .expect("tripped openai provider should fail over to anthropic");
    assert_eq!(third.name, "claude-haiku-3-5-20241022");

    breaker.record_failure("anthropic", t0);
    let err = router
        .select_healthy_model("hello", &req, &mut breaker, t0)
        .expect_err("all providers open must return AllCandidatesUnavailable");
    assert_eq!(
        err,
        RouterError::AllCandidatesUnavailable {
            candidates_checked: 6
        }
    );

    let t_probe = t0 + Duration::from_secs(30);
    let probed = router
        .select_healthy_model("hello", &req, &mut breaker, t_probe)
        .expect("expired cooldown should admit top candidate for probing");
    assert_eq!(probed.name, "gemini-2.0-flash");

    breaker.record_success(&gemini_key);
    let recovered = router
        .select_healthy_model("hello", &req, &mut breaker, t_probe)
        .expect("recovered tracked closed model should remain selectable");
    assert_eq!(recovered.name, "gemini-2.0-flash");
}

#[test]
fn select_healthy_model_preserves_provider_probe_when_model_is_open() {
    let mut router = SmartModelRouter::new();
    for (name, cost) in [("alpha", 1.0), ("beta", 2.0)] {
        router.register(ModelInfo {
            name: name.into(),
            provider: "acme".into(),
            context_window: 8_192,
            cost_per_input_token: cost,
            cost_per_output_token: cost,
            capabilities: vec![ModelCapability::Chat],
        });
    }
    router.register(ModelInfo {
        name: "local-only".into(),
        provider: String::new(),
        context_window: 8_192,
        cost_per_input_token: 3.0,
        cost_per_output_token: 3.0,
        capabilities: vec![ModelCapability::Chat],
    });

    let mut breaker = small_breaker(1, 10, 1, 16);
    let t0 = Instant::now();
    breaker.record_failure("acme", t0);
    breaker.record_rate_limit("acme/alpha", Duration::from_secs(60), t0);

    let t_probe = t0 + Duration::from_secs(10);
    let picked = router
        .select_healthy_model("hi", &chat_requirements(), &mut breaker, t_probe)
        .expect("blocked acme/alpha must not consume acme half-open probe slot");
    assert_eq!(picked.name, "beta");

    let fallback = router
        .select_healthy_model("hi", &chat_requirements(), &mut breaker, t_probe)
        .expect("exhausted acme probe slot should fall back to blank-provider model");
    assert_eq!(fallback.name, "local-only");

    let empty_err = SmartModelRouter::new()
        .select_healthy_model("hi", &chat_requirements(), &mut breaker, t_probe)
        .expect_err("empty router should return NoModelsRegistered");
    assert_eq!(empty_err, RouterError::NoModelsRegistered);
}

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
}
