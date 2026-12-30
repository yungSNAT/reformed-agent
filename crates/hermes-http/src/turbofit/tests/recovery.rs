// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use tokio::time::Instant;

#[tokio::test]
async fn rejected_demand_never_starts_background_work() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    device.capacity(1500, 200);
    assert_eq!(
        controller.request(request()).await.unwrap_err(),
        "no measured preset fits"
    );
    device.capacity(20_000, 10_000);
    for _ in 0..4 {
        controller.tick().await.unwrap();
    }
    let state = device.state();
    assert_eq!((state.samples, state.catalogues), (1, 1));
    assert!(state.log.is_empty());
    server.abort();
}

#[tokio::test]
async fn one_snapshot_scans_all_candidates_and_a_second_confirms_the_winner() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    device.capacity(3024, 0);
    assert_eq!(controller.request(request()).await.unwrap(), CPU);
    let state = device.state();
    assert_eq!((state.samples, state.catalogues), (2, 2));
    assert_eq!(state.log, ["load mercury-64"]);
    server.abort();
}

#[tokio::test]
async fn sustained_recovery_starts_over_when_telemetry_goes_missing() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    device.capacity(7024, 5512);
    assert_eq!(controller.request(request()).await.unwrap(), LOW);
    device.capacity(20_000, 10_000);
    controller.tick().await.unwrap();
    assert_eq!(controller.status()["recovery_samples"], 1);
    device.state().memory = None;
    assert_eq!(
        controller.tick().await.unwrap_err(),
        "available memory is unknown"
    );
    assert_eq!(controller.status()["recovery_samples"], 0);
    assert!(device.state().active.is_none());
    assert!(controller.status()["main"][0]["fits_memory"].is_null());
    device.capacity(20_000, 10_000);
    assert_eq!(
        controller.tick().await.unwrap_err(),
        "waiting for sustained headroom"
    );
    assert!(device.state().active.is_none());
    controller.tick().await.unwrap();
    assert_eq!(device.state().active.as_deref(), Some(HIGH));
    assert!(controller.status()["error"].is_null());
    server.abort();
}

#[tokio::test]
async fn a_failed_child_cannot_repeatedly_displace_a_healthy_model() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    device.state().failed.push(HIGH.into());
    let start = Instant::now();
    assert_eq!(controller.request(request()).await.unwrap(), LOW);
    device.state().failed.clear();
    let retry_at = controller.next_retry().unwrap();
    let failed_at = retry_at - Duration::from_secs(60);
    assert!((start..=Instant::now()).contains(&failed_at));
    for seconds in [1, 5, 55, 59] {
        controller
            .tick_at(failed_at + Duration::from_secs(seconds))
            .await
            .unwrap();
    }
    assert_eq!(controller.status()["main"][0]["retry_pending"], true);
    assert_eq!(device.state().log, ["load atlas-128", "load atlas-64"]);
    controller.tick_at(retry_at).await.unwrap();
    assert_eq!(controller.status()["main"][0]["retry_pending"], false);
    assert_eq!(device.state().active.as_deref(), Some(LOW));
    controller
        .tick_at(retry_at + Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(device.state().active.as_deref(), Some(HIGH));
    server.abort();
}

#[tokio::test]
async fn rejects_an_unexpected_footprint_before_dispatch() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    device.capacity(7024, 8512);
    device.state().load_penalty = 1;
    assert_eq!(controller.request(request()).await.unwrap(), LOW);
    assert_eq!(
        device.state().log,
        ["load atlas-128", "unload atlas-128", "load atlas-64"]
    );
    server.abort();
}

#[tokio::test]
async fn a_sudden_loss_of_gpu_memory_skips_every_remaining_gpu_preset() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    assert_eq!(controller.request(request()).await.unwrap(), HIGH);
    device.capacity(20_000, 200);
    controller.tick().await.unwrap();
    assert_eq!(
        device.state().log,
        ["load atlas-128", "unload atlas-128", "load mercury-64"]
    );
    assert_eq!(device.state().active.as_deref(), Some(CPU));
    server.abort();
}

#[tokio::test]
async fn an_unconfirmed_release_blocks_all_replacements() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    controller.request(request()).await.unwrap();
    device.state().refuses_release = true;
    device.capacity(20_000, 6500);
    assert_eq!(
        controller.tick().await.unwrap_err(),
        "router did not release the preset"
    );
    assert_eq!(device.state().active.as_deref(), Some(HIGH));
    assert_eq!(device.state().log.len(), 2);
    device.state().refuses_release = false;
    controller.tick().await.unwrap();
    assert_eq!(device.state().active.as_deref(), Some(LOW));
    server.abort();
}

#[tokio::test]
async fn a_long_response_is_not_idle_until_it_finishes() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    controller.request(request()).await.unwrap();
    let start = Instant::now();
    let finish = start + Duration::from_secs(600);
    controller.completed(finish);
    controller.completed(start);
    controller
        .tick_at(finish + Duration::from_secs(299))
        .await
        .unwrap();
    assert_eq!(device.state().active.as_deref(), Some(HIGH));
    controller
        .tick_at(finish + Duration::from_secs(300))
        .await
        .unwrap();
    assert!(device.state().active.is_none());
    server.abort();
}

#[tokio::test]
async fn idle_timeout_checks_ownership_and_does_not_wake_up_again() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    controller.request(request()).await.unwrap();
    let now = Instant::now();
    controller
        .tick_at(now + Duration::from_secs(299))
        .await
        .unwrap();
    assert_eq!(device.state().active.as_deref(), Some(HIGH));
    controller
        .tick_at(now + Duration::from_secs(300))
        .await
        .unwrap();
    controller.tick().await.unwrap();
    assert!(controller.status()["active"].is_null());
    assert_eq!(device.state().log, ["load atlas-128", "unload atlas-128"]);
    controller.request(request()).await.unwrap();
    device.state().active = Some("peer".into());
    assert!(controller.release().await.is_err());
    assert_eq!(device.state().active.as_deref(), Some("peer"));
    assert_eq!(device.state().log.len(), 3);
    server.abort();
}

#[tokio::test]
async fn loader_attempts_no_more_than_three_presets_per_decision() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    Arc::get_mut(&mut controller.config).unwrap().models[2].auxiliary = false;
    device.state().failed = vec![HIGH.into(), LOW.into(), CPU.into()];
    let error = controller.request(request()).await.unwrap_err();
    assert_eq!(error, "router declined the model change");
    assert_eq!(
        device.state().log,
        ["load atlas-128", "load atlas-64", "load mercury-64"]
    );
    assert_eq!(device.state().catalogues, 3);
    assert_eq!(controller.status()["yielded"], true);
    server.abort();
}

#[tokio::test]
async fn observes_external_unloads_but_never_adopts_changed_contexts() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    controller.request(request()).await.unwrap();
    device.state().stale = Some(HIGH.into());
    let error = controller.request(request()).await.unwrap_err();
    assert_eq!(error, "active preset changed outside TurboFit");
    device.state().active = None;
    device.state().stale = None;
    assert_eq!(controller.request(request()).await.unwrap(), HIGH);
    assert_eq!(device.state().log, ["load atlas-128", "load atlas-128"]);
    server.abort();
}

#[tokio::test]
async fn a_spike_during_unload_cannot_skip_the_confirmed_upgrade() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    device.capacity(20_000, 500);
    assert_eq!(controller.request(request()).await.unwrap(), CPU);
    device.capacity(20_000, 6000);
    device.state().gpu_after_release = Some(10_000);
    controller.tick().await.unwrap();
    assert_eq!(device.state().active.as_deref(), Some(CPU));
    controller.tick().await.unwrap();
    assert_eq!(device.state().active.as_deref(), Some(LOW));
    assert_eq!(
        device.state().log,
        ["load mercury-64", "unload mercury-64", "load atlas-64"]
    );
    controller.tick().await.unwrap();
    assert_eq!(device.state().active.as_deref(), Some(LOW));
    controller.tick().await.unwrap();
    assert_eq!(device.state().active.as_deref(), Some(HIGH));
    server.abort();
}

#[tokio::test]
async fn an_unbudgeted_card_in_the_actual_allocation_rules_out_a_loaded_preset() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    device.state().high_allocation = Some(json!({
        "n_ctx":131072,
        "devices":[
            {"kind":"host","name":"Host","model":1024,"context":0,"compute":0},
            {"kind":"device","name":"CUDA1","model":1024,"context":0,"compute":0}
        ]
    }));
    assert_eq!(controller.request(request()).await.unwrap(), LOW);
    assert_eq!(
        device.state().log,
        ["load atlas-128", "unload atlas-128", "load atlas-64"]
    );
    server.abort();
}

#[tokio::test]
async fn a_different_upgrade_has_to_earn_its_own_recovery_samples() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    device.capacity(20_000, 500);
    assert_eq!(controller.request(request()).await.unwrap(), CPU);
    device.capacity(20_000, 6000);
    controller.tick().await.unwrap();
    device.capacity(20_000, 9000);
    controller.tick().await.unwrap();
    assert_eq!(device.state().active.as_deref(), Some(CPU));
    assert_eq!(controller.status()["recovery_samples"], 1);
    controller.tick().await.unwrap();
    assert_eq!(device.state().active.as_deref(), Some(HIGH));
    server.abort();
}

#[tokio::test]
async fn manual_choice_respects_context_and_cannot_displace_a_usable_resident() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    controller.request(request()).await.unwrap();
    controller
        .shift(Selection {
            pinned: Some("mercury".to_owned()),
            ..Selection::default()
        })
        .unwrap();
    let large = Demand {
        minimum: FLOOR + 1,
        ..request()
    };
    assert_eq!(
        controller.request(large).await.unwrap_err(),
        "no measured context fits this request"
    );
    assert_eq!(device.state().active.as_deref(), Some(HIGH));
    assert_eq!(controller.request(request()).await.unwrap(), CPU);
    assert_eq!(
        device.state().log,
        ["load atlas-128", "unload atlas-128", "load mercury-64"]
    );
    server.abort();
}

#[tokio::test]
async fn changing_roles_cannot_promote_a_resident_under_pressure() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    controller.request(request()).await.unwrap();
    device.capacity(20_000, 5000);
    let next = Demand {
        name: AUX.into(),
        ..request()
    };
    assert!(controller.request(next).await.is_err());
    assert_eq!(device.state().log, ["load atlas-128", "unload atlas-128"]);
    assert_eq!(controller.status()["yielded"], true);
    server.abort();
}
