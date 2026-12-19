//! In-memory event queue and approval store backing [`super::HermesMcpServe`].

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use hermes_core::sync::MutexExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const QUEUE_LIMIT: usize = 1_000;
pub(crate) const MAX_PENDING_APPROVALS: usize = 1_000;
pub(crate) const MAX_RESOLVED_APPROVALS: usize = 1_000;

/// A single event in the bridge's event queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeEvent {
    pub cursor: u64,
    #[serde(rename = "type")]
    pub event_type: String,
    pub session_key: String,
    #[serde(flatten)]
    pub data: HashMap<String, Value>,
}

/// In-memory event queue with cursor-based polling and blocking wait support.
///
/// The Rust equivalent of Python's `EventBridge`.
pub struct EventBridge {
    queue: Mutex<VecDeque<BridgeEvent>>,
    notify: tokio::sync::Notify,
}

impl EventBridge {
    pub fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            notify: tokio::sync::Notify::new(),
        }
    }

    /// Push an event into the queue. Sets `cursor` automatically.
    pub fn push(&self, event_type: &str, session_key: &str, data: HashMap<String, Value>) {
        let mut q = self.queue.lock_or_recover();
        let cursor = q.back().map_or(1, |event| event.cursor.saturating_add(1));
        let event = BridgeEvent {
            cursor,
            event_type: event_type.to_string(),
            session_key: session_key.to_string(),
            data,
        };
        q.push_back(event);
        while q.len() > QUEUE_LIMIT {
            q.pop_front();
        }
        drop(q);
        self.notify.notify_waiters();
    }

    /// Poll for events after `after_cursor`, optionally filtered by `session_key`.
    pub fn poll(
        &self,
        after_cursor: u64,
        session_key: Option<&str>,
        limit: usize,
    ) -> (Vec<BridgeEvent>, u64) {
        let q = self.queue.lock_or_recover();
        let events: Vec<BridgeEvent> = q
            .iter()
            .filter(|e| e.cursor > after_cursor)
            .filter(|e| session_key.is_none_or(|sk| e.session_key == sk))
            .take(limit)
            .cloned()
            .collect();
        let next = events.last().map_or(after_cursor, |e| e.cursor);
        (events, next)
    }

    fn find_matching_event(
        &self,
        after_cursor: u64,
        session_key: Option<&str>,
    ) -> Option<BridgeEvent> {
        let q = self.queue.lock_or_recover();
        q.iter()
            .find(|e| e.cursor > after_cursor && session_key.is_none_or(|sk| e.session_key == sk))
            .cloned()
    }

    /// Wait for an event matching the criteria, with a timeout.
    pub async fn wait(
        &self,
        after_cursor: u64,
        session_key: Option<&str>,
        timeout: Duration,
    ) -> Option<BridgeEvent> {
        let deadline = tokio::time::Instant::now().checked_add(timeout);
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if let Some(event) = self.find_matching_event(after_cursor, session_key) {
                return Some(event);
            }

            let Some(deadline) = deadline else {
                notified.await;
                continue;
            };

            if tokio::time::Instant::now() >= deadline
                || tokio::time::timeout_at(deadline, notified).await.is_err()
            {
                return self.find_matching_event(after_cursor, session_key);
            }
        }
    }

    pub fn current_cursor(&self) -> u64 {
        self.queue
            .lock_or_recover()
            .back()
            .map_or(0, |event| event.cursor)
    }
}

impl Default for EventBridge {
    fn default() -> Self {
        Self::new()
    }
}

/// A pending approval request surfaced via MCP.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApproval {
    pub id: String,
    pub session_key: String,
    pub command: String,
    pub description: String,
    pub created_at: String,
}

/// Thread-safe store for pending approvals with bounded pending and resolved history.
pub struct ApprovalStore {
    pending: Mutex<VecDeque<PendingApproval>>,
    resolved: Mutex<VecDeque<(String, String)>>,
}

impl ApprovalStore {
    pub fn new() -> Self {
        Self {
            pending: Mutex::new(VecDeque::new()),
            resolved: Mutex::new(VecDeque::new()),
        }
    }

    pub fn add_pending(&self, approval: PendingApproval) {
        let mut pending = self.pending.lock_or_recover();
        if let Some(existing) = pending.iter_mut().find(|item| item.id == approval.id) {
            *existing = approval;
            return;
        }
        while pending.len() >= MAX_PENDING_APPROVALS {
            pending.pop_front();
        }
        pending.push_back(approval);
    }

    pub fn list_pending(&self) -> Vec<PendingApproval> {
        self.pending.lock_or_recover().iter().cloned().collect()
    }

    pub fn resolve(&self, id: &str, decision: &str) -> Option<PendingApproval> {
        let removed = {
            let mut pending = self.pending.lock_or_recover();
            pending
                .iter()
                .position(|item| item.id == id)
                .and_then(|idx| pending.remove(idx))
        };
        if let Some(ref approval) = removed {
            let mut resolved = self.resolved.lock_or_recover();
            while resolved.len() >= MAX_RESOLVED_APPROVALS {
                resolved.pop_front();
            }
            resolved.push_back((approval.id.clone(), decision.to_string()));
        }
        removed
    }
}

impl Default for ApprovalStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod state_tests;
