// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What the gateway's answers and events do to the recorded turn, and which message a Stop names.

use serde_json::json;
use tempfile::TempDir;

use crate::recovery::EARLY_COMPLETIONS;
use crate::recovery::Outcome;
use crate::recovery::TurnLedger;
use crate::recovery::TurnRecord;
use crate::recovery::assess::Running;
use crate::recovery::record::OWNED_RECORD;
use crate::rpc::GatewayNotification;
use crate::rpc::RpcError;

use super::complete;
use super::is_held;
use super::owned_state;
use super::settle;

#[test]
fn the_submit_reply_settles_refused_and_finished_turns_only() {
    let home = TempDir::new().expect("tempdir");
    let state = owned_state(home.path());
    let path = home.path().join(OWNED_RECORD);
    let ledger = TurnLedger::default();
    ledger
        .begin(&state, "s-1", "sub-1", Some("e"))
        .expect("records");
    ledger.settle_submit("sub-1", &Err(RpcError::Timeout));
    assert!(
        path.exists(),
        "an unanswered submit leaves the outcome unknown"
    );
    ledger.settle_submit(
        "sub-1",
        &Ok(json!({ "status": "started", "admission_id": "adm-1" })),
    );
    let admission = ledger.lock().as_ref().and_then(|t| t.admission_id.clone());
    assert_eq!(admission.as_deref(), Some("adm-1"));
    ledger.settle_submit("sub-1", &Ok(json!({ "status": "terminal" })));
    assert!(!path.exists() && !is_held(&ledger));

    ledger
        .begin(&state, "s-1", "sub-2", Some("e"))
        .expect("records");
    let refused = RpcError::Rpc {
        code: 4000,
        message: "refused".to_owned(),
    };
    ledger.settle_submit("sub-2", &Err(refused));
    assert!(
        !path.exists() && !is_held(&ledger),
        "a refused turn never ran"
    );
}

/// A ledger holding `sub-1` in `s-1`, with the gateway's answer applied when there is one.
fn sent_to(home: &TempDir, status: Option<&str>) -> TurnLedger {
    let ledger = TurnLedger::default();
    ledger
        .begin(&owned_state(home.path()), "s-1", "sub-1", Some("e"))
        .expect("records");
    if let Some(status) = status {
        let ack = json!({ "status": status, "admission_id": "adm-1" });
        ledger.settle_submit("sub-1", &Ok(ack));
    }
    ledger
}

#[test]
fn stop_names_only_this_windows_running_message() {
    let ours = Some("sub-1".to_owned());
    assert_eq!(TurnLedger::default().stop_target("s-1"), None, "not sent");

    let home = TempDir::new().expect("tempdir");
    let ledger = sent_to(&home, None);
    assert_eq!(ledger.stop_target("s-1"), None, "not acknowledged yet");

    let home = TempDir::new().expect("tempdir");
    let ledger = sent_to(&home, Some("started"));
    assert_eq!(ledger.stop_target("s-1"), ours);
    assert_eq!(ledger.stop_target("s-2"), None, "another chat");
    ledger.complete(&complete("s-1", Some("adm-1")));
    assert_eq!(ledger.stop_target("s-1"), None, "the turn ended");
}

#[test]
fn stop_names_a_message_that_waited_once_it_is_answered() {
    let start = |admission: Option<&str>| GatewayNotification {
        kind: "message.start".to_owned(),
        ..complete("s-1", admission)
    };
    let home = TempDir::new().expect("tempdir");
    let ledger = sent_to(&home, Some("queued"));
    for other in [None, Some("adm-0")] {
        ledger.started(&start(other));
        assert_eq!(ledger.stop_target("s-1"), None, "{other:?} runs");
    }
    ledger.started(&start(Some("adm-1")));
    assert_eq!(ledger.stop_target("s-1").as_deref(), Some("sub-1"));

    // What started before the acknowledgement counts only if it is this message.
    for (first, target) in [("adm-1", Some("sub-1")), ("adm-0", None)] {
        let home = TempDir::new().expect("tempdir");
        let early = sent_to(&home, None);
        early.started(&start(Some(first)));
        let queued = json!({ "status": "queued", "admission_id": "adm-1" });
        early.settle_submit("sub-1", &Ok(queued));
        assert_eq!(early.stop_target("s-1").as_deref(), target, "{first}");
    }
    TurnLedger::default().started(&start(Some("adm-1")));
}

#[test]
fn a_late_acknowledgement_says_whether_the_message_still_waits() {
    for (queued, target) in [(true, None), (false, Some("sub-1"))] {
        let home = TempDir::new().expect("tempdir");
        let ledger = sent_to(&home, None);
        let sent = TurnRecord {
            profile: String::new(),
            session_id: "s-1".to_owned(),
            submission_id: "sub-1".to_owned(),
            gateway_epoch: Some("e".to_owned()),
        };
        let running = Outcome::Interrupted {
            prompt: "hello".to_owned(),
            running: Some(Running {
                admission_id: "adm-1".to_owned(),
                queued,
                streamed: None,
            }),
        };
        ledger.settle_unanswered(&sent, running);
        assert_eq!(ledger.stop_target("s-1").as_deref(), target);
    }
}

#[test]
fn only_the_recorded_turns_completion_retires_it() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(OWNED_RECORD);
    let ledger = TurnLedger::default();
    ledger.dismiss().expect("nothing held dismisses");
    ledger
        .begin(&owned_state(home.path()), "s-1", "sub-1", Some("e"))
        .expect("records");
    ledger.settle_submit(
        "sub-1",
        &Ok(json!({ "status": "started", "admission_id": "adm-1" })),
    );
    ledger.complete(&complete("s-2", Some("adm-1")));
    ledger.complete(&complete("s-1", Some("adm-other")));
    ledger.complete(&complete("s-1", None));
    assert!(path.exists() && is_held(&ledger));
    ledger.complete(&complete("s-1", Some("adm-1")));
    assert!(!path.exists() && !is_held(&ledger));
}

#[test]
fn a_completion_before_the_acknowledgement_retires_only_a_matching_turn() {
    let home = TempDir::new().expect("tempdir");
    let state = owned_state(home.path());
    let path = home.path().join(OWNED_RECORD);
    let ledger = TurnLedger::default();
    ledger
        .begin(&state, "s-1", "sub-1", Some("e"))
        .expect("records");
    ledger.complete(&complete("s-1", None));
    ledger.complete(&complete("s-1", Some("adm-other")));
    ledger.settle_submit(
        "sub-1",
        &Ok(json!({ "status": "queued", "admission_id": "adm-1" })),
    );
    assert!(path.exists(), "another client's turn finished, not ours");
    ledger.complete(&complete("s-1", Some("adm-1")));
    assert!(!path.exists());

    ledger
        .begin(&state, "s-1", "sub-2", Some("e"))
        .expect("records");
    ledger.complete(&complete("s-1", Some("adm-2")));
    ledger.complete(&complete("s-1", Some("adm-other")));
    assert!(path.exists(), "the admission is not known yet");
    ledger.settle_submit(
        "sub-2",
        &Ok(json!({ "status": "started", "admission_id": "adm-2" })),
    );
    assert!(
        !path.exists() && !is_held(&ledger),
        "a later completion does not hide ours"
    );

    ledger
        .begin(&state, "s-1", "sub-3", Some("e"))
        .expect("records");
    for n in 0..=EARLY_COMPLETIONS {
        ledger.complete(&complete("s-1", Some(format!("adm-{n}").as_str())));
    }
    let remembered = ledger.lock().as_ref().map(|turn| turn.completed.len());
    assert_eq!(remembered, Some(EARLY_COMPLETIONS), "the memory is bounded");
}

#[test]
fn a_record_whose_turn_cannot_finish_here_ignores_replies_and_completions() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(OWNED_RECORD);
    let (ledger, _) = settle(home.path(), Outcome::Unknown);
    ledger.settle_submit("sub-1", &Ok(json!({ "status": "terminal" })));
    ledger.complete(&complete("s-1", None));
    assert!(path.exists() && is_held(&ledger));
    let err = ledger
        .begin(&owned_state(home.path()), "s-1", "sub-2", Some("e"))
        .expect_err("nothing would send a held message");
    assert!(err.contains("previous reply"), "{err}");
}
