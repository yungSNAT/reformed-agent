//! Helpers for CLI / tooling: build a [`CronScheduler`] backed by disk + a minimal LLM.
//!
//! This fallback scheduler is suitable for CRUD/status operations and tests.
//! Real execution paths should inject a live [`hermes_core::LlmProvider`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::{self, StreamExt};
use hermes_agent::agent_loop::ToolRegistry;
use hermes_core::runtime_lifecycle::estop::EstopStatus;
use hermes_core::{
    AgentError, LlmProvider, LlmResponse, Message, StreamChunk, StreamDelta, ToolSchema,
};

use crate::completion::{CronCompletionEvent, CronRunRecord, DeliveryOutcome};
use crate::lifecycle_guard::{
    check_default_dispatch_estop, check_dispatch_allowed, check_dispatch_estop,
    check_dispatch_estop_async, CronDispatchGate,
};
use crate::persistence::FileJobPersistence;
use crate::runner::CronRunner;
use crate::scheduler::{CronError, CronScheduler};

/// Minimal LLM used when the CLI constructs a scheduler without a real provider.
#[derive(Debug)]
pub struct MinimalCronLlm;

#[async_trait]
impl LlmProvider for MinimalCronLlm {
    async fn chat_completion(
        &self,
        _messages: &[hermes_core::Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        Ok(LlmResponse {
            message: Message::assistant(
                "CLI cron manual run (fallback LLM path — configure gateway for real execution).",
            ),
            usage: None,
            model: model.unwrap_or("fallback").to_string(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        _messages: &[hermes_core::Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        stream::iter(vec![
            Ok(StreamChunk {
                delta: Some(StreamDelta {
                    content: Some("ok".into()),
                    tool_calls: None,
                    extra: None,
                }),
                finish_reason: None,
                usage: None,
            }),
            Ok(StreamChunk {
                delta: None,
                finish_reason: Some("stop".into()),
                usage: None,
            }),
        ])
        .boxed()
    }
}

/// Build a scheduler that persists jobs under `data_dir` (e.g. `$HERMES_HOME/cron`).
pub fn cron_scheduler_for_data_dir(data_dir: PathBuf) -> CronScheduler {
    let inbox_config = crate::inbox::InboxDeliveryConfig::for_cron_dir(&data_dir);
    let persistence = Arc::new(FileJobPersistence::with_dir(data_dir));
    let llm: Arc<dyn LlmProvider> = Arc::new(MinimalCronLlm);
    let runner = Arc::new(
        CronRunner::new(llm, Arc::new(ToolRegistry::new())).with_inbox_config(inbox_config),
    );
    CronScheduler::new(persistence, runner)
}

/// Outcome of an ESTOP-guarded scheduled cron dispatch tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CronTickDecision {
    /// Emergency stop was clear and `count` due jobs were dispatched.
    Dispatched { count: usize },
    /// Emergency stop was engaged or corrupt-fail-closed; due jobs were cleanly deferred.
    DeferredEstop { status: EstopStatus, reason: String },
}

impl CronTickDecision {
    /// Number of due jobs dispatched (always `0` when deferred by ESTOP).
    #[must_use]
    pub const fn dispatched_count(&self) -> usize {
        match self {
            Self::Dispatched { count } => *count,
            Self::DeferredEstop { .. } => 0,
        }
    }

    /// Returns `true` when dispatch was deferred by an engaged or fail-closed ESTOP marker.
    #[must_use]
    pub const fn was_deferred_by_estop(&self) -> bool {
        matches!(self, Self::DeferredEstop { .. })
    }
}

/// Check `<hermes_home>/estop.json` synchronously before dispatching cron work.
pub fn check_cron_dispatch_estop(hermes_home: &Path) -> Result<(), CronError> {
    check_dispatch_allowed(hermes_home)
}

/// Returns `true` only when `<hermes_home>/estop.json` is clear and cron dispatch is allowed.
#[must_use]
pub fn is_cron_dispatch_allowed(hermes_home: &Path) -> bool {
    check_dispatch_estop(hermes_home).is_allowed()
}

/// Check the default configured `HERMES_HOME` emergency-stop marker for cron dispatch.
pub fn check_default_cron_dispatch_estop() -> Result<(), CronError> {
    check_default_dispatch_estop().into_result()
}

/// Dispatch due cron jobs only when `<hermes_home>/estop.json` is clear.
///
/// While ESTOP is engaged or corrupt-fail-closed, due jobs are cleanly deferred
/// without claiming or running them so they can run normally once cleared.
pub async fn tick_due_jobs_guarded(
    scheduler: &CronScheduler,
    hermes_home: &Path,
) -> CronTickDecision {
    match check_dispatch_estop_async(hermes_home.to_path_buf()).await {
        CronDispatchGate::Allow => CronTickDecision::Dispatched {
            count: scheduler.tick_due_jobs().await,
        },
        CronDispatchGate::DeferEngaged(state) => {
            let reason = format!(
                "emergency stop engaged by '{}' at {}ms: {}",
                state.actor, state.engaged_at_ms, state.reason
            );
            tracing::warn!(actor = %state.actor, "deferring due cron dispatch: {reason}");
            CronTickDecision::DeferredEstop {
                status: EstopStatus::Engaged(state),
                reason,
            }
        }
        CronDispatchGate::DeferCorruptFailClosed { reason } => {
            tracing::warn!("deferring due cron dispatch fail-closed: {reason}");
            CronTickDecision::DeferredEstop {
                status: EstopStatus::CorruptFailClosed {
                    reason: reason.clone(),
                },
                reason,
            }
        }
    }
}

/// Render a `cron runs` listing that distinguishes unconfirmed sends
/// (`unknown (may have arrived)`) from confirmed refusals (`NOT delivered`) and
/// `[SILENT]` suppressions (`suppressed (silent)`).
#[must_use]
pub fn render_cron_runs(runs: &[CronRunRecord]) -> String {
    if runs.is_empty() {
        return "No cron runs recorded.".to_owned();
    }
    let mut lines: Vec<String> = runs.iter().map(CronRunRecord::render_run_line).collect();
    if runs
        .iter()
        .any(|run| run.effective_delivery_outcome() == DeliveryOutcome::UnknownUnconfirmed)
    {
        lines.push(
            "Note: runs marked 'unknown (may have arrived)' interrupted before confirmation - check the target before resending to avoid double-sending."
                .to_owned(),
        );
    }
    lines.join("\n")
}

/// Render follow-up prompt/inspection context for one prior cron run.
#[must_use]
pub fn render_cron_run_follow_up(run: &CronRunRecord) -> String {
    run.render_follow_up_note()
}

/// Render a single completion event summary using an optional explicit [`DeliveryOutcome`].
#[must_use]
pub fn render_cron_completion_summary(
    event: &CronCompletionEvent,
    explicit_outcome: Option<DeliveryOutcome>,
) -> String {
    event.render_status_line(explicit_outcome)
}

#[cfg(test)]
#[path = "cli_support_tests.rs"]
mod cli_support_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fallback_scheduler_starts_and_stops_idempotently_without_jobs() {
        let state = tempfile::tempdir().unwrap();
        let scheduler = cron_scheduler_for_data_dir(state.path().to_path_buf());
        scheduler.load_persisted_jobs().await.unwrap();
        assert!(scheduler.list_jobs().await.is_empty());
        assert!(!scheduler.is_running().await);

        scheduler.start().await;
        scheduler.start().await;
        assert!(scheduler.is_running().await);
        tokio::task::yield_now().await;
        assert_eq!(scheduler.tick_due_jobs().await, 0);

        scheduler.stop().await;
        scheduler.stop().await;
        assert!(!scheduler.is_running().await);
        tokio::task::yield_now().await;
    }

    #[tokio::test]
    async fn fallback_cron_llm_returns_model_labels_and_a_terminal_stream_chunk() {
        let llm = MinimalCronLlm;
        for (requested, expected) in [(None, "fallback"), (Some("fixture-model"), "fixture-model")]
        {
            let result = llm
                .chat_completion(&[], &[], None, None, requested, None)
                .await
                .unwrap();
            assert_eq!(result.model, expected);
            assert_eq!(result.finish_reason.as_deref(), Some("stop"));
            assert!(result
                .message
                .content
                .as_deref()
                .unwrap()
                .contains("fallback LLM path"));
        }

        let chunks = llm
            .chat_completion_stream(&[], &[], None, None, None, None)
            .collect::<Vec<_>>()
            .await;
        assert_eq!(chunks.len(), 2);
        let first = chunks[0].as_ref().unwrap();
        let terminal = chunks[1].as_ref().unwrap();
        assert_eq!(first.delta.as_ref().unwrap().content.as_deref(), Some("ok"));
        assert!(first.finish_reason.is_none());
        assert!(terminal.delta.is_none());
        assert_eq!(terminal.finish_reason.as_deref(), Some("stop"));
    }
}
