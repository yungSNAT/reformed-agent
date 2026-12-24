use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use hermes_core::ToolHandler;
use serde_json::json;

use super::read_loop::{
    disk_metadata_stamp, system_time_to_nanos, DiskMetadataStamp, ReadContentFingerprint,
    ReadLoopKey, ReadLoopTracker, ReadLoopVerdict, ReadRange, MAX_LOOP_ENTRIES,
};
use crate::backends::file::LocalPatchBackend;
use crate::tools::file::{PatchHandler, ReadFileHandler, WriteFileHandler};

fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread tokio runtime")
        .block_on(future)
}

fn on_local<T>(home: &Path, run: impl FnOnce() -> T) -> T {
    crate::test_env::with_env(
        &[
            ("TERMINAL_ENV", None),
            ("TERMINAL_BACKEND", None),
            ("HERMES_HOME", Some(home)),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        run,
    )
}

fn loop_key(path: &str, offset: u64, limit: Option<u64>) -> ReadLoopKey {
    ReadLoopKey {
        path: PathBuf::from(path),
        range: ReadRange::Forward { offset, limit },
    }
}

fn settled_read(
    backend: Arc<dyn hermes_core::TerminalBackend>,
    mut params: serde_json::Value,
) -> Result<String, hermes_core::ToolError> {
    super::prepare_call("read_file", &mut params);
    let result = block_on(ReadFileHandler::new(backend).execute(params.clone()));
    if let Ok(ref content) = result {
        super::delivered("read_file", &params, true, content, false);
    }
    result
}

fn fixture_file(
    name: &str,
    body: &str,
) -> (
    tempfile::TempDir,
    PathBuf,
    Arc<dyn hermes_core::TerminalBackend>,
) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let file = tmp.path().join(name);
    std::fs::write(&file, body).expect("write fixture");
    let backend: Arc<dyn hermes_core::TerminalBackend> =
        Arc::new(hermes_environments::LocalBackend::new(30, 100_000));
    (tmp, file, backend)
}

fn fp_with_stamp(body: &str, size: u64, mtime: i128) -> ReadContentFingerprint {
    ReadContentFingerprint::compute(
        body,
        Some(DiskMetadataStamp {
            size,
            mtime_nanos: Some(mtime),
        }),
    )
}

#[test]
fn tracker_warns_on_third_and_blocks_on_fourth_unchanged_read() {
    let mut tracker = ReadLoopTracker::default();
    let key = loop_key("/repo/src/lib.rs", 0, Some(50));
    let fp = fp_with_stamp("fn main() {}\n", 13, 1_000);

    for expected_count in [1, 2] {
        assert_eq!(
            tracker.record(key.clone(), fp, u64::from(expected_count)),
            ReadLoopVerdict::Allow {
                count: expected_count,
                version: 1
            }
        );
    }
    match tracker.record(key.clone(), fp, 3) {
        ReadLoopVerdict::Warn {
            count,
            version,
            warning,
        } => {
            assert_eq!((count, version), (3, 1));
            assert!(warning.contains("3 times"), "{warning}");
        }
        other => panic!("expected Warn on 3rd unchanged read, got {other:?}"),
    }
    match tracker.record(key.clone(), fp, 4) {
        ReadLoopVerdict::Block {
            count,
            version,
            notice,
        } => {
            assert_eq!((count, version), (4, 1));
            assert!(notice.contains("BLOCKED"), "{notice}");
        }
        other => panic!("expected Block on 4th unchanged read, got {other:?}"),
    }
    let fp_v2 = fp_with_stamp("fn main() { 1 }\n", 16, 2_000);
    assert_eq!(
        tracker.record(key, fp_v2, 5),
        ReadLoopVerdict::Allow {
            count: 1,
            version: 2
        }
    );
}

#[test]
fn tracker_invalidation_and_bounded_lru_eviction() {
    let mut tracker = ReadLoopTracker::with_capacity_limit(3);
    let k1 = loop_key("/repo/a.rs", 0, None);
    let k2 = loop_key("/repo/b.rs", 0, None);
    let k3 = loop_key("/repo/c.rs", 0, None);
    let k4 = loop_key("/repo/d.rs", 0, None);
    let fp = ReadContentFingerprint::compute("same", None);

    tracker.record(k1.clone(), fp, 1);
    tracker.record(k2.clone(), fp, 2);
    tracker.record(k3.clone(), fp, 3);
    // Touch k1 so k2 becomes least recently used.
    tracker.record(k1.clone(), fp, 4);
    assert_eq!(tracker.len(), 3);

    // Inserting k4 must evict k2 and keep capacity bounded at 3.
    tracker.record(k4.clone(), fp, 5);
    assert_eq!(tracker.len(), 3);
    assert!(!tracker.contains(&k2));
    assert!(tracker.contains(&k1));
    assert!(tracker.contains(&k3));
    assert!(tracker.contains(&k4));

    // Invalidating /repo/a.rs resets k1 without touching /repo/c.rs.
    tracker.record(k3.clone(), fp, 6);
    tracker.invalidate_path(Path::new("/repo/a.rs"), 7);
    assert_eq!(
        tracker.record(k1, fp, 8),
        ReadLoopVerdict::Allow {
            count: 1,
            version: 2
        }
    );
    assert!(matches!(
        tracker.record(k3, fp, 9),
        ReadLoopVerdict::Warn { count: 3, .. }
    ));

    // Verify default cap never grows past MAX_LOOP_ENTRIES.
    let mut default_tracker = ReadLoopTracker::default();
    for i in 0..=(MAX_LOOP_ENTRIES + 8) {
        let key = loop_key(&format!("/repo/f-{i}.rs"), 0, None);
        default_tracker.record(key, fp, i as u64 + 1);
    }
    assert_eq!(default_tracker.len(), MAX_LOOP_ENTRIES);
}

#[test]
fn disk_metadata_stamp_and_pre_epoch_time_conversion() {
    let (tmp, file, _backend) = fixture_file("stamp.txt", "hello");
    let stamp = block_on(disk_metadata_stamp(&file)).expect("existing file stamp");
    assert_eq!(stamp.size, 5);
    assert!(stamp.mtime_nanos.is_some());
    assert_eq!(
        block_on(disk_metadata_stamp(&tmp.path().join("missing.txt"))),
        None
    );

    let after = UNIX_EPOCH + Duration::from_secs(2);
    assert_eq!(system_time_to_nanos(after), 2_000_000_000);
    let before = UNIX_EPOCH - Duration::from_secs(3);
    assert_eq!(system_time_to_nanos(before), -3_000_000_000);
}

#[test]
fn same_size_external_rewrites_never_trigger_loop_warning_or_block() {
    let (tmp, live, backend) = fixture_file("colors.txt", "init\nblue\n");
    let path_str = live.to_str().expect("path");

    on_local(tmp.path(), || {
        for color in ["cyan", "gold", "pink", "mint", "teal"] {
            std::fs::write(&live, format!("{color}\nblue\n")).expect("rewrite");
            let out = settled_read(
                backend.clone(),
                json!({ "path": path_str, "_hermes_session": "loop-changing-colors" }),
            )
            .expect("changing file must never be blocked");
            assert_eq!(out, format!("{color}\nblue\n"));
            assert!(!out.contains("Warning:"), "{out}");
        }
    });
}

fn read_session(
    backend: &Arc<dyn hermes_core::TerminalBackend>,
    path: &str,
    session: &str,
) -> Result<String, hermes_core::ToolError> {
    settled_read(
        backend.clone(),
        json!({ "path": path, "_hermes_session": session }),
    )
}

#[test]
fn pending_reads_evict_the_oldest_and_ignore_delivery_after_invalidation() {
    let session = "loop-pending-eviction";
    super::state().session_mut(session).0.read_loop = ReadLoopTracker::with_capacity_limit(2);
    let calls = ["old", "kept", "written"].map(|path| {
        let mut params = json!({"_hermes_session": session});
        super::prepare_call("read_file", &mut params);
        let key = loop_key(path, 0, None);
        block_on(super::check_read_loop(
            &params, &key.path, false, key.range, "same",
        ));
        params
    });
    super::read_loop::invalidate_in_state(&mut super::state(), session, Path::new("written"));
    for params in calls {
        super::delivered("read_file", &params, true, "same", false);
    }
    let tracker = super::state().sessions.remove(session).unwrap().read_loop;
    assert_eq!(tracker.len(), 1);
    assert!(tracker.contains(&loop_key("kept", 0, None)));
}

#[test]
fn only_intact_deliveries_count_toward_the_read_loop_limit() {
    let (tmp, file, backend) = fixture_file("delivery.txt", "whole");
    let session = "loop-delivery";
    let path = file.to_str().unwrap();
    on_local(tmp.path(), || {
        for attempt in 0..5 {
            let mut params = json!({"path": path, "_hermes_session": session});
            super::prepare_call("read_file", &mut params);
            let result =
                block_on(ReadFileHandler::new(backend.clone()).execute(params.clone())).unwrap();
            assert_eq!(result, "whole");
            let deferred = attempt % 2 == 0;
            super::delivered("read_file", &params, deferred, &result, deferred);
            if deferred {
                super::settle_view(Some(session), super::call(&params).unwrap(), "masked");
            }
        }
        for _ in 0..2 {
            assert_eq!(read_session(&backend, path, session).unwrap(), "whole");
        }
        let mut params = json!({"path": path, "_hermes_session": session});
        super::prepare_call("read_file", &mut params);
        let result =
            block_on(ReadFileHandler::new(backend.clone()).execute(params.clone())).unwrap();
        assert!(result.contains("Warning:"));
        super::delivered("read_file", &params, true, &result, true);
        super::settle_view(Some(session), super::call(&params).unwrap(), &result);
        assert!(read_session(&backend, path, session)
            .unwrap()
            .contains("BLOCKED"));
    });
}

#[test]
fn unchanged_reads_warn_then_block_and_isolate_sessions() {
    let (tmp, file, backend) = fixture_file("loop.txt", "alpha\nbeta\n");
    let path_str = file.to_str().expect("path");
    let session = "loop-e2e-block";
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(log.reopen().unwrap()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    on_local(tmp.path(), || {
        for _ in 0..2 {
            assert_eq!(
                read_session(&backend, path_str, session).expect("clean read"),
                "alpha\nbeta\n"
            );
        }
        let r3 = read_session(&backend, path_str, session).expect("read 3 warns");
        assert!(r3.starts_with("alpha\nbeta\n\n\nWarning:"), "{r3}");

        for expected in ["4 times", "5 times"] {
            let blocked = read_session(&backend, path_str, session)
                .expect("blocked read returns non-error notice");
            assert!(
                blocked.contains("BLOCKED") && blocked.contains(expected),
                "{blocked}"
            );
            assert!(
                !blocked.contains("alpha") && !blocked.contains("beta"),
                "{blocked}"
            );
        }

        let events = std::fs::read_to_string(log.path()).unwrap();
        assert!(events.contains("read_file loop warning"));
        assert!(events.contains("read_file loop blocked"));

        // A different session is isolated while `session` is actively blocked.
        let other = read_session(&backend, path_str, "loop-e2e-other").expect("other session");
        assert_eq!(other, "alpha\nbeta\n");

        // Changing the file resets the loop counter and serves fresh contents cleanly.
        std::fs::write(&file, "fresh\nlines\n").expect("update fixture");
        let fresh = read_session(&backend, path_str, session).expect("changed file resets loop");
        assert_eq!(fresh, "fresh\nlines\n");
    });
}

#[test]
fn write_file_and_patch_reset_read_loop_counter() {
    let (tmp, file, backend) = fixture_file("edit-reset.txt", "alpha\nbeta\n");
    let path_str = file.to_str().expect("path");
    let session = "loop-e2e-edits";

    on_local(tmp.path(), || {
        for _ in 0..2 {
            settled_read(
                backend.clone(),
                json!({ "path": path_str, "_hermes_session": session }),
            )
            .expect("prime reads");
        }
        // write_file resets the counter even when writing identical content.
        block_on(WriteFileHandler::new(backend.clone()).execute(json!({
            "path": path_str,
            "content": "alpha\nbeta\n",
            "_hermes_session": session
        })))
        .expect("write_file");
        let after_write = settled_read(
            backend.clone(),
            json!({ "path": path_str, "_hermes_session": session }),
        )
        .expect("read after write_file");
        assert_eq!(after_write, "alpha\nbeta\n");

        // Second read after write, then patch resets counter so next read stays clean.
        settled_read(
            backend.clone(),
            json!({ "path": path_str, "_hermes_session": session }),
        )
        .expect("read 2 after write");
        let patch = PatchHandler::new(Arc::new(LocalPatchBackend::new()));
        block_on(patch.execute(json!({
            "path": path_str,
            "old_string": "alpha",
            "new_string": "gamma",
            "_hermes_session": session
        })))
        .expect("patch");
        let after_patch = settled_read(
            backend.clone(),
            json!({ "path": path_str, "_hermes_session": session }),
        )
        .expect("read after patch");
        assert_eq!(after_patch, "gamma\nbeta\n");
    });
}

#[test]
fn non_local_tail_and_different_ranges_are_tracked_cleanly() {
    let (tmp, file, backend) = fixture_file("multi.txt", "l1\nl2\nl3\nl4\n");
    let path_str = file.to_str().expect("path");

    // Exercise non-local path (tracked=None, is_local=false) and tail range.
    crate::test_env::with_env(
        &[
            ("TERMINAL_ENV", Some(Path::new("docker"))),
            ("HERMES_HOME", Some(tmp.path())),
        ],
        || {
            for expected in ["l3\nl4", "l3\nl4"] {
                let out = block_on(ReadFileHandler::new(backend.clone()).execute(json!({
                    "path": path_str,
                    "offset": -2,
                    "_hermes_session": "loop-remote-tail"
                })))
                .expect("remote tail read");
                assert_eq!(out, expected);
            }
            let warned = block_on(ReadFileHandler::new(backend.clone()).execute(json!({
                "path": path_str,
                "offset": -2,
                "_hermes_session": "loop-remote-tail"
            })))
            .expect("3rd remote tail warns");
            assert!(warned.contains("Warning:"), "{warned}");

            // A different line range in the same session starts fresh.
            let other_range = block_on(ReadFileHandler::new(backend).execute(json!({
                "path": path_str,
                "offset": 1,
                "limit": 2,
                "_hermes_session": "loop-remote-tail"
            })))
            .expect("different range");
            assert_eq!(other_range, "l1\nl2");
        },
    );

    // Invalidation of an unseen session is a safe no-op.
    block_on(super::note_patch(
        &json!({ "_hermes_session": "never-read-session" }),
        &file,
    ));
}
