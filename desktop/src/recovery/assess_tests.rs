// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Cases ported from the legacy desktop's recovery tests: the gateway's reply decides, and a
//! reply that disagrees with the record confirms nothing.

use serde_json::Value;
use serde_json::json;

use crate::markdown::MAX_INPUT_BYTES;
use crate::rpc::RpcError;

use super::super::TurnRecord;
use super::Outcome;
use super::Running;
use super::classify;

const EPOCH: &str = "epoch-a";

fn record(epoch: Option<&str>) -> TurnRecord {
    TurnRecord {
        profile: "home".to_owned(),
        session_id: "s-1".to_owned(),
        submission_id: "sub-1".to_owned(),
        gateway_epoch: epoch.map(str::to_owned),
    }
}

fn snapshot(pending: Value, submission: Value) -> Value {
    json!({
        "session_id": "s-1",
        "replay_epoch": EPOCH,
        "messages": [{ "role": "user", "content": "earlier" }],
        "running": true,
        "pending": pending,
        "submission": submission,
    })
}

fn admission(status: &str) -> Value {
    json!({
        "admission_id": "adm-1",
        "input_id": "sub-1",
        "status": status,
        "text": "run the tool",
        "streamed_text": "partial",
    })
}

fn receipt(status: &str, outcome: Option<&str>, error: Option<&str>) -> Value {
    json!({
        "input_id": "sub-1",
        "admission_id": "adm-1",
        "ref": { "session_id": "s-1" },
        "status": status,
        "outcome": outcome,
        "error": error,
        "unsaved_reply": "kept reply",
    })
}

fn outcome_of(saved: &TurnRecord, value: Value) -> Outcome {
    classify(saved, Ok(value), EPOCH).0
}

fn interrupted(running: Option<Running>) -> Outcome {
    Outcome::Interrupted {
        prompt: "run the tool".to_owned(),
        running,
    }
}

#[test]
fn a_running_turn_on_the_same_gateway_is_rejoined_without_resubmitting() {
    let shared = record(Some(EPOCH));
    let started = snapshot(
        json!([admission("started")]),
        receipt("started", None, None),
    );
    let (outcome, history) = classify(&shared, Ok(started), EPOCH);
    assert_eq!(
        outcome,
        interrupted(Some(Running {
            admission_id: "adm-1".to_owned(),
            queued: false,
            streamed: Some("partial".to_owned()),
        }))
    );
    let history = history.expect("a running turn streams into its session's history");
    assert_eq!(history.session_id, "s-1");
    assert!(history.running);

    let queued = snapshot(json!([admission("queued")]), Value::Null);
    assert_eq!(
        outcome_of(&shared, queued),
        interrupted(Some(Running {
            admission_id: "adm-1".to_owned(),
            queued: true,
            streamed: None,
        }))
    );
}

#[test]
fn a_restarted_gateway_restores_the_saved_transcript_once_without_rejoining() {
    let mut reply = snapshot(json!([admission("unknown")]), Value::Null);
    reply["running"] = json!(false);
    reply["messages"] = json!([
        {"role": "user", "content": "run the tool"},
        {"role": "assistant", "content": "partial reply"}
    ]);
    let (outcome, history) = classify(&record(Some("old")), Ok(reply), EPOCH);
    assert_eq!(outcome, interrupted(None));
    let history = history.expect("saved interrupted transcript");
    assert!(!history.running);
    assert_eq!(history.messages.len(), 2);
    assert_eq!(history.messages[0].content, "run the tool");
    assert_eq!(history.messages[1].content, "partial reply");
}

#[test]
fn an_interrupted_chat_is_not_restored_empty_or_whilst_something_else_runs_in_it() {
    let asked = json!([{"role": "user", "content": "run the tool"}]);
    for (running, messages) in [(false, json!([])), (true, asked)] {
        let mut reply = snapshot(json!([admission("unknown")]), Value::Null);
        reply["running"] = json!(running);
        reply["messages"] = messages;
        let (outcome, history) = classify(&record(Some("old")), Ok(reply), EPOCH);
        assert_eq!(outcome, interrupted(None));
        assert!(history.is_none());
    }
}

#[test]
fn an_interrupted_turn_elsewhere_is_shown_but_never_rejoined() {
    let started = || snapshot(json!([admission("started")]), Value::Null);
    let owned = outcome_of(&record(None), started());
    assert_eq!(
        owned,
        interrupted(None),
        "an owned gateway never outlives its window"
    );
    let restarted = outcome_of(&record(Some("epoch-old")), started());
    assert_eq!(
        restarted,
        interrupted(None),
        "a restarted gateway runs nothing old"
    );

    let shared = record(Some(EPOCH));
    let unknown = snapshot(json!([admission("unknown")]), Value::Null);
    assert_eq!(outcome_of(&shared, unknown), interrupted(None));
    let mut anonymous = admission("started");
    anonymous["admission_id"] = json!("");
    let anonymous = snapshot(json!([anonymous]), Value::Null);
    assert_eq!(outcome_of(&shared, anonymous), interrupted(None));
    let finished = snapshot(json!([admission("completed")]), Value::Null);
    assert_eq!(outcome_of(&shared, finished), Outcome::Unknown);
}

#[test]
fn terminal_receipts_settle_only_on_the_recording_gateway() {
    let shared = record(Some(EPOCH));
    let settled = |outcome: Option<&str>, error: Option<&str>| {
        outcome_of(
            &shared,
            snapshot(json!([]), receipt("terminal", outcome, error)),
        )
    };
    assert_eq!(settled(Some("completed"), None), Outcome::Settled);
    assert_eq!(
        settled(Some("completed"), Some("reply_not_saved")),
        Outcome::Unsaved(Some("kept reply".to_owned()))
    );
    assert_eq!(settled(Some("failed"), None), Outcome::Failed);
    assert_eq!(settled(Some("cancelled"), None), Outcome::Unknown);

    let mut empty = receipt("terminal", Some("completed"), Some("reply_not_saved"));
    empty["unsaved_reply"] = json!("");
    let empty = outcome_of(&shared, snapshot(json!([]), empty));
    assert_eq!(empty, Outcome::Unsaved(None));

    let open = snapshot(json!([]), receipt("started", None, None));
    assert_eq!(outcome_of(&shared, open), Outcome::Unknown);
    let elsewhere = snapshot(json!([]), receipt("terminal", Some("completed"), None));
    assert_eq!(outcome_of(&record(None), elsewhere), Outcome::Unknown);
    let still_pending = snapshot(
        json!([admission("started")]),
        receipt("terminal", Some("completed"), None),
    );
    assert!(
        matches!(
            outcome_of(&shared, still_pending),
            Outcome::Interrupted {
                running: Some(_),
                ..
            }
        ),
        "a pending admission outweighs a terminal receipt"
    );
    assert_eq!(
        outcome_of(&shared, snapshot(json!([]), Value::Null)),
        Outcome::Unknown
    );
}

#[test]
fn gateway_replies_that_disagree_with_the_record_confirm_nothing() {
    let shared = record(Some(EPOCH));
    let base = || {
        snapshot(
            json!([admission("started")]),
            receipt("started", None, None),
        )
    };
    let mut cases = Vec::new();
    for (key, value) in [("session_id", "s-other"), ("replay_epoch", "epoch-other")] {
        let mut reply = base();
        reply[key] = json!(value);
        cases.push(reply);
    }
    cases.push(snapshot(
        json!([admission("started"), admission("queued")]),
        Value::Null,
    ));
    for (path, value) in [
        ("input_id", json!("sub-other")),
        ("admission_id", json!("")),
        ("admission_id", json!("adm-other")),
        ("ref", json!({ "session_id": "s-other" })),
    ] {
        let mut reply = base();
        reply["submission"][path] = value;
        cases.push(reply);
    }
    cases.push(json!({ "session_id": "s-1", "replay_epoch": EPOCH }));
    cases.push(json!({ "pending": "not a list" }));
    cases.push(json!("not a snapshot"));
    for reply in cases {
        let (outcome, history) = classify(&shared, Ok(reply.clone()), EPOCH);
        assert_eq!(outcome, Outcome::Unconfirmed, "{reply}");
        assert!(history.is_none(), "no history from {reply}");
    }
}

#[test]
fn only_a_missing_session_makes_delivery_unknown() {
    let shared = record(Some(EPOCH));
    let missing = RpcError::Rpc {
        code: 4001,
        message: "session_not_found".to_owned(),
    };
    assert_eq!(classify(&shared, Err(missing), EPOCH).0, Outcome::Unknown);
    for failure in [
        RpcError::Rpc {
            code: 4001,
            message: "other".to_owned(),
        },
        RpcError::Rpc {
            code: 5000,
            message: "session_not_found".to_owned(),
        },
        RpcError::Timeout,
        RpcError::Closed,
    ] {
        let (outcome, history) = classify(&shared, Err(failure), EPOCH);
        assert_eq!(outcome, Outcome::Unconfirmed);
        assert!(history.is_none());
    }
}

#[test]
fn oversized_gateway_text_is_bounded_before_display() {
    let huge = "x".repeat(MAX_INPUT_BYTES + 64);
    let mut long = admission("started");
    long["text"] = json!(huge);
    long["streamed_text"] = json!(huge);
    let reply = snapshot(json!([long]), Value::Null);
    let Outcome::Interrupted { prompt, running } = outcome_of(&record(Some(EPOCH)), reply) else {
        panic!("a started admission is interrupted");
    };
    assert_eq!(prompt.len(), MAX_INPUT_BYTES);
    let streamed = running.and_then(|run| run.streamed).expect("streamed text");
    assert_eq!(streamed.len(), MAX_INPUT_BYTES);

    let mut unsaved = receipt("terminal", Some("completed"), Some("reply_not_saved"));
    unsaved["unsaved_reply"] = json!(huge);
    let reply = snapshot(json!([]), unsaved);
    let Outcome::Unsaved(Some(kept)) = outcome_of(&record(Some(EPOCH)), reply) else {
        panic!("an unsaved reply is kept");
    };
    assert_eq!(kept.len(), MAX_INPUT_BYTES);
}
