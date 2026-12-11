use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use hermes_agent::agent_loop::ToolRegistry;
use hermes_core::{AgentResult, Message};
use jiff::{SignedDuration, Timestamp};
use rusqlite::Connection;
use tempfile::tempdir;
use tokio::sync::broadcast;
use tokio::time::Duration;

use super::delivery_tests::{inbox_config_in, inbox_deliver, tg_owner};
use super::*;
use crate::job::CronJob;
use crate::owner::CronJobOwner;
use crate::persistence::FileJobPersistence;
use crate::runner::tests::MockLlmProvider;
use crate::runner::CronRunner;
use crate::scheduler::{CronError, CronScheduler};

#[test]
fn one_row_limit_protects_pending_row_from_new_publish_and_replays_cleanly() {
    let dir = tempdir().unwrap();
    let limits = InboxLimits {
        max_rows_per_owner: 1,
        max_rows_per_profile: 5,
        ..InboxLimits::default()
    };
    let cfg = inbox_config_in(dir.path(), "prof-cap", limits);
    let owner = tg_owner("chat-a", "alice");
    let job_a = CronJob::new("0 9 * * *", "a").with_owner(owner.clone());
    let job_b = CronJob::new("0 10 * * *", "b").with_owner(owner.clone());
    let req_a = InboxDeliveryRequest::for_job(&job_a, "run-a", InboxItemKind::Result, "a".into());
    let req_b = InboxDeliveryRequest::for_job(&job_b, "run-b", InboxItemKind::Result, "b".into());

    assert!(
        publish_inbox_delivery_with_ack(&cfg, Some(&owner), &inbox_deliver(), &req_a, |_| {
            Err(CronError::Scheduler("ack failed".into()))
        })
        .is_err()
    );
    assert!(matches!(
        publish_inbox_delivery(&cfg, Some(&owner), &inbox_deliver(), &req_b),
        Err(CronError::Persistence(_))
    ));

    let replayed = replay_pending_inbox_publications(&cfg, Some(&owner), |_| Ok(())).unwrap();
    assert_eq!(replayed.len(), 1);
    assert_eq!(replayed[0].run_id, "run-a");
    assert_eq!(replayed[0].status, PublicationStatus::Published);
}

#[tokio::test]
async fn runner_rejects_mismatched_and_ownerless_jobs_even_with_spare_capacity() {
    let dir = tempdir().unwrap();
    let cfg = inbox_config_in(dir.path(), "prof-own", InboxLimits::default());
    let runner = CronRunner::new(
        Arc::new(MockLlmProvider::Success),
        Arc::new(ToolRegistry::new()),
    )
    .with_inbox_config(cfg.clone());

    let alice = tg_owner("c1", "alice");
    let bob = tg_owner("c2", "bob");
    let alice_job = CronJob::new("0 9 * * *", "ping").with_owner(alice.clone());
    let ownerless_job = CronJob::new("0 9 * * *", "legacy");
    let ok_res = AgentResult {
        messages: vec![Message::assistant("ok")],
        ..AgentResult::default()
    };

    for (job, supplied, run_id) in [(&alice_job, &bob, "r1"), (&ownerless_job, &alice, "r2")] {
        let res_err = runner
            .deliver_result(job, run_id, &ok_res, &inbox_deliver(), Some(supplied))
            .await;
        assert!(matches!(res_err, Err(CronError::InvalidJob(_))));
        let err_err = runner
            .deliver_error(job, run_id, "boom", &inbox_deliver(), Some(supplied))
            .await;
        assert!(matches!(err_err, Err(CronError::InvalidJob(_))));
    }
    assert!(!cfg.db_path.exists());
}

#[test]
fn disappearing_row_during_ack_fails_both_publish_and_replay_with_persistence_error() {
    let dir = tempdir().unwrap();
    let cfg = inbox_config_in(dir.path(), "prof-del", InboxLimits::default());
    let owner = tg_owner("c-del", "u-del");
    let job = CronJob::new("0 9 * * *", "delete-me").with_owner(owner.clone());

    let req1 = InboxDeliveryRequest::for_job(&job, "run-pub", InboxItemKind::Result, "one".into());
    let db_pub = cfg.db_path.clone();
    let err_pub =
        publish_inbox_delivery_with_ack(&cfg, Some(&owner), &inbox_deliver(), &req1, |item| {
            let conn = Connection::open(&db_pub).unwrap();
            conn.execute("DELETE FROM cron_inbox WHERE id = ?1", [&item.id])
                .unwrap();
            Ok(())
        })
        .unwrap_err();
    assert!(matches!(err_pub, CronError::Persistence(_)));

    let req2 = InboxDeliveryRequest::for_job(&job, "run-rep", InboxItemKind::Result, "two".into());
    assert!(
        publish_inbox_delivery_with_ack(&cfg, Some(&owner), &inbox_deliver(), &req2, |_| {
            Err(CronError::Scheduler("initial ack failed".into()))
        })
        .is_err()
    );
    let db_rep = cfg.db_path.clone();
    let err_rep = replay_pending_inbox_publications(&cfg, Some(&owner), |item| {
        let conn = Connection::open(&db_rep).unwrap();
        conn.execute("DELETE FROM cron_inbox WHERE id = ?1", [&item.id])
            .unwrap();
        Ok(())
    })
    .unwrap_err();
    assert!(matches!(err_rep, CronError::Persistence(_)));
}

#[test]
fn retrying_published_key_returns_existing_item_without_reinvoking_ack() {
    let dir = tempdir().unwrap();
    let cfg = inbox_config_in(dir.path(), "prof-idem", InboxLimits::default());
    let owner = tg_owner("c-idem", "u-idem");
    let job = CronJob::new("0 9 * * *", "once").with_owner(owner.clone());
    let req = InboxDeliveryRequest::for_job(&job, "run-1", InboxItemKind::Result, "body".into());

    let calls = Arc::new(AtomicUsize::new(0));
    let publish_once = || {
        let counter = calls.clone();
        publish_inbox_delivery_with_ack(&cfg, Some(&owner), &inbox_deliver(), &req, |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .unwrap()
    };
    let first = publish_once();
    let second = publish_once();

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(second.id, first.id);
    assert_eq!(second.status, PublicationStatus::Published);
}

#[tokio::test]
async fn scheduler_publication_failure_avoids_error_row_and_recovers_on_restart() {
    let dir = tempdir().unwrap();
    let cfg = inbox_config_in(dir.path(), "prof-rec", InboxLimits::default());
    let owner = tg_owner("chat-r", "user-r");

    let runner1 = Arc::new(
        CronRunner::new(
            Arc::new(MockLlmProvider::Success),
            Arc::new(ToolRegistry::new()),
        )
        .with_inbox_config(cfg.clone())
        .with_inbox_ack(|_| Err(CronError::Scheduler("transient ack failure".into()))),
    );
    let persistence1 = Arc::new(FileJobPersistence::with_dir(dir.path().to_path_buf()));
    let mut sched1 = CronScheduler::new(persistence1, runner1);
    let (tx, mut rx) = broadcast::channel(8);
    sched1.set_completion_broadcast(tx);

    let mut manual_job = CronJob::new("0 9 * * *", "manual work").with_owner(owner.clone());
    manual_job.deliver = Some(inbox_deliver());
    let manual_id = sched1.create_job(manual_job).await.unwrap();

    let mut due_job = CronJob::new("*/5 * * * * *", "sched work").with_owner(owner.clone());
    due_job.next_run = Some(Timestamp::now() - SignedDuration::from_secs(5));
    due_job.deliver = Some(inbox_deliver());
    sched1.create_job(due_job).await.unwrap();

    // Start before inbox.db exists to exercise empty-store startup path cleanly.
    sched1.start().await;
    sched1.stop().await;

    assert!(matches!(
        sched1.run_job(&manual_id).await,
        Err(CronError::Delivery(_))
    ));
    let manual_ev = rx.recv().await.unwrap();
    assert!(!manual_ev.ok);

    assert_eq!(sched1.tick_due_jobs().await, 1);
    let sched_ev = tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!sched_ev.ok);

    verify_pending_then_restart_recovery(dir.path(), &cfg, &owner).await;
}

async fn verify_pending_then_restart_recovery(
    dir: &Path,
    cfg: &InboxDeliveryConfig,
    owner: &CronJobOwner,
) {
    let scope = InboxOwnerScope::from_validated_owner(&cfg.profile_id, owner).unwrap();
    let store = CronInboxStore::open(&cfg.db_path, cfg.limits).unwrap();
    assert!(store.list_for_owner(&scope, 10).unwrap().is_empty());
    assert_eq!(store.unread_count_for_owner(&scope).unwrap(), 0);
    let pending = store.pending_publications_for_owner(&scope).unwrap();
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().all(|i| i.kind == InboxItemKind::Result));
    drop(store);

    restart_scheduler_with_runner(
        dir,
        Arc::new(
            CronRunner::new(
                Arc::new(MockLlmProvider::Success),
                Arc::new(ToolRegistry::new()),
            )
            .with_inbox_config(cfg.clone())
            .with_inbox_ack(|_| Err(CronError::Scheduler("still down".into()))),
        ),
    )
    .await;

    let seen = Arc::new(Mutex::new(Vec::<Message>::new()));
    restart_scheduler_with_runner(
        dir,
        Arc::new(
            CronRunner::new(
                Arc::new(MockLlmProvider::CaptureMessages(seen.clone())),
                Arc::new(ToolRegistry::new()),
            )
            .with_inbox_config(cfg.clone()),
        ),
    )
    .await;
    assert_replayed_visible(cfg, &scope, &seen);
}

async fn restart_scheduler_with_runner(dir: &Path, runner: Arc<CronRunner>) {
    let sched = CronScheduler::new(
        Arc::new(FileJobPersistence::with_dir(dir.to_path_buf())),
        runner,
    );
    sched.load_persisted_jobs().await.unwrap();
    sched.start().await;
    sched.stop().await;
}

fn assert_replayed_visible(
    cfg: &InboxDeliveryConfig,
    scope: &InboxOwnerScope,
    seen: &Arc<Mutex<Vec<Message>>>,
) {
    assert!(seen.lock().unwrap().is_empty());
    let store = CronInboxStore::open(&cfg.db_path, cfg.limits).unwrap();
    assert!(store
        .pending_publications_for_owner(scope)
        .unwrap()
        .is_empty());
    let visible = store.list_for_owner(scope, 10).unwrap();
    assert_eq!(visible.len(), 2);
    assert!(visible
        .iter()
        .all(|i| i.kind == InboxItemKind::Result && i.status == PublicationStatus::Published));
    assert_eq!(store.unread_count_for_owner(scope).unwrap(), 2);
}
