//! Task-local execution lease for hosted external side effects.
//!
//! Binds a monotonic deadline, draining flag, in-flight call counter, and drain
//! barrier to a Tokio task scope. Dropping or disconnecting an in-flight hosted
//! effect guard without explicit confirmation records an unconfirmed taint on
//! the lease so callers never blindly replay an uncertain external side effect.

use std::future::Future;
use std::mem;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;

use thiserror::Error;
use tokio::sync::Notify;
use tokio::time::Duration;
use tokio::time::Instant;

/// Maximum number of detailed unconfirmed effect records retained per lease.
pub const MAX_UNCONFIRMED_RECORDS: usize = 256;

const MAX_LEASE_TTL: Duration = Duration::from_secs(86_400 * 365 * 10);
const DRAINING_BIT: usize = 1 << (usize::BITS - 1);
const TAINTED_BIT: usize = 1 << (usize::BITS - 2);
const COUNT_MASK: usize = TAINTED_BIT - 1;

const DEFAULT_UNCONFIRMED_DROP_REASON: &str = "hosted effect guard dropped before confirmation";
const DEFAULT_UNCONFIRMED_REASON: &str = "hosted effect ended without confirmation";
const UNKNOWN_EFFECT_ID: &str = "<unknown>";
const UNNAMED_EFFECT_ID: &str = "<unnamed>";

tokio::task_local! {
    static ACTIVE_LEASE: HostedEffectLease;
}

/// Record of an in-flight hosted side effect whose outcome was not confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnconfirmedEffect {
    /// Identifier of the hosted effect (MCP tool call, webhook, or subagent effect).
    pub effect_id: String,
    /// Diagnostic reason explaining why confirmation did not occur.
    pub reason: String,
}

/// Settled outcome recorded for a guarded hosted side effect.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedEffectOutcome {
    /// The remote host acknowledged completion of the side effect.
    Confirmed { effect_id: String },
    /// The call failed locally before any remote side effect was dispatched.
    AbortedBeforeDispatch { effect_id: String },
    /// The call ended or disconnected after dispatch without remote confirmation.
    Unconfirmed { effect_id: String, reason: String },
}

impl HostedEffectOutcome {
    /// Returns the identifier of the settled effect.
    #[must_use]
    pub fn effect_id(&self) -> &str {
        match self {
            Self::Confirmed { effect_id }
            | Self::AbortedBeforeDispatch { effect_id }
            | Self::Unconfirmed { effect_id, .. } => effect_id,
        }
    }

    /// Returns `true` when the outcome is unconfirmed and unsafe to replay blindly.
    #[must_use]
    pub const fn is_unconfirmed(&self) -> bool {
        matches!(self, Self::Unconfirmed { .. })
    }

    /// Converts an unconfirmed outcome into [`HostedEffectError::Unconfirmed`].
    pub fn into_result(self) -> Result<Self, HostedEffectError> {
        match self {
            Self::Unconfirmed { effect_id, reason } => {
                Err(HostedEffectError::Unconfirmed { effect_id, reason })
            }
            settled => Ok(settled),
        }
    }
}

/// Errors returned when acquiring or validating a hosted effect execution lease.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HostedEffectError {
    /// An in-flight hosted effect ended without confirmation and must not be blindly replayed.
    #[error("hosted effect '{effect_id}' unconfirmed: {reason}")]
    Unconfirmed { effect_id: String, reason: String },
    /// The lease is draining and refuses new side effects.
    #[error("hosted effect lease is draining; refusing new side effects")]
    Draining,
    /// The lease's monotonic deadline has expired.
    #[error("hosted effect lease deadline exceeded")]
    DeadlineExceeded,
    /// No task-local hosted effect lease is bound to the current Tokio task.
    #[error("no hosted effect lease active in current task")]
    NoActiveLease,
    /// The caller supplied an empty or whitespace-only effect identifier.
    #[error("hosted effect id must not be empty")]
    InvalidEffectId,
}

#[derive(Debug)]
struct LeaseState {
    deadline: Instant,
    /// Top bits store `DRAINING_BIT` and `TAINTED_BIT`; lower bits hold active in-flight count.
    flight_state: AtomicUsize,
    drain_notify: Notify,
    unconfirmed: Mutex<Vec<UnconfirmedEffect>>,
}

impl LeaseState {
    fn try_acquire_in_flight(&self) -> Result<(), usize> {
        self.flight_state
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                if (state & !COUNT_MASK) != 0 || state == COUNT_MASK {
                    None
                } else {
                    Some(state + 1)
                }
            })
            .map(|_| ())
    }

    fn release_in_flight(&self) {
        let prev = self.flight_state.fetch_sub(1, Ordering::SeqCst);
        if (prev & COUNT_MASK) == 1 {
            self.drain_notify.notify_waiters();
        }
    }

    fn record_unconfirmed(&self, effect_id: String, reason: String) {
        let guard = self.unconfirmed.lock().map(|mut records| {
            if records.len() < MAX_UNCONFIRMED_RECORDS {
                records.push(UnconfirmedEffect { effect_id, reason });
            }
            records
        });
        self.flight_state.fetch_or(TAINTED_BIT, Ordering::SeqCst);
        drop(guard);
    }

    fn first_unconfirmed_error(&self) -> HostedEffectError {
        let first = self
            .unconfirmed
            .lock()
            .ok()
            .and_then(|records| records.first().cloned())
            .unwrap_or_else(|| UnconfirmedEffect {
                effect_id: UNKNOWN_EFFECT_ID.to_owned(),
                reason: DEFAULT_UNCONFIRMED_REASON.to_owned(),
            });
        HostedEffectError::Unconfirmed {
            effect_id: first.effect_id,
            reason: first.reason,
        }
    }
}

struct TaintOnUnwind<'a> {
    flight_state: &'a AtomicUsize,
    armed: bool,
}

impl Drop for TaintOnUnwind<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.flight_state.fetch_or(TAINTED_BIT, Ordering::SeqCst);
        }
    }
}

fn normalize_or_default(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Cloneable handle to a task-local hosted side-effect execution lease.
#[derive(Debug, Clone)]
pub struct HostedEffectLease {
    inner: Arc<LeaseState>,
}

impl HostedEffectLease {
    /// Creates a new lease expiring after `ttl` on Tokio's monotonic clock.
    #[must_use]
    pub fn new(ttl: Duration) -> Self {
        let now = Instant::now();
        let bounded = ttl.min(MAX_LEASE_TTL);
        Self::with_deadline(now.checked_add(bounded).unwrap_or(now))
    }

    /// Creates a new lease with an explicit monotonic `deadline`.
    #[must_use]
    pub fn with_deadline(deadline: Instant) -> Self {
        Self {
            inner: Arc::new(LeaseState {
                deadline,
                flight_state: AtomicUsize::new(0),
                drain_notify: Notify::new(),
                unconfirmed: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Runs `fut` with `self` bound to the current Tokio task-local lease slot.
    pub async fn scope<F>(&self, fut: F) -> F::Output
    where
        F: Future,
    {
        ACTIVE_LEASE.scope(self.clone(), fut).await
    }

    /// Returns a clone of the active task-local lease, if one is bound.
    #[must_use]
    pub fn current() -> Option<Self> {
        ACTIVE_LEASE.try_with(Clone::clone).ok()
    }

    /// Acquires a call guard from the active task-local lease.
    pub fn begin_current_effect(
        effect_id: impl Into<String>,
    ) -> Result<HostedEffectGuard, HostedEffectError> {
        let lease = Self::current().ok_or(HostedEffectError::NoActiveLease)?;
        lease.begin_effect(effect_id)
    }

    /// Returns the lease's monotonic expiration instant.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        self.inner.deadline
    }

    /// Returns the remaining duration before deadline expiration (saturating at zero).
    #[must_use]
    pub fn remaining(&self) -> Duration {
        self.inner
            .deadline
            .saturating_duration_since(Instant::now())
    }

    /// Returns `true` once the lease's monotonic deadline has elapsed.
    #[must_use]
    pub fn is_expired(&self) -> bool {
        Instant::now() >= self.inner.deadline
    }

    /// Returns `true` once draining has begun.
    #[must_use]
    pub fn is_draining(&self) -> bool {
        (self.inner.flight_state.load(Ordering::Acquire) & DRAINING_BIT) != 0
    }

    /// Returns the number of currently active in-flight hosted effect guards.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.inner.flight_state.load(Ordering::Acquire) & COUNT_MASK
    }

    /// Returns `true` if any hosted effect on this lease ended without confirmation.
    #[must_use]
    pub fn is_tainted(&self) -> bool {
        (self.inner.flight_state.load(Ordering::Acquire) & TAINTED_BIT) != 0
    }

    /// Returns a snapshot of all unconfirmed hosted effects recorded on this lease.
    #[must_use]
    pub fn unconfirmed_effects(&self) -> Vec<UnconfirmedEffect> {
        self.inner
            .unconfirmed
            .lock()
            .map(|records| records.clone())
            .unwrap_or_default()
    }

    /// Fails closed with [`HostedEffectError::Unconfirmed`] if the lease is tainted.
    pub fn ensure_untainted(&self) -> Result<(), HostedEffectError> {
        if !self.is_tainted() {
            return Ok(());
        }
        Err(self.inner.first_unconfirmed_error())
    }

    /// Transitions the lease to draining so no further hosted effects are admitted.
    pub fn begin_drain(&self) {
        self.inner
            .flight_state
            .fetch_or(DRAINING_BIT, Ordering::SeqCst);
    }

    /// Marks the lease as draining and waits until all active in-flight guards settle.
    pub async fn drain(&self) {
        self.begin_drain();
        loop {
            let notified = self.inner.drain_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if (self.inner.flight_state.load(Ordering::SeqCst) & COUNT_MASK) == 0 {
                return;
            }
            notified.await;
        }
    }

    /// Records an unconfirmed hosted effect directly on the lease and returns the
    /// corresponding [`HostedEffectError::Unconfirmed`].
    pub fn mark_unconfirmed(
        &self,
        effect_id: impl Into<String>,
        reason: impl Into<String>,
    ) -> HostedEffectError {
        // Set taint on unwind if caller-provided conversions panic before recording details.
        let mut unwind_guard = TaintOnUnwind {
            flight_state: &self.inner.flight_state,
            armed: true,
        };
        let effect_id = normalize_or_default(&effect_id.into(), UNNAMED_EFFECT_ID);
        let reason = normalize_or_default(&reason.into(), DEFAULT_UNCONFIRMED_REASON);
        self.inner
            .record_unconfirmed(effect_id.clone(), reason.clone());
        unwind_guard.armed = false;
        HostedEffectError::Unconfirmed { effect_id, reason }
    }

    /// Acquires an RAII guard for a single hosted side effect.
    ///
    /// Refuses new side effects when `effect_id` is empty, a previous outcome is
    /// unconfirmed (`Unconfirmed`), the lease is draining (`Draining`), or its
    /// deadline has passed (`DeadlineExceeded`).
    pub fn begin_effect(
        &self,
        effect_id: impl Into<String>,
    ) -> Result<HostedEffectGuard, HostedEffectError> {
        let raw_id = effect_id.into();
        let trimmed = raw_id.trim();
        if trimmed.is_empty() {
            return Err(HostedEffectError::InvalidEffectId);
        }
        let effect_id = trimmed.to_owned();
        if let Err(state) = self.inner.try_acquire_in_flight() {
            if (state & TAINTED_BIT) != 0 {
                return Err(self.inner.first_unconfirmed_error());
            }
            return Err(HostedEffectError::Draining);
        }
        if self.is_expired() {
            self.inner.release_in_flight();
            return Err(HostedEffectError::DeadlineExceeded);
        }
        Ok(HostedEffectGuard {
            inner: Arc::clone(&self.inner),
            effect_id,
            settled: false,
        })
    }
}

/// RAII guard for one in-flight hosted side effect.
///
/// Dropping this guard without calling [`HostedEffectGuard::confirm`],
/// [`HostedEffectGuard::abort_before_dispatch`], or
/// [`HostedEffectGuard::mark_unconfirmed`] taints the owning [`HostedEffectLease`]
/// with an unconfirmed record and releases the in-flight slot for drain waiters.
#[must_use]
#[derive(Debug)]
pub struct HostedEffectGuard {
    inner: Arc<LeaseState>,
    effect_id: String,
    settled: bool,
}

impl HostedEffectGuard {
    /// Returns the identifier of the guarded hosted effect.
    #[must_use]
    pub fn effect_id(&self) -> &str {
        &self.effect_id
    }

    /// Confirms that the hosted effect completed cleanly without tainting the lease.
    pub fn confirm(mut self) -> HostedEffectOutcome {
        self.settled = true;
        let effect_id = mem::take(&mut self.effect_id);
        self.inner.release_in_flight();
        HostedEffectOutcome::Confirmed { effect_id }
    }

    /// Settles the guard cleanly when execution aborted before dispatching any remote effect.
    pub fn abort_before_dispatch(mut self) -> HostedEffectOutcome {
        self.settled = true;
        let effect_id = mem::take(&mut self.effect_id);
        self.inner.release_in_flight();
        HostedEffectOutcome::AbortedBeforeDispatch { effect_id }
    }

    /// Explicitly marks the guarded effect as unconfirmed, tainting the owning lease.
    pub fn mark_unconfirmed(mut self, reason: impl Into<String>) -> HostedEffectOutcome {
        let reason = normalize_or_default(&reason.into(), DEFAULT_UNCONFIRMED_REASON);
        self.settled = true;
        let effect_id = mem::take(&mut self.effect_id);
        self.inner
            .record_unconfirmed(effect_id.clone(), reason.clone());
        self.inner.release_in_flight();
        HostedEffectOutcome::Unconfirmed { effect_id, reason }
    }
}

impl Drop for HostedEffectGuard {
    fn drop(&mut self) {
        if !self.settled {
            self.settled = true;
            self.inner.record_unconfirmed(
                mem::take(&mut self.effect_id),
                DEFAULT_UNCONFIRMED_DROP_REASON.to_owned(),
            );
            self.inner.release_in_flight();
        }
    }
}

#[cfg(test)]
#[path = "hosted_effects_tests.rs"]
mod tests;
