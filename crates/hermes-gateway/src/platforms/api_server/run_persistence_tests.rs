// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::super::*;
use super::*;
use tempfile::tempdir;

fn make_record(id: &str, status: &str) -> RunRecord {
    let mut rec = RunRecord::new(
        id.to_string(),
        format!("sess-{id}"),
        "tester".to_string(),
        None,
        None,
        None,
    );
    if status != "queued" {
        rec.status = status.to_string();
        rec.push_event(&format!("run.{status}"), None);
        if rec.is_terminal() {
            rec.completed_at = Some(rec.created_at);
        }
    }
    rec
}

#[test]
fn validates_api_identifiers_and_user_ids_strictly() {
    assert_eq!(validate_optional_id("session_id", None).unwrap(), None);
    assert_eq!(
        validate_optional_id("session_id", Some("  sess-123  ")).unwrap(),
        Some("sess-123".to_string())
    );
    let max_ok = "a".repeat(MAX_IDENTIFIER_LEN);
    assert_eq!(
        validate_optional_id("session_id", Some(&max_ok)).unwrap(),
        Some(max_ok)
    );
    let too_long = "a".repeat(MAX_IDENTIFIER_LEN + 1);
    let padded_long = format!("{}a", " ".repeat(MAX_IDENTIFIER_LEN));
    for bad in [
        "",
        "   ",
        ".",
        "..",
        "a..b",
        "../escape",
        "a/b",
        "a\\b",
        "c:stream",
        "bad\nid",
        "bad\0id",
        too_long.as_str(),
        padded_long.as_str(),
    ] {
        assert!(
            validate_optional_id("session_id", Some(bad)).is_err(),
            "expected invalid: {bad:?}"
        );
    }

    assert_eq!(validate_optional_user_id(None).unwrap(), "api-client");
    assert_eq!(validate_optional_user_id(Some("")).unwrap(), "api-client");
    assert_eq!(
        validate_optional_user_id(Some("   ")).unwrap(),
        "api-client"
    );
    assert_eq!(
        validate_optional_user_id(Some(" alice-1 ")).unwrap(),
        "alice-1"
    );
    assert!(validate_optional_user_id(Some("alice\n")).is_err());
    assert!(validate_optional_user_id(Some("a..b")).is_err());
}

#[test]
fn parses_last_event_id_and_formats_resumable_sse_frames() {
    assert_eq!(parse_last_event_id(None).unwrap(), None);
    assert_eq!(parse_last_event_id(Some("0")).unwrap(), Some(0));
    assert_eq!(parse_last_event_id(Some("  42 ")).unwrap(), Some(42));
    for bad in ["", "   ", "-1", "+1", "abc", "999999999999999999999999"] {
        assert!(
            parse_last_event_id(Some(bad)).is_err(),
            "expected error for {bad:?}"
        );
    }

    let mut rec = make_record("run_sse", "running");
    rec.status = "completed".to_string();
    rec.push_event("run.completed", Some(serde_json::json!({"output": "ok"})));
    assert_eq!(rec.events[0]["seq"], 1);
    assert_eq!(rec.events[1]["seq"], 2);
    assert_eq!(rec.events[2]["seq"], 3);

    let full = format_run_events_sse(&rec, None);
    assert!(full.contains("id: 1\nevent: run.queued\n"));
    assert!(full.contains("id: 2\nevent: run.running\n"));
    assert!(full.contains("id: 3\nevent: run.completed\n"));

    let resumed = format_run_events_sse(&rec, Some(1));
    assert!(!resumed.contains("id: 1\n"));
    assert!(resumed.contains("id: 2\nevent: run.running\n"));
    assert!(resumed.contains("id: 3\nevent: run.completed\n"));
    assert_eq!(format_run_events_sse(&rec, Some(3)), "data: [DONE]\n\n");

    // Legacy events without `seq` and sparse/high explicit `seq` stay monotonic without overflow.
    let mut legacy = rec.clone();
    legacy.next_seq = 0;
    for ev in &mut legacy.events {
        ev.as_object_mut().unwrap().remove("seq");
    }
    assert_eq!(event_sequence(&legacy.events[1], 1), 2);
    legacy.push_event("run.extra", None);
    assert_eq!(legacy.events[3]["seq"], 4);

    legacy.next_seq = 10;
    legacy.push_event("run.jump", None);
    assert_eq!(legacy.events[4]["seq"], 11);

    legacy.next_seq = 0;
    legacy.events[4]["seq"] = serde_json::json!(20);
    legacy.push_event("run.after_high", None);
    assert_eq!(legacy.events[5]["seq"], 21);

    legacy.next_seq = u64::MAX;
    legacy.push_event("run.max", None);
    assert_eq!(legacy.events[6]["seq"], u64::MAX);

    let mut injected = make_record("run_sse_cr", "running");
    injected.push_event("run.step\r\nevent: injected", None);
    assert!(format_run_events_sse(&injected, Some(2)).contains("event: run.stepevent: injected\n"));
}

#[test]
fn run_store_persists_and_recovers_interrupted_runs_on_restart() {
    let dir = tempdir().unwrap();
    let path = dir.path().join(RUN_STORE_FILENAME);
    assert_eq!(
        default_run_store_path(),
        hermes_config::paths::hermes_home().join("api_runs.json")
    );
    assert!(read_run_store_bytes(&path, MAX_RUN_STORE_BYTES)
        .unwrap()
        .is_none());

    let mut store = RunStore::load_from_path(path.clone(), 8);
    store.insert(make_record("run_done", "completed"));
    assert!(std::fs::read_to_string(&path).unwrap().contains("run_done"));

    store.insert(make_record("run_queued", "queued"));
    store.insert(make_record("run_running", "running"));
    store.insert(make_record("run_stopping", "stopping"));
    store.update("run_running", |r| r.push_event("run.progress", None));
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("run.progress"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Reloading recovers all 3 active states to failed and writes the recovered state to disk.
    let reloaded = RunStore::load_from_path(path.clone(), 8);
    assert_eq!(reloaded.get("run_done").unwrap().status, "completed");
    for id in ["run_queued", "run_running", "run_stopping"] {
        let rec = reloaded.get(id).unwrap();
        assert_eq!(rec.status, "failed", "{id}");
        assert!(rec.completed_at.is_some());
        assert_eq!(
            rec.events.last().unwrap()["error"],
            "Run interrupted by server restart"
        );
    }
    let disk_after_recovery = std::fs::read_to_string(&path).unwrap();
    assert!(disk_after_recovery.contains("Run interrupted by server restart"));
    let expected_events = reloaded.get("run_running").unwrap().events.len();

    let reloaded_again = RunStore::load_from_path(path, 8);
    assert_eq!(reloaded_again.get("run_done").unwrap().status, "completed");
    assert_eq!(
        reloaded_again.get("run_running").unwrap().events.len(),
        expected_events
    );
}

#[tokio::test]
async fn run_store_enforces_lru_bounds_dedup_and_wakes_evicted_watchers() {
    let dir = tempdir().unwrap();
    let dup_path = dir.path().join("dup_runs.json");
    let payload = PersistedRunStore {
        version: RUN_STORE_SCHEMA_VERSION,
        runs: vec![
            make_record("dup", "completed"),
            make_record("dup", "completed"),
        ],
    };
    std::fs::write(&dup_path, serde_json::to_vec(&payload).unwrap()).unwrap();
    let deduped = RunStore::load_from_path(dup_path, 4);
    assert_eq!(deduped.order.len(), 1);

    let mut min_cap = RunStore::with_limits(0, None);
    min_cap.insert(make_record("r_only", "completed"));
    assert!(min_cap.get("r_only").is_some());

    // Bounded eviction drops oldest terminal runs first, keeping active runs.
    let store = Arc::new(RwLock::new(RunStore::with_limits(2, None)));
    {
        let mut guard = store.write().await;
        guard.insert(make_record("r_active", "running"));
        guard.insert(make_record("r_active", "running"));
        assert_eq!(guard.order.len(), 1);
        guard.insert(make_record("r_term", "completed"));
        guard.insert(make_record("r_new", "running"));
        assert!(guard.get("r_term").is_none());
        assert_eq!(guard.notifiers.len(), guard.records.len());
    }

    // Evicting an active run wakes any waiting SSE subscriber immediately instead of hanging.
    let waiter = tokio::spawn(wait_for_run_event_snapshot_with_timeout(
        Arc::clone(&store),
        "r_active",
        Duration::from_secs(10),
    ));
    tokio::task::yield_now().await;
    store
        .write()
        .await
        .insert(make_record("r_overflow", "running"));
    let resolved = tokio::time::timeout(Duration::from_secs(2), waiter)
        .await
        .expect("eviction must wake watcher")
        .unwrap();
    assert!(resolved.is_none());
    let guard = store.read().await;
    assert!(guard.get("r_active").is_none());
    assert!(guard.get("r_new").is_some());
    assert!(guard.get("r_overflow").is_some());
    assert_eq!(guard.notifiers.len(), guard.records.len());
}

#[test]
fn run_store_preserves_unusable_files_and_checks_exact_size_bounds() {
    let dir = tempdir().unwrap();

    let exact = dir.path().join("exact.json");
    std::fs::write(&exact, vec![b' '; 64]).unwrap();
    assert_eq!(read_run_store_bytes(&exact, 64).unwrap().unwrap().len(), 64);
    assert!(read_run_store_bytes(&exact, 63).is_err());

    let corrupt = dir.path().join("corrupt.json");
    std::fs::write(&corrupt, b"{not valid json").unwrap();
    let mut corrupt_store = RunStore::load_from_path(corrupt.clone(), 4);
    assert!(corrupt_store.records.is_empty());
    corrupt_store.insert(make_record("no_clobber", "completed"));
    assert_eq!(std::fs::read(&corrupt).unwrap(), b"{not valid json");

    let wrong_ver = dir.path().join("wrong_ver.json");
    let v99 = br#"{"version": 99, "runs": []}"#;
    std::fs::write(&wrong_ver, v99).unwrap();
    let mut future_store = RunStore::load_from_path(wrong_ver.clone(), 4);
    assert!(future_store.records.is_empty());
    future_store.insert(make_record("no_clobber", "completed"));
    assert_eq!(std::fs::read(&wrong_ver).unwrap(), v99);

    let oversized = dir.path().join("oversized.json");
    let big = vec![b' '; 128];
    std::fs::write(&oversized, &big).unwrap();
    let mut big_store = RunStore::load_from_path_with_caps(oversized.clone(), 4, 64);
    assert!(big_store.records.is_empty());
    big_store.insert(make_record("no_clobber", "completed"));
    assert_eq!(std::fs::read(&oversized).unwrap(), big);

    assert!(read_run_store_bytes(Path::new("bad\0path"), 64).is_err());

    let subdir = dir.path().join("as_dir");
    std::fs::create_dir(&subdir).unwrap();
    assert!(read_run_store_bytes(&subdir, 64).is_err());
    let mut unwritable = RunStore::with_limits(2, Some(subdir));
    unwritable.insert(make_record("r1", "completed"));
    assert!(unwritable.get("r1").is_some());

    #[cfg(unix)]
    {
        let real = dir.path().join("real.json");
        std::fs::write(&real, br#"{"version": 1, "runs": []}"#).unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(read_run_store_bytes(&link, MAX_RUN_STORE_BYTES).is_err());
    }
}

#[test]
fn failed_bounded_persistence_preserves_in_memory_runs() {
    let dir = tempdir().unwrap();
    let destination = dir.path().join("destination");
    std::fs::create_dir(&destination).unwrap();
    let mut store = RunStore::with_limits(2, Some(destination));
    store.insert(make_record("r1", "completed"));
    store.insert(make_record("r2", "completed"));
    assert!(store.get("r1").is_some());
    assert!(store.get("r2").is_some());

    store.persist_with_cap(1);

    assert!(
        store.get("r1").is_some(),
        "r1 was evicted by a failed write"
    );
    assert!(
        store.get("r2").is_some(),
        "r2 was evicted by a failed write"
    );
}

#[test]
fn failed_bounded_persistence_after_eviction_preserves_in_memory_runs() {
    let dir = tempdir().unwrap();
    let destination = dir.path().join("destination");
    std::fs::create_dir(&destination).unwrap();
    let mut store = RunStore::with_limits(2, Some(destination));
    store.insert(make_record("r1", "completed"));
    store.insert(make_record("r2", "completed"));

    let mut one_record = store.clone();
    one_record.evict_one();
    let cap = one_record.encode_snapshot().unwrap().len() as u64;
    assert!(cap < store.encode_snapshot().unwrap().len() as u64);

    store.persist_with_cap(cap);

    assert!(
        store.get("r1").is_some(),
        "r1 was evicted before the failed write"
    );
    assert!(
        store.get("r2").is_some(),
        "r2 was evicted before the failed write"
    );
}

fn make_test_runtime(dir: &Path) -> ApiServerRuntime {
    ApiServerRuntime {
        mailbox: Arc::new(RwLock::new(ResponseMailbox::default())),
        response_store: Arc::new(RwLock::new(ResponseStore::default())),
        run_cancels: Arc::new(RwLock::new(RunCancelRegistry::default())),
        run_store: Arc::new(RwLock::new(RunStore::default())),
        cron_scheduler: Arc::new(hermes_cron::cron_scheduler_for_data_dir(dir.to_path_buf())),
        inbound_tx: Arc::new(RwLock::new(None)),
        auth_token: None,
    }
}

async fn send_raw_api_request(runtime: ApiServerRuntime, raw: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bound = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        handle_connection(stream, peer, runtime).await.unwrap();
    });
    let mut client = tokio::net::TcpStream::connect(bound).await.unwrap();
    client.write_all(raw.as_bytes()).await.unwrap();
    client.shutdown().await.unwrap();
    let mut out = Vec::new();
    client.read_to_end(&mut out).await.unwrap();
    srv.await.unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

#[tokio::test]
async fn http_get_run_events_resumes_and_rejects_bad_last_event_id() {
    let dir = tempdir().unwrap();
    let runtime = make_test_runtime(dir.path());
    let mut rec = make_record("run_http_1", "running");
    rec.status = "completed".to_string();
    rec.push_event("run.completed", Some(serde_json::json!({"output": "done"})));
    runtime.run_store.write().await.insert(rec);

    let resumed = send_raw_api_request(
        runtime.clone(),
        "GET /v1/runs/run_http_1/events HTTP/1.1\r\nHost: localhost\r\nLast-Event-ID: 2\r\n\r\n",
    )
    .await;
    assert!(resumed.starts_with("HTTP/1.1 200 OK"), "{resumed}");
    assert!(!resumed.contains("id: 1\n") && !resumed.contains("id: 2\n"));
    assert!(resumed.contains("id: 3\nevent: run.completed\n"));

    let bad_hdr = send_raw_api_request(
        runtime.clone(),
        "GET /v1/runs/run_http_1/events HTTP/1.1\r\nHost: localhost\r\nLast-Event-ID: bad\r\n\r\n",
    )
    .await;
    assert!(bad_hdr.starts_with("HTTP/1.1 400 Bad Request"), "{bad_hdr}");

    let missing = send_raw_api_request(
        runtime,
        "GET /v1/runs/run_missing/events HTTP/1.1\r\nHost: localhost\r\n\r\n",
    )
    .await;
    assert!(missing.starts_with("HTTP/1.1 404 Not Found"), "{missing}");
}

#[tokio::test]
async fn http_endpoints_reject_invalid_identifiers_with_400() {
    let dir = tempdir().unwrap();
    let runtime = make_test_runtime(dir.path());
    for (path, payload) in [
        ("/v1/runs", r#"{"input":"hi","session_id":"../escape"}"#),
        ("/v1/runs", r#"{"input":"hi","user":"bad/user"}"#),
        (
            "/v1/chat/completions",
            r#"{"messages":[{"role":"user","content":"hi"}],"session_id":"a/b"}"#,
        ),
        (
            "/v1/chat/completions",
            r#"{"messages":[{"role":"user","content":"hi"}],"user":"bad\\user"}"#,
        ),
        (
            "/v1/responses",
            r#"{"input":"hi","previous_response_id":"../resp"}"#,
        ),
        ("/v1/responses", r#"{"input":"hi","conversation":"conv/1"}"#),
        ("/v1/responses", r#"{"input":"hi","session_id":"   "}"#),
        ("/v1/responses", r#"{"input":"hi","user":"bad\nuser"}"#),
    ] {
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        );
        let resp = send_raw_api_request(runtime.clone(), &req).await;
        assert!(
            resp.starts_with("HTTP/1.1 400 Bad Request"),
            "expected 400 for {path} {payload}: {resp}"
        );
    }
}

#[test]
fn persist_with_cap_evicts_to_stay_reloadable_and_survives_single_oversized_record() {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("bounded_runs.json");
    let mut store = RunStore::with_limits(16, Some(path.clone()));

    let mut r1 = make_record("run_term_old", "completed");
    r1.output = Some("a".repeat(350));
    let r2 = make_record("run_active_mid", "running");
    store.insert(r1);
    store.insert(r2);
    let exact_two = store.encode_snapshot().expect("encode two").len() as u64;
    store.persist_with_cap(exact_two);
    assert_eq!(store.order.len(), 2);

    let mut r3 = make_record("run_term_new", "completed");
    r3.output = Some("b".repeat(350));
    store.insert(r3);
    store.persist_with_cap(exact_two);
    assert!(store.get("run_term_old").is_none());
    assert!(store.get("run_active_mid").is_some());
    assert!(store.get("run_term_new").is_some());
    assert!(std::fs::metadata(&path).expect("persisted").len() <= exact_two);

    let reloaded = RunStore::load_from_path_with_caps(path.clone(), 16, exact_two);
    assert!(reloaded.storage_path.is_some());
    assert!(reloaded.get("run_term_new").is_some());
    assert_eq!(
        reloaded.get("run_active_mid").expect("active").status,
        "failed"
    );

    let solo_path = dir.path().join("solo_runs.json");
    let mut solo = RunStore::with_limits(16, Some(solo_path.clone()));
    let mut big = make_record("run_solo_big", "completed");
    big.output = Some("z".repeat(400));
    solo.insert(big);
    let exact_one = solo.encode_snapshot().expect("encode one").len() as u64;
    std::fs::remove_file(&solo_path).expect("clear solo file");
    solo.persist_with_cap(exact_one - 1);
    assert!(solo.storage_path.is_some());
    assert!(solo.get("run_solo_big").is_some());
    assert!(!solo_path.exists());
    solo.persist_with_cap(exact_one);
    assert_eq!(
        std::fs::metadata(&solo_path).expect("solo file").len(),
        exact_one
    );
}

async fn fetch_loopback_http(port: u16, req: &[u8]) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .unwrap()
    .unwrap();
    s.write_all(req).await.unwrap();
    s.shutdown().await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

async fn assert_conflict_keeps_store(cfg: ApiServerConfig, path: &Path, before: &[u8]) {
    let conflict = ApiServerAdapter::with_run_store_path(cfg, path.to_path_buf());
    assert!(conflict.run_store.read().await.get("run_boot").is_none());
    assert_eq!(std::fs::read(path).unwrap(), before);
    conflict.start().await.unwrap();
    let mut g = conflict.shutdown_tx.write().await;
    tokio::time::timeout(Duration::from_secs(2), g.as_mut().unwrap().closed())
        .await
        .unwrap();
    drop(g);
    conflict.stop().await.unwrap();
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[tokio::test]
async fn adapter_new_defers_run_store_recovery_until_start_binds() {
    let dir = tempdir().unwrap();
    let path = dir.path().join(RUN_STORE_FILENAME);
    RunStore::with_limits(8, Some(path.clone())).insert(make_record("run_boot", "running"));
    let before = std::fs::read(&path).unwrap();

    let blocker = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = blocker.local_addr().unwrap().port();
    let cfg = ApiServerConfig {
        host: "127.0.0.1".into(),
        port,
        auth_token: None,
    };
    assert_conflict_keeps_store(cfg.clone(), &path, &before).await;
    drop(blocker);

    let adapter = ApiServerAdapter::with_run_store_path(cfg, path);
    adapter.start().await.unwrap();
    assert!(adapter.is_running());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while adapter.run_store.read().await.get("run_boot").is_none() {
        let alive = adapter
            .shutdown_tx
            .read()
            .await
            .as_ref()
            .is_some_and(|tx| !tx.is_closed());
        assert!(alive && tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let req = b"GET /v1/runs/run_boot HTTP/1.1\r\nHost: localhost\r\n\r\n";
    let resp = fetch_loopback_http(port, req).await;
    assert!(resp.starts_with("HTTP/1.1 200 OK") && resp.contains("\"status\":\"failed\""));
    adapter.stop().await.unwrap();
    let stop_at = tokio::time::Instant::now() + Duration::from_secs(2);
    while Arc::strong_count(&adapter.run_store) > 1 {
        assert!(tokio::time::Instant::now() < stop_at);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
