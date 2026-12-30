// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A late reply or an older recovery must never replace a newer turn.

use std::fs;

use serde_json::json;
use tempfile::TempDir;

use crate::recovery::Outcome;
use crate::recovery::Target;
use crate::recovery::TurnLedger;
use crate::recovery::record::OWNED_RECORD;
use crate::recovery::record::SHARED_RECORD;
use crate::rpc::RpcClient;
use crate::rpc::RpcConfig;
use crate::rpc::RpcError;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::rpc::resolve_loopback_target;

use super::complete;
use super::is_held;
use super::owned_state;
use super::record_json;
use super::shared_state;

#[test]
fn a_reply_settles_only_the_turn_it_was_sent_for() {
    let home = TempDir::new().expect("tempdir");
    let ledger = TurnLedger::default();
    let state = shared_state(home.path());
    let path = home.path().join(SHARED_RECORD);
    ledger
        .begin(&state, "s-1", "new", Some("e"))
        .expect("records");
    let recorded = fs::read(&path).expect("recorded");
    let refused = RpcError::Rpc {
        code: 4000,
        message: "refused".to_owned(),
    };
    for late in [
        Ok(json!({ "status": "started", "admission_id": "adm-1" })),
        Ok(json!({ "status": "terminal" })),
        Err(refused),
    ] {
        ledger.settle_submit("old", &late);
    }
    let admission = ledger.lock().as_ref().and_then(|t| t.admission_id.clone());
    assert!(admission.is_none(), "{admission:?}");
    assert!(is_held(&ledger), "the earlier reply cleared the new record");
    assert_eq!(
        fs::read(&path).expect("late replies leave the record"),
        recorded
    );
    ledger.settle_submit(
        "new",
        &Ok(json!({ "status": "started", "admission_id": "adm-2" })),
    );
    ledger.complete(&complete("s-1", Some("adm-2")));
    assert!(!is_held(&ledger));
    assert!(!path.exists());
}

#[test]
fn late_recovery_preserves_the_new_live_turn() {
    let home = TempDir::new().expect("tempdir");
    let target = Target::new(home.path(), true);
    let ledger = TurnLedger::default();
    let state = shared_state(home.path());
    let old = record_json(home.path(), "s-1").to_string().into_bytes();
    ledger
        .begin(&state, "s-1", "new", Some("e"))
        .expect("records");
    let live = fs::read(&target.path).expect("current turn");
    for on_disk in [&live, &old] {
        fs::write(&target.path, on_disk).expect("on disk");
        ledger.settle(
            &mut ledger.lock(),
            target.clone(),
            Some(old.clone()),
            Some("s-1".to_owned()),
            (Outcome::Unknown, None),
        );
        assert!(
            !ledger.view(true).dismissible,
            "the new turn is still running"
        );
    }
    fs::write(&target.path, live).expect("current record");
    ledger.settle_submit("new", &Ok(json!({ "status": "terminal" })));
    assert!(!is_held(&ledger), "the new reply releases the live record");
}

#[test]
fn late_recovery_blocks_a_shared_send_over_an_unverified_replacement() {
    let home = TempDir::new().expect("tempdir");
    let state = shared_state(home.path());
    let target = Target::new(home.path(), true);
    let old = record_json(home.path(), "s-1").to_string().into_bytes();
    let new = record_json(home.path(), "s-2").to_string();
    for replacement in [Some(new.as_bytes()), None] {
        let ledger = TurnLedger::default();
        if let Some(bytes) = replacement {
            fs::write(&target.path, bytes).expect("replacement");
        } else {
            fs::create_dir(&target.path).expect("unreadable record");
        }
        ledger.settle(
            &mut ledger.lock(),
            target.clone(),
            Some(old.clone()),
            Some("s-1".to_owned()),
            (Outcome::Settled, None),
        );
        assert!(ledger.begin(&state, "s-1", "sub-2", None).is_err());
        assert!(!ledger.view(true).lines.is_empty());
        assert!(ledger.dismiss().is_err());
        if let Some(bytes) = replacement {
            assert_eq!(fs::read(&target.path).expect("kept"), bytes);
            fs::remove_file(&target.path).expect("checked");
        } else {
            fs::remove_dir(&target.path).expect("checked");
        }
        ledger.dismiss().expect("cleared after checking");
    }
}

#[test]
fn a_completed_turn_does_not_reappear_after_late_recovery() {
    let home = TempDir::new().expect("tempdir");
    let ledger = TurnLedger::default();
    ledger.settle(
        &mut ledger.lock(),
        Target::new(home.path(), true),
        Some(record_json(home.path(), "s-1").to_string().into_bytes()),
        Some("s-1".to_owned()),
        (Outcome::Unknown, None),
    );
    assert!(!is_held(&ledger));
    assert!(ledger.view(true).lines.is_empty());
}

#[test]
fn a_record_changed_on_disk_is_left_alone_and_stays_held() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(OWNED_RECORD);
    let ledger = TurnLedger::default();
    ledger
        .begin(&owned_state(home.path()), "s-1", "sub-1", Some("e"))
        .expect("records");
    fs::write(&path, b"replaced by another writer").expect("replace");
    ledger.settle_submit("sub-1", &Ok(json!({ "admission_id": "adm-1" })));
    ledger.complete(&complete("s-1", Some("adm-1")));
    assert_eq!(
        fs::read(&path).expect("kept"),
        b"replaced by another writer"
    );
    assert!(is_held(&ledger));
    let view = ledger.view(true);
    assert!(view.movable && !view.dismissible, "{view:?}");
    assert!(
        ledger.dismiss().is_err(),
        "a replaced record is never removed"
    );

    fs::remove_file(&path).expect("user checks the profile");
    ledger.dismiss().expect("an absent record dismisses");
    assert!(!is_held(&ledger));
}

#[tokio::test]
async fn a_reply_that_ends_during_the_check_is_not_shown_as_running() {
    let chat = "20261218_100000_cedar01";
    let home = TempDir::new().expect("tempdir");
    let state = shared_state(home.path());
    let faults = MockFaults {
        submitted: Some("started"),
        ..MockFaults::default()
    };
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
    let target = resolve_loopback_target(&server.url).expect("loopback");
    let (client, _events, _) = RpcClient::connect(&target, None, RpcConfig::default())
        .await
        .expect("connects");
    let ledger = TurnLedger::default();
    ledger
        .begin(&state, chat, "sub-1", Some("epoch-mock-1"))
        .expect("records");
    let started = json!({ "status": "started", "admission_id": "adm-1" });
    ledger.settle_submit("sub-1", &Ok(started));
    fs::write(home.path().join(SHARED_RECORD), "{ corrupt").expect("damaged");

    // The check waits for the gateway first, so the reply ends before its answer arrives.
    let ends = async {
        ledger.complete(&complete(chat, Some("adm-1")));
        ledger.view(true)
    };
    let (history, ended) = tokio::join!(ledger.recover(&state, &client), ends);
    assert!(ended.movable, "the damaged file still blocks: {ended:?}");
    assert_eq!(ledger.view(true), ended, "a late answer changed it");
    assert!(history.is_none());
}
