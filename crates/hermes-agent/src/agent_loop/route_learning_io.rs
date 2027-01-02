// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use super::{now_unix_ms, RouteLearningState, RouteLearningStats};

/// Tracks active runs on an `AgentLoop` so per-turn route-learning updates do
/// not perform synchronous atomic disk writes on every LLM turn.
#[derive(Default)]
pub(super) struct RouteLearningIoState {
    active_runs: AtomicUsize,
    dirty: AtomicBool,
}

pub(super) struct RouteLearningRunGuard {
    state: Arc<RouteLearningIoState>,
}

impl Drop for RouteLearningRunGuard {
    fn drop(&mut self) {
        self.state.active_runs.fetch_sub(1, Ordering::AcqRel);
    }
}

impl RouteLearningIoState {
    pub(super) fn begin_run(self: &Arc<Self>) -> RouteLearningRunGuard {
        self.active_runs.fetch_add(1, Ordering::AcqRel);
        RouteLearningRunGuard {
            state: Arc::clone(self),
        }
    }

    /// Returns `true` when disk persistence should be skipped or deferred for
    /// the current active run. When `smart_routing_enabled` is true, marks the
    /// state dirty so end-of-run flushes once via `spawn_blocking`.
    pub(super) fn defer_if_in_run(&self, smart_routing_enabled: bool) -> bool {
        if self.active_runs.load(Ordering::Acquire) == 0 {
            return false;
        }
        if smart_routing_enabled {
            self.dirty.store(true, Ordering::Release);
        }
        true
    }

    pub(super) fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }
}

pub(super) fn persist_route_learning_state(
    path: &Path,
    entries: &HashMap<String, RouteLearningStats>,
) {
    let parent = path.parent().expect("route learning path has parent");
    if let Err(err) = std::fs::create_dir_all(parent) {
        let parent_display = parent.display();
        tracing::warn!(
            path = %parent_display,
            error = %err,
            "failed to create route-learning state directory"
        );
        return;
    }
    let body = RouteLearningState {
        schema_version: 1,
        saved_at_unix_ms: now_unix_ms(),
        entries: entries.clone(),
    };
    let serialized =
        serde_json::to_vec_pretty(&body).expect("RouteLearningState serialization is infallible");
    if let Err(err) = hermes_config::atomic_write_bytes(path, &serialized) {
        let path_display = path.display();
        tracing::warn!(
            path = %path_display,
            error = %err,
            "failed to write route-learning state"
        );
    }
}
