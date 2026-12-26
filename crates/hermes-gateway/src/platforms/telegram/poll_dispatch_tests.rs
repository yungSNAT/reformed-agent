// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[test]
fn poll_time_is_in_unix_milliseconds() {
    let observed = unix_time_ms();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    assert!(observed.abs_diff(i64::try_from(now.as_millis()).unwrap()) < 60_000);
}

#[tokio::test]
async fn checkpoint_reader_rejects_a_valid_json_prefix_over_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("checkpoint.json");
    let mut bytes = br#"{"last_update_id":42}"#.to_vec();
    bytes.resize(16_384, b' ');
    tokio::fs::write(&path, &bytes).await.unwrap();
    assert!(matches!(
        read_checkpoint_file(&path).await.unwrap(),
        CheckpointRead::Valid(_)
    ));
    bytes.extend_from_slice(b"  ");
    tokio::fs::write(&path, &bytes).await.unwrap();
    assert_eq!(
        read_file_bounded(&path, 16_384).await.unwrap().len(),
        16_385
    );
    assert!(matches!(
        read_checkpoint_file(&path).await.unwrap(),
        CheckpointRead::Corrupt(_)
    ));
}

#[test]
fn poll_gap_warning_reports_elapsed_whole_seconds() {
    use tracing::span::{Attributes, Id, Record};

    struct Capture(Arc<AtomicUsize>);
    impl tracing::Subscriber for Capture {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            event.record(
                &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    if field.name() == "gap_secs" {
                        assert_eq!(format!("{value:?}"), "86401");
                        self.0.fetch_add(1, Ordering::Relaxed);
                    }
                },
            );
        }
    }
    let hits = Arc::new(AtomicUsize::new(0));
    tracing::subscriber::with_default(Capture(hits.clone()), || {
        tracing::callsite::rebuild_interest_cache();
        log_poll_gap(&TelegramPollGap {
            last_successful_poll_ms: 1_000,
            resumed_at_ms: 86_402_999,
            elapsed_ms: 86_401_999,
            preserved_last_update_id: Some(42),
        });
    });
    assert_eq!(hits.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn first_empty_poll_records_time_without_inventing_an_update_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("checkpoint.json");
    let mut tracker = TelegramPollCheckpointTracker::at_path(path.clone());
    let server = MockServer::start().await;
    let adapter = fixture_adapter(&server.uri());
    let empty = ResponseTemplate::new(200).set_body_json(json!({"ok":true,"result":[]}));
    mount_get_updates(&server, 0, empty).await;
    adapter
        .poll_and_dispatch(
            &mut tracker,
            || 1_000,
            async |batch| assert!(batch.is_empty()),
        )
        .await
        .unwrap();
    assert_eq!(adapter.poll_offset(), 0);
    let mut reader = TelegramPollCheckpointTracker::at_path(path);
    let disk = reader.load_at(2_000).await.unwrap().checkpoint;
    assert_eq!(disk.last_update_id, None);
    assert_eq!(disk.last_successful_poll_ms, Some(1_000));
    server.verify().await;
}

#[tokio::test]
async fn live_poll_can_start_a_lower_sequence_and_resume_it_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut tracker = seeded_tracker(&dir, 900_000_000, 1_000).await;
    let server = MockServer::start().await;
    let adapter = fixture_adapter(&server.uri());
    adapter
        .initialize_poll_checkpoint(&mut tracker, 2_000)
        .await
        .unwrap();
    let batch = ResponseTemplate::new(200).set_body_json(json!({
        "ok": true, "result": [{"update_id": 100_000_000}, {"update_id": 100_000_001}]
    }));
    mount_get_updates(&server, 900_000_001, batch).await;
    adapter
        .poll_and_dispatch(
            &mut tracker,
            || 3_000,
            async |updates| {
                assert_eq!(updates.len(), 2);
                assert_eq!(adapter.poll_offset(), 900_000_001);
            },
        )
        .await
        .unwrap();
    assert_eq!(adapter.poll_offset(), 100_000_002);
    assert_eq!(
        tracker.persisted_checkpoint().last_update_id,
        Some(100_000_001)
    );

    let restarted = fixture_adapter(&server.uri());
    let mut loaded = TelegramPollCheckpointTracker::at_path(tracker.path().to_owned());
    restarted
        .initialize_poll_checkpoint(&mut loaded, 4_000)
        .await
        .unwrap();
    assert_eq!(restarted.poll_offset(), 100_000_002);
    let next = ResponseTemplate::new(200).set_body_json(json!({
        "ok": true, "result": [{"update_id": 7}]
    }));
    mount_get_updates(&server, 100_000_002, next).await;
    restarted.get_updates().await.unwrap();
    assert_eq!(restarted.poll_offset(), 8);
    server.verify().await;
}

#[tokio::test]
async fn stale_response_cannot_rewind_a_cursor_changed_during_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let mut tracker = seeded_tracker(&dir, 42, 1_000).await;
    let server = MockServer::start().await;
    let adapter = fixture_adapter(&server.uri());
    adapter
        .initialize_poll_checkpoint(&mut tracker, 2_000)
        .await
        .unwrap();
    let batch = ResponseTemplate::new(200).set_body_json(json!({
        "ok": true, "result": [{"update_id": 10}]
    }));
    mount_get_updates(&server, 43, batch).await;
    adapter
        .poll_and_dispatch(
            &mut tracker,
            || 90_000,
            async |_| {
                let mut newer = seeded_tracker(&dir, 60, 91_000).await;
                adapter
                    .initialize_poll_checkpoint(&mut newer, 92_000)
                    .await
                    .unwrap();
            },
        )
        .await
        .unwrap();
    assert_eq!(adapter.poll_offset(), 61);
    assert_eq!(tracker.checkpoint().last_update_id, Some(42));
    assert_eq!(tracker.persisted_checkpoint().last_update_id, Some(42));
    let mut reader = TelegramPollCheckpointTracker::at_path(tracker.path().to_owned());
    let disk = reader.load_at(93_000).await.unwrap().checkpoint;
    assert_eq!(disk.last_update_id, Some(60));
    assert_eq!(disk.last_successful_poll_ms, Some(91_000));
    let empty = ResponseTemplate::new(200).set_body_json(json!({"ok": true, "result": []}));
    mount_get_updates(&server, 61, empty).await;
    adapter
        .poll_and_dispatch(
            &mut tracker,
            || 160_000,
            async |updates| assert!(updates.is_empty()),
        )
        .await
        .unwrap();
    assert_eq!(tracker.checkpoint().last_update_id, Some(60));
    let disk = reader.load_at(161_000).await.unwrap().checkpoint;
    assert_eq!(disk.last_update_id, Some(60));
    assert_eq!(disk.last_successful_poll_ms, Some(160_000));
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
