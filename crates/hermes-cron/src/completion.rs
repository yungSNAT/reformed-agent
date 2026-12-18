//! Events emitted when a cron job finishes (for gateway HTTP webhooks, metrics, etc.).

use std::fmt;

use hermes_core::{classify_send_error_text, AgentResult, MessageRole, SendErrorKind};
use serde::{Deserialize, Serialize};

use crate::job::{CronJob, DeliverConfig, DeliverTarget};
use crate::silent::has_silent_control_marker;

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

    /// Infer the delivery outcome for this completion event when no explicit
    /// delivery receipt was recorded alongside it.
    #[must_use]
    pub fn inferred_delivery_outcome(&self) -> DeliveryOutcome {
        let text = self
            .assistant_output
            .as_deref()
            .or(self.assistant_snippet.as_deref());
        infer_completion_delivery_outcome(
            self.deliver.as_ref(),
            self.ok,
            text,
            self.error.as_deref(),
        )
    }

    /// Build a serializable [`CronRunRecord`] carrying an optional explicit [`DeliveryOutcome`].
    #[must_use]
    pub fn to_run_record(
        &self,
        run_id: Option<String>,
        explicit_outcome: Option<DeliveryOutcome>,
        delivery_detail: Option<String>,
    ) -> CronRunRecord {
        CronRunRecord {
            job_id: self.job_id.clone(),
            job_name: self.job_name.clone(),
            run_id,
            trigger: self.trigger.to_owned(),
            deliver: self.deliver.clone(),
            ok: self.ok,
            error: self.error.clone(),
            assistant_snippet: self.assistant_snippet.clone(),
            finished_at: self.finished_at.clone(),
            delivery_outcome: explicit_outcome,
            delivery_detail,
        }
    }

    /// Render a single operator-facing status line distinguishing unconfirmed sends
    /// from confirmed refusals and silent suppressions.
    #[must_use]
    pub fn render_status_line(&self, explicit_outcome: Option<DeliveryOutcome>) -> String {
        self.to_run_record(None, explicit_outcome, None)
            .render_run_line()
    }
}

/// Explicit terminal or in-flight delivery state for a cron run.
///
/// Separates interrupted or unacknowledged deliveries ([`Self::UnknownUnconfirmed`])
/// from confirmed delivery refusals ([`Self::Failed`]) so `cron runs` and follow-up
/// prompts never trigger blind duplicate sends when a message may already have arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryOutcome {
    /// Target confirmed delivery or durable inbox publication committed.
    Delivered,
    /// Delivery was confirmed refused or failed before reaching the recipient.
    Failed,
    /// Send started or was interrupted before acknowledgement; message may have arrived.
    #[serde(alias = "unknown")]
    UnknownUnconfirmed,
    /// Sent over a fire-and-forget route that provides no delivery confirmation.
    Unverified,
    /// Persisted in a pending queue awaiting acknowledgement or replay.
    Queued,
    /// Intentionally suppressed (for example `[SILENT]` control marker or empty output).
    Suppressed,
    /// No delivery target was configured on the job.
    NotConfigured,
}

impl DeliveryOutcome {
    /// Canonical snake_case token used in JSON and SQLite storage.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::UnknownUnconfirmed => "unknown_unconfirmed",
            Self::Unverified => "unverified",
            Self::Queued => "queued",
            Self::Suppressed => "suppressed",
            Self::NotConfigured => "not_configured",
        }
    }

    /// Parse a canonical snake_case token (accepting `"unknown"` as an alias for
    /// [`Self::UnknownUnconfirmed`]).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "delivered" => Some(Self::Delivered),
            "failed" => Some(Self::Failed),
            "unknown_unconfirmed" | "unknown" => Some(Self::UnknownUnconfirmed),
            "unverified" => Some(Self::Unverified),
            "queued" => Some(Self::Queued),
            "suppressed" => Some(Self::Suppressed),
            "not_configured" => Some(Self::NotConfigured),
            _ => None,
        }
    }

    /// Human-readable label shown in `cron runs` and completion summaries.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Failed => "NOT delivered",
            Self::UnknownUnconfirmed => "unknown (may have arrived)",
            Self::Unverified => "unverified",
            Self::Queued => "queued",
            Self::Suppressed => "suppressed (silent)",
            Self::NotConfigured => "not configured",
        }
    }

    /// Returns `true` when the recipient may already have received the message.
    #[must_use]
    pub const fn may_have_arrived(self) -> bool {
        matches!(
            self,
            Self::Delivered | Self::UnknownUnconfirmed | Self::Unverified | Self::Queued
        )
    }

    /// Returns `true` only for confirmed refusals where resending cannot duplicate a send.
    #[must_use]
    pub const fn safe_to_blindly_resend(self) -> bool {
        matches!(self, Self::Failed)
    }

    /// Actionable guidance for follow-up runs and operator inspection.
    #[must_use]
    pub const fn follow_up_guidance(self) -> &'static str {
        match self {
            Self::Delivered => "Delivery was confirmed.",
            Self::Failed => "Message was NOT delivered (confirmed refusal/failure).",
            Self::UnknownUnconfirmed => {
                "Delivery outcome is unknown (may have arrived); do not blindly double-send before checking the target."
            }
            Self::Unverified => {
                "Delivery is unverified (no receipt from target); check the target before resending."
            }
            Self::Queued => "Delivery is queued for replay; do not blindly double-send.",
            Self::Suppressed => "Delivery was intentionally suppressed ([SILENT] or empty output).",
            Self::NotConfigured => "No delivery target was configured for this job.",
        }
    }
}

impl fmt::Display for DeliveryOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_label())
    }
}

const UNCONFIRMED_ERROR_PHRASES: [&str; 13] = [
    "interrupted",
    "unconfirmed",
    "may have arrived",
    "gateway stopped",
    "shutdown",
    "shutting down",
    "aborted",
    "cancelled",
    "canceled",
    "dropped",
    "outcome unknown",
    "delivery unknown",
    "mid-send",
];

fn has_unconfirmed_marker(lower: &str) -> bool {
    UNCONFIRMED_ERROR_PHRASES
        .iter()
        .any(|needle| lower.contains(needle))
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|token| matches!(token, "ack" | "eof"))
}

fn is_pre_send_connection_refused(lower: &str) -> bool {
    lower.contains("connection refused") || lower.contains("econnrefused")
}

/// Classify a delivery error string into an unconfirmed mid-send outcome vs a
/// confirmed pre-delivery refusal/failure.
#[must_use]
pub fn classify_delivery_error(error_text: &str) -> DeliveryOutcome {
    let trimmed = error_text.trim();
    if trimmed.is_empty() {
        return DeliveryOutcome::UnknownUnconfirmed;
    }
    let lower = trimmed.to_ascii_lowercase();
    if is_pre_send_connection_refused(&lower) {
        return DeliveryOutcome::Failed;
    }
    match classify_send_error_text(trimmed) {
        SendErrorKind::TooLong
        | SendErrorKind::BadFormat
        | SendErrorKind::Forbidden
        | SendErrorKind::NotFound
        | SendErrorKind::RateLimited => DeliveryOutcome::Failed,
        SendErrorKind::Transient => DeliveryOutcome::UnknownUnconfirmed,
        SendErrorKind::Unknown => {
            if has_unconfirmed_marker(&lower) {
                DeliveryOutcome::UnknownUnconfirmed
            } else {
                DeliveryOutcome::Failed
            }
        }
    }
}

fn is_silent_or_empty(text: &str) -> bool {
    text.trim().is_empty() || has_silent_control_marker(text)
}

/// Derive a fallback [`DeliveryOutcome`] from legacy completion fields when no
/// explicit `delivery_outcome` was persisted.
#[must_use]
pub fn infer_completion_delivery_outcome(
    deliver: Option<&DeliverConfig>,
    ok: bool,
    assistant_text: Option<&str>,
    error: Option<&str>,
) -> DeliveryOutcome {
    let Some(config) = deliver else {
        return DeliveryOutcome::NotConfigured;
    };
    if !ok {
        return classify_delivery_error(error.unwrap_or_default());
    }
    if assistant_text.is_some_and(is_silent_or_empty) {
        return DeliveryOutcome::Suppressed;
    }
    match config.target {
        DeliverTarget::Origin | DeliverTarget::Local | DeliverTarget::Inbox => {
            DeliveryOutcome::Delivered
        }
        _ => DeliveryOutcome::Unverified,
    }
}

/// Backward-compatible persisted or displayable cron run record carrying an
/// optional explicit [`DeliveryOutcome`].
///
/// Legacy JSON records lacking `delivery_outcome` deserialize with
/// `delivery_outcome: None` and resolve cleanly via [`Self::effective_delivery_outcome`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CronRunRecord {
    pub job_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default)]
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver: Option<DeliverConfig>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_snippet: Option<String>,
    pub finished_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_outcome: Option<DeliveryOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_detail: Option<String>,
}

impl CronRunRecord {
    /// Return the explicit [`DeliveryOutcome`] if recorded, or infer it from legacy fields.
    #[must_use]
    pub fn effective_delivery_outcome(&self) -> DeliveryOutcome {
        self.delivery_outcome.unwrap_or_else(|| {
            infer_completion_delivery_outcome(
                self.deliver.as_ref(),
                self.ok,
                self.assistant_snippet.as_deref(),
                self.error.as_deref(),
            )
        })
    }

    fn display_job_label(&self) -> &str {
        self.job_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.job_id)
    }

    fn detail_text(&self) -> Option<&str> {
        self.delivery_detail
            .as_deref()
            .or(self.error.as_deref())
            .map(str::trim)
            .filter(|detail| !detail.is_empty())
    }

    /// Render one `cron runs` line with clear delivery-outcome semantics.
    #[must_use]
    pub fn render_run_line(&self) -> String {
        let outcome = self.effective_delivery_outcome();
        let status = if self.ok { "ok" } else { "error" };
        let run_part = self
            .run_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(|id| format!(" run={id}"))
            .unwrap_or_default();
        let detail_part = self
            .detail_text()
            .map(|detail| format!(" - {detail}"))
            .unwrap_or_default();
        format!(
            "[{}] {}{} | status={} | delivery={}{}",
            self.finished_at,
            self.display_job_label(),
            run_part,
            status,
            outcome.display_label(),
            detail_part
        )
    }

    /// Render follow-up context for an agent or operator inspecting a prior cron run.
    #[must_use]
    pub fn render_follow_up_note(&self) -> String {
        let outcome = self.effective_delivery_outcome();
        let detail_suffix = self
            .detail_text()
            .map(|detail| format!(" Detail: {detail}"))
            .unwrap_or_default();
        format!(
            "Prior cron run for '{}' finished at {}: delivery={} - {}{}",
            self.display_job_label(),
            self.finished_at,
            outcome.display_label(),
            outcome.follow_up_guidance(),
            detail_suffix
        )
    }
}

#[cfg(test)]
#[path = "completion_tests.rs"]
mod tests;
