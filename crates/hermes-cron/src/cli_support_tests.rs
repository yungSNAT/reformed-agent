use std::fs;

use hermes_core::runtime_lifecycle::estop::{EstopMarker, EstopStatus, ESTOP_FILENAME};
use hermes_core::{AgentResult, Message};
use jiff::{SignedDuration, Timestamp};
use tempfile::tempdir;

use super::*;
use crate::job::{CronJob, DeliverConfig, DeliverTarget};
use crate::owner::CronJobOwner;

fn sample_run(
    job_id: &str,
    name: &str,
    run_id: &str,
    ok: bool,
    outcome: Option<DeliveryOutcome>,
    detail: Option<&str>,
) -> CronRunRecord {
    CronRunRecord {
        job_id: job_id.to_owned(),
        job_name: Some(name.to_owned()),
        run_id: Some(run_id.to_owned()),
        trigger: "schedule".to_owned(),
        deliver: Some(DeliverConfig {
            target: DeliverTarget::Telegram,
            platform: Some("12345".to_owned()),
        }),
        ok,
        error: (!ok).then(|| "delivery error".to_owned()),
        assistant_snippet: ok.then(|| "[SILENT]".to_owned()),
        finished_at: "2026-12-18T12:00:00Z".to_owned(),
        delivery_outcome: outcome,
        delivery_detail: detail.map(str::to_owned),
    }
}

#[tokio::test]
async fn tick_due_jobs_guarded_defers_while_estop_engaged_or_corrupt_then_dispatches() {
    let dir = tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let scheduler = cron_scheduler_for_data_dir(home.join("cron"));
    let owner = CronJobOwner::local_cli(vec!["read_file".to_owned()]);
    let mut job = CronJob::new("*/5 * * * * *", "check disk").with_owner(owner);
    job.next_run = Some(Timestamp::now() - SignedDuration::from_secs(10));
    scheduler.create_job(job).await.expect("create due job");

    let marker = EstopMarker::for_hermes_home(&home);
    marker
        .engage("operator", "emergency freeze")
        .expect("engage estop");
    assert!(check_cron_dispatch_estop(&home).is_err());
    assert!(!is_cron_dispatch_allowed(&home));
    {
        let _lock = crate::test_env_lock();
        let home_str = home.to_str().expect("utf-8 home path");
        let _env = crate::runner::tests::EnvGuard::set("HERMES_HOME", home_str);
        assert!(check_default_cron_dispatch_estop().is_err());
    }

    let deferred = tick_due_jobs_guarded(&scheduler, &home).await;
    assert!(deferred.was_deferred_by_estop() && deferred.dispatched_count() == 0);
    assert!(matches!(
        deferred,
        CronTickDecision::DeferredEstop {
            status: EstopStatus::Engaged(_),
            ref reason
        } if reason.contains("emergency freeze")
    ));

    fs::write(home.join(ESTOP_FILENAME), b"{broken").expect("write corrupt marker");
    let corrupt = tick_due_jobs_guarded(&scheduler, &home).await;
    assert!(corrupt.was_deferred_by_estop() && corrupt.dispatched_count() == 0);
    assert!(matches!(
        corrupt,
        CronTickDecision::DeferredEstop {
            status: EstopStatus::CorruptFailClosed { .. },
            ..
        }
    ));

    assert_eq!(marker.clear(), Ok(true));
    assert!(check_cron_dispatch_estop(&home).is_ok());
    let dispatched = tick_due_jobs_guarded(&scheduler, &home).await;
    assert!(!dispatched.was_deferred_by_estop() && dispatched.dispatched_count() == 1);
}

#[test]
fn render_cron_runs_distinguishes_unconfirmed_refused_and_silent_outcomes() {
    assert_eq!(render_cron_runs(&[]), "No cron runs recorded.");
    let unconfirmed = sample_run(
        "j-unconf",
        "alerts",
        "r-1",
        false,
        Some(DeliveryOutcome::UnknownUnconfirmed),
        Some("gateway stopped before ack"),
    );
    let refused = sample_run(
        "j-refused",
        "digest",
        "r-2",
        false,
        Some(DeliveryOutcome::Failed),
        Some("Forbidden: bot blocked"),
    );
    let silent = sample_run("j-silent", "heartbeat", "r-3", true, None, None);

    let rendered = render_cron_runs(&[unconfirmed.clone(), refused.clone(), silent]);
    assert!(
        rendered.contains("alerts run=r-1 | status=error | delivery=unknown (may have arrived)")
    );
    assert!(rendered.contains("digest run=r-2 | status=error | delivery=NOT delivered"));
    assert!(rendered.contains("heartbeat run=r-3 | status=ok | delivery=suppressed (silent)"));
    assert!(rendered.contains("avoid double-sending"));

    let refused_only = render_cron_runs(std::slice::from_ref(&refused));
    assert!(!refused_only.contains("avoid double-sending"));
    assert!(render_cron_run_follow_up(&unconfirmed).contains("do not blindly double-send"));
    assert!(render_cron_run_follow_up(&refused).contains("NOT delivered"));
}

#[test]
fn render_cron_completion_summary_supports_inferred_and_explicit_outcomes() {
    let mut job = CronJob::new("0 * * * *", "summarize");
    job.deliver = Some(DeliverConfig {
        target: DeliverTarget::Inbox,
        platform: None,
    });
    let res = AgentResult {
        messages: vec![Message::assistant("Summary ready")],
        total_turns: 1,
        ..AgentResult::default()
    };
    let ev = CronCompletionEvent::new(&job, "manual", Ok(&res));
    assert!(render_cron_completion_summary(&ev, None).contains("delivery=delivered"));
    assert!(
        render_cron_completion_summary(&ev, Some(DeliveryOutcome::Queued))
            .contains("delivery=queued")
    );
}
