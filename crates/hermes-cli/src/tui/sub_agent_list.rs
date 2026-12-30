// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `/agents`: a list to look at, also whilst a reply runs. Nothing in it can be chosen.

use std::cmp::Reverse;

use hermes_agent::sub_agent_orchestrator::{SubAgentLineage, SubAgentStatus};
use hermes_intelligence::usage_pricing::format_duration_compact;
use jiff::Timestamp;

use super::*;
use crate::app::SubAgentRecords;

const MAX_ROWS: usize = 20;
/// More than the widest picker shows. A task or a model name can be very long.
const MAX_ROW_CHARS: usize = 200;

pub(super) fn is_list_command(input: &str) -> bool {
    let Some((command, args)) = parse_slash_parts(input) else {
        return false;
    };
    command.eq_ignore_ascii_case("/agents")
        && (args.is_empty() || (args.len() == 1 && args[0].eq_ignore_ascii_case("list")))
}

/// Opens the list at once. `show` adds the sub-agents when their records are read.
pub(super) fn open(state: &mut TuiState, app: &App) {
    let title = "Sub-agents (loading)";
    state.open_modal(PickerModal::new(PickerKind::SubAgents, title, Vec::new()));
    let records = SubAgentRecords::of(app);
    state.sub_agent_rows = Some(tokio::task::spawn_blocking(move || {
        rows(&records, Timestamp::now())
    }));
}

/// Adds the sub-agents to the open list once they are here, and says whether it did.
pub(super) async fn show(state: &mut TuiState) -> bool {
    let rows = state.sub_agent_rows.take_if(|rows| rows.is_finished());
    let Some((rows, modal)) = rows.zip(state.modal.as_mut()) else {
        return false;
    };
    modal.items = rows.await.unwrap_or_default();
    modal.title = if modal.items.is_empty() {
        "This chat has not started any sub-agents".to_string()
    } else {
        "Sub-agents of this chat".to_string()
    };
    modal.refresh_filter();
    true
}

/// Running ones first, then those that ended last.
fn rows(records: &SubAgentRecords, now: Timestamp) -> Vec<PickerItem> {
    let mut found: Vec<_> = records
        .read(Timestamp::UNIX_EPOCH)
        .into_iter()
        .map(|record| (records.is_running(&record, now), record))
        .collect();
    found.sort_by_key(|(running, record)| {
        let latest = record.ended_at.unwrap_or(record.started_at);
        (!running, Reverse(latest))
    });
    let shown = found.iter().take(MAX_ROWS);
    shown
        .map(|(running, record)| PickerItem {
            label: clean(&label(record, *running, now)),
            detail: clean(record.model.as_deref().unwrap_or("chat model")),
            value: record.sub_agent_id.clone(),
        })
        .collect()
}

fn clean(text: &str) -> String {
    truncate_chars(&crate::kanban::sanitize_text(text), MAX_ROW_CHARS)
}

fn label(record: &SubAgentLineage, running: bool, now: Timestamp) -> String {
    let status = match record.status {
        SubAgentStatus::Started if running => "running for",
        SubAgentStatus::Started => "interrupted after",
        SubAgentStatus::Completed => "finished after",
        SubAgentStatus::Failed => "failed after",
        SubAgentStatus::Cancelled => "cancelled after",
        SubAgentStatus::Timeout => "timed out after",
    };
    let end = if running { Some(now) } else { record.ended_at };
    let time = end.map_or("?".to_string(), |end| {
        let seconds = end.duration_since(record.started_at).as_secs_f64();
        // The clock can be set back.
        format_duration_compact(seconds.max(0.0))
    });
    format!("{status} {time} • {}", record.task)
}

#[cfg(test)]
#[path = "tests/sub_agent_list_contract.rs"]
mod tests;
