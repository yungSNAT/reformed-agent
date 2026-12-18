use hermes_core::{AgentResult, Message};

use super::*;
use crate::job::{CronJob, DeliverConfig, DeliverTarget};

fn job_with_deliver(target: DeliverTarget) -> CronJob {
    let mut job = CronJob::new("0 * * * *", "check alerts");
    job.name = Some("daily-alerts".to_owned());
    job.deliver = Some(DeliverConfig {
        target,
        platform: None,
    });
    job
}

const OUTCOME_CASES: [(DeliveryOutcome, &str, &str, bool, bool); 7] = [
    (
        DeliveryOutcome::Delivered,
        "delivered",
        "delivered",
        true,
        false,
    ),
    (
        DeliveryOutcome::Failed,
        "failed",
        "NOT delivered",
        false,
        true,
    ),
    (
        DeliveryOutcome::UnknownUnconfirmed,
        "unknown_unconfirmed",
        "unknown (may have arrived)",
        true,
        false,
    ),
    (
        DeliveryOutcome::Unverified,
        "unverified",
        "unverified",
        true,
        false,
    ),
    (DeliveryOutcome::Queued, "queued", "queued", true, false),
    (
        DeliveryOutcome::Suppressed,
        "suppressed",
        "suppressed (silent)",
        false,
        false,
    ),
    (
        DeliveryOutcome::NotConfigured,
        "not_configured",
        "not configured",
        false,
        false,
    ),
];

#[test]
fn delivery_outcome_roundtrips_tokens_labels_and_resend_safety() {
    for (outcome, token, label, may_arrive, safe_resend) in OUTCOME_CASES {
        assert_eq!(outcome.as_str(), token);
        assert_eq!(DeliveryOutcome::parse(token), Some(outcome));
        assert_eq!(outcome.display_label(), label);
        assert_eq!(outcome.to_string(), label);
        assert_eq!(outcome.may_have_arrived(), may_arrive);
        assert_eq!(outcome.safe_to_blindly_resend(), safe_resend);
        assert!(!outcome.follow_up_guidance().is_empty());

        let json = serde_json::to_string(&outcome).expect("serialize outcome");
        let parsed: DeliveryOutcome = serde_json::from_str(&json).expect("deserialize outcome");
        assert_eq!(parsed, outcome);
    }
    assert_eq!(
        DeliveryOutcome::parse("unknown"),
        Some(DeliveryOutcome::UnknownUnconfirmed)
    );
    assert_eq!(
        serde_json::from_str::<DeliveryOutcome>("\"unknown\"").expect("alias unknown"),
        DeliveryOutcome::UnknownUnconfirmed
    );
    assert_eq!(DeliveryOutcome::parse("bogus"), None);
}

#[test]
fn classify_delivery_error_distinguishes_unconfirmed_sends_from_confirmed_refusals() {
    let unconfirmed_errors = [
        "",
        "   ",
        "request timed out awaiting telegram ack",
        "connection reset by peer mid-send",
        "gateway stopped while delivering",
        "simulated ack crash",
        "HTTP 504 gateway timeout",
        "unexpected EOF reading response",
        "delivery cancelled during shutdown",
    ];
    for err in unconfirmed_errors {
        assert_eq!(
            classify_delivery_error(err),
            DeliveryOutcome::UnknownUnconfirmed,
            "expected UnknownUnconfirmed for {err:?}"
        );
    }

    let confirmed_refusals = [
        "Forbidden: bot was blocked by the user",
        "Bad Request: chat not found",
        "message is too long",
        "can't parse entities in markdown",
        "Too Many Requests: retry after 30",
        "TCP connection refused (ECONNREFUSED)",
        "invalid inbox owner or scope",
        "profile inbox quota exceeded",
        "Slack API error: invalid_auth",
        "Slack API error: channel_not_found",
        "Slack API error: invalid_blocks",
        "Slack API error: unknown_method",
        "webhook callback rejected (HTTP 400)",
        "fallback target rejected",
        "backend refused message",
    ];
    for err in confirmed_refusals {
        assert_eq!(
            classify_delivery_error(err),
            DeliveryOutcome::Failed,
            "expected Failed for {err:?}"
        );
    }
}

#[test]
fn completion_event_infers_not_configured_delivered_and_silent() {
    let no_deliver = CronJob::new("0 * * * *", "ping");
    let ok_res = AgentResult {
        messages: vec![Message::assistant("All green.")],
        total_turns: 1,
        ..AgentResult::default()
    };
    let ev_none = CronCompletionEvent::new(&no_deliver, "schedule", Ok(&ok_res));
    assert_eq!(
        ev_none.inferred_delivery_outcome(),
        DeliveryOutcome::NotConfigured
    );

    let inbox_job = job_with_deliver(DeliverTarget::Inbox);
    let ev_inbox = CronCompletionEvent::new(&inbox_job, "schedule", Ok(&ok_res));
    assert_eq!(
        ev_inbox.inferred_delivery_outcome(),
        DeliveryOutcome::Delivered
    );

    let silent_res = AgentResult {
        messages: vec![Message::assistant("Checked status.\n[SILENT]")],
        total_turns: 1,
        ..AgentResult::default()
    };
    let ev_silent = CronCompletionEvent::new(&inbox_job, "schedule", Ok(&silent_res));
    assert_eq!(
        ev_silent.inferred_delivery_outcome(),
        DeliveryOutcome::Suppressed
    );
    assert!(ev_silent
        .render_status_line(None)
        .contains("suppressed (silent)"));
}

#[test]
fn completion_event_distinguishes_unverified_unconfirmed_and_refused() {
    let tg_job = job_with_deliver(DeliverTarget::Telegram);
    let ok_res = AgentResult {
        messages: vec![Message::assistant("All green.")],
        total_turns: 1,
        ..AgentResult::default()
    };
    let ev_tg_ok = CronCompletionEvent::new(&tg_job, "schedule", Ok(&ok_res));
    assert_eq!(
        ev_tg_ok.inferred_delivery_outcome(),
        DeliveryOutcome::Unverified
    );

    let ev_interrupted =
        CronCompletionEvent::new(&tg_job, "schedule", Err("gateway stopped mid-send".into()));
    assert_eq!(
        ev_interrupted.inferred_delivery_outcome(),
        DeliveryOutcome::UnknownUnconfirmed
    );
    let line = ev_interrupted.render_status_line(None);
    assert!(line.contains("unknown (may have arrived)"));
    assert!(!line.contains("NOT delivered"));

    let ev_refused = CronCompletionEvent::new(
        &tg_job,
        "schedule",
        Err("Forbidden: bot was blocked by the user".into()),
    );
    assert_eq!(
        ev_refused.inferred_delivery_outcome(),
        DeliveryOutcome::Failed
    );
    assert!(ev_refused
        .render_status_line(None)
        .contains("NOT delivered"));
}

#[test]
fn cron_run_record_deserializes_legacy_json_and_renders_follow_up_notes() {
    let legacy_json = r#"{
        "job_id": "job-legacy",
        "deliver": { "target": "inbox" },
        "ok": true,
        "finished_at": "2026-12-18T12:00:00Z"
    }"#;
    let legacy: CronRunRecord = serde_json::from_str(legacy_json).expect("legacy json");
    assert_eq!(legacy.delivery_outcome, None);
    assert_eq!(
        legacy.effective_delivery_outcome(),
        DeliveryOutcome::Delivered
    );
    assert!(legacy.render_run_line().contains("job-legacy"));

    let mut unconfirmed = legacy;
    unconfirmed.job_name = Some("nightly-digest".to_owned());
    unconfirmed.run_id = Some("sched-7".to_owned());
    unconfirmed.ok = false;
    unconfirmed.delivery_outcome = Some(DeliveryOutcome::UnknownUnconfirmed);
    unconfirmed.delivery_detail = Some("connection reset before ack".to_owned());

    let run_line = unconfirmed.render_run_line();
    assert!(run_line.contains("nightly-digest") && run_line.contains("run=sched-7"));
    assert!(run_line.contains("delivery=unknown (may have arrived)"));
    assert!(run_line.contains("connection reset before ack"));

    let follow_up = unconfirmed.render_follow_up_note();
    assert!(follow_up.contains("unknown (may have arrived)"));
    assert!(follow_up.contains("do not blindly double-send"));
    assert!(!follow_up.contains("NOT delivered"));

    let mut refused = unconfirmed;
    refused.delivery_outcome = Some(DeliveryOutcome::Failed);
    refused.delivery_detail = Some("chat not found".to_owned());
    assert!(refused.render_run_line().contains("delivery=NOT delivered"));
    assert!(refused.render_follow_up_note().contains("NOT delivered"));
}

#[test]
fn truncate_chars_truncates_long_prompts_and_handles_non_assistant_messages() {
    let long_prompt = "p".repeat(4100);
    let job = CronJob::new("0 * * * *", long_prompt);
    let result = AgentResult {
        messages: vec![Message::user("ignore user message")],
        total_turns: 2,
        ..AgentResult::default()
    };
    let ev = CronCompletionEvent::new(&job, "manual", Ok(&result));
    assert!(ev.prompt.ends_with('…'));
    assert_eq!(ev.assistant_output, None);
    assert_eq!(ev.assistant_snippet, None);
}
