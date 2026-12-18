use std::sync::atomic::{AtomicUsize, Ordering};

use tempfile::{tempdir, TempDir};

use super::*;
use crate::inbox::delivery_tests::{inbox_config_in, inbox_deliver, ok_ack, tg_owner};
use crate::job::CronJob;

fn setup_inbox_fixture(
    profile: &str,
) -> (
    TempDir,
    InboxDeliveryConfig,
    CronJobOwner,
    InboxOwnerScope,
    CronJob,
) {
    let dir = tempdir().expect("tempdir");
    let cfg = inbox_config_in(dir.path(), profile, InboxLimits::default());
    let owner = tg_owner("chat-o", "user-o");
    let scope = InboxOwnerScope::from_validated_owner(profile, &owner).expect("scope");
    let job = CronJob::new("0 9 * * *", "digest").with_owner(owner.clone());
    (dir, cfg, owner, scope, job)
}

#[test]
fn publish_with_outcome_preserves_silent_suppression_and_delivers_errors() {
    let (_dir, cfg, owner, _scope, job) = setup_inbox_fixture("prof-out");
    let silent_req = InboxDeliveryRequest::for_job(
        &job,
        "run-silent",
        InboxItemKind::Result,
        "Checked queue.\n[SILENT]".to_owned(),
    );
    let silent = publish_inbox_delivery_with_outcome(
        &cfg,
        Some(&owner),
        &inbox_deliver(),
        &silent_req,
        |_| panic!("ack must not run on suppressed payload"),
    )
    .expect("silent suppression succeeds");
    assert_eq!(silent.item, None);
    assert_eq!(silent.outcome, DeliveryOutcome::Suppressed);
    assert!(!cfg.db_path.exists());

    let err_req =
        InboxDeliveryRequest::for_job(&job, "run-err", InboxItemKind::Error, "[SILENT]".to_owned());
    let delivered_err =
        publish_inbox_delivery_with_outcome(&cfg, Some(&owner), &inbox_deliver(), &err_req, ok_ack)
            .expect("error payload must deliver");
    assert_eq!(delivered_err.outcome, DeliveryOutcome::Delivered);
    assert!(delivered_err.item.is_some());
}

#[test]
fn publish_with_outcome_records_unconfirmed_vs_refusal() {
    let (_dir, cfg, owner, scope, job) = setup_inbox_fixture("prof-rec");
    let cases = [
        (
            "run-unconf",
            "gateway stopped mid-send before ack",
            DeliveryOutcome::UnknownUnconfirmed,
        ),
        (
            "run-refused",
            "Forbidden: bot was blocked by the user",
            DeliveryOutcome::Failed,
        ),
    ];
    for (run_id, err_msg, expected) in cases {
        let req =
            InboxDeliveryRequest::for_job(&job, run_id, InboxItemKind::Result, "payload".into());
        let outcome =
            publish_inbox_delivery_with_outcome(&cfg, Some(&owner), &inbox_deliver(), &req, |_| {
                Err(CronError::Delivery(err_msg.to_owned()))
            })
            .expect("outcome returned");
        assert_eq!(outcome.outcome, expected);
        assert!(outcome
            .detail
            .as_deref()
            .is_some_and(|d| d.contains(err_msg)));
    }

    let store = CronInboxStore::open(&cfg.db_path, cfg.limits).expect("open store");
    for (run_id, _, expected) in cases {
        let stored = store
            .delivery_outcome_for_run(&scope, &job.id, run_id)
            .expect("lookup stored outcome")
            .expect("row exists");
        assert_eq!(stored.effective_outcome(), expected);
    }
}

#[test]
fn replay_updates_failed_outcome_and_deduplicates_published_rows() {
    let (_dir, cfg, owner, scope, job) = setup_inbox_fixture("prof-rep");
    let req = InboxDeliveryRequest::for_job(&job, "run-1", InboxItemKind::Result, "body".into());

    let _ = publish_inbox_delivery_with_outcome(&cfg, Some(&owner), &inbox_deliver(), &req, |_| {
        Err(CronError::Delivery("Forbidden: temporary block".into()))
    })
    .expect("initial failure recorded");

    let replay_err = replay_pending_inbox_publications(&cfg, Some(&owner), |_| {
        Err(CronError::Delivery("request timed out".into()))
    })
    .expect_err("failed replay returns error");
    assert!(replay_err.to_string().contains("timed out"));

    let store = CronInboxStore::open(&cfg.db_path, cfg.limits).expect("open store");
    assert_eq!(
        store
            .delivery_outcome_for_run(&scope, &job.id, "run-1")
            .expect("lookup after replay fail")
            .expect("row")
            .effective_outcome(),
        DeliveryOutcome::UnknownUnconfirmed
    );
    drop(store);

    let committed = replay_pending_inbox_publications(&cfg, Some(&owner), ok_ack)
        .expect("replay commits pending row");
    assert_eq!(committed.len(), 1);

    let acks = AtomicUsize::new(0);
    let dedup =
        publish_inbox_delivery_with_outcome(&cfg, Some(&owner), &inbox_deliver(), &req, |_| {
            acks.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .expect("dedup succeeds");
    assert_eq!(dedup.outcome, DeliveryOutcome::Delivered);
    assert_eq!(acks.load(Ordering::SeqCst), 0);
}
