//! Per-source token cache state and single-flight refresh coalescing for Vertex AI.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::credentials::{AccessToken, GoogleCredentials, MintError};
use super::VertexAccess;

const REFRESH_MARGIN: Duration = Duration::from_secs(300);

pub(super) fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone)]
pub(super) struct VersionedToken {
    pub(super) value: String,
    expires_at: Option<Instant>,
    pub(super) generation: u64,
}

impl VersionedToken {
    pub(super) fn is_reusable(&self) -> bool {
        self.expires_at
            .is_some_and(|at| at.saturating_duration_since(Instant::now()) >= REFRESH_MARGIN)
    }
}

pub(super) struct CachedSourceState {
    pub(super) credentials: Option<GoogleCredentials>,
    pub(super) project_id: Option<String>,
    pub(super) token: Option<VersionedToken>,
    pub(super) generation: u64,
}

pub(super) struct InFlightRefresh {
    done: tokio::sync::Notify,
    outcome: Mutex<Option<Result<VertexAccess, String>>>,
}

pub(super) struct InFlightLeaderGuard<'a> {
    slot: &'a SourceSlot,
    flight: Arc<InFlightRefresh>,
    finished: bool,
}

impl<'a> InFlightLeaderGuard<'a> {
    pub(super) fn new(slot: &'a SourceSlot, flight: Arc<InFlightRefresh>) -> Self {
        Self {
            slot,
            flight,
            finished: false,
        }
    }

    pub(super) fn finish(
        mut self,
        result: Result<VertexAccess, String>,
    ) -> Result<VertexAccess, String> {
        self.finished = true;
        *lock_unpoisoned(&self.flight.outcome) = Some(result.clone());
        self.detach_and_wake();
        result
    }

    fn detach_and_wake(&self) {
        let mut active = lock_unpoisoned(&self.slot.in_flight);
        let _ = active.take_if(|cur| Arc::ptr_eq(cur, &self.flight));
        drop(active);
        self.flight.done.notify_waiters();
    }
}

impl Drop for InFlightLeaderGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.detach_and_wake();
        }
    }
}

pub(super) enum RefreshRole {
    Cached(VertexAccess),
    Leader(Arc<InFlightRefresh>),
    Waiter(Arc<InFlightRefresh>),
}

pub(super) async fn await_in_flight(
    flight: &InFlightRefresh,
) -> Option<Result<VertexAccess, String>> {
    let notified = flight.done.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if lock_unpoisoned(&flight.outcome).is_none() {
        notified.await;
    }
    lock_unpoisoned(&flight.outcome).clone()
}

#[derive(Default)]
pub(super) struct SourceSlot {
    pub(super) state: Mutex<Option<CachedSourceState>>,
    pub(super) in_flight: Mutex<Option<Arc<InFlightRefresh>>>,
}

impl SourceSlot {
    pub(super) fn new_in_flight() -> Arc<InFlightRefresh> {
        Arc::new(InFlightRefresh {
            done: tokio::sync::Notify::new(),
            outcome: Mutex::new(None),
        })
    }

    pub(super) fn commit_token(
        &self,
        credentials: GoogleCredentials,
        project_id: Option<String>,
        token: AccessToken,
    ) -> u64 {
        let mut guard = lock_unpoisoned(&self.state);
        let next_gen = guard
            .as_ref()
            .map_or(1, |entry| entry.generation.saturating_add(1));
        *guard = Some(CachedSourceState {
            credentials: Some(credentials),
            project_id,
            token: Some(VersionedToken {
                value: token.value,
                expires_at: token.expires_at,
                generation: next_gen,
            }),
            generation: next_gen,
        });
        next_gen
    }

    pub(super) fn record_mint_failure(&self, err: &MintError) {
        if let Some(entry) = lock_unpoisoned(&self.state).as_mut() {
            entry.token = None;
            if err.permanent_rejection {
                entry.credentials = None;
                entry.project_id = None;
            }
        }
    }
}
