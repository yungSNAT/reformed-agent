//! BeforeToolCall circuit breaker with independent per-tool and global state machines,
//! generation-safe probe ownership, bounded time-windowed identical-call loop detection,
//! and RAII admission guards.

mod hash;
mod types;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value;

use self::hash::canonical_params_hash;
use self::types::{trip, MAX_TRACKED_KEYS_CAP};
pub use self::types::{BreakerState, CircuitBreakerConfig, CircuitBreakerTripped, TripKind};

#[derive(Debug, Clone, Default)]
struct Slot {
    state: BreakerState,
    consecutive_failures: u32,
    generation: u64,
    active_probe_token: Option<u64>,
    probe_started_at: Option<Instant>,
    last_active: Option<Instant>,
}

impl Slot {
    fn check_admission(
        &self,
        now: Instant,
        recovery: Duration,
        probe_timeout: Duration,
    ) -> Result<bool, u64> {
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
                if !probe_in_flight
                    || self
                        .probe_started_at
                        .is_some_and(|s| now.saturating_duration_since(s) >= probe_timeout)
                {
                    Ok(true)
                } else {
                    Err(recovery.as_millis() as u64)
                }
            }
        }
    }

    fn reserve_probe(&mut self, token: u64, now: Instant) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.state = BreakerState::HalfOpen {
            probe_in_flight: true,
        };
        self.active_probe_token = Some(token);
        self.probe_started_at = Some(now);
        self.last_active = Some(now);
        self.generation
    }

    fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.state = BreakerState::Closed;
        self.consecutive_failures = 0;
        self.active_probe_token = None;
        self.probe_started_at = None;
    }

    fn record_success(&mut self, guard_gen: u64, probe_token: Option<u64>) {
        if self.generation != guard_gen {
            return;
        }
        if matches!(self.state, BreakerState::HalfOpen { .. })
            && (probe_token.is_none() || self.active_probe_token != probe_token)
        {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        self.consecutive_failures = 0;
        self.state = BreakerState::Closed;
        self.active_probe_token = None;
        self.probe_started_at = None;
    }

    fn record_failure(
        &mut self,
        threshold: u32,
        now: Instant,
        guard_gen: u64,
        probe_token: Option<u64>,
    ) {
        if self.generation != guard_gen {
            return;
        }
        let is_owner_probe = probe_token.is_some() && self.active_probe_token == probe_token;
        if matches!(self.state, BreakerState::HalfOpen { .. }) && !is_owner_probe {
            return;
        }
        if is_owner_probe || threshold > 0 {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            self.last_active = Some(now);
            if is_owner_probe || self.consecutive_failures >= threshold {
                self.generation = self.generation.wrapping_add(1);
                self.state = BreakerState::Open { opened_at: now };
                self.active_probe_token = None;
                self.probe_started_at = None;
            }
        }
    }

    fn release_probe_non_operational(&mut self, guard_gen: u64, probe_token: Option<u64>) {
        if self.generation == guard_gen
            && probe_token.is_some()
            && self.active_probe_token == probe_token
        {
            self.generation = self.generation.wrapping_add(1);
            self.state = BreakerState::HalfOpen {
                probe_in_flight: false,
            };
            self.active_probe_token = None;
            self.probe_started_at = None;
        }
    }
}

type IdenticalKey = (String, [u8; 32]);

struct CircuitBreakerInner {
    config: CircuitBreakerConfig,
    next_token: u64,
    global: Slot,
    tools: HashMap<String, Slot>,
    identical_calls: HashMap<IdenticalKey, VecDeque<Instant>>,
}

impl CircuitBreakerInner {
    fn alloc_token(&mut self) -> u64 {
        self.next_token = self.next_token.wrapping_add(1).max(1);
        self.next_token
    }

    fn bound_tools(&mut self, incoming: &str) {
        if self.tools.contains_key(incoming) || self.tools.len() < MAX_TRACKED_KEYS_CAP {
            return;
        }
        if let Some(evict_key) = self
            .tools
            .iter()
            .filter(|(_, s)| s.state == BreakerState::Closed && s.consecutive_failures == 0)
            .min_by_key(|(_, s)| s.last_active)
            .map(|(k, _)| k.clone())
        {
            self.tools.remove(&evict_key);
        }
    }

    fn tool_slot(&mut self, name: &str) -> &mut Slot {
        self.bound_tools(name);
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
    max_identical_calls: u32,
    max_param_bytes: usize,
}

impl Default for CircuitBreaker {
    fn default() -> Self {
        Self::new(CircuitBreakerConfig::default())
    }
}

impl CircuitBreaker {
    pub fn new(config: CircuitBreakerConfig) -> Self {
        let config = config.validated();
        let max_identical_calls = config.max_identical_calls;
        let max_param_bytes = config.max_param_bytes;
        Self {
            inner: Arc::new(Mutex::new(CircuitBreakerInner {
                config,
                next_token: 0,
                global: Slot::default(),
                tools: HashMap::new(),
                identical_calls: HashMap::new(),
            })),
            max_identical_calls,
            max_param_bytes,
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
        inner.global.reset();
        for slot in inner.tools.values_mut() {
            slot.reset();
        }
        inner.identical_calls.clear();
    }

    pub fn reset_tool(&self, tool_name: &str) {
        let mut inner = lock_inner(&self.inner);
        inner.tool_slot(tool_name).reset();
        inner.identical_calls.retain(|(n, _), _| n != tool_name);
    }

    pub fn before_call(
        &self,
        tool_name: &str,
        params: &Value,
    ) -> Result<AdmissionGuard, CircuitBreakerTripped> {
        let precomputed_hash = (self.max_identical_calls > 0)
            .then(|| canonical_params_hash(params, self.max_param_bytes));
        let mut inner = lock_inner(&self.inner);
        let now = Instant::now();
        self.admit_locked(&mut inner, tool_name, precomputed_hash, now)
    }

    pub fn before_call_at(
        &self,
        tool_name: &str,
        params: &Value,
        now: Instant,
    ) -> Result<AdmissionGuard, CircuitBreakerTripped> {
        let precomputed_hash = (self.max_identical_calls > 0)
            .then(|| canonical_params_hash(params, self.max_param_bytes));
        let mut inner = lock_inner(&self.inner);
        self.admit_locked(&mut inner, tool_name, precomputed_hash, now)
    }

    fn admit_locked(
        &self,
        inner: &mut CircuitBreakerInner,
        tool_name: &str,
        precomputed_hash: Option<[u8; 32]>,
        now: Instant,
    ) -> Result<AdmissionGuard, CircuitBreakerTripped> {
        let recovery = inner.config.recovery_timeout;
        let probe_timeout = inner.config.probe_timeout;

        let global_probe = inner
            .global
            .check_admission(now, recovery, probe_timeout)
            .map_err(|ms| {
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
            slot.map_or(Ok(false), |s| {
                s.check_admission(now, recovery, probe_timeout)
            })
            .map_err(|ms| {
                let n = slot.map_or(0, |s| s.consecutive_failures);
                trip(
                    TripKind::ToolOpen,
                    tool_name,
                    format!(
                        "tool '{tool_name}' circuit breaker open after {n} operational failures"
                    ),
                    ms,
                )
            })?
        };

        let (max_id, window, max_keys) = (
            inner.config.max_identical_calls,
            inner.config.identical_call_window,
            inner.config.max_tracked_keys,
        );
        let identical_key = if let Some(hash) = precomputed_hash {
            let key = (tool_name.to_string(), hash);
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

        let (global_gen, global_probe_token) = if global_probe {
            let tok = inner.alloc_token();
            (inner.global.reserve_probe(tok, now), Some(tok))
        } else {
            inner.global.last_active = Some(now);
            (inner.global.generation, None)
        };

        let (tool_gen, tool_probe_token) = if tool_probe {
            let tok = inner.alloc_token();
            (
                inner.tool_slot(tool_name).reserve_probe(tok, now),
                Some(tok),
            )
        } else {
            let slot = inner.tool_slot(tool_name);
            slot.last_active = Some(now);
            (slot.generation, None)
        };

        if let Some(key) = identical_key {
            inner.identical_calls.entry(key).or_default().push_back(now);
        }

        Ok(AdmissionGuard {
            inner: Arc::clone(&self.inner),
            tool_name: tool_name.to_string(),
            global_gen,
            global_probe_token,
            tool_gen,
            tool_probe_token,
            completed: false,
        })
    }
}

/// RAII guard for an admitted tool call. Records an operational failure on drop if not completed.
pub struct AdmissionGuard {
    inner: Arc<Mutex<CircuitBreakerInner>>,
    tool_name: String,
    global_gen: u64,
    global_probe_token: Option<u64>,
    tool_gen: u64,
    tool_probe_token: Option<u64>,
    completed: bool,
}

impl AdmissionGuard {
    pub fn complete_success(mut self) {
        self.completed = true;
        let mut inner = lock_inner(&self.inner);
        inner
            .global
            .record_success(self.global_gen, self.global_probe_token);
        if let Some(slot) = inner.tools.get_mut(&self.tool_name) {
            slot.record_success(self.tool_gen, self.tool_probe_token);
        }
    }

    pub fn complete_failure(self) {
        let now = Instant::now();
        self.complete_failure_at(now);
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
            .release_probe_non_operational(self.global_gen, self.global_probe_token);
        if let Some(slot) = inner.tools.get_mut(&self.tool_name) {
            slot.release_probe_non_operational(self.tool_gen, self.tool_probe_token);
        }
    }

    fn record_failure_locked(&self, now: Instant) {
        let mut inner = lock_inner(&self.inner);
        let (gt, tt) = (
            inner.config.max_consecutive_global_failures,
            inner.config.max_consecutive_tool_failures,
        );
        inner
            .global
            .record_failure(gt, now, self.global_gen, self.global_probe_token);
        if let Some(slot) = inner.tools.get_mut(&self.tool_name) {
            slot.record_failure(tt, now, self.tool_gen, self.tool_probe_token);
        }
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

#[cfg(test)]
mod slot_tests;
