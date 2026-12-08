//! BeforeToolCall circuit breaker with independent per-tool and global state machines,
//! bounded time-windowed identical-call loop detection, and RAII admission guards.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

const MAX_THRESHOLD: u32 = 1_000;
const MAX_DURATION_SECS: u64 = 3_600;
const MAX_PARAM_BYTES_CAP: usize = 1_048_576;
const MAX_TRACKED_KEYS_CAP: usize = 4_096;

/// Configuration for [`CircuitBreaker`]. `0` disables a threshold rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CircuitBreakerConfig {
    pub max_consecutive_tool_failures: u32,
    pub max_consecutive_global_failures: u32,
    pub max_identical_calls: u32,
    pub identical_call_window: Duration,
    pub recovery_timeout: Duration,
    pub max_param_bytes: usize,
    pub max_tracked_keys: usize,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            max_consecutive_tool_failures: 5,
            max_consecutive_global_failures: 12,
            max_identical_calls: 16,
            identical_call_window: Duration::from_secs(60),
            recovery_timeout: Duration::from_secs(30),
            max_param_bytes: 65_536,
            max_tracked_keys: 256,
        }
    }
}

fn env_parse<T: std::str::FromStr>(key: &str, default: T) -> T {
    std::env::var(key)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(default)
}

impl CircuitBreakerConfig {
    /// Load validated config from env (`0` disables; invalid falls back to defaults; extreme capped).
    pub fn from_env() -> Self {
        let mut c = Self::default();
        c.max_consecutive_tool_failures = env_parse(
            "HERMES_CIRCUIT_BREAKER_TOOL_FAILURES",
            c.max_consecutive_tool_failures,
        );
        c.max_consecutive_global_failures = env_parse(
            "HERMES_CIRCUIT_BREAKER_GLOBAL_FAILURES",
            c.max_consecutive_global_failures,
        );
        c.max_identical_calls = env_parse(
            "HERMES_CIRCUIT_BREAKER_IDENTICAL_CALLS",
            c.max_identical_calls,
        );
        c.identical_call_window = Duration::from_secs(env_parse(
            "HERMES_CIRCUIT_BREAKER_IDENTICAL_WINDOW_SECS",
            c.identical_call_window.as_secs(),
        ));
        c.recovery_timeout = Duration::from_secs(env_parse(
            "HERMES_CIRCUIT_BREAKER_RECOVERY_SECS",
            c.recovery_timeout.as_secs(),
        ));
        c.validated()
    }

    pub fn validated(mut self) -> Self {
        let cap_dur = Duration::from_secs(MAX_DURATION_SECS);
        self.max_consecutive_tool_failures = self.max_consecutive_tool_failures.min(MAX_THRESHOLD);
        self.max_consecutive_global_failures =
            self.max_consecutive_global_failures.min(MAX_THRESHOLD);
        self.max_identical_calls = self.max_identical_calls.min(MAX_THRESHOLD);
        self.identical_call_window = self.identical_call_window.min(cap_dur);
        self.recovery_timeout = self.recovery_timeout.min(cap_dur);
        self.max_param_bytes = self.max_param_bytes.clamp(256, MAX_PARAM_BYTES_CAP);
        self.max_tracked_keys = self.max_tracked_keys.clamp(1, MAX_TRACKED_KEYS_CAP);
        self
    }
}

/// Explicit state of a single circuit breaker (global or per-tool).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BreakerState {
    #[default]
    Closed,
    Open {
        opened_at: Instant,
    },
    HalfOpen {
        probe_in_flight: bool,
    },
}

/// Reason a call was rejected by the circuit breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TripKind {
    ToolOpen,
    GlobalOpen,
    IdenticalCallLoop,
}

/// Structured rejection details returned when [`CircuitBreaker::before_call`] denies admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CircuitBreakerTripped {
    pub kind: TripKind,
    pub tool: String,
    pub reason: String,
    pub retry_after_ms: u64,
}

impl CircuitBreakerTripped {
    pub fn to_error_json(&self) -> String {
        serde_json::json!({
            "error": format!("Circuit breaker tripped: {}", self.reason),
            "circuit_breaker": {
                "tripped": true,
                "kind": self.kind,
                "tool": self.tool,
                "reason": self.reason,
                "retry_after_ms": self.retry_after_ms,
            }
        })
        .to_string()
    }
}

fn trip(kind: TripKind, tool: &str, reason: String, retry_after_ms: u64) -> CircuitBreakerTripped {
    CircuitBreakerTripped {
        kind,
        tool: tool.to_string(),
        reason,
        retry_after_ms,
    }
}

#[derive(Debug, Clone, Default)]
struct Slot {
    state: BreakerState,
    consecutive_failures: u32,
}

impl Slot {
    fn check_admission(&self, now: Instant, recovery: Duration) -> Result<bool, u64> {
        match self.state {
            BreakerState::Closed => Ok(false),
            BreakerState::Open { opened_at } => {
                let elapsed = now.saturating_duration_since(opened_at);
                if elapsed >= recovery {
                    Ok(true)
                } else {
                    Err(recovery.saturating_sub(elapsed).as_millis() as u64)
                }
            }
            BreakerState::HalfOpen { probe_in_flight } => {
                if probe_in_flight {
                    Err(recovery.as_millis() as u64)
                } else {
                    Ok(true)
                }
            }
        }
    }

    fn reserve_probe(&mut self) {
        self.state = BreakerState::HalfOpen {
            probe_in_flight: true,
        };
    }

    fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.state = BreakerState::Closed;
    }

    fn record_failure(&mut self, threshold: u32, now: Instant, was_probe: bool) {
        if was_probe || threshold > 0 {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            if was_probe || self.consecutive_failures >= threshold {
                self.state = BreakerState::Open { opened_at: now };
            }
        }
    }

    fn release_probe_non_operational(&mut self, was_probe: bool) {
        if was_probe {
            self.state = BreakerState::HalfOpen {
                probe_in_flight: false,
            };
        }
    }
}

type IdenticalKey = (String, [u8; 32]);

struct CircuitBreakerInner {
    config: CircuitBreakerConfig,
    global: Slot,
    tools: HashMap<String, Slot>,
    identical_calls: HashMap<IdenticalKey, VecDeque<Instant>>,
}

impl CircuitBreakerInner {
    fn tool_slot(&mut self, name: &str) -> &mut Slot {
        self.tools.entry(name.to_string()).or_default()
    }
}

fn lock_inner(mu: &Mutex<CircuitBreakerInner>) -> MutexGuard<'_, CircuitBreakerInner> {
    mu.lock().unwrap_or_else(|e| e.into_inner())
}

/// Thread-safe, clonable `BeforeToolCall` circuit breaker handle.
#[derive(Clone)]
pub struct CircuitBreaker {
    inner: Arc<Mutex<CircuitBreakerInner>>,
}

impl Default for CircuitBreaker {
    fn default() -> Self {
        Self::new(CircuitBreakerConfig::default())
    }
}

impl CircuitBreaker {
    pub fn new(config: CircuitBreakerConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new(CircuitBreakerInner {
                config: config.validated(),
                global: Slot::default(),
                tools: HashMap::new(),
                identical_calls: HashMap::new(),
            })),
        }
    }

    pub fn from_env() -> Self {
        Self::new(CircuitBreakerConfig::from_env())
    }

    pub fn global_state(&self) -> BreakerState {
        lock_inner(&self.inner).global.state
    }

    pub fn tool_state(&self, tool_name: &str) -> BreakerState {
        lock_inner(&self.inner)
            .tools
            .get(tool_name)
            .map_or(BreakerState::Closed, |s| s.state)
    }

    pub fn reset(&self) {
        let mut inner = lock_inner(&self.inner);
        inner.global = Slot::default();
        inner.tools.clear();
        inner.identical_calls.clear();
    }

    pub fn reset_tool(&self, tool_name: &str) {
        let mut inner = lock_inner(&self.inner);
        inner.tools.remove(tool_name);
        inner.identical_calls.retain(|(n, _), _| n != tool_name);
    }

    pub fn before_call(
        &self,
        tool_name: &str,
        params: &Value,
    ) -> Result<AdmissionGuard, CircuitBreakerTripped> {
        self.before_call_at(tool_name, params, Instant::now())
    }

    pub fn before_call_at(
        &self,
        tool_name: &str,
        params: &Value,
        now: Instant,
    ) -> Result<AdmissionGuard, CircuitBreakerTripped> {
        let mut inner = lock_inner(&self.inner);
        let recovery = inner.config.recovery_timeout;

        let global_probe = inner.global.check_admission(now, recovery).map_err(|ms| {
            let n = inner.global.consecutive_failures;
            trip(
                TripKind::GlobalOpen,
                tool_name,
                format!("global circuit breaker open after {n} operational failures"),
                ms,
            )
        })?;

        let tool_probe = {
            let slot = inner.tools.get(tool_name);
            slot.map_or(Ok(false), |s| s.check_admission(now, recovery)).map_err(|ms| {
                let n = slot.map_or(0, |s| s.consecutive_failures);
                trip(TripKind::ToolOpen, tool_name, format!("tool '{tool_name}' circuit breaker open after {n} operational failures"), ms)
            })?
        };

        let (max_id, window, max_bytes, max_keys) = (
            inner.config.max_identical_calls,
            inner.config.identical_call_window,
            inner.config.max_param_bytes,
            inner.config.max_tracked_keys,
        );
        let identical_key = if max_id > 0 {
            let key = (
                tool_name.to_string(),
                canonical_params_hash(params, max_bytes),
            );
            prune_identical_calls(&mut inner.identical_calls, &key, now, window, max_keys);
            if let Some(entries) = inner.identical_calls.get(&key) {
                if entries.len() >= max_id as usize {
                    let ms = entries.front().map_or(0, |o| {
                        window
                            .saturating_sub(now.saturating_duration_since(*o))
                            .as_millis() as u64
                    });
                    let secs = window.as_secs();
                    return Err(trip(
                        TripKind::IdenticalCallLoop,
                        tool_name,
                        format!(
                            "identical call loop for '{tool_name}' ({max_id} calls in {secs}s)"
                        ),
                        ms,
                    ));
                }
            }
            Some(key)
        } else {
            None
        };

        if global_probe {
            inner.global.reserve_probe();
        }
        if tool_probe {
            inner.tool_slot(tool_name).reserve_probe();
        }
        if let Some(key) = identical_key {
            inner.identical_calls.entry(key).or_default().push_back(now);
        }

        Ok(AdmissionGuard {
            inner: Arc::clone(&self.inner),
            tool_name: tool_name.to_string(),
            global_probe,
            tool_probe,
            completed: false,
        })
    }
}

/// RAII guard for an admitted tool call. Records an operational failure on drop if not completed.
pub struct AdmissionGuard {
    inner: Arc<Mutex<CircuitBreakerInner>>,
    tool_name: String,
    global_probe: bool,
    tool_probe: bool,
    completed: bool,
}

impl AdmissionGuard {
    pub fn complete_success(mut self) {
        self.completed = true;
        let mut inner = lock_inner(&self.inner);
        inner.global.record_success();
        inner.tool_slot(&self.tool_name).record_success();
    }

    pub fn complete_failure(self) {
        self.complete_failure_at(Instant::now());
    }

    pub fn complete_failure_at(mut self, now: Instant) {
        self.completed = true;
        self.record_failure_locked(now);
    }

    pub fn complete_non_operational(mut self) {
        self.completed = true;
        let mut inner = lock_inner(&self.inner);
        inner
            .global
            .release_probe_non_operational(self.global_probe);
        if let Some(slot) = inner.tools.get_mut(&self.tool_name) {
            slot.release_probe_non_operational(self.tool_probe);
        }
    }

    fn record_failure_locked(&self, now: Instant) {
        let mut inner = lock_inner(&self.inner);
        let (gt, tt) = (
            inner.config.max_consecutive_global_failures,
            inner.config.max_consecutive_tool_failures,
        );
        inner.global.record_failure(gt, now, self.global_probe);
        inner
            .tool_slot(&self.tool_name)
            .record_failure(tt, now, self.tool_probe);
    }
}

impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.record_failure_locked(Instant::now());
        }
    }
}

fn prune_identical_calls(
    map: &mut HashMap<IdenticalKey, VecDeque<Instant>>,
    incoming_key: &IdenticalKey,
    now: Instant,
    window: Duration,
    max_keys: usize,
) {
    map.retain(|_, q| {
        while q
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= window)
        {
            q.pop_front();
        }
        !q.is_empty()
    });
    if map.contains_key(incoming_key) {
        return;
    }
    while map.len() >= max_keys {
        let key = map
            .iter()
            .min_by_key(|(_, q)| q.back().copied())
            .map(|(k, _)| k.clone())
            .expect("map is non-empty when len >= max_keys >= 1");
        map.remove(&key);
    }
}

fn canonical_params_hash(value: &Value, max_bytes: usize) -> [u8; 32] {
    let mut hasher = Sha256::new();
    let mut rem = max_bytes;
    hash_canonical_value(value, &mut hasher, &mut rem);
    hasher.finalize().into()
}

fn feed_bounded(hasher: &mut Sha256, bytes: &[u8], rem: &mut usize) {
    if *rem == 0 {
        return;
    }
    let take = bytes.len().min(*rem);
    hasher.update(&bytes[..take]);
    *rem -= take;
    if take < bytes.len() {
        hasher.update(b"<truncated>");
        hasher.update((bytes.len() as u64).to_le_bytes());
    }
}

fn hash_canonical_value(value: &Value, hasher: &mut Sha256, rem: &mut usize) {
    if *rem == 0 {
        return;
    }
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            feed_bounded(hasher, value.to_string().as_bytes(), rem);
        }
        Value::Array(arr) => {
            feed_bounded(hasher, b"[", rem);
            for item in arr {
                hash_canonical_value(item, hasher, rem);
                feed_bounded(hasher, b",", rem);
            }
            feed_bounded(hasher, b"]", rem);
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            feed_bounded(hasher, b"{", rem);
            for (k, v) in sorted {
                feed_bounded(hasher, k.as_bytes(), rem);
                feed_bounded(hasher, b":", rem);
                hash_canonical_value(v, hasher, rem);
                feed_bounded(hasher, b",", rem);
            }
            feed_bounded(hasher, b"}", rem);
        }
    }
}
