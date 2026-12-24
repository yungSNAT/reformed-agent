use tokio::sync::oneshot;
use tokio::time::Duration;
use tokio::time::Instant;

use super::*;

#[test]
fn reason_conversion_panic_releases_guard_and_blocks_replay() {
    struct BadReason;
    impl From<BadReason> for String {
        fn from(_: BadReason) -> String {
            panic!("reason conversion failed")
        }
    }
    for bad_id in [true, false] {
        let direct = HostedEffectLease::new(Duration::from_secs(30));
        let worker_lease = direct.clone();
        assert!(std::thread::spawn(move || {
            if bad_id {
                worker_lease.mark_unconfirmed(BadReason, "timeout")
            } else {
                worker_lease.mark_unconfirmed("charge", BadReason)
            }
        })
        .join()
        .is_err());
        assert!(matches!(
            direct.begin_effect("charge"),
            Err(HostedEffectError::Unconfirmed { .. })
        ));
    }
    let lease = HostedEffectLease::new(Duration::from_secs(30));
    let guard = lease.begin_effect("charge").expect("first admission");
    assert!(
        std::thread::spawn(move || guard.mark_unconfirmed(BadReason))
            .join()
            .is_err()
    );
    assert_eq!(lease.in_flight(), 0);
    assert!(matches!(
        lease.begin_effect("charge"),
        Err(HostedEffectError::Unconfirmed { effect_id, .. }) if effect_id == "charge"
    ));
    assert_eq!(lease.in_flight(), 0);
}

#[tokio::test]
async fn task_local_scope_binds_lease_and_confirmed_guard_stays_clean() {
    assert!(
        HostedEffectLease::current().is_none(),
        "no lease should be active outside scope"
    );
    assert_eq!(
        HostedEffectLease::begin_current_effect("mcp:orphan")
            .expect_err("no active lease must fail"),
        HostedEffectError::NoActiveLease
    );

    let lease = HostedEffectLease::new(Duration::from_secs(30));
    assert!(lease.remaining() > Duration::ZERO);
    assert!(!lease.is_expired());
    assert!(!lease.is_draining());
    assert!(!lease.is_tainted());
    assert_eq!(lease.in_flight(), 0);
    assert!(lease.unconfirmed_effects().is_empty());
    assert_eq!(lease.ensure_untainted(), Ok(()));

    let outcome = lease
        .scope(async {
            let active = HostedEffectLease::current().expect("lease must be visible in scope");
            assert_eq!(active.deadline(), lease.deadline());
            assert_eq!(
                active
                    .begin_effect("   ")
                    .expect_err("blank effect id must fail"),
                HostedEffectError::InvalidEffectId
            );
            let guard = HostedEffectLease::begin_current_effect("mcp:docs:write")
                .expect("active lease must issue guard");
            assert_eq!(guard.effect_id(), "mcp:docs:write");
            assert_eq!(active.in_flight(), 1);
            guard.confirm()
        })
        .await;

    assert_eq!(outcome, confirmed("mcp:docs:write"));
    assert_eq!(outcome.effect_id(), "mcp:docs:write");
    assert!(!outcome.is_unconfirmed());
    assert_eq!(outcome.clone().into_result(), Ok(outcome));
    assert_eq!(lease.in_flight(), 0);
    assert!(!lease.is_tainted());
    assert!(lease.unconfirmed_effects().is_empty());
    assert!(HostedEffectLease::current().is_none());
}

#[tokio::test]
async fn drop_without_confirm_taints_lease_and_releases_in_flight() {
    let lease = HostedEffectLease::new(Duration::from_secs(30));
    lease
        .scope(async {
            let guard = HostedEffectLease::begin_current_effect("webhook:invoice-post")
                .expect("active lease must issue guard");
            assert_eq!(lease.in_flight(), 1);
            drop(guard);
        })
        .await;

    assert_eq!(lease.in_flight(), 0);
    assert!(lease.is_tainted(), "dropped guard must taint lease");
    let unconfirmed = lease.unconfirmed_effects();
    assert_eq!(
        unconfirmed,
        vec![UnconfirmedEffect {
            effect_id: "webhook:invoice-post".to_owned(),
            reason: "hosted effect guard dropped before confirmation".to_owned(),
        }]
    );
    let err = lease
        .ensure_untainted()
        .expect_err("tainted lease must fail ensure_untainted");
    assert_eq!(
        err,
        HostedEffectError::Unconfirmed {
            effect_id: "webhook:invoice-post".to_owned(),
            reason: "hosted effect guard dropped before confirmation".to_owned(),
        }
    );
    assert!(
        err.to_string().contains("webhook:invoice-post"),
        "error display must include effect id: {err}"
    );
}

#[tokio::test]
async fn explicit_abort_and_mark_unconfirmed_record_expected_outcomes() {
    let lease = HostedEffectLease::new(Duration::from_secs(30));

    let aborted = lease
        .begin_effect("subagent:dry-run")
        .expect("lease must issue guard")
        .abort_before_dispatch();
    assert_eq!(aborted.effect_id(), "subagent:dry-run");
    assert!(!aborted.is_unconfirmed());
    assert_eq!(aborted.clone().into_result(), Ok(aborted));
    assert!(!lease.is_tainted(), "pre-dispatch abort must not taint");
    assert_eq!(lease.in_flight(), 0);

    let unconfirmed = lease
        .begin_effect("mcp:billing:charge")
        .expect("lease must issue guard")
        .mark_unconfirmed("  transport closed mid-response  ");
    assert_eq!(unconfirmed.effect_id(), "mcp:billing:charge");
    assert!(unconfirmed.is_unconfirmed());
    assert_eq!(
        unconfirmed.into_result(),
        Err(HostedEffectError::Unconfirmed {
            effect_id: "mcp:billing:charge".to_owned(),
            reason: "transport closed mid-response".to_owned(),
        })
    );
    assert!(lease.is_tainted());
    assert_eq!(lease.in_flight(), 0);

    let blank_reason_err = lease.mark_unconfirmed("webhook:notify", "   ");
    assert_eq!(
        blank_reason_err,
        HostedEffectError::Unconfirmed {
            effect_id: "webhook:notify".to_owned(),
            reason: "hosted effect ended without confirmation".to_owned(),
        }
    );
    assert_eq!(lease.unconfirmed_effects().len(), 2);
}

fn confirmed(effect_id: &str) -> HostedEffectOutcome {
    HostedEffectOutcome::Confirmed {
        effect_id: effect_id.to_owned(),
    }
}

#[tokio::test]
async fn drain_waits_for_all_active_calls_while_rejecting_new_ones() {
    let lease = HostedEffectLease::new(Duration::from_secs(30));
    let guard_one = lease
        .begin_effect("mcp:slow-a")
        .expect("lease must issue first guard");
    let guard_two = lease
        .begin_effect("mcp:slow-b")
        .expect("lease must issue second guard");
    assert_eq!(lease.in_flight(), 2);

    let (drain_done_tx, mut drain_done_rx) = oneshot::channel::<()>();
    let drain_lease = lease.clone();
    let drain_task = tokio::spawn(async move {
        drain_lease.drain().await;
        let _ = drain_done_tx.send(());
    });
    while !lease.is_draining() {
        tokio::task::yield_now().await;
    }
    tokio::task::yield_now().await;

    assert!(
        drain_done_rx.try_recv().is_err(),
        "drain must wait while in-flight guards remain active"
    );
    assert_eq!(
        lease
            .begin_effect("mcp:rejected-during-drain")
            .expect_err("draining lease must reject new effects"),
        HostedEffectError::Draining
    );
    assert_eq!(lease.in_flight(), 2);

    assert_eq!(guard_one.confirm(), confirmed("mcp:slow-a"));
    tokio::task::yield_now().await;
    assert_eq!(lease.in_flight(), 1);
    assert!(
        drain_done_rx.try_recv().is_err(),
        "drain must wait until the final active guard settles"
    );

    assert_eq!(guard_two.confirm(), confirmed("mcp:slow-b"));
    drain_task.await.expect("drain task must finish cleanly");
    assert_eq!(drain_done_rx.try_recv(), Ok(()));
    assert_eq!(lease.in_flight(), 0);
    assert!(!lease.is_tainted());
}

#[tokio::test]
async fn draining_empty_lease_returns_immediately_and_rejects_new_effects() {
    let lease = HostedEffectLease::new(Duration::from_secs(30));
    lease.drain().await;
    assert!(lease.is_draining());
    assert_eq!(
        lease
            .begin_effect("mcp:after-drain")
            .expect_err("drained lease must reject new effects"),
        HostedEffectError::Draining
    );
    assert_eq!(lease.in_flight(), 0);
}

#[tokio::test]
async fn drain_unblocks_and_taints_when_in_flight_task_is_cancelled() {
    let lease = HostedEffectLease::new(Duration::from_secs(30));
    let (entered_tx, entered_rx) = oneshot::channel::<()>();

    let worker_lease = lease.clone();
    let worker = tokio::spawn(async move {
        worker_lease
            .scope(async move {
                let _guard = HostedEffectLease::begin_current_effect("subagent:cancelled")
                    .expect("lease must issue guard");
                let _ = entered_tx.send(());
                std::future::pending::<()>().await;
            })
            .await;
    });

    entered_rx
        .await
        .expect("worker must enter hosted effect guard");
    assert_eq!(lease.in_flight(), 1);

    let drain_lease = lease.clone();
    let drain_task = tokio::spawn(async move {
        drain_lease.drain().await;
    });
    while !lease.is_draining() {
        tokio::task::yield_now().await;
    }

    worker.abort();
    let _ = worker.await;
    drain_task.await.expect("drain must complete after abort");

    assert_eq!(lease.in_flight(), 0);
    assert!(lease.is_tainted(), "aborted guard must taint lease");
    assert_eq!(
        lease.unconfirmed_effects(),
        vec![UnconfirmedEffect {
            effect_id: "subagent:cancelled".to_owned(),
            reason: "hosted effect guard dropped before confirmation".to_owned(),
        }]
    );
}

#[tokio::test]
async fn deadline_expiry_refuses_new_effects_and_drain_precedence_holds() {
    let active = HostedEffectLease::new(Duration::from_secs(30));
    assert!(!active.is_expired());
    assert!(active.remaining() > Duration::ZERO);
    let active_guard = active
        .begin_effect("mcp:before-expiry")
        .expect("guard before deadline must succeed");
    assert_eq!(active_guard.confirm(), confirmed("mcp:before-expiry"));
    assert_eq!(active.in_flight(), 0);
    assert!(!active.is_tainted());

    let immediate_expired = HostedEffectLease::with_deadline(Instant::now());
    assert!(immediate_expired.is_expired());
    assert_eq!(immediate_expired.remaining(), Duration::ZERO);
    assert_eq!(
        immediate_expired
            .begin_effect("mcp:at-deadline")
            .expect_err("expired lease must reject new effects"),
        HostedEffectError::DeadlineExceeded
    );
    assert_eq!(immediate_expired.in_flight(), 0);

    let short = HostedEffectLease::new(Duration::from_millis(5));
    tokio::time::sleep_until(short.deadline() + Duration::from_millis(2)).await;
    assert!(short.is_expired());
    assert_eq!(short.remaining(), Duration::ZERO);
    assert_eq!(
        short
            .begin_effect("mcp:after-deadline")
            .expect_err("elapsed deadline must reject new effects"),
        HostedEffectError::DeadlineExceeded
    );

    short.begin_drain();
    assert_eq!(
        short
            .begin_effect("mcp:draining-after-expiry")
            .expect_err("draining lease must report draining"),
        HostedEffectError::Draining
    );
}

#[test]
fn unconfirmed_taint_outranks_drain_and_deadline_and_max_ttl_does_not_panic() {
    let expired = HostedEffectLease::with_deadline(Instant::now());
    expired.begin_drain();
    let _ = expired.mark_unconfirmed("mcp:tainted-after-drain", "dropped");
    assert_eq!(
        expired
            .begin_effect("mcp:retry-after-taint")
            .expect_err("unconfirmed taint must outrank draining and deadline"),
        HostedEffectError::Unconfirmed {
            effect_id: "mcp:tainted-after-drain".to_owned(),
            reason: "dropped".to_owned(),
        }
    );
    let max_ttl = HostedEffectLease::new(Duration::MAX);
    assert!(!max_ttl.is_expired());
    let saturated = HostedEffectLease::new(Duration::from_secs(30));
    saturated
        .inner
        .flight_state
        .store(COUNT_MASK, Ordering::SeqCst);
    assert_eq!(
        saturated
            .begin_effect("mcp:saturated")
            .expect_err("saturated in-flight counter must refuse"),
        HostedEffectError::Draining
    );
}

#[tokio::test]
async fn unconfirmed_records_are_bounded_normalized_and_fail_closed_when_tainted() {
    let lease = HostedEffectLease::new(Duration::from_secs(30));

    let blank_id_err = lease.mark_unconfirmed("   ", "disconnect");
    assert_eq!(
        blank_id_err,
        HostedEffectError::Unconfirmed {
            effect_id: "<unnamed>".to_owned(),
            reason: "disconnect".to_owned(),
        }
    );

    for idx in 0..(MAX_UNCONFIRMED_RECORDS + 5) {
        let _ = lease.mark_unconfirmed(format!("  effect:{idx}  "), "timeout");
    }
    assert!(lease.is_tainted(), "capped lease must remain tainted");
    let records = lease.unconfirmed_effects();
    assert_eq!(records.len(), MAX_UNCONFIRMED_RECORDS);
    assert_eq!(records[0].effect_id, "<unnamed>");
    assert_eq!(records[1].effect_id, "effect:0");

    // Simulate a poisoned/empty unconfirmed store while the atomic taint flag is set:
    // ensure_untainted must fail closed rather than returning Ok(()).
    let orphan_tainted = HostedEffectLease::new(Duration::from_secs(30));
    orphan_tainted
        .inner
        .flight_state
        .fetch_or(TAINTED_BIT, Ordering::SeqCst);
    assert!(orphan_tainted.unconfirmed_effects().is_empty());
    assert_eq!(
        orphan_tainted
            .ensure_untainted()
            .expect_err("tainted lease with empty detail store must fail closed"),
        HostedEffectError::Unconfirmed {
            effect_id: "<unknown>".to_owned(),
            reason: "hosted effect ended without confirmation".to_owned(),
        }
    );
}
