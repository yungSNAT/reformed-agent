// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::*;

pub(super) fn cache_with_limits(
    dir: &Path,
    max_size: u64,
    ttl_seconds: u64,
    max_file_size: u64,
) -> MediaCache {
    MediaCache::new(&MediaCacheConfig {
        cache_dir: dir.to_string_lossy().into_owned(),
        max_size,
        ttl_seconds,
        max_file_size,
    })
    .expect("create media cache")
}

pub(super) fn write_with_mtime(path: &Path, data: &[u8], modified: SystemTime) {
    std::fs::write(path, data).expect("write fixture file");
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open fixture file")
        .set_modified(modified)
        .expect("set fixture mtime");
}

pub(super) fn tracker_snapshot(cache: &MediaCache) -> (bool, u64, u64, u64, u64) {
    let state = cache.size_tracker.state.lock_or_recover();
    (
        state.initialized,
        state.committed_bytes,
        state.in_flight_bytes,
        state.recount_epoch,
        state.cleanup_epoch,
    )
}

#[tokio::test]
async fn size_tracker_initializes_lazily_and_skips_rescans_under_cap() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let nested = tmp.path().join("documents/nested");
    std::fs::create_dir_all(&nested).expect("create nested dir");
    std::fs::write(nested.join("seed.pdf"), b"12345").expect("write seed");

    let cache = cache_with_limits(tmp.path(), 1024, 3600, 512);
    assert!(!cache.size_tracker.is_initialized());

    let first = cache
        .cache_document_from_bytes(b"abcdef", Some("first.pdf"))
        .await
        .expect("first write");
    assert!(first.path.is_file());

    let (init, committed, in_flight, recount_epoch, cleanup_epoch) = tracker_snapshot(&cache);
    assert!(init, "tracker should initialize on first capped write");
    assert_eq!(committed, 11);
    assert_eq!(in_flight, 0);
    assert_eq!(recount_epoch, 1);
    assert_eq!(cleanup_epoch, 0);

    for i in 0..20usize {
        cache
            .cache_document_from_bytes(b"0123456789", Some(&format!("doc-{i}.pdf")))
            .await
            .expect("under-cap write");
    }

    let (_, committed_after, in_flight_after, epoch_after, _) = tracker_snapshot(&cache);
    assert_eq!(committed_after, 211);
    assert_eq!(in_flight_after, 0);
    assert_eq!(
        epoch_after, 1,
        "under-cap writes must not trigger directory rescans"
    );
    assert_eq!(
        cache.calculate_cache_size().await.expect("disk size"),
        committed_after
    );
}

#[tokio::test]
async fn unlimited_cache_skips_init_on_writes_and_tracks_after_cleanup() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cache = cache_with_limits(tmp.path(), 0, 3600, 0);

    cache
        .cache_document_from_bytes(b"hello", Some("a.pdf"))
        .await
        .expect("unlimited write");
    assert!(
        !cache.size_tracker.is_initialized(),
        "unlimited cache should not walk disk on write"
    );

    let removed = cache.cleanup_expired(3600).await.expect("cleanup");
    assert_eq!(removed, 0);
    let (init, committed, in_flight, _, cleanup_epoch) = tracker_snapshot(&cache);
    assert!(init);
    assert_eq!(committed, 5);
    assert_eq!(in_flight, 0);
    assert_eq!(cleanup_epoch, 1);

    cache
        .cache_document_from_bytes(b"world!", Some("b.pdf"))
        .await
        .expect("second unlimited write");
    let (_, committed_after, _, _, _) = tracker_snapshot(&cache);
    assert_eq!(committed_after, 11);
}

#[tokio::test]
async fn cold_start_and_eviction_bursts_coalesce_concurrent_scans() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let docs = tmp.path().join("documents");
    std::fs::create_dir_all(&docs).expect("create docs");
    let expired_time = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
    for i in 0..80usize {
        write_with_mtime(
            &docs.join(format!("old-{i:03}.pdf")),
            &[b'x'; 64],
            expired_time,
        );
    }
    for i in 0..20usize {
        std::fs::write(docs.join(format!("fresh-{i:03}.pdf")), [b'y'; 64]).expect("fresh file");
    }

    // 100 files * 64B = 6400B on disk; cap at 6400B so concurrent writes hit cold init + eviction.
    let cache = Arc::new(cache_with_limits(tmp.path(), 6400, 60, 1024));
    let mut handles = Vec::new();
    for i in 0..16usize {
        let cache = Arc::clone(&cache);
        handles.push(tokio::spawn(async move {
            cache
                .cache_document_from_bytes(&[b'z'; 512], Some(&format!("burst-{i}.pdf")))
                .await
        }));
    }

    let mut succeeded = 0usize;
    let mut failed = 0usize;
    for handle in handles {
        match handle.await.expect("join burst writer") {
            Ok(_) => succeeded += 1,
            Err(err) => {
                assert!(
                    err.to_string().contains("Cache size limit exceeded"),
                    "unexpected error: {err}"
                );
                failed += 1;
            }
        }
    }

    // 20 fresh files occupy 1280B; remaining capacity is 5120B = exactly 10 writes of 512B.
    assert_eq!(succeeded, 10, "expected 10 writes to fit after eviction");
    assert_eq!(failed, 6, "expected 6 writes to be rejected at capacity");

    let (init, committed, in_flight, recount_epoch, cleanup_epoch) = tracker_snapshot(&cache);
    assert!(init);
    assert_eq!(in_flight, 0);
    assert_eq!(committed, 6400);
    assert_eq!(cache.calculate_cache_size().await.expect("disk size"), 6400);
    assert!(
        cleanup_epoch <= 2,
        "concurrent eviction burst should coalesce scans (cleanup_epoch={cleanup_epoch}, recount_epoch={recount_epoch})"
    );
}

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
async fn stale_high_and_stale_low_counters_self_heal_on_recount() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // ttl_seconds = 0 exercises the recount-only slow path when capacity is reached.
    let cache = cache_with_limits(tmp.path(), 20, 0, 20);

    let first = cache
        .cache_document_from_bytes(b"0123456789", Some("a.pdf"))
        .await
        .expect("write a");
    let second = cache
        .cache_document_from_bytes(b"abcdefghij", Some("b.pdf"))
        .await
        .expect("write b");

    let full_err = cache
        .cache_document_from_bytes(b"x", Some("c.pdf"))
        .await
        .unwrap_err();
    assert!(full_err.to_string().contains("Cache size limit exceeded"));

    // External delete + external truncation make the cached counter stale-high (20 vs 3 on disk).
    std::fs::remove_file(&first.path).expect("external remove");
    std::fs::write(&second.path, b"abc").expect("external truncate");

    cache
        .cache_document_from_bytes(b"01234567890123456", Some("d.pdf"))
        .await
        .expect("stale-high counter must self-heal and accept 17B");
    let (_, committed, in_flight, _, _) = tracker_snapshot(&cache);
    assert_eq!(committed, 20);
    assert_eq!(in_flight, 0);

    // External file addition makes the cached counter stale-low until recount.
    let external = tmp.path().join("documents/external.pdf");
    std::fs::write(&external, b"1234567890").expect("external add");
    let over_err = cache
        .cache_document_from_bytes(b"z", Some("e.pdf"))
        .await
        .unwrap_err();
    assert!(
        over_err.to_string().contains("current=30"),
        "recount must detect external bytes: {over_err}"
    );
    let (_, healed_committed, _, _, _) = tracker_snapshot(&cache);
    assert_eq!(healed_committed, 30);
}

#[test]
fn recount_cannot_erase_a_write_that_completed_after_the_scan() {
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let tmp = tempfile::tempdir().unwrap();
            let cache = cache_with_limits(tmp.path(), 4, 0, 4);
            cache.size_tracker.ensure_initialized(tmp.path()).await;

            // Queue the directory creation and recount before either can run.
            let (release, gate) = std::sync::mpsc::channel();
            let blocked = tokio::task::spawn_blocking(move || gate.recv().unwrap());
            let mut write = std::pin::pin!(futures::future::maybe_done(
                cache.write_bytes_to_cache("docs", b"full", "a")
            ));
            let mut recount = std::pin::pin!(cache.write_bytes_to_cache("docs", b"x", "b"));
            assert!(futures::poll!(write.as_mut()).is_pending());
            assert!(futures::poll!(&mut recount).is_pending());
            release.send(()).unwrap();
            blocked.await.unwrap();
            // Drain directory creation and then the write before applying the scan.
            // A writer waiting on the scan lock can finish in the join below.
            for _ in 0..2 {
                tokio::task::spawn_blocking(|| ()).await.unwrap();
                let _ = futures::poll!(write.as_mut());
            }
            let ((), result) = tokio::join!(write.as_mut(), recount);
            write.as_mut().take_output().unwrap().unwrap();
            let err = result.expect_err("a stale scan admitted a fifth byte");
            assert!(err.to_string().contains("Cache size limit exceeded"));
            assert_eq!(cache.calculate_cache_size().await.unwrap(), 4);
            let (_, committed, pending, _, _) = tracker_snapshot(&cache);
            assert_eq!((committed, pending), (4, 0));
        });
}

#[tokio::test]
async fn cleanup_does_not_charge_a_flushed_download_twice() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = cache_with_limits(tmp.path(), 16, 0, 16);
    let reservation = cache
        .prepare_download_reservation(Some(8), "a")
        .await
        .unwrap();
    let part = TempFileGuard::tracked(tmp.path().join(".a.part"), &cache.size_tracker).await;
    fs::write(part.path(), b"complete").await.unwrap();
    fs::write(tmp.path().join("unrelated.part"), b"old")
        .await
        .unwrap();

    assert_eq!(cache.calculate_cache_size().await.unwrap(), 11);
    cache.cleanup_expired(3600).await.unwrap();
    cache
        .commit_downloaded_file(part, &tmp.path().join("a"), 8, reservation)
        .await
        .unwrap();
    let (_, committed, pending, _, _) = tracker_snapshot(&cache);
    let disk = cache.calculate_cache_size().await.unwrap();
    assert_eq!(disk, 11);
    assert_eq!((committed, pending), (disk, 0));
}

#[tokio::test]
async fn concurrent_writers_strictly_respect_max_size_under_contention() {
    let max_size = 50 * 1024;
    for round in 0..4usize {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cache = Arc::new(cache_with_limits(tmp.path(), max_size, 3600, 8192));

        let mut handles = Vec::new();
        for i in 0..64usize {
            let cache = Arc::clone(&cache);
            handles.push(tokio::spawn(async move {
                cache
                    .cache_document_from_bytes(&[b'a'; 4096], Some(&format!("c-{round}-{i}.pdf")))
                    .await
            }));
        }

        let mut ok_count = 0usize;
        let mut err_count = 0usize;
        for handle in handles {
            match handle.await.expect("join concurrent writer") {
                Ok(_) => ok_count += 1,
                Err(_) => err_count += 1,
            }
        }

        // floor(51200 / 4096) == 12 writes.
        assert_eq!(ok_count, 12, "round {round}");
        assert_eq!(err_count, 52, "round {round}");
        let (_, committed, in_flight, _, _) = tracker_snapshot(&cache);
        assert_eq!(committed, 12 * 4096, "round {round}");
        assert_eq!(in_flight, 0, "round {round}");
        assert_eq!(
            cache.calculate_cache_size().await.expect("disk size"),
            12 * 4096,
            "round {round}"
        );
    }
}

#[tokio::test]
async fn large_cache_writes_and_cleanup_keep_tokio_runtime_responsive() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let docs = tmp.path().join("documents");
    std::fs::create_dir_all(&docs).expect("create docs");
    for i in 0..2000usize {
        std::fs::write(docs.join(format!("seed-{i:04}.bin")), [b's'; 64]).expect("seed file");
    }

    let cache = Arc::new(cache_with_limits(
        tmp.path(),
        64 * 1024 * 1024,
        3600,
        1024 * 1024,
    ));
    let stop = Arc::new(AtomicBool::new(false));
    let ticks = Arc::new(AtomicU64::new(0));
    let stop_c = Arc::clone(&stop);
    let ticks_c = Arc::clone(&ticks);
    let timer = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(2));
        while !stop_c.load(Ordering::Relaxed) {
            interval.tick().await;
            ticks_c.fetch_add(1, Ordering::Relaxed);
        }
    });

    for i in 0..50usize {
        cache
            .cache_document_from_bytes(&[b'n'; 128], Some(&format!("new-{i}.pdf")))
            .await
            .expect("large cache write");
    }
    let removed = cache
        .cleanup_expired(3600)
        .await
        .expect("cleanup large cache");
    assert_eq!(removed, 0);

    stop.store(true, Ordering::Relaxed);
    timer.await.expect("join timer");
    assert!(
        ticks.load(Ordering::Relaxed) > 0,
        "timer must continue ticking"
    );

    let expected = 2000 * 64 + 50 * 128;
    let (_, committed, in_flight, recount_epoch, _) = tracker_snapshot(&cache);
    assert_eq!(committed, expected);
    assert_eq!(in_flight, 0);
    assert_eq!(
        recount_epoch, 2,
        "only initial lazy scan + explicit cleanup scan"
    );
    assert_eq!(
        cache.calculate_cache_size().await.expect("disk size"),
        expected
    );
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
        removed_files: 0,
        remaining_bytes: 7,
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
            cache.size_tracker.apply_scan(6, false);

            let mut res_a = cache.size_tracker.try_reserve(0, 8).unwrap();
            let mut res_b = cache.size_tracker.try_reserve(0, 8).unwrap();

            let (release, gate) = std::sync::mpsc::channel();
            let blocked = tokio::task::spawn_blocking(move || gate.recv().unwrap());
            let mut grow_a =
                std::pin::pin!(cache
                    .size_tracker
                    .grow_reservation(&mut res_a, tmp.path(), 4, 8));
            let mut grow_b =
                std::pin::pin!(cache
                    .size_tracker
                    .grow_reservation(&mut res_b, tmp.path(), 4, 8));
            assert!(futures::poll!(grow_a.as_mut()).is_pending());
            assert!(futures::poll!(grow_b.as_mut()).is_pending());
            release.send(()).unwrap();
            blocked.await.unwrap();

            let (ra, rb) = tokio::join!(grow_a, grow_b);
            assert!(ra.is_ok());
            assert!(rb.is_ok());
            let (_, _, _, recount_epoch, _) = tracker_snapshot(&cache);
            assert_eq!(recount_epoch, 3);
        });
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
