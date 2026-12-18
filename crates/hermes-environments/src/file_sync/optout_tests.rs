use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use super::tests::MockBackend;
use super::{FileSync, SyncOutcome};

#[tokio::test]
async fn disabled_file_sync_skips_uploads_without_reading_or_writing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (sender, mut received) = tokio::sync::mpsc::unbounded_channel();
    let sync = FileSync::new(
        dir.path().to_path_buf(),
        Arc::new(MockBackend {
            files: HashMap::new(),
            writes: Some(sender),
        }),
    )
    .with_sync_enabled(false);

    assert!(!sync.sync_enabled());
    let missing = [PathBuf::from("does-not-exist.txt")];
    let outcome = sync
        .sync_to_remote_with_outcome(&missing)
        .await
        .expect("disabled upload succeeds as no-op");
    assert_eq!(outcome, SyncOutcome::SkippedDisabled);

    sync.sync_to_remote(&missing)
        .await
        .expect("disabled legacy upload returns Ok");
    assert!(received.try_recv().is_err());
}

#[tokio::test]
async fn disabled_file_sync_skips_downloads_without_touching_remote_or_disk() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sync = FileSync::new(
        dir.path().to_path_buf(),
        Arc::new(MockBackend {
            files: HashMap::from([("remote.txt".to_string(), "should not write".to_string())]),
            writes: None,
        }),
    )
    .with_sync_enabled(false);

    let targets = [PathBuf::from("remote.txt"), PathBuf::from("missing.txt")];
    let outcome = sync
        .sync_from_remote_with_outcome(&targets)
        .await
        .expect("disabled download succeeds as no-op");
    assert_eq!(outcome, SyncOutcome::SkippedDisabled);

    sync.sync_from_remote(&targets)
        .await
        .expect("disabled legacy download returns Ok");
    assert!(!tokio::fs::try_exists(dir.path().join("remote.txt"))
        .await
        .expect("check local file absence"));
}

#[tokio::test]
async fn disabled_file_sync_skips_watch_loop_even_for_missing_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing_root = dir.path().join("never-created");
    let sync = FileSync::new(
        missing_root,
        Arc::new(MockBackend {
            files: HashMap::new(),
            writes: None,
        }),
    )
    .with_sync_enabled(false);

    let outcome = sync
        .watch_and_sync_with_outcome()
        .await
        .expect("disabled watch returns immediately");
    assert_eq!(outcome, SyncOutcome::SkippedDisabled);

    sync.watch_and_sync()
        .await
        .expect("disabled legacy watch returns immediately");
}

#[tokio::test]
async fn toggling_sync_enabled_in_place_restores_bidirectional_transfers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let upload_path = PathBuf::from("input.txt");
    tokio::fs::write(dir.path().join(&upload_path), "local payload")
        .await
        .expect("seed local file");

    let (sender, mut received) = tokio::sync::mpsc::unbounded_channel();
    let mut sync = FileSync::new(
        dir.path().to_path_buf(),
        Arc::new(MockBackend {
            files: HashMap::from([("output.txt".to_string(), "remote payload".to_string())]),
            writes: Some(sender),
        }),
    );
    assert!(sync.sync_enabled());

    sync.set_sync_enabled(false);
    assert!(!sync.sync_enabled());
    assert_eq!(
        sync.sync_to_remote_with_outcome(std::slice::from_ref(&upload_path))
            .await
            .expect("skipped upload"),
        SyncOutcome::SkippedDisabled
    );
    assert!(received.try_recv().is_err());

    sync.set_sync_enabled(true);
    assert!(sync.sync_enabled());
    assert_eq!(
        sync.sync_to_remote_with_outcome(std::slice::from_ref(&upload_path))
            .await
            .expect("enabled upload"),
        SyncOutcome::Synced { files: 1 }
    );
    let (remote_name, uploaded) = received.try_recv().expect("received uploaded payload");
    assert_eq!(remote_name, "input.txt");
    assert_eq!(uploaded, "local payload");

    assert_eq!(
        sync.sync_from_remote_with_outcome(&[PathBuf::from("output.txt")])
            .await
            .expect("enabled download"),
        SyncOutcome::Synced { files: 1 }
    );
    let downloaded = tokio::fs::read_to_string(dir.path().join("output.txt"))
        .await
        .expect("read downloaded file");
    assert_eq!(downloaded, "remote payload");
}
