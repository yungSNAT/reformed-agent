use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;

use super::attempts::{
    abandon_if_needed, list_marker_names, read_marker, write_marker, MarkerStatus, PendingMarker,
    MAX_LINEAGE_BYTES, MAX_MARKER_BYTES, MAX_RECOVERED_RECORDS_PER_NOTE, MAX_RECOVERY_ATTEMPTS,
};
use super::{
    mark_delivered, pending_dir, read_lineage, record_path, recover, render_candidates,
    write_lineage, RecoveryCandidate, SubAgentLineage, SubAgentStatus, RECOVERED_RESULTS_CLOSE,
};

const BASE_TS: &str = "2026-11-01T00:00:00Z";
const DEFAULT_LIMIT: Duration = Duration::from_secs(600);

fn make_lineage(id: &str, session: &str, status: SubAgentStatus, ts: &str) -> SubAgentLineage {
    serde_json::from_value(serde_json::json!({
        "sub_agent_id": id,
        "parent_session_id": session,
        "task": format!("task {id}"),
        "depth": 1,
        "max_depth": 4,
        "status": status,
        "started_at": ts,
        "delivered": false,
        "result": format!("answer {id}"),
    }))
    .expect("fixture SubAgentLineage JSON must deserialize")
}

fn marker_file(home: &Path, session: &str, id: &str) -> PathBuf {
    pending_dir(home, session).join(id)
}

fn write_completed(home: &Path, session: &str, id: &str, ts: &str) {
    write_lineage(
        home,
        &make_lineage(id, session, SubAgentStatus::Completed, ts),
    );
}

fn seed_custom_marker(home: &Path, session: &str, id: &str, raw: &[u8]) -> PathBuf {
    write_completed(home, session, id, BASE_TS);
    let path = marker_file(home, session, id);
    fs::write(&path, raw).expect("overwrite marker fixture");
    path
}

fn assert_marker(path: &Path, attempts: u32, status: MarkerStatus) {
    assert_eq!(
        read_marker(path).expect("marker must remain readable"),
        PendingMarker {
            recovery_attempts: attempts,
            status,
        }
    );
}

#[test]
fn continuation_recovery_displays_the_child_but_acknowledges_the_run() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let session = "continuation";
    let child = "child.run-resumed";
    let run = "child.run-resumed.run-82127ce5-1516-47ac-9849-16d1e6467366";
    write_completed(home, session, child, BASE_TS);
    write_completed(home, session, run, BASE_TS);

    let (note, ids) = recover(home, session, DEFAULT_LIMIT).unwrap();
    assert_eq!(note.matches(" (child.run-resumed): ").count(), 2);
    assert!(ids.iter().any(|id| id == run));
    mark_delivered(home, session, &HashSet::from([child.to_string()]));

    let (next, ids) = recover(home, session, DEFAULT_LIMIT).unwrap();
    assert_eq!(ids, [run]);
    assert!(next.contains(" (child.run-resumed): "));
    assert_marker(&marker_file(home, session, run), 2, MarkerStatus::Pending);
    mark_delivered(home, session, &ids.into_iter().collect());
    assert!(recover(home, session, DEFAULT_LIMIT).is_none());
}

#[test]
fn legacy_empty_and_partial_json_markers_deserialize_with_default_attempts() {
    let home = tempfile::tempdir().expect("create tempdir");
    let cases: [(&str, &[u8], u32); 5] = [
        ("m-empty", b"", 0),
        ("m-ws", b" \n\t ", 0),
        ("m-bare", b"{}", 0),
        ("m-extra", br#"{"sub_agent_id":"m-extra","legacy":true}"#, 0),
        ("m-part", br#"{"recovery_attempts":3}"#, 3),
    ];
    let paths: Vec<(PathBuf, u32)> = cases
        .into_iter()
        .map(|(id, raw, want)| (seed_custom_marker(home.path(), "s-legacy", id, raw), want))
        .collect();
    for (path, want) in &paths {
        assert_marker(path, *want, MarkerStatus::Pending);
    }

    let (_, ids) =
        recover(home.path(), "s-legacy", DEFAULT_LIMIT).expect("legacy markers should recover");
    assert_eq!(ids.len(), 5, "all five legacy markers should resurface");
    assert_marker(&paths[0].0, 1, MarkerStatus::Pending);
    assert_marker(&paths[4].0, 4, MarkerStatus::Pending);
}

#[test]
fn busy_recovery_lock_leaves_the_attempt_available() {
    let home = tempfile::tempdir().unwrap();
    let path = seed_custom_marker(home.path(), "busy", "done", b"{}");
    let dir = pending_dir(home.path(), "busy");
    let held = super::attempts::lock_recovery(&dir).unwrap();
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;

        let info =
            std::fs::read_to_string(format!("/proc/self/fdinfo/{}", held.as_raw_fd())).unwrap();
        let flags = info
            .lines()
            .find_map(|line| line.strip_prefix("flags:"))
            .unwrap();
        let flags = i32::from_str_radix(flags.trim(), 8).unwrap();
        assert_ne!(flags & libc::O_NONBLOCK, 0);
        assert_ne!(flags & libc::O_NOFOLLOW, 0);
    }
    assert!(recover(home.path(), "busy", DEFAULT_LIMIT).is_none());
    assert_marker(&path, 0, MarkerStatus::Pending);
    drop(held);
    assert!(recover(home.path(), "busy", DEFAULT_LIMIT).is_some());
    assert_marker(&path, 1, MarkerStatus::Pending);
}

#[test]
fn concurrent_recovery_offers_the_last_attempt_only_once() {
    let home = tempfile::tempdir().unwrap();
    let path = seed_custom_marker(home.path(), "race", "done", br#"{"recovery_attempts":7}"#);
    let start = std::sync::Barrier::new(8);
    let offers = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    recover(home.path(), "race", DEFAULT_LIMIT)
                })
            })
            .collect();
        workers
            .into_iter()
            .filter_map(|worker| worker.join().unwrap())
            .count()
    });
    assert_eq!(offers, 1);
    assert_marker(&path, 8, MarkerStatus::Abandoned);
}

#[test]
fn recovery_attempts_increment_1_to_8_and_abandon_after_8() {
    let home = tempfile::tempdir().expect("create tempdir");
    let session = "s-cap";
    write_completed(home.path(), session, "done", BASE_TS);
    write_lineage(
        home.path(),
        &make_lineage("hung", session, SubAgentStatus::Started, BASE_TS),
    );
    let mut live = make_lineage("live", session, SubAgentStatus::Started, BASE_TS);
    live.started_at = Timestamp::now();
    write_lineage(home.path(), &live);

    for expected in 1..=MAX_RECOVERY_ATTEMPTS {
        let (note, ids) =
            recover(home.path(), session, DEFAULT_LIMIT).expect("record resurfaces within cap");
        assert_eq!(ids, vec!["done", "hung"]);
        let want_status = if expected == MAX_RECOVERY_ATTEMPTS {
            MarkerStatus::Abandoned
        } else {
            MarkerStatus::Pending
        };
        assert_marker(
            &marker_file(home.path(), session, "done"),
            expected,
            want_status,
        );
        assert_marker(
            &marker_file(home.path(), session, "hung"),
            expected,
            want_status,
        );
        assert_eq!(
            note.contains("final recovery attempt 8/8; abandoned if undelivered"),
            expected == MAX_RECOVERY_ATTEMPTS
        );
    }

    assert_marker(
        &marker_file(home.path(), session, "live"),
        0,
        MarkerStatus::Pending,
    );
    assert!(recover(home.path(), session, DEFAULT_LIMIT).is_none());
    assert_marker(
        &marker_file(home.path(), session, "done"),
        MAX_RECOVERY_ATTEMPTS,
        MarkerStatus::Abandoned,
    );
}

#[test]
fn final_attempt_delivery_and_pre_exhausted_markers_transition_cleanly() {
    let home = tempfile::tempdir().expect("create tempdir");
    let path = seed_custom_marker(
        home.path(),
        "s-final",
        "eighth",
        br#"{"recovery_attempts":7,"status":"pending"}"#,
    );
    let (note, ids) =
        recover(home.path(), "s-final", DEFAULT_LIMIT).expect("attempt 8 resurfaces once");
    assert_eq!(ids, vec!["eighth"]);
    assert!(note.contains("final recovery attempt 8/8; abandoned if undelivered"));
    assert_marker(&path, MAX_RECOVERY_ATTEMPTS, MarkerStatus::Abandoned);

    mark_delivered(
        home.path(),
        "s-final",
        &HashSet::from(["eighth".to_string()]),
    );
    let delivered = read_lineage(home.path(), "eighth").expect("lineage stays readable");
    assert_eq!((delivered.delivered, delivered.result), (Some(true), None));
    assert!(!path.exists(), "marker must be removed after delivery");

    let stale = seed_custom_marker(
        home.path(),
        "s-pre",
        "stale-cap",
        br#"{"recovery_attempts":8,"status":"pending"}"#,
    );
    assert!(recover(home.path(), "s-pre", DEFAULT_LIMIT).is_none());
    assert_marker(&stale, MAX_RECOVERY_ATTEMPTS, MarkerStatus::Abandoned);

    let blocked = home.path().join("blocked-parent");
    fs::write(&blocked, b"file").expect("create blocking file");
    let mut failing = PendingMarker {
        recovery_attempts: MAX_RECOVERY_ATTEMPTS,
        status: MarkerStatus::Pending,
    };
    abandon_if_needed(&blocked.join("child"), &mut failing);
    assert_eq!(failing.status, MarkerStatus::Abandoned);
}

fn seed_timed_batch(home: &Path, session: &str, prefix: &str, count: usize) {
    for idx in 0..count {
        let id = format!("{prefix}-{idx:02}");
        let ts = format!("2026-11-01T01:{idx:02}:00Z");
        write_completed(home, session, &id, &ts);
    }
}

fn assert_capped_window(ids: &[String], newest: &str, oldest: &str) {
    assert_eq!(ids.len(), MAX_RECOVERED_RECORDS_PER_NOTE);
    assert_eq!(ids.first().map(String::as_str), Some(newest));
    assert_eq!(ids.last().map(String::as_str), Some(oldest));
}

#[test]
fn note_cap_handles_zero_and_exact_boundary_counts() {
    let home = tempfile::tempdir().expect("create tempdir");
    assert!(recover(home.path(), "s-zero", DEFAULT_LIMIT).is_none());

    seed_timed_batch(
        home.path(),
        "s-exact",
        "exact",
        MAX_RECOVERED_RECORDS_PER_NOTE,
    );
    let (note, ids) =
        recover(home.path(), "s-exact", DEFAULT_LIMIT).expect("exact boundary recovers");
    assert_capped_window(&ids, "exact-09", "exact-00");
    assert!(!note.contains("omitted"), "exact boundary omits nothing");
}

#[test]
fn note_cap_reports_omitted_count_and_preserves_omitted_attempts() {
    let home = tempfile::tempdir().expect("create tempdir");
    seed_timed_batch(
        home.path(),
        "s-storm",
        "storm",
        MAX_RECOVERED_RECORDS_PER_NOTE + 3,
    );
    seed_custom_marker(
        home.path(),
        "s-storm",
        "already-gone",
        br#"{"recovery_attempts":8,"status":"abandoned"}"#,
    );

    let (note, ids) =
        recover(home.path(), "s-storm", DEFAULT_LIMIT).expect("storm recovers top cap");
    assert_capped_window(&ids, "storm-12", "storm-03");
    assert!(note.contains("... and 3 additional recovered record(s) omitted"));
    assert!(note.ends_with(RECOVERED_RESULTS_CLOSE));
    for omitted_id in ["storm-00", "storm-01", "storm-02"] {
        assert_marker(
            &marker_file(home.path(), "s-storm", omitted_id),
            0,
            MarkerStatus::Pending,
        );
    }

    let delivered: HashSet<String> = ids.into_iter().collect();
    mark_delivered(home.path(), "s-storm", &delivered);
    let (next_note, next_ids) =
        recover(home.path(), "s-storm", DEFAULT_LIMIT).expect("omitted batch surfaces next");
    assert_eq!(next_ids, vec!["storm-02", "storm-01", "storm-00"]);
    assert!(!next_note.contains("omitted"));
}

#[test]
fn corrupt_oversized_hidden_and_stale_markers_fail_cleanly() {
    let home = tempfile::tempdir().expect("create tempdir");
    let session = "s-bad";
    let corrupt = seed_custom_marker(home.path(), session, "corrupt", b"{not valid json");
    assert_eq!(
        read_marker(&corrupt).expect_err("corrupt").kind(),
        ErrorKind::InvalidData
    );

    let prefix = r#"{"recovery_attempts":2,"pad":""#;
    let suffix = r#""}"#;
    let pad = "a".repeat(MAX_MARKER_BYTES - prefix.len() - suffix.len());
    let exact_body = format!("{prefix}{pad}{suffix}");
    let exact_path = seed_custom_marker(home.path(), session, "exact-64k", exact_body.as_bytes());
    assert_marker(&exact_path, 2, MarkerStatus::Pending);

    let over = seed_custom_marker(
        home.path(),
        session,
        "huge",
        &vec![b' '; MAX_MARKER_BYTES + 1],
    );
    assert_eq!(
        read_marker(&over).expect_err("oversized").kind(),
        ErrorKind::InvalidData
    );
    fs::write(marker_file(home.path(), session, ".stray.tmp.1"), b"tmp").expect("hidden temp");
    fs::write(marker_file(home.path(), session, "orphan"), b"{}").expect("orphan marker");

    let mut stale = make_lineage(
        "wrong-sess",
        "other-sess",
        SubAgentStatus::Completed,
        BASE_TS,
    );
    write_lineage(home.path(), &stale);
    fs::write(marker_file(home.path(), session, "wrong-sess"), b"{}").expect("wrong-sess marker");

    stale.sub_agent_id = "done-already".to_string();
    stale.parent_session_id = Some(session.to_string());
    stale.delivered = Some(true);
    write_lineage(home.path(), &stale);
    fs::write(marker_file(home.path(), session, "done-already"), b"{}").expect("delivered marker");

    let (_, ids) =
        recover(home.path(), session, DEFAULT_LIMIT).expect("valid 64k marker recovers cleanly");
    assert_eq!(ids, vec!["exact-64k"]);
}

#[test]
fn marker_validation_and_render_persist_failure_fail_closed() {
    let home = tempfile::tempdir().expect("create tempdir");
    for invalid in [Path::new(""), Path::new("bare"), Path::new("\0/marker")] {
        let err = write_marker(invalid, &PendingMarker::default()).expect_err("invalid path");
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
    }

    let dir_marker = pending_dir(home.path(), "s-dir").join("dir-marker");
    fs::create_dir_all(&dir_marker).expect("create dir marker");
    assert_eq!(
        read_marker(&dir_marker).expect_err("dir read").kind(),
        ErrorKind::InvalidInput
    );
    let err = write_marker(&dir_marker, &PendingMarker::default()).expect_err("dir write");
    assert_eq!(err.kind(), ErrorKind::InvalidInput);

    let candidate = RecoveryCandidate {
        record: make_lineage("dir-marker", "s-dir", SubAgentStatus::Completed, BASE_TS),
        marker_path: dir_marker,
        marker: PendingMarker::default(),
        status: "completed".to_string(),
    };
    assert!(render_candidates(home.path(), vec![candidate], 0).is_none());
}

#[test]
fn byte_limits_are_64_kib_for_markers_and_16_mib_for_lineage() {
    assert_eq!(MAX_MARKER_BYTES, 65_536);
    assert_eq!(MAX_LINEAGE_BYTES, 16_777_216);
}

#[test]
fn a_regular_file_in_place_of_the_pending_dir_is_refused() {
    let home = tempfile::tempdir().expect("create tempdir");
    let pending = pending_dir(home.path(), "s-file-dir");
    let pending_root = pending.parent().expect("pending dir has a parent");
    fs::create_dir_all(pending_root).expect("create pending root");
    fs::write(&pending, b"file").expect("create blocking file");
    let err = write_marker(&pending.join("m"), &PendingMarker::default()).expect_err("file dir");
    // Creating the folder over the file would fail with AlreadyExists instead.
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    assert_eq!(fs::read(&pending).expect("file intact"), b"file");
}

#[cfg(unix)]
#[test]
fn unix_symlinks_are_refused_and_markers_are_owner_only() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let home = tempfile::tempdir().expect("create tempdir");
    let outside = home.path().join("outside-secret");
    let outside_dir = home.path().join("outside-dir");
    fs::write(&outside, b"do-not-touch").expect("write outside");
    fs::create_dir(&outside_dir).expect("create outside dir");

    write_completed(home.path(), "s-unix", "ok", BASE_TS);
    let mode = fs::metadata(marker_file(home.path(), "s-unix", "ok"))
        .expect("stat marker")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    let linked_marker = marker_file(home.path(), "s-unix", "linked");
    symlink(&outside, &linked_marker).expect("symlink marker");
    assert_eq!(
        read_marker(&linked_marker).expect_err("link read").kind(),
        ErrorKind::InvalidInput
    );
    let err = write_marker(&linked_marker, &PendingMarker::default()).expect_err("link write");
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    assert_eq!(
        recover(home.path(), "s-unix", DEFAULT_LIMIT).expect("ok").1,
        vec!["ok"]
    );

    symlink(&outside, record_path(home.path(), "linked-lin")).expect("symlink lineage");
    assert!(read_lineage(home.path(), "linked-lin").is_none());

    let link_pending = pending_dir(home.path(), "s-link-dir");
    symlink(&outside_dir, &link_pending).expect("symlink pending dir");
    assert!(list_marker_names(&link_pending).is_empty());
    let err = write_marker(&link_pending.join("x"), &PendingMarker::default()).expect_err("dir");
    assert_eq!(err.kind(), ErrorKind::InvalidInput);

    let alt = tempfile::tempdir().expect("create alt tempdir");
    let pending_root = alt.path().join("subagents").join("pending");
    fs::create_dir_all(alt.path().join("subagents")).expect("create subagents dir");
    symlink(&outside_dir, &pending_root).expect("symlink pending root");
    let root_pending = pending_dir(alt.path(), "s-root");
    assert!(list_marker_names(&root_pending).is_empty());
    let err = write_marker(&root_pending.join("x"), &PendingMarker::default()).expect_err("root");
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    assert_eq!(fs::read(&outside).expect("outside intact"), b"do-not-touch");
}

#[cfg(unix)]
#[test]
fn unix_marker_listing_refuses_a_linked_dir_or_parent_with_entries() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().expect("create tempdir");
    let outside = home.path().join("outside-dir");
    fs::create_dir(&outside).expect("create outside dir");
    fs::write(outside.join("leak"), b"x").expect("write outside entry");

    let link_pending = pending_dir(home.path(), "s-link-full");
    fs::create_dir_all(link_pending.parent().expect("pending root")).expect("create root");
    symlink(&outside, &link_pending).expect("symlink pending dir");
    assert!(list_marker_names(&link_pending).is_empty());

    // The pending root is the link; the session dir under it is a real dir.
    let alt = tempfile::tempdir().expect("create alt tempdir");
    fs::create_dir_all(alt.path().join("subagents")).expect("create subagents dir");
    symlink(&outside, alt.path().join("subagents").join("pending")).expect("symlink root");
    let root_pending = pending_dir(alt.path(), "s-root-full");
    let hash = root_pending.file_name().expect("session hash");
    fs::create_dir(outside.join(hash)).expect("create session dir in target");
    fs::write(outside.join(hash).join("leak"), b"x").expect("write session entry");
    assert!(root_pending.is_dir());
    assert!(list_marker_names(&root_pending).is_empty());
}

#[cfg(windows)]
fn make_windows_junction(link: &Path, target: &Path) {
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .status()
        .expect("run mklink /J");
    assert!(status.success(), "mklink /J must succeed");
}

#[cfg(windows)]
#[test]
fn windows_junctions_are_refused_for_markers_lineage_and_pending_dirs() {
    let home = tempfile::tempdir().expect("create tempdir");
    let outside = home.path().join("outside-target");
    fs::create_dir(&outside).expect("create outside dir");
    fs::write(outside.join("keep.txt"), b"intact").expect("write sentinel");

    write_completed(home.path(), "s-win", "ok", BASE_TS);
    let junc_marker = marker_file(home.path(), "s-win", "junc-marker");
    make_windows_junction(&junc_marker, &outside);
    assert_eq!(
        read_marker(&junc_marker).expect_err("junc read").kind(),
        ErrorKind::InvalidInput
    );
    let err = write_marker(&junc_marker, &PendingMarker::default()).expect_err("junc write");
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    assert_eq!(
        recover(home.path(), "s-win", DEFAULT_LIMIT).expect("ok").1,
        vec!["ok"]
    );

    let junc_lineage = record_path(home.path(), "junc-lineage");
    make_windows_junction(&junc_lineage, &outside);
    assert!(read_lineage(home.path(), "junc-lineage").is_none());

    let junc_pending = pending_dir(home.path(), "s-junc-dir");
    make_windows_junction(&junc_pending, &outside);
    assert!(list_marker_names(&junc_pending).is_empty());
    let err = write_marker(&junc_pending.join("x"), &PendingMarker::default()).expect_err("dir");
    assert_eq!(err.kind(), ErrorKind::InvalidInput);

    let alt = tempfile::tempdir().expect("create alt tempdir");
    fs::create_dir_all(alt.path().join("subagents")).expect("create subagents dir");
    let junc_root = alt.path().join("subagents").join("pending");
    make_windows_junction(&junc_root, &outside);
    let root_pending = pending_dir(alt.path(), "s-root");
    assert!(list_marker_names(&root_pending).is_empty());
    let err = write_marker(&root_pending.join("x"), &PendingMarker::default()).expect_err("root");
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    assert_eq!(
        fs::read(outside.join("keep.txt")).expect("sentinel"),
        b"intact"
    );
    for link in [junc_marker, junc_lineage, junc_pending, junc_root] {
        let _ = fs::remove_dir(link);
    }
}
