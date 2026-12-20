use super::*;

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
