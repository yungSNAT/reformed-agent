use std::path::Path;
use std::sync::atomic::AtomicI64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde_json::json;
use wiremock::matchers::body_partial_json;
use wiremock::matchers::method;
use wiremock::matchers::path;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::Request;
use wiremock::Respond;
use wiremock::ResponseTemplate;

use super::*;
use crate::platforms::telegram::TelegramAdapter;
use crate::platforms::telegram::TelegramConfig;

fn fixture_adapter(server_uri: &str) -> TelegramAdapter {
    let config: TelegramConfig = serde_json::from_value(json!({
        "token": "checkpoint-fixture-token",
        "command_menu_enabled": false,
        "poll_timeout": 5
    }))
    .expect("valid telegram config");
    let mut adapter = TelegramAdapter::new(config).expect("valid telegram adapter");
    adapter.api_base = server_uri.to_string();
    adapter.client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("fixture HTTP client");
    adapter
}

#[test]
fn checkpoint_path_hashes_token_without_leaking_secret() {
    let home = Path::new("fixture-home");
    let token_a = "123456:fixture-secret-alpha";
    let token_b = "123456:fixture-secret-beta";

    let path_a = poll_checkpoint_path(home, token_a);
    let path_b = poll_checkpoint_path(home, token_b);

    assert_ne!(path_a, path_b);
    let rendered = path_a.to_string_lossy();
    assert!(!rendered.contains("fixture-secret-alpha"));
    let file_name = path_a
        .file_name()
        .and_then(|name| name.to_str())
        .expect("checkpoint file name");
    assert!(file_name.starts_with("poll-checkpoint-"));
    assert!(file_name.ends_with(".json"));
    let hex_part = file_name
        .strip_prefix("poll-checkpoint-")
        .and_then(|rest| rest.strip_suffix(".json"))
        .expect("hex fingerprint");
    assert_eq!(hex_part.len(), 16);
    assert!(hex_part
        .chars()
        .all(|ch| ch.is_ascii_digit() || ('a'..='f').contains(&ch)));
    assert!(unix_time_ms() >= 1);
    assert!(TelegramPollCheckpointTracker::for_token(token_a)
        .path()
        .ends_with(file_name));
}

#[test]
fn checkpoint_validation_and_next_offset_enforce_bounds() {
    assert!(!is_valid_update_id(-1));
    assert!(is_valid_update_id(0));
    assert!(is_valid_update_id(42));
    assert!(is_valid_update_id(i64::MAX - 1));
    assert!(!is_valid_update_id(i64::MAX));

    let fresh = TelegramPollCheckpoint::default();
    assert!(fresh.is_valid());
    assert_eq!(fresh.next_poll_offset(), None);

    let parsed = parse_checkpoint_bytes(br#"{"last_update_id":0,"last_successful_poll_ms":1}"#)
        .expect("default version omitted should parse");
    assert_eq!(parsed.version, CHECKPOINT_VERSION);
    assert_eq!(parsed.next_poll_offset(), Some(1));

    let mut exact_limit =
        br#"{"version":1,"last_update_id":1,"last_successful_poll_ms":1}"#.to_vec();
    exact_limit.resize(MAX_CHECKPOINT_BYTES, b' ');
    assert!(parse_checkpoint_bytes(&exact_limit).is_ok());
}

#[test]
fn checkpoint_validation_rejects_invalid_versions_ids_and_timestamps() {
    let invalid_cases = [
        (0, None, None),
        (2, None, None),
        (1, Some(-1), None),
        (1, Some(i64::MAX), None),
        (1, None, Some(0)),
        (1, None, Some(-1)),
    ];
    for (version, last_update_id, last_successful_poll_ms) in invalid_cases {
        let bad = TelegramPollCheckpoint {
            version,
            last_update_id,
            last_successful_poll_ms,
        };
        assert!(!bad.is_valid(), "{bad:?}");
        if last_update_id.is_some() {
            assert_eq!(bad.next_poll_offset(), None);
        }
    }
}

#[test]
fn throttle_persists_cursor_advances_and_respects_60s_empty_window() {
    let fresh = TelegramPollCheckpoint::default();
    assert!(should_persist_checkpoint(&fresh, None, 10_000));

    let persisted = TelegramPollCheckpoint {
        version: CHECKPOINT_VERSION,
        last_update_id: Some(10),
        last_successful_poll_ms: Some(1_000_000),
    };
    assert!(!should_persist_checkpoint(&persisted, Some(10), 1_000_000));
    assert!(!should_persist_checkpoint(
        &persisted,
        Some(10),
        1_000_000 + POLL_CHECKPOINT_THROTTLE_MS - 1
    ));
    assert!(should_persist_checkpoint(
        &persisted,
        Some(10),
        1_000_000 + POLL_CHECKPOINT_THROTTLE_MS
    ));
    assert!(should_persist_checkpoint(&persisted, Some(10), 999_999));
    assert!(should_persist_checkpoint(&persisted, Some(11), 1_000_001));
}

#[test]
fn gap_detection_enforces_strict_24h_boundary_and_preserves_offset() {
    let fresh = TelegramPollCheckpoint::default();
    assert_eq!(fresh.detect_gap(i64::MAX), None);

    let checkpoint = TelegramPollCheckpoint {
        version: CHECKPOINT_VERSION,
        last_update_id: Some(777),
        last_successful_poll_ms: Some(1_000_000),
    };
    assert_eq!(checkpoint.detect_gap(999_999), None);
    assert_eq!(
        checkpoint.detect_gap(1_000_000 + POLL_BACKLOG_GAP_THRESHOLD_MS - 1),
        None
    );
    assert_eq!(
        checkpoint.detect_gap(1_000_000 + POLL_BACKLOG_GAP_THRESHOLD_MS),
        None
    );

    let resumed_at = 1_000_000 + POLL_BACKLOG_GAP_THRESHOLD_MS + 1;
    let gap = checkpoint
        .detect_gap(resumed_at)
        .expect("gap strictly over 24h must be detected");
    assert_eq!(
        gap,
        TelegramPollGap {
            last_successful_poll_ms: 1_000_000,
            resumed_at_ms: resumed_at,
            elapsed_ms: POLL_BACKLOG_GAP_THRESHOLD_MS + 1,
            preserved_last_update_id: Some(777),
        }
    );
    assert_eq!(checkpoint.next_poll_offset(), Some(778));
    log_poll_gap(&gap);
}

#[tokio::test]
async fn tracker_recovers_cleanly_from_missing_and_corrupt_checkpoints() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file_path = dir.path().join("checkpoint.json");
    let mut tracker = TelegramPollCheckpointTracker::at_path(file_path.clone());

    let missing = tracker.load_at(10_000).await.expect("missing file");
    assert!(!missing.recovered_corrupt);
    assert_eq!(missing.gap, None);
    assert_eq!(missing.checkpoint, TelegramPollCheckpoint::default());

    let corrupt_payloads: [Vec<u8>; 4] = [
        b"{not-valid-json".to_vec(),
        br#"{"version":1,"last_update_id":-5,"last_successful_poll_ms":1000}"#.to_vec(),
        br#"{"version":9,"last_update_id":5,"last_successful_poll_ms":1000}"#.to_vec(),
        vec![b' '; MAX_CHECKPOINT_BYTES + 1],
    ];
    for payload in corrupt_payloads {
        tokio::fs::write(&file_path, payload)
            .await
            .expect("write corrupt fixture");
        let recovered = tracker.load_at(20_000).await.expect("corrupt file");
        assert!(recovered.recovered_corrupt);
        assert_eq!(recovered.gap, None);
        assert_eq!(recovered.checkpoint, TelegramPollCheckpoint::default());
    }

    let dir_tracker_path = dir.path().join("as-dir");
    tokio::fs::create_dir_all(&dir_tracker_path)
        .await
        .expect("create directory collision");
    let mut dir_tracker = TelegramPollCheckpointTracker::at_path(dir_tracker_path);
    assert!(dir_tracker.load_at(20_000).await.is_err());

    let saved = tracker.record_successful_poll_at(Some(55), 30_000).await;
    assert!(saved.persisted);
    assert_eq!(saved.persist_error, None);

    let mut reloaded = TelegramPollCheckpointTracker::at_path(file_path);
    let outcome = reloaded.load_at(40_000).await.expect("reload");
    assert!(!outcome.recovered_corrupt);
    assert_eq!(outcome.gap, None);
    assert_eq!(outcome.checkpoint.last_update_id, Some(55));
    assert_eq!(outcome.checkpoint.last_successful_poll_ms, Some(30_000));
}

#[tokio::test]
async fn tracker_throttles_empty_polls_and_persists_cursor_advances() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file_path = dir.path().join("nested").join("checkpoint.json");
    let mut tracker = TelegramPollCheckpointTracker::at_path(file_path.clone());

    let first = tracker.record_successful_poll_at(None, 1_000_000).await;
    assert!(first.persisted);
    assert_eq!(first.gap, None);
    let bytes_first = tokio::fs::read(&file_path).await.expect("first persisted");

    let throttled = tracker.record_successful_poll_at(None, 1_059_999).await;
    assert!(!throttled.persisted);
    assert_eq!(
        tracker.checkpoint().last_successful_poll_ms,
        Some(1_059_999)
    );
    assert_eq!(
        tracker.persisted_checkpoint().last_successful_poll_ms,
        Some(1_000_000)
    );
    assert_eq!(
        tokio::fs::read(&file_path).await.expect("unchanged bytes"),
        bytes_first
    );

    let periodic = tracker.record_successful_poll_at(None, 1_060_000).await;
    assert!(periodic.persisted);
    assert_eq!(
        tracker.persisted_checkpoint().last_successful_poll_ms,
        Some(1_060_000)
    );

    let cursor_advance = tracker.record_successful_poll_at(Some(42), 1_065_000).await;
    assert!(cursor_advance.persisted);
    assert_eq!(tracker.persisted_checkpoint().last_update_id, Some(42));

    let stale = tracker.record_successful_poll_at(Some(10), 1_070_000).await;
    assert!(!stale.persisted);
    assert_eq!(tracker.checkpoint().last_update_id, Some(42));

    let invalid = tracker.record_successful_poll_at(Some(-5), 1_075_000).await;
    assert!(!invalid.persisted);
    assert_eq!(tracker.checkpoint().last_update_id, Some(42));
}

#[tokio::test]
async fn tracker_detects_over_24h_gaps_without_resetting_last_update_id() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file_path = dir.path().join("checkpoint.json");
    let mut initial = TelegramPollCheckpointTracker::at_path(file_path.clone());
    let seeded = initial
        .record_successful_poll_at(Some(500), 1_000_000)
        .await;
    assert!(seeded.persisted);

    let resumed_at = 1_000_000 + POLL_BACKLOG_GAP_THRESHOLD_MS + 5_000;
    let mut resumed = TelegramPollCheckpointTracker::at_path(file_path);
    let loaded = resumed.load_at(resumed_at).await.expect("resume");
    assert_eq!(loaded.checkpoint.last_update_id, Some(500));
    assert_eq!(loaded.checkpoint.next_poll_offset(), Some(501));
    let restart_gap = loaded.gap.expect("restart gap over 24h must be reported");
    assert_eq!(restart_gap.preserved_last_update_id, Some(500));
    assert_eq!(
        restart_gap.elapsed_ms,
        POLL_BACKLOG_GAP_THRESHOLD_MS + 5_000
    );

    let first_poll = resumed
        .record_successful_poll_at(None, resumed_at + 1_000)
        .await;
    assert_eq!(first_poll.gap, None);
    assert!(first_poll.persisted);
    assert_eq!(resumed.checkpoint().last_update_id, Some(500));

    let after_outage = resumed_at + 1_000 + POLL_BACKLOG_GAP_THRESHOLD_MS + 1;
    let outage_poll = resumed.record_successful_poll_at(None, after_outage).await;
    let in_process_gap = outage_poll
        .gap
        .expect("in-process >24h outage must be reported");
    assert_eq!(in_process_gap.preserved_last_update_id, Some(500));
    assert!(outage_poll.persisted);
    assert_eq!(resumed.persisted_checkpoint().last_update_id, Some(500));

    let clamped = resumed.record_successful_poll_at(None, 0).await;
    assert!(clamped.persisted);
    assert_eq!(
        resumed.persisted_checkpoint().last_successful_poll_ms,
        Some(1)
    );
    let mut reloaded_clamped = TelegramPollCheckpointTracker::at_path(resumed.path().to_path_buf());
    let loaded_clamped = reloaded_clamped.load_at(0).await.expect("clamp");
    assert!(!loaded_clamped.recovered_corrupt);
    assert_eq!(loaded_clamped.checkpoint.last_successful_poll_ms, Some(1));
}

#[tokio::test]
async fn tracker_surfaces_persist_errors_and_handles_blocking_join_errors() {
    assert_eq!(flatten_blocking_result::<&str>(Ok(Ok(()))), Ok(()));
    assert_eq!(
        flatten_blocking_result::<&str>(Ok(Err("disk full".into()))),
        Err("disk full".to_string())
    );
    let join_err = flatten_blocking_result::<&str>(Err("cancelled"))
        .expect_err("join error must surface as Err");
    assert!(join_err.contains("cancelled"));

    let dir = tempfile::tempdir().expect("tempdir");
    let mut tracker = TelegramPollCheckpointTracker::at_path(dir.path().to_path_buf());
    let failed = tracker.record_successful_poll_at(Some(9), 50_000).await;
    assert!(!failed.persisted);
    assert!(failed.persist_error.is_some());
    assert_eq!(tracker.persisted_checkpoint().last_update_id, None);
}

async fn mount_get_updates(server: &MockServer, expected_offset: i64, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/getUpdates"))
        .and(body_partial_json(json!({"offset": expected_offset})))
        .respond_with(response)
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
}

struct ClockAdvancingResponder {
    clock: Arc<AtomicI64>,
    after_ms: i64,
    body: serde_json::Value,
}

impl Respond for ClockAdvancingResponder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.clock.store(self.after_ms, Ordering::SeqCst);
        ResponseTemplate::new(200).set_body_json(self.body.clone())
    }
}

async fn mount_clock_advancing_updates(
    server: &MockServer,
    expected_offset: i64,
    clock: Arc<AtomicI64>,
    after_ms: i64,
    body: serde_json::Value,
) {
    Mock::given(method("POST"))
        .and(path("/getUpdates"))
        .and(body_partial_json(json!({"offset": expected_offset})))
        .respond_with(ClockAdvancingResponder {
            clock,
            after_ms,
            body,
        })
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
}

async fn seeded_tracker(
    dir: &tempfile::TempDir,
    update_id: i64,
    now: i64,
) -> TelegramPollCheckpointTracker {
    let mut tracker = TelegramPollCheckpointTracker::at_path(dir.path().join("checkpoint.json"));
    let result = tracker
        .record_successful_poll_at(Some(update_id), now)
        .await;
    assert!(result.persisted);
    tracker
}

#[tokio::test]
async fn adapter_preserves_offset_across_24h_gap_and_advances_on_updates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let seed = seeded_tracker(&dir, 500, 1_000_000).await;
    let resumed_at = 1_000_000 + POLL_BACKLOG_GAP_THRESHOLD_MS + 10_000;
    let poll_finished_at = resumed_at + 35_000;
    let clock = Arc::new(AtomicI64::new(resumed_at));
    let server = MockServer::start().await;
    let batch = json!({
        "ok": true,
        "result": [{"update_id": 505}, {"update_id": i64::MAX}, {"update_id": 502}]
    });
    mount_clock_advancing_updates(&server, 501, clock.clone(), poll_finished_at, batch).await;

    let adapter = fixture_adapter(&server.uri());
    assert_eq!(adapter.restore_poll_offset_from_last_update_id(-1), None);
    assert_eq!(adapter.poll_offset(), 0);

    let mut tracker = TelegramPollCheckpointTracker::at_path(seed.path().to_owned());
    let loaded = adapter
        .initialize_poll_checkpoint(&mut tracker, resumed_at)
        .await
        .expect("initialise");
    assert!(loaded.gap.is_some());
    assert_eq!(adapter.poll_offset(), 501);
    assert_eq!(
        adapter.restore_poll_offset_from_last_update_id(100),
        Some(501)
    );

    adapter
        .poll_and_dispatch(
            &mut tracker,
            || clock.load(Ordering::SeqCst),
            async |updates| {
                assert_eq!(updates.len(), 3);
                assert_eq!(adapter.poll_offset(), 501);
                clock.store(poll_finished_at + 1_000, Ordering::SeqCst);
            },
        )
        .await
        .expect("dispatch");
    assert_eq!(adapter.poll_offset(), 506);
    assert_eq!(tracker.persisted_checkpoint().last_update_id, Some(505));
    assert_eq!(
        tracker.persisted_checkpoint().last_successful_poll_ms,
        Some(poll_finished_at)
    );
    server.verify().await;
}

#[tokio::test]
async fn interrupted_dispatch_leaves_the_batch_available_after_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut tracker = seeded_tracker(&dir, 7, 1_000).await;
    let server = MockServer::start().await;
    let batch = ResponseTemplate::new(200).set_body_json(json!({
        "ok": true, "result": [{"update_id": 8}, {"update_id": 9}]
    }));
    mount_get_updates(&server, 8, batch.clone()).await;
    let adapter = fixture_adapter(&server.uri());
    adapter
        .initialize_poll_checkpoint(&mut tracker, 2_000)
        .await
        .expect("initialise");
    let (started, waiting) = tokio::sync::oneshot::channel();
    tokio::select! {
        result = adapter.poll_and_dispatch(&mut tracker, || 3_000, async move |updates| {
            assert_eq!(updates.len(), 2);
            started.send(()).expect("dispatch started");
            std::future::pending::<()>().await;
        }) => panic!("dispatch finished unexpectedly: {result:?}"),
        signal = waiting => signal.expect("batch reached the handler"),
    }
    assert_eq!(adapter.poll_offset(), 8);
    assert_eq!(tracker.persisted_checkpoint().last_update_id, Some(7));

    let restarted = fixture_adapter(&server.uri());
    let mut reloaded = TelegramPollCheckpointTracker::at_path(tracker.path().to_owned());
    restarted
        .initialize_poll_checkpoint(&mut reloaded, 4_000)
        .await
        .expect("restart");
    assert_eq!(restarted.poll_offset(), 8);
    mount_get_updates(&server, 8, batch).await;
    restarted
        .poll_and_dispatch(
            &mut reloaded,
            || 5_000,
            async |updates| {
                assert_eq!(updates.len(), 2);
            },
        )
        .await
        .expect("redelivery");
    assert_eq!(restarted.poll_offset(), 10);
    assert_eq!(reloaded.persisted_checkpoint().last_update_id, Some(9));
    server.verify().await;
}

#[tokio::test]
async fn rejected_poll_cannot_acknowledge_updates_or_refresh_the_checkpoint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut tracker = TelegramPollCheckpointTracker::at_path(dir.path().join("checkpoint.json"));
    let server = MockServer::start().await;
    mount_get_updates(
        &server,
        0,
        ResponseTemplate::new(200).set_body_json(json!({
            "ok": false, "description": "poll refused", "result": [{"update_id": 42}]
        })),
    )
    .await;
    let adapter = fixture_adapter(&server.uri());
    let (error, delay) = adapter
        .poll_and_dispatch(
            &mut tracker,
            || panic!("failed poll must not sample the clock"),
            async |_| panic!("failed poll must not dispatch"),
        )
        .await
        .expect_err("rejected Telegram response");
    assert!(error.to_string().contains("poll refused"));
    assert_eq!(delay, 1_000);
    assert_eq!(adapter.poll_offset(), 0);
    assert_eq!(tracker.persisted_checkpoint().last_successful_poll_ms, None);
    server.verify().await;
}

#[tokio::test]
async fn adapter_records_in_process_gap_and_skips_checkpoint_on_backoff() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut tracker = seeded_tracker(&dir, 505, 2_000_000).await;
    let server = MockServer::start().await;
    let empty_ok = ResponseTemplate::new(200).set_body_json(json!({"ok": true, "result": []}));
    let outage =
        ResponseTemplate::new(503).set_body_json(json!({"ok": false, "description": "outage"}));
    mount_get_updates(&server, 506, empty_ok).await;
    mount_get_updates(&server, 506, outage).await;

    let adapter = fixture_adapter(&server.uri());
    assert_eq!(
        adapter.restore_poll_offset_from_last_update_id(505),
        Some(506)
    );

    let gap_at = 2_000_000 + POLL_BACKLOG_GAP_THRESHOLD_MS + 5;
    adapter
        .poll_and_dispatch(
            &mut tracker,
            || gap_at,
            async |updates| assert!(updates.is_empty()),
        )
        .await
        .expect("empty poll");
    assert_eq!(tracker.persisted_checkpoint().last_update_id, Some(505));
    assert_eq!(
        tracker.persisted_checkpoint().last_successful_poll_ms,
        Some(gap_at)
    );

    let clock_calls = AtomicUsize::new(0);
    let backoff = adapter
        .poll_and_dispatch(
            &mut tracker,
            || {
                clock_calls.fetch_add(1, Ordering::SeqCst);
                gap_at + 100_000
            },
            async |_| panic!("backoff must not dispatch"),
        )
        .await;
    assert!(backoff.is_err());
    assert_eq!(clock_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        tracker.persisted_checkpoint().last_successful_poll_ms,
        Some(gap_at)
    );
    server.verify().await;
}

#[tokio::test]
async fn adapter_logs_and_continues_when_checkpoint_persist_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/getUpdates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok": true,
            "result": []
        })))
        .expect(1)
        .mount(&server)
        .await;

    let adapter = fixture_adapter(&server.uri());
    let mut bad_tracker = TelegramPollCheckpointTracker::at_path(dir.path().to_path_buf());
    adapter
        .poll_and_dispatch(
            &mut bad_tracker,
            || 50_000,
            async |updates| assert!(updates.is_empty()),
        )
        .await
        .expect("poll continues after failed persist");
    assert_eq!(
        bad_tracker.persisted_checkpoint().last_successful_poll_ms,
        None
    );
    server.verify().await;
}
