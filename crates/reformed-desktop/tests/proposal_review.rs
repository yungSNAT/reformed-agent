//! Headless egui_kittest tests for PR M2 plain-text skill proposal review panel and DesktopApp RPC wiring.

#[allow(dead_code)]
#[path = "support/chat_helpers.rs"]
mod chat_helpers;
#[allow(dead_code)]
#[path = "support/fake.rs"]
mod fake;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chat_helpers::{ready_with_epoch, rpc_error, rpc_reply, token, wait_until};
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use fake::{Behaviour, Fake, Log, Ws};
use futures::{SinkExt, StreamExt};
use reformed_desktop::app::{
    apply_proposal_outcome, proposal_get_rpc_params, proposal_mutation_rpc_params, DesktopApp,
    ProposalRpcOutcome,
};
use reformed_desktop::bridge::{Bridge, Status, MAX_NOTIFICATIONS};
use reformed_desktop::client::{Client, Options};
use reformed_desktop::proposal_review::{
    sanitize_plain_text, show_proposal_review_panel, ProposalDetailView, ProposalReviewAction,
    ProposalReviewState, ProposalSummaryItem,
};
use reformed_desktop::ui::{AppState, Screen, UiAction};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

struct PanelHarnessState {
    review: ProposalReviewState,
    last_action: Option<ProposalReviewAction>,
}

fn render_panel(ui: &mut eframe::egui::Ui, state: &mut PanelHarnessState) {
    if let Some(action) = show_proposal_review_panel(ui, &state.review) {
        state.last_action = Some(action);
    }
}

#[test]
fn plain_text_proposal_panel_gates_approve_on_full_diff_and_sanitizes_output() {
    let item = ProposalSummaryItem {
        proposal_id: "p-01".into(),
        target_skill_id: "skill-a".into(),
        // Intentionally multibyte to verify safe char-boundary prefixing never panics.
        revision_sha256: "éééééééééééé0123456789".into(),
        original_sha256: None,
        proposed_sha256: "1111".into(),
    };
    let raw_diff = "--- /dev/null\n+++ b/SKILL.md\n+<script>alert(1)</script>\u{202E}rlo\u{2066}iso\u{2028}ls\u{2029}ps";
    let expected_diff = sanitize_plain_text(raw_diff);
    assert!(expected_diff.contains("<script>alert(1)</script>"));
    assert!(expected_diff.contains("\\u{202e}"));
    assert!(expected_diff.contains("\\u{2066}"));
    assert!(expected_diff.contains("\\u{2028}"));
    assert!(expected_diff.contains("\\u{2029}"));

    let state = PanelHarnessState {
        review: ProposalReviewState {
            items: vec![item.clone()],
            next_cursor: Some("p-01".into()),
            selected: Some(ProposalDetailView {
                summary: item.clone(),
                unified_diff: raw_diff.into(),
                truncated: true,
                next_offset: Some(64),
            }),
            busy: false,
            last_error: Some("stale\u{202E}err\u{2028}line".into()),
        },
        last_action: None,
    };

    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(render_panel, state);
    harness.run();

    assert!(harness
        .query_by_label("Diff truncated — load full diff before approving.")
        .is_some());
    assert!(harness
        .query_by_label("Proposal error: stale\\u{202e}err\\u{2028}line")
        .is_some());
    assert!(harness.query_by_label(expected_diff.as_str()).is_some());

    // Approve MUST stay disabled while truncated; clicking it emits no Approve action.
    harness.get_by_label("Approve").click();
    harness.run();
    assert_eq!(harness.state().last_action, None);

    // Load more diff emits LoadMoreDiff against the exact same revision & offset.
    harness.get_by_label("Load more diff").click();
    harness.run();
    assert_eq!(
        harness.state().last_action,
        Some(ProposalReviewAction::LoadMoreDiff {
            proposal_id: "p-01".into(),
            revision_sha256: item.revision_sha256.clone(),
            offset: 64,
        })
    );

    // Reject remains available even while truncated.
    harness.get_by_label("Reject").click();
    harness.run();
    assert_eq!(
        harness.state().last_action,
        Some(ProposalReviewAction::Reject {
            proposal_id: "p-01".into(),
            revision_sha256: item.revision_sha256.clone(),
        })
    );

    // Once the full diff is loaded (truncated == false), Approve becomes enabled and fires.
    assert!(harness.state_mut().review.append_diff_chunk(
        &item.revision_sha256,
        "\n+end",
        false,
        None
    ));
    harness.state_mut().last_action = None;
    harness.run();
    harness.get_by_label("Approve").click();
    harness.run();
    assert_eq!(
        harness.state().last_action,
        Some(ProposalReviewAction::Approve {
            proposal_id: "p-01".into(),
            revision_sha256: item.revision_sha256.clone(),
        })
    );
}

#[test]
fn late_rpc_outcome_cannot_overwrite_newer_selection_and_params_bind_revision() {
    let params = proposal_get_rpc_params("p-1", "rev-1", 128);
    assert_eq!(params["expected_revision_sha256"], "rev-1");
    assert_eq!(params["diff_offset"], 128);
    let mut_params = proposal_mutation_rpc_params("p-1", "rev-1");
    assert_eq!(mut_params["expected_revision_sha256"], "rev-1");

    let item_a = ProposalSummaryItem {
        proposal_id: "p-a".into(),
        target_skill_id: "skill-a".into(),
        revision_sha256: "rev-a".into(),
        original_sha256: None,
        proposed_sha256: "ha".into(),
    };
    let item_b = ProposalSummaryItem {
        proposal_id: "p-b".into(),
        target_skill_id: "skill-b".into(),
        revision_sha256: "rev-b".into(),
        original_sha256: None,
        proposed_sha256: "hb".into(),
    };
    let mut state = ProposalReviewState::default();
    // Newer selection B (seq 2) lands first.
    assert!(apply_proposal_outcome(
        &mut state,
        2,
        ProposalRpcOutcome::Get {
            req_seq: 2,
            append_diff: false,
            expected_revision_sha256: Some("rev-b".into()),
            result: Ok(ProposalDetailView {
                summary: item_b.clone(),
                unified_diff: "+b".into(),
                truncated: false,
                next_offset: None,
            }),
        },
    ));
    // Late out-of-order response for older selection A (seq 1) is dropped.
    assert!(!apply_proposal_outcome(
        &mut state,
        2,
        ProposalRpcOutcome::Get {
            req_seq: 1,
            append_diff: false,
            expected_revision_sha256: Some("rev-a".into()),
            result: Ok(ProposalDetailView {
                summary: item_a,
                unified_diff: "+a".into(),
                truncated: false,
                next_offset: None,
            }),
        },
    ));
    assert_eq!(state.selected.as_ref().unwrap().summary.proposal_id, "p-b");
    assert!(!state.append_diff_chunk("rev-a", "+stale", false, None));
}

#[test]
fn empty_and_busy_states_render_cleanly() {
    let empty = PanelHarnessState {
        review: ProposalReviewState::default(),
        last_action: None,
    };
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(render_panel, empty);
    harness.run();
    assert!(harness
        .query_by_label("No pending skill proposals.")
        .is_some());

    // append_diff_chunk returns false when no proposal is selected.
    assert!(!harness
        .state_mut()
        .review
        .append_diff_chunk("rev-none", "+x", false, None));

    // Busy state renders "Working..." indicator.
    let item = ProposalSummaryItem {
        proposal_id: "p-busy".into(),
        target_skill_id: "skill-busy".into(),
        revision_sha256: "rev-busy".into(),
        original_sha256: None,
        proposed_sha256: "hb".into(),
    };
    let busy_state = PanelHarnessState {
        review: ProposalReviewState {
            items: vec![item.clone()],
            next_cursor: None,
            selected: Some(ProposalDetailView {
                summary: item,
                unified_diff: "+busy".into(),
                truncated: false,
                next_offset: None,
            }),
            busy: true,
            last_error: None,
        },
        last_action: None,
    };
    let mut busy_harness = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(render_panel, busy_state);
    busy_harness.run();
    assert!(busy_harness.query_by_label("Working...").is_some());
}

fn proposals_rpc_script(
    mut ws: Ws,
    _log: Log,
    _conn_num: usize,
) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(async move {
        ws.send(ready_with_epoch("ep-proposals")).await.unwrap();
        let mut list_calls = 0usize;
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let req: Value = serde_json::from_str(text.as_str()).unwrap();
            let id = &req["id"];
            let method = req["method"].as_str().unwrap();
            let params = &req["params"];
            match method {
                "session.create" => {
                    ws.send(rpc_reply(id, json!({ "session_id": "sess-p1" })))
                        .await
                        .unwrap();
                }
                "skills.proposals.list" => {
                    list_calls += 1;
                    match params.get("cursor").and_then(Value::as_str) {
                        None if list_calls == 1 => {
                            ws.send(rpc_reply(
                                id,
                                json!({
                                    "items": [{
                                        "proposal_id": "p-1",
                                        "target_skill_id": "skill-a",
                                        "revision_sha256": "rev-1",
                                        "original_sha256": "orig-1",
                                        "proposed_sha256": "prop-1"
                                    }],
                                    "next_cursor": "p-1"
                                }),
                            ))
                            .await
                            .unwrap();
                        }
                        Some("p-1") => {
                            ws.send(rpc_reply(
                                id,
                                json!({
                                    "items": [{
                                        "proposal_id": "p-2",
                                        "target_skill_id": "skill-b",
                                        "revision_sha256": "rev-2",
                                        "original_sha256": null,
                                        "proposed_sha256": "prop-2"
                                    }],
                                    "next_cursor": null
                                }),
                            ))
                            .await
                            .unwrap();
                        }
                        Some("err-list") => {
                            ws.send(rpc_error(id, 4500, "list failed")).await.unwrap();
                        }
                        Some("bad-list") => {
                            ws.send(rpc_reply(id, json!({ "wrong": 1 }))).await.unwrap();
                        }
                        _ => {
                            // Refresh returns empty list cleanly.
                            ws.send(rpc_reply(id, json!({ "items": [], "next_cursor": null })))
                                .await
                                .unwrap();
                        }
                    }
                }
                "skills.proposals.get" => {
                    let pid = params["proposal_id"].as_str().unwrap_or("");
                    let off = params["diff_offset"].as_u64().unwrap_or(0);
                    match pid {
                        "p-1" if off == 0 => {
                            ws.send(rpc_reply(
                                id,
                                json!({
                                    "summary": {
                                        "proposal_id": "p-1",
                                        "target_skill_id": "skill-a",
                                        "revision_sha256": "rev-1",
                                        "original_sha256": "orig-1",
                                        "proposed_sha256": "prop-1"
                                    },
                                    "unified_diff": "+part1\n",
                                    "truncated": true,
                                    "next_offset": 7
                                }),
                            ))
                            .await
                            .unwrap();
                        }
                        "p-1" => {
                            ws.send(rpc_reply(
                                id,
                                json!({
                                    "summary": {
                                        "proposal_id": "p-1",
                                        "target_skill_id": "skill-a",
                                        "revision_sha256": "rev-1",
                                        "original_sha256": "orig-1",
                                        "proposed_sha256": "prop-1"
                                    },
                                    "unified_diff": "+part2",
                                    "truncated": false,
                                    "next_offset": null
                                }),
                            ))
                            .await
                            .unwrap();
                        }
                        "p-2" => {
                            ws.send(rpc_reply(
                                id,
                                json!({
                                    "summary": {
                                        "proposal_id": "p-2",
                                        "target_skill_id": "skill-b",
                                        "revision_sha256": "rev-2",
                                        "original_sha256": null,
                                        "proposed_sha256": "prop-2"
                                    },
                                    "unified_diff": "+p2",
                                    "truncated": false,
                                    "next_offset": null
                                }),
                            ))
                            .await
                            .unwrap();
                        }
                        "p-bad" => {
                            ws.send(rpc_reply(id, json!({ "summary": {} })))
                                .await
                                .unwrap();
                        }
                        "p-nodiff" => {
                            ws.send(rpc_reply(
                                id,
                                json!({
                                    "summary": {
                                        "proposal_id": "p-nodiff",
                                        "target_skill_id": "s",
                                        "revision_sha256": "r",
                                        "proposed_sha256": "p"
                                    }
                                }),
                            ))
                            .await
                            .unwrap();
                        }
                        "p-stall" => {
                            // Never reply so wait_rpc_reply hits bounded timeout.
                        }
                        _ => {
                            ws.send(rpc_error(id, 4004, "not found")).await.unwrap();
                        }
                    }
                }
                "skills.proposals.approve" => {
                    ws.send(rpc_reply(id, json!({ "status": "applied" })))
                        .await
                        .unwrap();
                }
                "skills.proposals.reject" => {
                    let pid = params["proposal_id"].as_str().unwrap_or("");
                    if pid == "p-err-rej" {
                        ws.send(rpc_error(id, 4090, "stale rev")).await.unwrap();
                    } else {
                        ws.send(rpc_reply(id, json!({ "status": "rejected" })))
                            .await
                            .unwrap();
                    }
                }
                _ => {}
            }
        }
    })
}

#[test]
fn desktop_app_drives_proposal_rpc_lifecycle_ui_navigation_and_disconnected_errors() {
    // 1. Disconnected bridge covers all three "Gateway is not connected." paths.
    let mut disc = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(|_cc| DesktopApp::new(AppState::default(), false));
    for act in [
        UiAction::RefreshProposals,
        UiAction::ProposalReview(ProposalReviewAction::Select {
            proposal_id: "p-1".into(),
            revision_sha256: "rev-1".into(),
        }),
        UiAction::ProposalReview(ProposalReviewAction::Approve {
            proposal_id: "p-1".into(),
            revision_sha256: "rev-1".into(),
        }),
    ] {
        disc.state_mut().state_mut().actions.push(act);
        disc.step();
        assert_eq!(
            disc.state_mut().state_mut().proposals.last_error.as_deref(),
            Some("Gateway is not connected.")
        );
    }

    // 2. Live bridge drives full Home -> Proposals -> LoadMore -> Select -> LoadMoreDiff -> Approve -> Reject -> errors -> timeout -> Refresh -> Back.
    let fake = Fake::start(Behaviour::default(), proposals_rpc_script);
    let (client, events) = Client::with_options(Options::default(), || {});
    let bridge = Bridge::from_client(
        client,
        events,
        MAX_NOTIFICATIONS,
        Arc::new(|_| {}),
        Arc::new(|| {}),
    );
    bridge.select_run(1);
    bridge.connect(fake.addr, token(), 1);
    wait_until("connected", || {
        matches!(bridge.status(), Status::Connected { .. })
    });

    let bridge_slot = Arc::new(Mutex::new(Some(bridge)));
    let bridge_for_app = Arc::clone(&bridge_slot);
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            DesktopApp::build_from(&cc.egui_ctx, None, None, false)
                .with_bridge(bridge_for_app.lock().unwrap().take().unwrap())
                .with_verify_timeout(Duration::from_millis(80))
        });

    let wait_idle = |h: &mut Harness<'_, DesktopApp>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            h.step();
            if !h.state_mut().state_mut().proposals.busy {
                break;
            }
            assert!(Instant::now() < deadline, "proposals stayed busy");
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    // Navigate from Home to Proposals screen via the Proposals button.
    harness.step();
    harness.get_by_label("Proposals").click();
    harness.step();
    assert_eq!(harness.state_mut().state_mut().screen, Screen::Proposals);
    wait_idle(&mut harness);
    assert_eq!(harness.state_mut().state_mut().proposals.items.len(), 1);

    // Load more appends page 2.
    harness.get_by_label("Load more").click();
    harness.step();
    wait_idle(&mut harness);
    assert_eq!(harness.state_mut().state_mut().proposals.items.len(), 2);

    // Select item p-1 (truncated diff), then click Load more diff, then Approve.
    harness.get_by_label("skill-a (p-1)").click();
    harness.step();
    wait_idle(&mut harness);
    assert!(
        harness
            .state_mut()
            .state_mut()
            .proposals
            .selected
            .as_ref()
            .unwrap()
            .truncated
    );

    harness.get_by_label("Load more diff").click();
    harness.step();
    wait_idle(&mut harness);
    let sel = harness
        .state_mut()
        .state_mut()
        .proposals
        .selected
        .as_ref()
        .unwrap();
    assert!(!sel.truncated);
    assert_eq!(sel.unified_diff, "+part1\n+part2");

    harness.get_by_label("Approve").click();
    harness.step();
    wait_idle(&mut harness);
    assert!(harness.state_mut().state_mut().proposals.selected.is_none());
    assert_eq!(harness.state_mut().state_mut().proposals.items.len(), 1);

    // Select p-2 and Reject it.
    harness.get_by_label("skill-b (p-2)").click();
    harness.step();
    wait_idle(&mut harness);
    harness.get_by_label("Reject").click();
    harness.step();
    wait_idle(&mut harness);
    assert!(harness.state_mut().state_mut().proposals.items.is_empty());

    // Error & malformed payload & timeout paths for list, get and mutate.
    for act in [
        UiAction::ProposalReview(ProposalReviewAction::LoadMore {
            cursor: "err-list".into(),
        }),
        UiAction::ProposalReview(ProposalReviewAction::LoadMore {
            cursor: "bad-list".into(),
        }),
        UiAction::ProposalReview(ProposalReviewAction::Select {
            proposal_id: "p-bad".into(),
            revision_sha256: "r".into(),
        }),
        UiAction::ProposalReview(ProposalReviewAction::Select {
            proposal_id: "p-nodiff".into(),
            revision_sha256: "r".into(),
        }),
        UiAction::ProposalReview(ProposalReviewAction::Select {
            proposal_id: "p-missing".into(),
            revision_sha256: "r".into(),
        }),
        UiAction::ProposalReview(ProposalReviewAction::Select {
            proposal_id: "p-stall".into(),
            revision_sha256: "r".into(),
        }),
        UiAction::ProposalReview(ProposalReviewAction::Reject {
            proposal_id: "p-err-rej".into(),
            revision_sha256: "r".into(),
        }),
    ] {
        harness.state_mut().state_mut().actions.push(act);
        harness.step();
        wait_idle(&mut harness);
        assert!(harness
            .state_mut()
            .state_mut()
            .proposals
            .last_error
            .is_some());
    }

    // Refresh button and Back button return to Home screen.
    harness.get_by_label("Refresh").click();
    harness.step();
    wait_idle(&mut harness);
    assert!(harness
        .state_mut()
        .state_mut()
        .proposals
        .last_error
        .is_none());
    harness.get_by_label("Back").click();
    harness.step();
    assert_eq!(harness.state_mut().state_mut().screen, Screen::Home);
}
