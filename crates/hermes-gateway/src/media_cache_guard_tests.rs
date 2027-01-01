// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::cache_tests::{cache_with_limits, tracker_snapshot};
use super::*;

#[test]
fn cancelling_removal_releases_the_active_download_path() {
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let tmp = tempfile::tempdir().unwrap();
            let cache = cache_with_limits(tmp.path(), 16, 0, 16);
            let path = tmp.path().join(".cancel.part");
            let part = TempFileGuard::tracked(path.clone(), &cache.size_tracker).await;
            fs::write(&path, b"partial").await.unwrap();

            // Keep removal queued until its waiter has been dropped.
            let (release, gate) = std::sync::mpsc::channel();
            let blocked = tokio::task::spawn_blocking(move || gate.recv().unwrap());
            let mut cleanup = Box::pin(part.remove_now());
            assert!(futures::poll!(cleanup.as_mut()).is_pending());
            drop(cleanup);
            release.send(()).unwrap();
            blocked.await.unwrap();
            tokio::task::spawn_blocking(|| ()).await.unwrap();

            assert!(!path.try_exists().unwrap());
            assert!(
                cache.size_tracker.snapshot_active_temp_files().is_empty(),
                "cancelled removal retained an active path"
            );
        });
}

#[test]
fn dropping_a_partial_download_after_runtime_shutdown_cleans_up() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = cache_with_limits(tmp.path(), 16, 0, 16);
    let path = tmp.path().join(".shutdown.part");
    let other = tmp.path().join("other.part");
    std::fs::write(&path, b"partial").unwrap();
    std::fs::write(&other, b"keep").unwrap();
    let part = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(TempFileGuard::tracked(path.clone(), &cache.size_tracker));
    drop(part);
    assert!(
        !path.try_exists().unwrap(),
        "partial file survived shutdown"
    );
    assert!(cache.size_tracker.snapshot_active_temp_files().is_empty());
    assert_eq!(std::fs::read(other).unwrap(), b"keep");
}

#[test]
fn explicit_cleanup_without_a_runtime_finishes_inline() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(".abandoned.part");
    std::fs::write(&path, b"partial").unwrap();
    let part = TempFileGuard::new(path.clone());
    let removed = futures::FutureExt::now_or_never(part.remove_now());
    assert_eq!(removed, Some(()));
    assert!(!path.try_exists().unwrap());
}

#[test]
fn entered_handle_cannot_lose_cleanup_after_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = cache_with_limits(tmp.path(), 16, 0, 16);
    let path = tmp.path().join(".stopped.part");
    std::fs::write(&path, b"partial").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let handle = runtime.handle().clone();
    let part = runtime.block_on(TempFileGuard::tracked(path.clone(), &cache.size_tracker));
    drop(runtime);

    let _entered = handle.enter();
    drop(part);
    assert!(!path.try_exists().unwrap(), "stopped handle lost cleanup");
    assert!(cache.size_tracker.snapshot_active_temp_files().is_empty());
}

#[tokio::test]
async fn scan_error_when_cache_root_replaced_by_file_fails_cleanly() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("cache");
    let cache = cache_with_limits(&root, 8, 60, 64);
    std::fs::remove_dir(&root).expect("remove dir");
    std::fs::write(&root, b"not-a-dir").expect("replace with file");

    let err = cache
        .write_bytes_to_cache("documents", &[b'a'; 16], "over-cap.pdf")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Cache size limit exceeded"));
    assert!(!cache.size_tracker.is_initialized());
}

#[test]
fn disarm_and_missing_metadata_scan_paths_are_safe() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut untracked = TempFileGuard::new(tmp.path().join("untracked.part"));
    untracked.disarm();
    untracked.disarm();

    let mut stats = WalkStats {
        remaining_bytes: 7,
        ..WalkStats::default()
    };
    account_scanned_file(&tmp.path().join("vanished.part"), None, None, &mut stats);
    assert_eq!((stats.removed_files, stats.remaining_bytes), (0, 7));

    let exact_ttl_file = tmp.path().join("exact_ttl.bin");
    std::fs::write(&exact_ttl_file, b"12345").unwrap();
    let meta = std::fs::metadata(&exact_ttl_file).unwrap();
    let now = meta.modified().unwrap() + Duration::from_secs(60);
    account_scanned_file(
        &exact_ttl_file,
        Some(meta),
        Some((60, now, Metadata::modified)),
        &mut stats,
    );
    assert!(exact_ttl_file.exists());
    assert_eq!((stats.removed_files, stats.remaining_bytes), (0, 12));
}

#[test]
fn concurrent_grow_reservations_coalesce_recount() {
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let tmp = tempfile::tempdir().unwrap();
            let cache = cache_with_limits(tmp.path(), 8, 0, 8);
            cache.size_tracker.ensure_initialized(tmp.path()).await;
            cache.size_tracker.apply_scan(
                WalkStats {
                    remaining_bytes: 6,
                    ..WalkStats::default()
                },
                false,
            );

            let mut res_a = cache.size_tracker.try_reserve(0, 8).unwrap();
            let mut res_b = cache.size_tracker.try_reserve(0, 8).unwrap();

            {
                let (release, gate) = std::sync::mpsc::channel();
                let blocked = tokio::task::spawn_blocking(move || gate.recv().unwrap());
                let mut grow_a = std::pin::pin!(cache.size_tracker.grow_reservation(
                    &mut res_a,
                    tmp.path(),
                    4,
                    8
                ));
                let mut grow_b = std::pin::pin!(cache.size_tracker.grow_reservation(
                    &mut res_b,
                    tmp.path(),
                    4,
                    8
                ));
                assert!(futures::poll!(grow_a.as_mut()).is_pending());
                assert!(futures::poll!(grow_b.as_mut()).is_pending());
                release.send(()).unwrap();
                blocked.await.unwrap();

                let (ra, rb) = tokio::join!(grow_a, grow_b);
                assert!(ra.is_ok() && rb.is_ok());
            }
            assert_eq!(tracker_snapshot(&cache).3, 3);
            let err = cache
                .size_tracker
                .grow_reservation(&mut res_a, tmp.path(), 10, 8)
                .await;
            assert_eq!((err, tracker_snapshot(&cache).3), (Err(4), 3));
        });
}

#[test]
fn reservation_overflow_preserves_in_flight_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = cache_with_limits(tmp.path(), u64::MAX, 0, 0);
    let mut existing = cache.size_tracker.try_reserve(16, u64::MAX).unwrap();
    assert!(cache.size_tracker.try_reserve(u64::MAX, u64::MAX).is_none());
    assert!(!existing.try_grow(u64::MAX, u64::MAX));
    assert_eq!(tracker_snapshot(&cache).2, 16);
    drop(existing);
    assert_eq!(tracker_snapshot(&cache).2, 0);
}

#[tokio::test]
async fn is_fresh_cache_hit_treats_exact_ttl_as_expired() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = cache_with_limits(tmp.path(), 64, 60, 64);
    let file = tmp.path().join("boundary.bin");
    fs::write(&file, b"ok").await.unwrap();

    let exact_hit = cache
        .is_fresh_cache_hit(&file, |_| Ok(SystemTime::now() - Duration::from_secs(60)))
        .await;
    assert!(!exact_hit);

    let fresh_hit = cache
        .is_fresh_cache_hit(&file, |_| Ok(SystemTime::now() - Duration::from_secs(59)))
        .await;
    assert!(fresh_hit);
}

#[cfg(unix)]
#[tokio::test]
async fn replacing_a_symlink_does_not_subtract_symlink_length() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = cache_with_limits(tmp.path(), 64, 0, 64);
    let existing = tmp.path().join("kept.bin");
    fs::write(&existing, b"0123456789").await.unwrap();
    let dest = tmp.path().join("link.bin");
    std::os::unix::fs::symlink(&existing, &dest).unwrap();

    cache.size_tracker.ensure_initialized(tmp.path()).await;
    let part = TempFileGuard::tracked(tmp.path().join(".new.part"), &cache.size_tracker).await;
    fs::write(part.path(), b"abcd").await.unwrap();
    let reservation = cache
        .prepare_download_reservation(Some(4), "link.bin")
        .await
        .unwrap();
    cache
        .commit_downloaded_file(part, &dest, 4, reservation)
        .await
        .unwrap();

    let (_, committed, pending, _, _) = tracker_snapshot(&cache);
    assert_eq!((committed, pending), (14, 0));
    assert_eq!(cache.calculate_cache_size().await.unwrap(), 14);
}

#[tokio::test]
async fn external_shared_cache_writes_trigger_recount_and_enforce_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = cache_with_limits(tmp.path(), 100, 0, 100);
    cache
        .cache_document_from_bytes(&[b'a'; 10], Some("first.pdf"))
        .await
        .unwrap();
    assert_eq!(tracker_snapshot(&cache).1, 10);

    // An independent writer adds a sibling screenshots directory filling the remaining 90 bytes.
    let screenshots = tmp.path().join("screenshots");
    std::fs::create_dir_all(&screenshots).unwrap();
    std::fs::write(screenshots.join("shot.png"), [b's'; 90]).unwrap();

    let err = cache
        .cache_document_from_bytes(&[b'b'; 10], Some("second.pdf"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Cache size limit exceeded"));
    assert_eq!(tracker_snapshot(&cache).1, 100);

    // Removing the external directory also invalidates the top-level count and recovers capacity.
    std::fs::remove_dir_all(&screenshots).unwrap();
    cache
        .cache_document_from_bytes(&[b'c'; 20], Some("third.pdf"))
        .await
        .unwrap();
    assert_eq!(tracker_snapshot(&cache).1, 30);
    assert!(!fingerprint_matches_sync(
        &tmp.path().join("nonexistent"),
        &DirFingerprint::default()
    ));
}

#[tokio::test]
async fn existing_subdir_external_write_and_uninitialized_guard_stay_accurate() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = cache_with_limits(tmp.path(), 100, 0, 100);
    // Empty root must still report fingerprint_matches == false before initialization.
    assert!(!cache.size_tracker.fingerprint_matches(tmp.path()).await);

    let screenshots = tmp.path().join("screenshots");
    std::fs::create_dir_all(&screenshots).unwrap();
    cache
        .cache_document_from_bytes(&[b'a'; 10], Some("seed.pdf"))
        .await
        .unwrap();
    assert_eq!(tracker_snapshot(&cache).3, 1);
    assert!(cache.size_tracker.fingerprint_matches(tmp.path()).await);

    // Wait past coarse filesystem mtime tick so adding to an existing subdir advances mtime.
    tokio::time::sleep(Duration::from_millis(30)).await;
    std::fs::write(screenshots.join("later.png"), [b's'; 90]).unwrap();

    // Stale pre-write mtimes must not mask the external change in the recorded fingerprint.
    let stale = Some(SystemTime::UNIX_EPOCH);
    cache
        .size_tracker
        .record_own_dir_mutation(tmp.path(), &screenshots, stale, stale);
    cache
        .size_tracker
        .record_own_dir_mutation(tmp.path(), &tmp.path().join("other"), stale, None);
    assert!(!cache.size_tracker.fingerprint_matches(tmp.path()).await);

    let err = cache
        .cache_document_from_bytes(&[b'b'; 10], Some("blocked.pdf"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Cache size limit exceeded"));
    assert_eq!(tracker_snapshot(&cache).1, 100);
}

#[tokio::test]
async fn cancelled_commit_downloaded_file_still_accounts_for_committed_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = cache_with_limits(tmp.path(), 20, 0, 20);
    let docs = tmp.path().join("documents");
    std::fs::create_dir_all(&docs).unwrap();
    cache.size_tracker.ensure_initialized(tmp.path()).await;

    let part_path = docs.join(".cancel-commit.part");
    let dest_path = docs.join("final.bin");
    let part = TempFileGuard::tracked(part_path.clone(), &cache.size_tracker).await;
    fs::write(&part_path, [b'x'; 15]).await.unwrap();
    let reservation = cache
        .prepare_download_reservation(Some(15), "final.bin")
        .await
        .unwrap();

    // Hold io_lock so commit_downloaded_file spawns its task and pauses before renaming.
    let lock = cache.size_tracker.io_lock.write().await;
    let mut commit = Box::pin(cache.commit_downloaded_file(part, &dest_path, 15, reservation));
    assert!(futures::poll!(commit.as_mut()).is_pending());
    // Let the spawned commit task enqueue on io_lock before cancelling the caller.
    tokio::task::yield_now().await;
    drop(commit);
    drop(lock);

    // FIFO io_lock ensures the spawned commit finishes before this lock succeeds.
    let _settled = cache.size_tracker.io_lock.write().await;
    drop(_settled);
    assert!(dest_path.is_file() && !part_path.exists());
    assert_eq!(
        (tracker_snapshot(&cache).1, tracker_snapshot(&cache).2),
        (15, 0)
    );

    let err = cache
        .cache_document_from_bytes(&[b'y'; 10], Some("over-cap.bin"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Cache size limit exceeded"));
}
