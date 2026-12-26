// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::sync::{mpsc, Barrier};
use std::thread;

use super::*;

#[test]
fn durations_follow_the_upstream_grammar() {
    assert_eq!(parse_mute_duration(""), Some(None));
    assert_eq!(parse_mute_duration(" On "), Some(None));
    assert_eq!(parse_mute_duration("30"), Some(Some(1800.0)));
    assert_eq!(parse_mute_duration("30 mins"), Some(Some(1800.0)));
    assert_eq!(parse_mute_duration("2h"), Some(Some(7200.0)));
    assert_eq!(parse_mute_duration("1 Day"), Some(Some(86400.0)));
    for bad in [
        "0",
        "0m",
        "-5",
        "5w",
        "h",
        "abc",
        "99999999999999999999d",
        // Fits u64, but its seconds overflow.
        "18446744073709551615m",
    ] {
        assert_eq!(parse_mute_duration(bad), None, "{bad}");
    }
}

#[test]
fn remaining_time_rounds_up() {
    assert_eq!(format_remaining(7200.0, 0.0), "2h 0m");
    assert_eq!(format_remaining(90061.0, 0.0), "1d 1h 2m");
    assert_eq!(format_remaining(86400.0, 0.0), "1d 0h");
    // `/mute 1499m` ends 59 minutes after a day.
    assert_eq!(format_remaining(1499.0 * 60.0, 0.0), "1d 0h 59m");
    assert_eq!(format_remaining(300.0, 0.5), "5m");
    assert_eq!(format_remaining(10.0, 0.0), "1m");
    assert_eq!(format_remaining(0.0, 50.0), "1m");
}

#[test]
fn mutes_toggle_per_chat_and_judge_by_time() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let key = chat_key("telegram", "42");
    assert!(handle_mute(home, &key, "", || 1000.0).starts_with("🔇 Muted."));
    assert!(is_muted(home, &key, 1000.0));
    assert!(!is_muted(home, &key, 999.0));
    assert!(!is_muted(home, &chat_key("telegram", "43"), 1000.0));
    // A new duration keeps the start and moves the end.
    assert_eq!(
        handle_mute(home, &key, "1h", || 1100.0),
        "🔇 Muted for 1h 0m. I'll ignore messages in this chat until then; slash commands still work, and `/mute` again lifts it early."
    );
    assert!(is_muted(home, &key, 1000.0));
    assert!(!is_muted(home, &key, 4700.0));
    assert_eq!(handle_mute(home, &key, "", || 2000.0), UNMUTED);
    assert!(!is_muted(home, &key, 2000.0));
    assert!(is_muted(home, &key, 1500.0), "earlier arrivals stay muted");
    // Not muted: a bare /mute mutes again; a bad argument changes nothing.
    assert_eq!(handle_mute(home, &key, "soon", || 2100.0), USAGE);
    assert!(!is_muted(home, &key, 2100.0));
    assert_eq!(handle_mute(home, &key, "on", || 2100.0), MUTED);
    assert!(is_muted(home, &key, 2100.0));
}

#[test]
fn one_mute_is_live_after_the_clock_steps_back() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    assert_eq!(handle_mute(home, "a:1", "", || 100.0), MUTED);
    assert_eq!(handle_mute(home, "a:1", "", || 90.0), MUTED);
    assert_eq!(handle_mute(home, "a:1", "", || 101.0), UNMUTED);
    assert!(!is_muted(home, "a:1", 101.0));
    assert!(!is_muted(home, "a:1", 1e12));
}

#[test]
fn closed_intervals_are_pruned_after_the_retention_period() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    set_mute(&store_path(home), "a:1", Some(60.0), 0.0).expect("mute a:1");
    set_mute(&store_path(home), "b:2", None, 0.0).expect("mute b:2");
    clear_mute(&store_path(home), "b:2", 10.0).expect("clear b:2");
    assert!(load(home).contains_key("a:1"));
    set_mute(&store_path(home), "c:3", None, 10_000.0).expect("mute c:3");
    let store = load(home);
    assert!(!store.contains_key("a:1") && !store.contains_key("b:2"));
    assert!(!clear_mute(&store_path(home), "a:1", 10_000.0).expect("clear pruned a:1"));
}

#[test]
fn a_broken_store_reads_as_nothing_muted() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    std::fs::write(store_path(home), "not json").expect("write broken store");
    assert!(!is_muted(home, "a:1", 0.0));
    std::fs::write(
        store_path(home),
        r#"{"a:1": {"intervals": [[0, "x"], ["bad", 5], [1], 7]}, "b:2": 3,
            "d:4": {"intervals": [[0, null]]}}"#,
    )
    .expect("write partial store");
    assert!(!is_muted(home, "a:1", 1.0), "a malformed row mutes nothing");
    assert!(!is_muted(home, "b:2", 1.0));
    // The next write drops the malformed rows and keeps the valid mute.
    set_mute(&store_path(home), "e:5", None, 1.0).expect("mute e:5");
    assert!(!is_muted(home, "a:1", 1.0) && !load(home).contains_key("a:1"));
    assert!(is_muted(home, "d:4", 1.0));
    // A store that exists but cannot be read at all reads as nothing muted.
    std::fs::remove_file(store_path(home)).expect("remove store file");
    std::fs::create_dir(store_path(home)).expect("create store dir");
    assert!(!is_muted(home, "c:3", 0.0));
    // Nor can it be replaced, which is reported.
    assert!(handle_mute(home, "c:3", "", || 0.0).starts_with("❌ Could not save the mute"));
}

#[test]
fn a_store_that_cannot_be_read_is_left_as_it_was() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let path = store_path(home);
    let stores: [&[u8]; 3] = [
        // A mute to keep, beside a byte that is not UTF-8.
        b"{\"a:1\": {\"intervals\": [[0, null]]}, \"\xff\": 3}",
        b"not json",
        b"[]",
    ];
    for bytes in stores {
        std::fs::write(&path, bytes).expect("write unreadable store");
        assert!(!is_muted(home, "a:1", 1.0));
        assert!(set_mute(&path, "c:3", None, 1.0).is_err());
        assert!(clear_mute(&path, "a:1", 1.0).is_err());
        for args in ["", "5m"] {
            let reply = handle_mute(home, "c:3", args, || 1.0);
            assert!(reply.starts_with("❌ Could not save the mute"), "{reply}");
        }
        let kept = std::fs::read(&path).expect("read store back");
        assert_eq!(kept, bytes, "the file must be left as it was");
    }
}

#[test]
fn a_store_that_cannot_be_written_is_reported() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let file = tmp.path().join("file");
    std::fs::write(&file, "").expect("write blocking file");
    // A home below a file can be neither read nor written.
    let home = file.join("home");
    assert!(handle_mute(&home, "a:1", "", || 1.0).starts_with("❌ Could not save the mute"));
    assert!(handle_mute(&home, "a:1", "5m", || 1.0).starts_with("❌ Could not save the mute"));
    assert!(now() > 0.0);
}

#[cfg(unix)]
#[test]
fn a_live_mute_that_cannot_be_lifted_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    // Leaves the lock file in place, so only the store write can fail.
    assert_eq!(handle_mute(home, "a:1", "", || 0.0), MUTED);
    std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o555)).expect("lock dir");
    // Root ignores the mode, so there is nothing to test.
    let ignored = std::fs::write(home.join("probe"), "").is_ok();
    let reply = handle_mute(home, "a:1", "", || 1.0);
    std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o755)).expect("unlock dir");
    // Reported, not left looking lifted.
    assert!(
        ignored || reply.starts_with("❌ Could not save the mute"),
        "{reply}"
    );
    assert!(ignored || is_muted(home, "a:1", 1.0));
}

#[test]
fn chat_key_keeps_platforms_distinct_with_colon_chat_ids() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let telegram_topic = chat_key("telegram", "123:456");
    let wecom_dm = chat_key("wecom_callback", "corp:user");
    let matrix_room = chat_key("matrix", "!room:example.org");
    assert_eq!(telegram_topic, "telegram:123:456");
    assert_eq!(wecom_dm, "wecom_callback:corp:user");
    assert_eq!(matrix_room, "matrix:!room:example.org");

    set_mute(&store_path(home), &telegram_topic, None, 10.0).expect("mute telegram topic");
    assert!(
        is_muted(home, &telegram_topic, 10.0),
        "{telegram_topic} should be muted"
    );
    assert!(
        !is_muted(home, &chat_key("telegram", "123"), 10.0),
        "parent telegram chat must not inherit topic mute"
    );
    assert!(
        !is_muted(home, &wecom_dm, 10.0),
        "{wecom_dm} must stay unmuted"
    );
    assert!(
        !is_muted(home, &matrix_room, 10.0),
        "{matrix_room} must stay unmuted"
    );
}

#[cfg(unix)]
#[test]
fn mute_store_is_owner_only_from_first_creation_and_tightens_existing_file() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let path = store_path(home);

    set_mute(&store_path(home), "telegram:42", None, 100.0).expect("create mute store");
    let created_mode = std::fs::symlink_metadata(&path)
        .expect("stat created store")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        created_mode, 0o600,
        "first-created mute store must be owner-only, got {created_mode:#o}"
    );

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("loosen mode");
    assert!(clear_mute(&store_path(home), "telegram:42", 200.0).expect("clear mute"));
    let updated_mode = std::fs::symlink_metadata(&path)
        .expect("stat updated store")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        updated_mode, 0o600,
        "rewritten mute store must tighten back to owner-only, got {updated_mode:#o}"
    );
}

#[test]
fn concurrent_mutes_preserve_every_chat() {
    const THREADS: usize = 16;
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let barrier = Barrier::new(THREADS);

    thread::scope(|scope| {
        for idx in 0..THREADS {
            let barrier = &barrier;
            scope.spawn(move || {
                let key = chat_key("telegram", &idx.to_string());
                barrier.wait();
                assert_eq!(handle_mute(home, &key, "", || 100.0), MUTED);
            });
        }
    });

    let store = load(home);
    assert_eq!(
        store.len(),
        THREADS,
        "all {THREADS} keys must survive concurrent mutes"
    );
    for idx in 0..THREADS {
        let key = chat_key("telegram", &idx.to_string());
        assert!(is_muted(home, &key, 100.0), "{key} must remain muted");
    }
}

fn assert_mixed_mute_results(home: &Path, bystander: &str, pairs: usize) {
    assert!(
        is_muted(home, bystander, 200.0),
        "bystander must stay muted"
    );
    assert_eq!(
        load(home).len(),
        pairs * 2 + 1,
        "store must keep all active and cleared chats"
    );
    for idx in 0..pairs {
        let cleared = chat_key("clear", &idx.to_string());
        let added = chat_key("add", &idx.to_string());
        assert!(
            !is_muted(home, &cleared, 200.0),
            "{cleared} must be unmuted"
        );
        assert!(
            is_muted(home, &cleared, 150.0),
            "{cleared} keeps prior interval"
        );
        assert!(is_muted(home, &added, 200.0), "{added} must be muted");
    }
}

#[test]
fn concurrent_mutes_and_unmutes_keep_other_chats_intact() {
    const PAIRS: usize = 8;
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let bystander = chat_key("telegram", "keep");
    set_mute(&store_path(home), &bystander, None, 100.0).expect("seed bystander");
    for idx in 0..PAIRS {
        let key = chat_key("clear", &idx.to_string());
        set_mute(&store_path(home), &key, None, 100.0).expect("seed mute to clear");
    }

    let barrier = Barrier::new(PAIRS * 2);
    thread::scope(|scope| {
        for idx in 0..PAIRS {
            let barrier = &barrier;
            scope.spawn(move || {
                let key = chat_key("clear", &idx.to_string());
                barrier.wait();
                assert_eq!(handle_mute(home, &key, "", || 200.0), UNMUTED);
            });
            scope.spawn(move || {
                let key = chat_key("add", &idx.to_string());
                barrier.wait();
                assert_eq!(handle_mute(home, &key, "", || 200.0), MUTED);
            });
        }
    });

    assert_mixed_mute_results(home, &bystander, PAIRS);
}

#[test]
fn two_bare_mutes_at_once_mute_then_unmute() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let (entered, first_is_inside) = mpsc::channel();
    thread::scope(|scope| {
        let second = scope.spawn(move || {
            first_is_inside.recv().expect("first /mute under way");
            handle_mute(home, "a:1", "", || 101.0)
        });
        let first = handle_mute(home, "a:1", "", move || {
            // Another process sees the lock as this separate handle does.
            let other = std::fs::File::open(home.join(".chat_mutes.json.lock")).expect("lock file");
            assert!(
                matches!(other.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
                "the lock must be held before the store is read"
            );
            entered.send(()).expect("start the second /mute");
            100.0
        });
        assert_eq!(first, MUTED);
        assert_eq!(second.join().expect("second /mute"), UNMUTED);
    });
    assert!(is_muted(home, "a:1", 100.5));
    assert!(!is_muted(home, "a:1", 101.0));
}

#[cfg(unix)]
#[test]
fn homes_linked_to_one_store_share_its_lock() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let shared = tmp.path().join("shared.json");
    let homes = ["one", "two"].map(|name| {
        let home = tmp.path().join(name);
        std::fs::create_dir(&home).expect("create home");
        std::os::unix::fs::symlink(&shared, store_path(&home)).expect("link store");
        home
    });
    for (home, key) in homes.iter().zip(["a:1", "b:2"]) {
        let reply = handle_mute(home, key, "", || {
            let lock = std::fs::File::open(tmp.path().join("shared.json.lock"))
                .expect("lock file beside the shared store");
            assert!(
                matches!(lock.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
                "each home must hold the shared store's lock"
            );
            100.0
        });
        assert_eq!(reply, MUTED);
    }
    for home in &homes {
        assert!(store_path(home).is_symlink(), "the store link was replaced");
        assert!(is_muted(home, "a:1", 100.0) && is_muted(home, "b:2", 100.0));
    }
}

#[cfg(unix)]
#[test]
fn a_store_linked_into_a_missing_folder_is_reported_and_not_created() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let missing = tmp.path().join("missing");
    std::os::unix::fs::symlink(missing.join("shared.json"), store_path(tmp.path()))
        .expect("link store");
    let reply = handle_mute(tmp.path(), "a:1", "", || 1.0);
    assert!(reply.starts_with("❌ Could not save the mute"), "{reply}");
    assert!(!missing.exists(), "the missing folder was created");
}

#[tokio::test]
async fn waiting_for_the_lock_leaves_the_runtime_free() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().to_path_buf();
    let held = hermes_config::loader::lock_for_update(&store_path(&home)).expect("hold the lock");
    // This test has one runtime thread. If the wait blocked it, the lock would
    // never be released and the reply would be an error.
    let (reply, ()) = tokio::join!(
        biased;
        run_mute(home.clone(), "a:1".to_owned(), String::new()),
        async { drop(held) },
    );
    assert_eq!(reply, MUTED);
    assert!(is_muted(&home, "a:1", now()));
}
