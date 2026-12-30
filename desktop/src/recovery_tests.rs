// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The turn record: written once per turn in this profile's home, holding identifiers only, and
//! removed only when the gateway settles the turn or the user dismisses its notice.

use std::fs;
use std::path::Path;

use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use crate::rpc::GatewayNotification;
use crate::rpc::RpcError;
use crate::state::AppState;

use super::EARLY_COMPLETIONS;
use super::Outcome;
use super::RecoveryView;
use super::Saved;
use super::Target;
use super::TurnLedger;
use super::TurnRecord;
use super::assess::Running;
use super::read_saved;
use super::record::MAX_ID_BYTES;
use super::record::OWNED_RECORD;
use super::record::SHARED_RECORD;

#[path = "recovery_aside_tests.rs"]
mod aside;
#[path = "recovery_race_tests.rs"]
mod races;

fn owned_state(home: &Path) -> AppState {
    AppState::with_home(false, false, None, Some(home.to_path_buf()))
}

fn shared_state(home: &Path) -> AppState {
    AppState::with_home(true, false, None, Some(home.to_path_buf()))
}

fn record_json(home: &Path, session_id: &str) -> Value {
    json!({
        "profile": home.to_string_lossy(),
        "session_id": session_id,
        "submission_id": "desktop-sub-1",
        "gateway_epoch": "epoch-a",
    })
}

fn complete(session_id: &str, admission_id: Option<&str>) -> GatewayNotification {
    GatewayNotification {
        kind: "message.complete".to_owned(),
        session_id: Some(session_id.to_owned()),
        seq: Some(4),
        replay_epoch: None,
        admission_id: admission_id.map(str::to_owned),
        payload: json!({ "status": "complete" }),
    }
}

fn is_held(ledger: &TurnLedger) -> bool {
    ledger.lock().is_some()
}

#[test]
fn the_record_holds_identifiers_only_in_this_profile_home() {
    let home = TempDir::new().expect("tempdir");
    let ledger = TurnLedger::default();
    ledger
        .begin(
            &shared_state(home.path()),
            "s-1",
            "desktop-sub-1",
            Some("epoch-a"),
        )
        .expect("first turn records");
    let saved: Value = serde_json::from_slice(
        &fs::read(home.path().join(SHARED_RECORD)).expect("record is written in the home"),
    )
    .expect("record is JSON");
    assert_eq!(saved, record_json(home.path(), "s-1"));
    let entries = fs::read_dir(home.path()).expect("home lists").count();
    assert_eq!(entries, 1, "nothing else is written");

    let owned_home = TempDir::new().expect("tempdir");
    TurnLedger::default()
        .begin(
            &owned_state(owned_home.path()),
            "s-1",
            "desktop-sub-1",
            Some("e"),
        )
        .expect("owned turn records");
    let owned: Value = serde_json::from_slice(
        &fs::read(owned_home.path().join(OWNED_RECORD)).expect("owned record"),
    )
    .expect("record is JSON");
    assert!(owned.get("gateway_epoch").is_none(), "{owned}");

    let no_home = TurnLedger::default();
    no_home
        .begin(&AppState::new(false, false, None), "s", "sub", Some("e"))
        .expect("no profile, no record");
    assert!(!is_held(&no_home));
}

#[cfg(unix)]
#[test]
fn the_record_is_readable_by_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let home = TempDir::new().expect("tempdir");
    TurnLedger::default()
        .begin(&owned_state(home.path()), "s-1", "desktop-sub-1", Some("e"))
        .expect("records");
    let meta = fs::metadata(home.path().join(OWNED_RECORD)).expect("metadata");
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
}

#[test]
fn a_held_or_existing_record_blocks_the_next_turn() {
    let home = TempDir::new().expect("tempdir");
    let state = owned_state(home.path());
    let ledger = TurnLedger::default();
    ledger
        .begin(&state, "s-1", "desktop-sub-1", Some("e"))
        .expect("records");
    let replying = ledger
        .begin(&state, "s-2", "desktop-sub-2", Some("e"))
        .expect("the message can wait");
    assert_eq!(replying.as_deref(), Some("s-1"), "one turn at a time");

    let path = home.path().join(OWNED_RECORD);
    let before = fs::read(&path).expect("record");
    let fresh = TurnLedger::default();
    let err = fresh
        .begin(&state, "s-9", "desktop-sub-9", Some("e"))
        .expect_err("an existing record is never replaced");
    assert!(
        err.contains("could not write to the profile folder"),
        "{err}"
    );
    assert_eq!(fs::read(&path).expect("record"), before);
    assert!(!is_held(&fresh));
}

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

    let home = TempDir::new().expect("tempdir");
    let early = sent_to(&home, None);
    early.started(&start(Some("adm-1")));
    let queued = json!({ "status": "queued", "admission_id": "adm-1" });
    early.settle_submit("sub-1", &Ok(queued));
    assert_eq!(early.stop_target("s-1").as_deref(), Some("sub-1"));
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

#[cfg(unix)]
#[test]
fn a_record_replaced_by_a_link_is_never_removed() {
    let home = TempDir::new().expect("tempdir");
    let elsewhere = TempDir::new().expect("tempdir");
    let path = home.path().join(OWNED_RECORD);
    let ledger = TurnLedger::default();
    ledger
        .begin(&owned_state(home.path()), "s-1", "sub-1", Some("e"))
        .expect("records");
    let outside = elsewhere.path().join("same.json");
    fs::rename(&path, &outside).expect("move the record away");
    std::os::unix::fs::symlink(&outside, &path).expect("link");
    ledger.settle_submit("sub-1", &Ok(json!({ "admission_id": "adm-1" })));
    ledger.complete(&complete("s-1", Some("adm-1")));
    assert!(fs::symlink_metadata(&path).is_ok() && outside.exists());
    assert!(is_held(&ledger));
}

#[test]
fn untrusted_records_never_reach_the_gateway() {
    let home = TempDir::new().expect("tempdir");
    let target = Target::new(home.path(), true);
    assert!(matches!(read_saved(&target), Saved::Absent));
    let valid = record_json(home.path(), "s-1").to_string();
    fs::write(&target.path, &valid).expect("write");
    assert!(matches!(read_saved(&target), Saved::Valid { .. }));
    let longest = record_json(home.path(), &"a".repeat(MAX_ID_BYTES)).to_string();
    fs::write(&target.path, &longest).expect("write");
    assert!(matches!(read_saved(&target), Saved::Valid { .. }));
    let mut largest = valid.as_bytes().to_vec();
    largest.resize(65_536, b' ');
    fs::write(&target.path, &largest).expect("write");
    assert!(matches!(read_saved(&target), Saved::Valid { .. }));
    largest.push(b' ');
    fs::write(&target.path, largest).expect("write");
    assert!(matches!(read_saved(&target), Saved::Unreadable));

    let mut unknown_field = record_json(home.path(), "s-1");
    unknown_field["text"] = json!("the prompt");
    let mut other_profile = record_json(home.path(), "s-1");
    other_profile["profile"] = json!("/another/profile");
    let mut odd_epoch = record_json(home.path(), "s-1");
    odd_epoch["gateway_epoch"] = json!("");
    let invalid = [
        "{".to_owned(),
        valid[..valid.len() / 2].to_owned(),
        record_json(home.path(), "../escape").to_string(),
        record_json(home.path(), &"a".repeat(MAX_ID_BYTES + 1)).to_string(),
        unknown_field.to_string(),
        other_profile.to_string(),
        odd_epoch.to_string(),
    ];
    for text in invalid {
        fs::write(&target.path, &text).expect("write");
        assert!(
            matches!(read_saved(&target), Saved::Invalid { .. }),
            "{text}"
        );
    }

    fs::remove_file(&target.path).expect("remove");
    fs::create_dir(&target.path).expect("a folder in its place");
    assert!(matches!(read_saved(&target), Saved::Unreadable));
}

#[cfg(unix)]
#[test]
fn a_non_directory_profile_is_unreadable_not_absent() {
    let home = tempfile::NamedTempFile::new().expect("regular file");
    let target = Target::new(home.path(), true);
    assert!(matches!(read_saved(&target), Saved::Unreadable));
}

#[cfg(unix)]
#[test]
fn a_linked_record_is_never_followed() {
    let home = TempDir::new().expect("tempdir");
    let elsewhere = TempDir::new().expect("tempdir");
    let outside = elsewhere.path().join("outside.json");
    fs::write(&outside, record_json(home.path(), "s-1").to_string()).expect("write");
    let target = Target::new(home.path(), true);
    std::os::unix::fs::symlink(&outside, &target.path).expect("link");
    assert!(matches!(read_saved(&target), Saved::Unreadable));
}

fn settle(home: &Path, outcome: Outcome) -> (TurnLedger, RecoveryView) {
    let target = Target::new(home, false);
    let bytes = b"saved".to_vec();
    fs::write(&target.path, &bytes).expect("write");
    let ledger = TurnLedger::default();
    ledger.settle(
        &mut ledger.lock(),
        target,
        Some(bytes),
        Some("s-1".to_owned()),
        (outcome, None),
    );
    let view = ledger.view(true);
    (ledger, view)
}

fn kept_line(home: &Path) -> String {
    format!(
        "You cannot send a message whilst this file exists: {}",
        home.join(OWNED_RECORD).display()
    )
}

#[test]
fn settled_outcomes_retire_the_record_and_report_once() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(OWNED_RECORD);
    let (ledger, view) = settle(home.path(), Outcome::Settled);
    assert_eq!(view, RecoveryView::default());
    assert!(!path.exists() && !is_held(&ledger));

    let (ledger, view) = settle(home.path(), Outcome::Unsaved(Some("kept".to_owned())));
    let unsaved = "The previous reply finished but was not saved.";
    assert_eq!(view.lines, [unsaved, "Reply: kept"]);
    assert!(view.dismissible && !path.exists());
    let later = Target::new(home.path(), false);
    ledger.settle(
        &mut ledger.lock(),
        later,
        None,
        None,
        (Outcome::Settled, None),
    );
    assert_eq!(ledger.view(true), view, "shown until dismissed");
    ledger.dismiss().expect("dismissal hides it");
    assert_eq!(ledger.view(true), RecoveryView::default());

    let (_, view) = settle(home.path(), Outcome::Failed);
    assert!(view.lines[0].contains("failed") && view.dismissible);
    assert!(!path.exists());
}

#[test]
fn sending_is_never_blocked_without_a_visible_reason() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(OWNED_RECORD);
    let running = Outcome::Interrupted {
        prompt: "run the tool".to_owned(),
        running: Some(Running {
            admission_id: "adm-1".to_owned(),
            queued: false,
            streamed: Some("partial".to_owned()),
        }),
    };
    assert_eq!(running.running().expect("runs").admission_id, "adm-1");
    let (ledger, view) = settle(home.path(), running);
    let interrupted = "The previous reply was interrupted. A tool may already have run.";
    let waiting = "A message that you send now waits until the previous reply finishes.";
    assert_eq!(
        view.lines,
        [
            interrupted,
            "Your message: run the tool",
            "Reply: partial",
            waiting
        ]
    );
    assert!(!view.dismissible, "a running turn ends on its own");
    ledger.dismiss().expect("nothing to dismiss yet");
    assert!(path.exists(), "a running turn stays recorded until it ends");
    ledger.complete(&complete("s-1", Some("adm-1")));
    assert!(!path.exists());
    let view = ledger.view(true);
    assert!(view.dismissible && view.lines.len() == 3);

    for outcome in [
        Outcome::Unknown,
        Outcome::Interrupted {
            prompt: String::new(),
            running: None,
        },
    ] {
        let (ledger, view) = settle(home.path(), outcome);
        assert!(view.lines[0].contains("A tool may already have run"));
        assert_eq!(
            view.lines[1..],
            ["Choose Dismiss before you send another message."]
        );
        assert!(view.dismissible && path.exists());
        ledger.dismiss().expect("dismissal removes the record");
        assert!(!path.exists() && !is_held(&ledger));
        assert_eq!(ledger.view(true), RecoveryView::default());
    }
}

#[test]
fn a_record_that_cannot_be_dismissed_names_its_file() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(OWNED_RECORD);
    for outcome in [Outcome::Unconfirmed, Outcome::Unreadable] {
        let (ledger, view) = settle(home.path(), outcome);
        assert_eq!(view.lines.last(), Some(&kept_line(home.path())));
        assert!(!view.dismissible);
        assert!(
            ledger.dismiss().is_err(),
            "an unverified record is never removed"
        );
        assert!(path.exists());
    }

    let ledger = TurnLedger::default();
    fs::remove_file(&path).expect("remove");
    ledger
        .begin(&owned_state(home.path()), "s-1", "sub-1", Some("e"))
        .expect("records");
    let waiting = "A message that you send now waits until the previous reply finishes.";
    assert_eq!(
        ledger.view(true).lines,
        [waiting],
        "a turn in flight says why"
    );
}

#[test]
fn a_turn_the_gateway_did_not_accept_in_time_never_blocks_for_good() {
    let running = |id: &str| Outcome::Interrupted {
        prompt: "hello".to_owned(),
        running: Some(Running {
            admission_id: id.to_owned(),
            queued: false,
            streamed: None,
        }),
    };
    let begun = || {
        let home = TempDir::new().expect("tempdir");
        let ledger = TurnLedger::default();
        ledger
            .begin(&owned_state(home.path()), "s-1", "sub-1", Some("e"))
            .expect("records");
        (home, ledger)
    };
    let sent = |submission_id: &str| TurnRecord {
        profile: String::new(),
        session_id: "s-1".to_owned(),
        submission_id: submission_id.to_owned(),
        gateway_epoch: Some("e".to_owned()),
    };

    // The gateway runs it, so its reply finishes it, whether that comes later or came before.
    let (_home, ledger) = begun();
    ledger.settle_unanswered(&sent("sub-1"), running("adm-1"));
    assert!(!ledger.view(true).dismissible);
    ledger.complete(&complete("s-1", Some("adm-1")));
    assert!(!is_held(&ledger));

    let (_home, ledger) = begun();
    ledger.complete(&complete("s-1", Some("adm-1")));
    ledger.settle_unanswered(&sent("sub-1"), running("adm-1"));
    assert!(!is_held(&ledger));

    // It has finished.
    let (_home, ledger) = begun();
    ledger.settle_unanswered(&sent("sub-1"), Outcome::Settled);
    assert!(!is_held(&ledger) && ledger.view(true).lines.is_empty());

    // It has finished, but its reply was not saved.
    let (_home, ledger) = begun();
    ledger.settle_unanswered(&sent("sub-1"), Outcome::Unsaved(Some("kept".to_owned())));
    assert!(!is_held(&ledger));
    let view = ledger.view(true);
    assert!(view.dismissible && view.lines[0].contains("was not saved"));

    // The gateway cannot say.
    let (_home, ledger) = begun();
    ledger.settle_unanswered(&sent("another"), Outcome::Unconfirmed);
    assert!(
        !ledger.view(true).dismissible,
        "another message changed this one"
    );
    ledger.settle_unanswered(&sent("sub-1"), Outcome::Unconfirmed);
    let view = ledger.view(true);
    assert!(view.dismissible && view.lines[0].contains("could not tell"));
    ledger.dismiss().expect("dismisses");
    assert!(!is_held(&ledger));
}
