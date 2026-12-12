//! Events emitted when a cron job finishes (for gateway HTTP webhooks, metrics, etc.).

use hermes_core::{AgentResult, MessageRole};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::job::{CronJob, DeliverConfig};
use crate::scheduler::CronError;

/// The outcome belongs to one attempt, independent of the job's current schedule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronRun {
    pub cron_execution_id: String,
    #[serde(with = "hermes_core::time::serde_utc")]
    pub finished_at: Timestamp,
    pub execution_outcome: RunOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunOutcome {
    pub status: RunStatus,
    /// An absent delivery receipt says nothing about successful delivery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_outcome: Option<RunStatus>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Completed,
    Failed,
    Cancelled,
}

impl CronRun {
    pub(crate) fn finished(id: &str, result: &Result<AgentResult, CronError>) -> Self {
        use RunStatus::*;
        let (status, delivery_outcome) = match result {
            Ok(result) if result.interrupted => (Cancelled, None),
            Ok(_) => (Completed, None),
            Err(CronError::Delivery(_)) => (Completed, Some(Failed)),
            Err(CronError::Agent(hermes_core::AgentError::Interrupted { .. })) => (Cancelled, None),
            Err(_) => (Failed, None),
        };
        Self {
            cron_execution_id: id.to_owned(),
            finished_at: Timestamp::now(),
            execution_outcome: RunOutcome {
                status,
                delivery_outcome,
            },
        }
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max).collect::<String>() + "…"
}

/// Payload broadcast after a scheduled or manual cron run completes.
#[derive(Debug, Clone, Serialize)]
pub struct CronCompletionEvent {
    /// Always `cron_job_finished`.
    pub event: &'static str,
    /// `schedule` or `manual`.
    pub trigger: &'static str,
    pub job_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_name: Option<String>,
    pub schedule: String,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deliver: Option<DeliverConfig>,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_turns: Option<u32>,
    #[serde(skip)]
    pub assistant_output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assistant_snippet: Option<String>,
    pub finished_at: String,
}

impl CronCompletionEvent {
    /// Build a webhook-friendly completion record.
    pub fn new(
        job: &CronJob,
        trigger: &'static str,
        outcome: Result<&AgentResult, String>,
    ) -> Self {
        let finished_at = hermes_core::time::now_rfc3339();
        let (ok, error, total_turns, assistant_output, assistant_snippet) = match outcome {
            Ok(r) => {
                let output = r.messages.iter().rev().find_map(|m| {
                    if m.role == MessageRole::Assistant {
                        m.content.clone()
                    } else {
                        None
                    }
                });
                let snippet = output.as_ref().map(|c| truncate_chars(c, 2000));
                (true, None, Some(r.total_turns), output, snippet)
            }
            Err(msg) => (false, Some(msg), None, None, None),
        };
        Self {
            event: "cron_job_finished",
            trigger,
            job_id: job.id.clone(),
            job_name: job.name.clone(),
            schedule: job.schedule.clone(),
            prompt: truncate_chars(&job.prompt, 4096),
            deliver: job.deliver.clone(),
            ok,
            error,
            total_turns,
            assistant_output,
            assistant_snippet,
            finished_at,
        }
    }
}
