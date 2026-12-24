//! Deterministic provider circuit breaker and stagnation tracker for model routing.
//!
//! All state transitions accept explicit `Instant` and `Duration` inputs so
//! routing failover, half-open probing, rate-limit backoff, and loop-stagnation
//! bounds execute without wall-clock sleeps or hash-seed nondeterminism.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

const MAX_COOLDOWN: Duration = Duration::from_secs(86_400);
const FNV1A_64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_64_PRIME: u64 = 0x0100_0000_01b3;

// ---------------------------------------------------------------------------
// Key & fingerprint helpers
// ---------------------------------------------------------------------------

/// Build a canonical lowercase `provider/model` key for circuit tracking.
///
/// If `provider` is blank after trimming, returns the normalized model name.
#[must_use]
pub fn provider_model_key(provider: &str, model: &str) -> String {
    let norm_provider = normalize_key(provider);
    let norm_model = normalize_key(model);
    if norm_provider.is_empty() {
        norm_model
    } else {
        format!("{norm_provider}/{norm_model}")
    }
}

/// Compute a deterministic 64-bit FNV-1a fingerprint over UTF-8 text.
#[must_use]
pub fn fnv1a_64(input: &str) -> u64 {
    let mut hash = FNV1A_64_OFFSET_BASIS;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV1A_64_PRIME);
    }
    hash
}

fn normalize_key(key: &str) -> String {
    key.trim().to_ascii_lowercase()
}

fn clamped_until(now: Instant, duration: Duration) -> Instant {
    now.checked_add(duration.min(MAX_COOLDOWN)).unwrap_or(now)
}

// ---------------------------------------------------------------------------
// ProviderCircuitBreaker
// ---------------------------------------------------------------------------

/// Configuration controlling provider circuit-breaker thresholds and capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CircuitBreakerConfig {
    /// Consecutive failures in `Closed` required to trip the circuit to `Open`.
    pub failure_threshold: u32,
    /// Cooldown duration before an `Open` circuit accepts half-open probes.
    pub cooldown: Duration,
    /// Maximum failed half-open probes before escalating to `NeedsAttention`.
    pub max_half_open_probes: u32,
    /// Upper bound on tracked keys to prevent unbounded memory growth.
    pub max_tracked_keys: usize,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 3,
            cooldown: Duration::from_secs(30),
            max_half_open_probes: 2,
            max_tracked_keys: 256,
        }
    }
}

/// Effective circuit-breaker state for a provider or provider/model key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    Closed,
    Open { until: Instant },
    HalfOpen { probes_used: u32 },
    NeedsAttention { failed_probes: u32 },
}

/// Result of asking the circuit breaker whether a request may proceed.
///
/// `HalfOpenProbe` carries the zero-based probe slot granted during half-open
/// verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionDecision {
    Admitted,
    HalfOpenProbe { probe_index: u32 },
    RejectedOpen { retry_after: Duration },
    RejectedNeedsAttention { failed_probes: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BreakerEntry {
    state: CircuitState,
    consecutive_failures: u32,
    failed_probes: u32,
    outstanding_probes: u32,
    last_touch: u64,
}

/// Deterministic per-provider / per-model circuit breaker with bounded storage.
#[derive(Debug, Clone)]
pub struct ProviderCircuitBreaker {
    config: CircuitBreakerConfig,
    entries: BTreeMap<String, BreakerEntry>,
    next_seq: u64,
}

impl ProviderCircuitBreaker {
    /// Create a circuit breaker with sanitized positive thresholds and capacity.
    #[must_use]
    pub fn new(config: CircuitBreakerConfig) -> Self {
        Self {
            config: CircuitBreakerConfig {
                failure_threshold: config.failure_threshold.max(1),
                cooldown: config.cooldown.min(MAX_COOLDOWN),
                max_half_open_probes: config.max_half_open_probes.max(1),
                max_tracked_keys: config.max_tracked_keys.max(1),
            },
            entries: BTreeMap::new(),
            next_seq: 0,
        }
    }

    /// Return the effective sanitized configuration.
    #[must_use]
    pub fn config(&self) -> CircuitBreakerConfig {
        self.config
    }

    /// Number of currently tracked circuit keys.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no circuit keys are currently tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Inspect the effective state of `key` at `now` without mutating probe counts.
    #[must_use]
    pub fn state(&self, key: &str, now: Instant) -> CircuitState {
        let normalized = normalize_key(key);
        match self.entries.get(&normalized) {
            None => CircuitState::Closed,
            Some(entry) => effective_state(entry, now),
        }
    }

    /// Decide whether a request to `key` is admitted at `now`.
    ///
    /// Expired `Open` circuits transition to `HalfOpen` and grant bounded probe
    /// slots up to `max_half_open_probes`.
    #[must_use]
    pub fn admit(&mut self, key: &str, now: Instant) -> AdmissionDecision {
        let normalized = normalize_key(key);
        self.admit_normalized(&normalized, now)
    }

    /// Record a successful call for `key`, resetting its circuit to `Closed`.
    ///
    /// Keys escalated to `NeedsAttention` stay latched until [`Self::reset`].
    pub fn record_success(&mut self, key: &str) {
        let normalized = normalize_key(key);
        let touch = self.bump_seq();
        if let Some(entry) = self.entries.get_mut(&normalized) {
            if matches!(entry.state, CircuitState::NeedsAttention { .. }) {
                return;
            }
            entry.state = CircuitState::Closed;
            entry.consecutive_failures = 0;
            entry.failed_probes = 0;
            entry.outstanding_probes = 0;
            entry.last_touch = touch;
        }
    }

    /// Record a failure for `key` at `now` and return the resulting state.
    ///
    /// A `Closed` circuit opens once `failure_threshold` consecutive failures
    /// occur. A failed `HalfOpen` probe increments `failed_probes`, re-opening
    /// with cooldown until `failed_probes >= max_half_open_probes`, at which
    /// point the circuit escalates to `NeedsAttention`.
    pub fn record_failure(&mut self, key: &str, now: Instant) -> CircuitState {
        let normalized = normalize_key(key);
        let config = self.config;
        let entry = self.get_or_insert_entry(normalized, now);
        record_failure_entry(entry, config, now)
    }

    /// Immediately open `key` until at least `now + retry_after`.
    ///
    /// If `key` is already `Open` with a later deadline, the longer cooldown is
    /// preserved.
    pub fn record_rate_limit(
        &mut self,
        key: &str,
        retry_after: Duration,
        now: Instant,
    ) -> CircuitState {
        let normalized = normalize_key(key);
        let requested_until = clamped_until(now, retry_after);
        let entry = self.get_or_insert_entry(normalized, now);
        let until = match entry.state {
            CircuitState::Open { until: existing } => existing.max(requested_until),
            CircuitState::NeedsAttention { .. } => return entry.state,
            _ => requested_until,
        };
        entry.outstanding_probes = entry.outstanding_probes.saturating_sub(1);
        entry.state = CircuitState::Open { until };
        entry.state
    }

    /// Remove `key` from tracked state, returning it cleanly to `Closed`.
    pub fn reset(&mut self, key: &str) {
        self.entries.remove(&normalize_key(key));
    }

    pub(crate) fn try_admit_model(&mut self, provider: &str, model: &str, now: Instant) -> bool {
        let norm_provider = normalize_key(provider);
        let model_key = provider_model_key(provider, model);
        let provider_ok =
            norm_provider.is_empty() || self.can_admit_normalized(&norm_provider, now);
        if !provider_ok || !self.can_admit_normalized(&model_key, now) {
            return false;
        }
        if !norm_provider.is_empty() {
            let _ = self.admit_normalized(&norm_provider, now);
        }
        let _ = self.admit_normalized(&model_key, now);
        true
    }

    fn admit_normalized(&mut self, normalized: &str, now: Instant) -> AdmissionDecision {
        let touch = self.bump_seq();
        let Some(entry) = self.entries.get_mut(normalized) else {
            return AdmissionDecision::Admitted;
        };
        entry.last_touch = touch;
        admit_entry(entry, self.config, now)
    }

    fn can_admit_normalized(&self, normalized: &str, now: Instant) -> bool {
        let Some(entry) = self.entries.get(normalized) else {
            return true;
        };
        match effective_state(entry, now) {
            CircuitState::Closed => true,
            CircuitState::HalfOpen { probes_used } => {
                entry.failed_probes.saturating_add(probes_used) < self.config.max_half_open_probes
            }
            CircuitState::Open { .. } | CircuitState::NeedsAttention { .. } => false,
        }
    }

    fn get_or_insert_entry(&mut self, normalized: String, now: Instant) -> &mut BreakerEntry {
        let touch = self.bump_seq();
        if !self.entries.contains_key(&normalized) {
            self.evict_if_full(now);
        }
        let entry = self.entries.entry(normalized).or_insert(BreakerEntry {
            state: CircuitState::Closed,
            consecutive_failures: 0,
            failed_probes: 0,
            outstanding_probes: 0,
            last_touch: touch,
        });
        entry.last_touch = touch;
        entry
    }

    fn evict_if_full(&mut self, now: Instant) {
        if self.entries.len() < self.config.max_tracked_keys {
            return;
        }
        let victim = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| (eviction_tier(effective_state(entry, now)), entry.last_touch))
            .map(|(k, _)| k.clone());
        if let Some(key) = victim {
            self.entries.remove(&key);
        }
    }

    fn bump_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1);
        self.next_seq
    }
}

impl Default for ProviderCircuitBreaker {
    fn default() -> Self {
        Self::new(CircuitBreakerConfig::default())
    }
}

fn eviction_tier(state: CircuitState) -> u8 {
    match state {
        CircuitState::Closed => 0,
        CircuitState::Open { .. } => 1,
        CircuitState::HalfOpen { .. } => 2,
        CircuitState::NeedsAttention { .. } => 3,
    }
}

fn effective_state(entry: &BreakerEntry, now: Instant) -> CircuitState {
    match entry.state {
        CircuitState::Open { until } if now >= until => CircuitState::HalfOpen {
            probes_used: entry.outstanding_probes,
        },
        other => other,
    }
}

fn admit_entry(
    entry: &mut BreakerEntry,
    config: CircuitBreakerConfig,
    now: Instant,
) -> AdmissionDecision {
    match effective_state(entry, now) {
        CircuitState::Closed => AdmissionDecision::Admitted,
        CircuitState::Open { until } => AdmissionDecision::RejectedOpen {
            retry_after: until.saturating_duration_since(now),
        },
        CircuitState::HalfOpen { probes_used }
            if entry.failed_probes.saturating_add(probes_used) < config.max_half_open_probes =>
        {
            entry.outstanding_probes = probes_used + 1;
            entry.state = CircuitState::HalfOpen {
                probes_used: entry.outstanding_probes,
            };
            AdmissionDecision::HalfOpenProbe {
                probe_index: probes_used,
            }
        }
        CircuitState::HalfOpen { .. } => AdmissionDecision::RejectedOpen {
            retry_after: config.cooldown,
        },
        CircuitState::NeedsAttention { failed_probes } => {
            AdmissionDecision::RejectedNeedsAttention { failed_probes }
        }
    }
}

fn record_failure_entry(
    entry: &mut BreakerEntry,
    config: CircuitBreakerConfig,
    now: Instant,
) -> CircuitState {
    let mut cooldown_until = clamped_until(now, config.cooldown);
    if let CircuitState::Open { until } = entry.state {
        cooldown_until = cooldown_until.max(until);
    }
    match entry.state {
        CircuitState::Closed => {
            entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
            if entry.consecutive_failures >= config.failure_threshold {
                entry.state = CircuitState::Open {
                    until: cooldown_until,
                };
            }
        }
        CircuitState::Open { .. } if entry.outstanding_probes == 0 => {
            entry.state = CircuitState::Open {
                until: cooldown_until,
            };
        }
        CircuitState::HalfOpen { .. } | CircuitState::Open { .. } => {
            entry.outstanding_probes = entry.outstanding_probes.saturating_sub(1);
            entry.failed_probes = entry.failed_probes.saturating_add(1);
            entry.state = if entry.failed_probes >= config.max_half_open_probes {
                CircuitState::NeedsAttention {
                    failed_probes: entry.failed_probes,
                }
            } else {
                CircuitState::Open {
                    until: cooldown_until,
                }
            };
        }
        CircuitState::NeedsAttention { .. } => {}
    }
    entry.state
}

// ---------------------------------------------------------------------------
// StagnationTracker
// ---------------------------------------------------------------------------

/// Configuration controlling sliding-window stagnation and recovery caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StagnationConfig {
    /// Maximum number of recent non-progressing steps retained in the window.
    pub window_size: usize,
    /// Repeated identical `(tool, args, outcome)` count triggering `ExactRepeat`.
    pub repeat_threshold: usize,
    /// Distinct argument counts with identical `(tool, outcome)` triggering
    /// `RotatingArguments`.
    pub rotating_threshold: usize,
    /// Maximum recovery cycles allowed before returning `Exhausted`.
    pub max_recovery_cycles: u32,
}

impl Default for StagnationConfig {
    fn default() -> Self {
        Self {
            window_size: 12,
            repeat_threshold: 3,
            rotating_threshold: 4,
            max_recovery_cycles: 3,
        }
    }
}

/// Classification of a detected zero-progress loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagnationKind {
    ExactRepeat,
    RotatingArguments,
}

/// Outcome returned after recording a tool step or recovery cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagnationVerdict {
    Progressing,
    Stagnating { streak: usize, kind: StagnationKind },
    Exhausted { cycles: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StepRecord {
    tool_name: String,
    args_fp: u64,
    outcome_fp: u64,
}

/// Bounded sliding-window detector for exact-repeat, rotating-argument, and
/// cyclic-recovery stagnation loops.
#[derive(Debug, Clone)]
pub struct StagnationTracker {
    config: StagnationConfig,
    window: VecDeque<StepRecord>,
    recovery_cycles: u32,
}

impl StagnationTracker {
    /// Create a stagnation tracker with sanitized thresholds.
    #[must_use]
    pub fn new(config: StagnationConfig) -> Self {
        let repeat_threshold = config.repeat_threshold.max(2);
        let rotating_threshold = config.rotating_threshold.max(2);
        let window_size = config
            .window_size
            .max(repeat_threshold)
            .max(rotating_threshold);
        Self {
            config: StagnationConfig {
                window_size,
                repeat_threshold,
                rotating_threshold,
                max_recovery_cycles: config.max_recovery_cycles.max(1),
            },
            window: VecDeque::new(),
            recovery_cycles: 0,
        }
    }

    /// Return the effective sanitized configuration.
    #[must_use]
    pub fn config(&self) -> StagnationConfig {
        self.config
    }

    /// Number of recovery cycles recorded so far.
    #[must_use]
    pub fn recovery_cycles(&self) -> u32 {
        self.recovery_cycles
    }

    /// Number of non-progressing steps currently stored in the sliding window.
    #[must_use]
    pub fn window_len(&self) -> usize {
        self.window.len()
    }

    /// Clear both the sliding window and recorded recovery cycles.
    pub fn reset(&mut self) {
        self.window.clear();
        self.recovery_cycles = 0;
    }

    /// Record a tool step and evaluate whether execution is stagnating.
    ///
    /// Setting `made_progress = true` clears the non-progressing window while
    /// preserving the cumulative recovery-cycle cap.
    #[must_use]
    pub fn record_step(
        &mut self,
        tool_name: &str,
        canonical_args: &str,
        outcome_signature: &str,
        made_progress: bool,
    ) -> StagnationVerdict {
        if self.recovery_cycles >= self.config.max_recovery_cycles {
            return StagnationVerdict::Exhausted {
                cycles: self.recovery_cycles,
            };
        }
        if made_progress {
            self.window.clear();
            return StagnationVerdict::Progressing;
        }

        let record = StepRecord {
            tool_name: normalize_key(tool_name),
            args_fp: fnv1a_64(canonical_args.trim()),
            outcome_fp: fnv1a_64(outcome_signature.trim()),
        };
        if self.window.len() >= self.config.window_size {
            self.window.pop_front();
        }
        let verdict = self.evaluate_with_candidate(&record);
        self.window.push_back(record);
        verdict
    }

    /// Clear the current stagnation window and advance the recovery-cycle count.
    ///
    /// Returns `Exhausted` once `recovery_cycles >= max_recovery_cycles`.
    #[must_use]
    pub fn record_recovery_cycle(&mut self) -> StagnationVerdict {
        self.window.clear();
        self.recovery_cycles = self.recovery_cycles.saturating_add(1);
        if self.recovery_cycles >= self.config.max_recovery_cycles {
            StagnationVerdict::Exhausted {
                cycles: self.recovery_cycles,
            }
        } else {
            StagnationVerdict::Progressing
        }
    }

    fn evaluate_with_candidate(&self, latest: &StepRecord) -> StagnationVerdict {
        let mut exact_count = 1usize;
        let mut distinct_args = BTreeSet::from([latest.args_fp]);
        for entry in &self.window {
            if entry.tool_name != latest.tool_name || entry.outcome_fp != latest.outcome_fp {
                continue;
            }
            if entry.args_fp == latest.args_fp {
                exact_count += 1;
            }
            distinct_args.insert(entry.args_fp);
        }

        if exact_count >= self.config.repeat_threshold {
            return StagnationVerdict::Stagnating {
                streak: exact_count,
                kind: StagnationKind::ExactRepeat,
            };
        }
        if distinct_args.len() >= self.config.rotating_threshold {
            return StagnationVerdict::Stagnating {
                streak: distinct_args.len(),
                kind: StagnationKind::RotatingArguments,
            };
        }
        StagnationVerdict::Progressing
    }
}

impl Default for StagnationTracker {
    fn default() -> Self {
        Self::new(StagnationConfig::default())
    }
}
