// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Waits for a model host that cannot be reached at all.
//!
//! No request reaches a server during a wait, so it spends no retry and no money.

use std::time::Duration;

use tokio::time::Instant;

use super::{jittered_backoff, AgentLoop, CONNECTION_STATUS};

/// The waits of 1 model request for its host.
#[derive(Default)]
pub(super) struct HostWait {
    since: Option<Instant>,
    tries: u32,
}

impl AgentLoop {
    /// Pauses before the next try and returns `true`, or returns `false` once the time limit is
    /// used up. An interrupt ends the pause at once, and the caller checks for it.
    pub(super) async fn wait_for_host(&self, wait: &mut HostWait) -> bool {
        let retry = &self.config.retry;
        let limit = Duration::from_millis(retry.max_unreachable_wait_ms);
        let waited = wait.since.get_or_insert_with(Instant::now).elapsed();
        let left = limit.saturating_sub(waited);
        if left.is_zero() {
            return false;
        }
        if wait.tries == 0 {
            // Once only: a chat platform may send each notice as a message.
            self.emit_status(
                CONNECTION_STATUS,
                &format!(
                    "Cannot reach the model host. Waiting up to {} seconds for it to come back.",
                    limit.as_secs()
                ),
            );
        }
        let delay = jittered_backoff(wait.tries, retry.base_delay_ms, retry.max_delay_ms).min(left);
        wait.tries += 1;
        tracing::warn!(
            tries = wait.tries,
            waited_secs = waited.as_secs(),
            limit_secs = limit.as_secs(),
            "model host unreachable; next try in {}ms",
            delay.as_millis()
        );
        tokio::select! {
            biased;
            () = self.interrupt.interrupted() => {}
            () = tokio::time::sleep(delay) => {}
        }
        true
    }

    /// Tells the user that the host answered, if they were told of a wait for it.
    pub(super) fn note_host_is_back(&self, wait: &HostWait) {
        if wait.tries > 0 {
            self.emit_status(CONNECTION_STATUS, "Reached the model host again.");
        }
    }
}

#[cfg(test)]
#[path = "tests/host_wait.rs"]
mod tests;
