// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A record that cannot be read is moved aside only when the user asks, and never lost.

use std::fs;
use std::path::Path;

use tempfile::TempDir;

use crate::recovery::MAX_RECORD_BYTES;
use crate::recovery::MAX_SET_ASIDE;
use crate::recovery::OWNED_RECORD;
use crate::recovery::Outcome;
use crate::recovery::Target;
use crate::recovery::TurnLedger;

use super::is_held;
use super::kept_line;
use super::owned_state;
use super::record_json;

/// A window that found a record it could not read when it connected.
fn blocked(home: &Path) -> TurnLedger {
    let ledger = TurnLedger::default();
    ledger.settle(
        &mut ledger.lock(),
        Target::new(home, false),
        None,
        None,
        (Outcome::Unreadable, None),
    );
    ledger
}

fn begins(ledger: &TurnLedger, home: &Path) -> bool {
    ledger
        .begin(&owned_state(home), "s-1", "sub-1", Some("e"))
        .is_ok()
}

#[test]
fn a_record_that_cannot_be_read_moves_aside_whole() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(OWNED_RECORD);
    let earlier = home.path().join("desktop-interrupted.unread-1.json");
    let kept = home.path().join("desktop-interrupted.unread-2.json");
    fs::write(&earlier, "earlier").expect("write");
    let len = usize::try_from(MAX_RECORD_BYTES).expect("fits") + 1;
    let oversized = vec![b'x'; len];
    fs::write(&path, &oversized).expect("write");

    let ledger = blocked(home.path());
    let view = ledger.view(true);
    assert!(view.movable && !view.dismissible);
    assert_eq!(view.lines.last(), Some(&kept_line(home.path())));
    assert!(!begins(&ledger, home.path()), "nothing is sent over it");

    ledger.set_aside().expect("moves");
    assert_eq!(fs::read(&kept).expect("kept"), oversized);
    assert_eq!(fs::read(&earlier).expect("kept"), b"earlier");
    assert!(!path.exists());
    let view = ledger.view(true);
    assert!(view.dismissible && !view.movable);
    let [line] = view.lines.as_slice() else {
        panic!("1 line: {view:?}");
    };
    assert!(line.ends_with(&kept.display().to_string()), "{line}");
    assert!(begins(&ledger, home.path()));
}

#[cfg(unix)]
#[test]
fn a_link_moves_aside_and_what_it_names_stays() {
    let home = TempDir::new().expect("tempdir");
    let outside = home.path().join("outside.json");
    fs::write(&outside, "outside").expect("write");
    let path = home.path().join(OWNED_RECORD);
    std::os::unix::fs::symlink(&outside, &path).expect("link");
    let ledger = blocked(home.path());

    ledger.set_aside().expect("moves");
    let kept = home.path().join("desktop-interrupted.unread-1.json");
    assert_eq!(fs::read_link(&kept).expect("still a link"), outside);
    assert_eq!(fs::read(&outside).expect("untouched"), b"outside");
}

#[test]
fn a_file_that_went_or_can_be_read_by_now_is_not_moved() {
    let home = TempDir::new().expect("tempdir");
    let ledger = blocked(home.path());
    ledger.set_aside().expect("nothing blocks it");
    assert!(ledger.view(true).lines[0].contains("the file is gone"));
    assert!(!is_held(&ledger));

    let path = home.path().join(OWNED_RECORD);
    for text in [record_json(home.path(), "s-1").to_string(), "{".to_owned()] {
        let ledger = blocked(home.path());
        fs::write(&path, &text).expect("write");
        ledger.set_aside().expect("reads it instead");
        assert_eq!(fs::read(&path).expect("stays"), text.as_bytes());
        assert!(is_held(&ledger), "the person decides");
        let view = ledger.view(true);
        assert!(view.dismissible && !view.movable);
        assert!(view.lines[0].contains("could not tell"), "{view:?}");
        ledger.dismiss().expect("dismisses");
        assert!(!path.exists() && !is_held(&ledger));
    }
}

#[test]
fn a_reply_that_never_ended_does_not_hide_a_record_that_cannot_be_used() {
    for unreadable in [true, false] {
        let home = TempDir::new().expect("tempdir");
        let path = home.path().join(OWNED_RECORD);
        let ledger = TurnLedger::default();
        assert!(begins(&ledger, home.path()));
        fs::remove_file(&path).expect("remove");
        let (bytes, outcome) = if unreadable {
            fs::create_dir(&path).expect("a folder in its place");
            (None, Outcome::Unreadable)
        } else {
            fs::write(&path, "{").expect("write");
            (Some(b"{".to_vec()), Outcome::Unknown)
        };
        // The gateway stopped, and the app connects to a new one that does not know the message.
        let target = Target::new(home.path(), false);
        ledger.settle(&mut ledger.lock(), target, bytes, None, (outcome, None));
        let view = ledger.view(true);
        assert_eq!((view.movable, view.dismissible), (unreadable, !unreadable));
        assert_eq!(ledger.replying_chat(), None);
    }
}

#[test]
fn a_move_that_fails_leaves_the_file_and_the_block() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(OWNED_RECORD);
    fs::create_dir(&path).expect("a folder in its place");
    for n in 1..=MAX_SET_ASIDE {
        let taken = home
            .path()
            .join(format!("desktop-interrupted.unread-{n}.json"));
        fs::write(taken, "").expect("write");
    }
    let ledger = blocked(home.path());
    let why = ledger.set_aside().expect_err("no name is free");
    assert!(why.contains("could not move the file"), "{why}");
    assert!(path.is_dir() && ledger.view(true).movable);
}

#[test]
fn only_a_record_that_cannot_be_read_is_offered() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(OWNED_RECORD);
    for outcome in [Outcome::Unconfirmed, Outcome::Unknown] {
        let (ledger, view) = super::settle(home.path(), outcome);
        assert!(!view.movable);
        ledger.set_aside().expect("does nothing");
        assert!(path.exists() && is_held(&ledger));
    }
    let ledger = TurnLedger::default();
    ledger.set_aside().expect("does nothing");
    assert!(ledger.view(true).lines.is_empty());
}
