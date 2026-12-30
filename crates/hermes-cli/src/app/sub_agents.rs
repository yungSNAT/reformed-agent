// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The sub-agents of a chat, from the records they leave in `subagents/`.

use std::path::PathBuf;
use std::time::SystemTime;

use hermes_agent::sub_agent_orchestrator::{
    SubAgentLineage, SubAgentStatus, DEFAULT_SUB_AGENT_TIMEOUT_SECS,
};
use jiff::{SignedDuration, Timestamp};

use super::App;

/// The orchestrator reads no longer record either.
const MAX_RECORD_BYTES: usize = 16 * 1024 * 1024;
/// The time limit of a sub-agent and the minute that recovery gives its record to say so.
const LONGEST_RUN: SignedDuration =
    SignedDuration::from_secs(DEFAULT_SUB_AGENT_TIMEOUT_SECS as i64 + 60);

/// Where the records of one chat are, for use away from the event loop.
pub(crate) struct SubAgentRecords {
    dir: PathBuf,
    session_id: String,
    process_started_at: Timestamp,
}

impl SubAgentRecords {
    pub(crate) fn of(app: &App) -> Self {
        // The clock can have been set back since the start, and new records follow it. One left by a
        // crash within the time it was set back then also counts, until its limit has passed.
        let start_by_clock_now = Timestamp::now() - app.process_clock.elapsed();
        Self {
            dir: app.state_root.join("subagents"),
            session_id: app.session_id.clone(),
            process_started_at: app.process_started_at.min(start_by_clock_now),
        }
    }

    /// This chat's readable records that were last written at or after `since`.
    pub(crate) fn read(&self, since: Timestamp) -> Vec<SubAgentLineage> {
        let since = SystemTime::from(since);
        let files = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
        files
            .filter(|file| {
                let written = file.metadata().and_then(|meta| meta.modified());
                written.is_ok_and(|written| written >= since)
            })
            .map(|file| file.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .filter_map(|path| {
                let body = crate::fs_bounded::read_regular_file_bounded(&path, MAX_RECORD_BYTES);
                serde_json::from_slice::<SubAgentLineage>(&body.ok()?).ok()
            })
            .filter(|record| self.holds(record))
            .collect()
    }

    /// A sub-agent's own session is `<parent session>::<sub-agent>`, so the parents of nested ones
    /// start with this chat's session too.
    fn holds(&self, record: &SubAgentLineage) -> bool {
        let parent = record.parent_session_id.as_deref();
        parent
            .and_then(|parent| parent.strip_prefix(&self.session_id))
            .is_some_and(|nested| nested.is_empty() || nested.starts_with("::"))
    }

    /// Whether the sub-agent can be running. It ends with its process, and a crash leaves its
    /// record at `started`.
    pub(crate) fn is_running(&self, record: &SubAgentLineage, now: Timestamp) -> bool {
        record.status == SubAgentStatus::Started
            && record.started_at >= self.process_started_at
            && now.duration_since(record.started_at) <= LONGEST_RUN
    }
}

impl App {
    /// Counts this chat's sub-agents that can be running, nested ones included.
    pub fn active_subagent_count(&self) -> usize {
        let records = SubAgentRecords::of(self);
        let now = Timestamp::now();
        records
            .read(records.process_started_at)
            .iter()
            .filter(|record| records.is_running(record, now))
            .count()
    }
}

#[cfg(test)]
#[path = "sub_agents_tests.rs"]
pub(crate) mod tests;
