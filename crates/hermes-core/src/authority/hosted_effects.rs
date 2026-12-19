//! Task-local execution lease for hosted external side effects.
//!
//! Binds a monotonic deadline, draining flag, in-flight call counter, and drain
//! barrier to a Tokio task scope. Dropping or disconnecting an in-flight hosted
//! effect guard without explicit confirmation records an unconfirmed taint on
//! the lease so callers never blindly replay an uncertain external side effect.

use std::future::Future;
use std::mem;
use std::sync::atomic::AtomicBool;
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
    draining: AtomicBool,
    tainted: AtomicBool,
    in_flight: AtomicUsize,
    drain_notify: Notify,
    unconfirmed: Mutex<Vec<UnconfirmedEffect>>,
}

impl LeaseState {
    fn release_in_flight(&self) {
        if self.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.drain_notify.notify_waiters();
        }
    }

    fn record_unconfirmed(&self, effect_id: String, reason: String) {
        let _ = self.unconfirmed.lock().map(|mut records| {
            if records.len() < MAX_UNCONFIRMED_RECORDS {
                records.push(UnconfirmedEffect { effect_id, reason });
            }
            records.len()
        });
        self.tainted.store(true, Ordering::Release);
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
        Self::with_deadline(Instant::now() + ttl)
    }

    /// Creates a new lease with an explicit monotonic `deadline`.
    #[must_use]
    pub fn with_deadline(deadline: Instant) -> Self {
        Self {
            inner: Arc::new(LeaseState {
                deadline,
                draining: AtomicBool::new(false),
                tainted: AtomicBool::new(false),
                in_flight: AtomicUsize::new(0),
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
        self.inner.draining.load(Ordering::Acquire)
    }

    /// Returns the number of currently active in-flight hosted effect guards.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.inner.in_flight.load(Ordering::Acquire)
    }

    /// Returns `true` if any hosted effect on this lease ended without confirmation.
    #[must_use]
    pub fn is_tainted(&self) -> bool {
        self.inner.tainted.load(Ordering::Acquire)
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
        let first = self
            .inner
            .unconfirmed
            .lock()
            .ok()
            .and_then(|records| records.first().cloned())
            .unwrap_or_else(|| UnconfirmedEffect {
                effect_id: UNKNOWN_EFFECT_ID.to_owned(),
                reason: DEFAULT_UNCONFIRMED_REASON.to_owned(),
            });
        Err(HostedEffectError::Unconfirmed {
            effect_id: first.effect_id,
            reason: first.reason,
        })
    }

    /// Transitions the lease to draining so no further hosted effects are admitted.
    pub fn begin_drain(&self) {
        self.inner.draining.store(true, Ordering::SeqCst);
    }

    /// Marks the lease as draining and waits until all active in-flight guards settle.
    pub async fn drain(&self) {
        self.begin_drain();
        loop {
            let notified = self.inner.drain_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.inner.in_flight.load(Ordering::SeqCst) == 0 {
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
        let effect_id = normalize_or_default(&effect_id.into(), UNNAMED_EFFECT_ID);
        let reason = normalize_or_default(&reason.into(), DEFAULT_UNCONFIRMED_REASON);
        self.inner
            .record_unconfirmed(effect_id.clone(), reason.clone());
        HostedEffectError::Unconfirmed { effect_id, reason }
    }

    /// Acquires an RAII guard for a single hosted side effect.
    ///
    /// Refuses new side effects when the lease is draining (`Draining`), when its
    /// monotonic deadline has passed (`DeadlineExceeded`), or when `effect_id` is empty.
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
        self.inner.in_flight.fetch_add(1, Ordering::SeqCst);
        if self.inner.draining.load(Ordering::SeqCst) {
            self.inner.release_in_flight();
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
        self.settled = true;
        let effect_id = mem::take(&mut self.effect_id);
        let reason = normalize_or_default(&reason.into(), DEFAULT_UNCONFIRMED_REASON);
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
