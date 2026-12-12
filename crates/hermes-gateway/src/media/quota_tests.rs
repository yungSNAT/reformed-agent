use super::*;
use crate::media::{MediaCache, MediaCacheConfig};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn count_part_files(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |rd| {
        rd.filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "part"))
            .count()
    })
}

fn cache_with_max_size(dir: &Path, max_size: u64) -> MediaCache {
    MediaCache::new(&MediaCacheConfig {
        cache_dir: dir.to_string_lossy().to_string(),
        max_size,
        ttl_seconds: 0,
        max_file_size: 1024 * 1024,
    })
    .unwrap()
}

fn create_test_dir_link(base_dir: &Path, sub: &str, link_name: &str, target_rel: &str) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        base_dir.join(target_rel),
        base_dir.join(sub).join(link_name),
    )
    .unwrap();
    #[cfg(windows)]
    {
        let link_rel = format!(r"{sub}\{link_name}");
        let status = std::process::Command::new("cmd")
            .current_dir(base_dir)
            .args(["/D", "/C", "mklink", "/J", &link_rel, target_rel])
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
    }
}

fn part_file_has_bytes_sync(dir: &Path, min_len: u64) -> bool {
    std::fs::read_dir(dir).ok().is_some_and(|rd| {
        rd.filter_map(Result::ok).any(|entry| {
            let path = entry.path();
            path.extension().is_some_and(|ext| ext == "part")
                && std::fs::metadata(&path).is_ok_and(|meta| meta.len() >= min_len)
        })
    })
}

async fn wait_for_part_bytes(dir: &Path, min_len: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut ready = false;
    while !ready {
        assert!(tokio::time::Instant::now() < deadline, "part file timeout");
        tokio::time::sleep(Duration::from_millis(10)).await;
        let dir_buf = dir.to_path_buf();
        ready = tokio::task::spawn_blocking(move || part_file_has_bytes_sync(&dir_buf, min_len))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn committed_part_files_count_and_error_helpers_propagate() {
    let dir = tempfile::tempdir().unwrap();
    let subdir = dir.path().join("docs");
    std::fs::create_dir_all(&subdir).unwrap();
    std::fs::write(subdir.join("legit.part"), b"123456").unwrap();

    let c1 = DirQuotaCoordinator::for_dir(dir.path()).unwrap();
    let c2 = DirQuotaCoordinator::for_dir(&dir.path().join(".")).unwrap();
    assert!(Arc::ptr_eq(&c1, &c2));
    assert_eq!(c1.committed_size().await.unwrap(), 6);

    let tmp_path = subdir.join("orphan.part");
    let file = std::fs::File::create(&tmp_path).unwrap();
    let err = finalize_stage_creation(
        file,
        &tmp_path,
        Err(GatewayError::ConnectionFailed("boom".into())),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("boom"));
    assert!(!tmp_path.exists());

    let missing_err = inspect_entry_no_symlink(&subdir.join("missing"))
        .unwrap_err()
        .to_string();
    assert!(missing_err.contains("Failed to read file metadata"));

    let aborted = tokio::spawn(std::future::pending::<Result<(), GatewayError>>());
    aborted.abort();
    let join_err = flatten_blocking(aborted.await).unwrap_err().to_string();
    assert!(join_err.contains("Cache task failed"));
}

fn stage_spec(tmp_path: PathBuf, safe_name: &str, max_size: u64) -> StageSpec {
    StageSpec {
        tmp_path,
        safe_name: safe_name.into(),
        max_size,
    }
}

#[tokio::test]
async fn unlimited_in_flight_write_is_visible_to_bounded_instance() {
    let dir = tempfile::tempdir().unwrap();
    let docs = dir.path().join("documents");
    std::fs::create_dir_all(&docs).unwrap();
    let bounded = cache_with_max_size(dir.path(), 16);
    let coord = DirQuotaCoordinator::for_dir(dir.path()).unwrap();

    let staged = StagedCacheFile::create(
        Arc::clone(&coord),
        stage_spec(docs.join(".unlimited.part"), "u.bin", 0),
    )
    .await
    .unwrap();
    let staged = staged.write_chunk(Vec::new()).await.unwrap();
    let staged = staged.write_chunk(b"0123456789".to_vec()).await.unwrap();

    let err = bounded
        .cache_document_from_bytes(b"abcdefgh", Some("b.txt"))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Cache size limit exceeded"));

    let chunk_stage = StagedCacheFile::create(
        Arc::clone(&coord),
        stage_spec(docs.join(".over.part"), "over.bin", 16),
    )
    .await
    .unwrap();
    let chunk_err = chunk_stage.write_chunk(vec![b'x'; 8]).await.err().unwrap();
    assert!(chunk_err.to_string().contains("Cache size limit exceeded"));
    assert!(!docs.join(".over.part").exists());

    let waiter_coord = Arc::clone(&coord);
    let waiter = tokio::spawn(async move {
        waiter_coord.wait_until_idle(Duration::from_secs(5)).await;
    });
    tokio::task::yield_now().await;
    staged.commit(docs.join("u.bin")).await.unwrap();
    waiter.await.unwrap();
    assert!(bounded
        .cache_document_from_bytes(b"123456", Some("fit.txt"))
        .await
        .is_ok());
}

#[tokio::test]
async fn symlink_inside_cache_is_rejected_by_scan_cleanup_and_create() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("cache");
    let outside = tmp.path().join("outside");
    let nested_outside = outside.join("nested");
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::create_dir_all(&nested_outside).unwrap();
    std::fs::write(outside.join("ext.bin"), b"secret").unwrap();
    create_test_dir_link(tmp.path(), "cache", "linked_dir", "outside");

    let coord = DirQuotaCoordinator::for_dir(&cache_dir).unwrap();
    let scan_err = coord.committed_size().await.unwrap_err().to_string();
    assert!(scan_err.contains("Symlink entries are not permitted"));

    let clean_err = coord.cleanup_expired(60).await.unwrap_err().to_string();
    assert!(clean_err.contains("Symlink entries are not permitted"));

    let linked_err = StagedCacheFile::create(
        Arc::clone(&coord),
        stage_spec(cache_dir.join("linked_dir/.a.part"), "a.bin", 64),
    )
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(linked_err.contains("Symlink entries are not permitted"));

    let nested_err = StagedCacheFile::create(
        Arc::clone(&coord),
        stage_spec(cache_dir.join("linked_dir/nested/.b.part"), "b.bin", 64),
    )
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(nested_err.contains("Symlink entries are not permitted"));

    let atomic_err = StagedCacheFile::write_atomic_bytes(
        Arc::clone(&coord),
        stage_spec(cache_dir.join("linked_dir/.c.part"), "c.bin", 64),
        cache_dir.join("linked_dir/c.bin"),
        b"hi".to_vec(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(atomic_err.contains("Symlink entries are not permitted"));
}

#[tokio::test]
async fn cleanup_expired_skips_active_temps() {
    let dir = tempfile::tempdir().unwrap();
    let docs = dir.path().join("documents");
    std::fs::create_dir_all(&docs).unwrap();
    let old = docs.join("old.txt");
    let old_time = SystemTime::now() - Duration::from_secs(7200);
    std::fs::File::create(&old)
        .unwrap()
        .set_modified(old_time)
        .unwrap();

    let coord = DirQuotaCoordinator::for_dir(dir.path()).unwrap();
    let part_path = docs.join(".active.part");
    let spec = StageSpec {
        tmp_path: part_path.clone(),
        safe_name: "active.txt".into(),
        max_size: 32,
    };
    let staged = StagedCacheFile::create(Arc::clone(&coord), spec)
        .await
        .unwrap();
    let staged = staged.write_chunk(b"active".to_vec()).await.unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&part_path)
        .unwrap()
        .set_modified(old_time)
        .unwrap();

    assert_eq!(coord.cleanup_expired(3600).await.unwrap(), 1);
    assert!(!old.exists());
    assert!(part_path.exists());
    staged.commit(docs.join("active.txt")).await.unwrap();
    assert_eq!(std::fs::read(docs.join("active.txt")).unwrap(), b"active");
}

#[tokio::test]
async fn commit_rename_failure_releases_part_and_quota() {
    let dir = tempfile::tempdir().unwrap();
    let docs = dir.path().join("documents");
    let blocked_dest = docs.join("dir_target");
    std::fs::create_dir_all(&blocked_dest).unwrap();
    let coord = DirQuotaCoordinator::for_dir(dir.path()).unwrap();
    let spec = StageSpec {
        tmp_path: docs.join(".bad.part"),
        safe_name: "bad.txt".into(),
        max_size: 32,
    };
    let bad = StagedCacheFile::create(Arc::clone(&coord), spec)
        .await
        .unwrap();
    let bad = bad.write_chunk(b"1234".to_vec()).await.unwrap();
    assert!(bad.commit(blocked_dest).await.is_err());
    coord.wait_until_idle(Duration::from_secs(5)).await;
    assert_eq!(count_part_files(&docs), 0);
}

#[test]
fn sync_drop_and_exclusive_create_enforce_raii_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let docs = dir.path().join("documents");
    std::fs::create_dir_all(&docs).unwrap();
    let coord = DirQuotaCoordinator::for_dir(dir.path()).unwrap();
    let tmp_path = docs.join(".sync.part");
    let mut stage = create_and_register_sync(
        Arc::clone(&coord),
        stage_spec(tmp_path.clone(), "sync.bin", 64),
    )
    .unwrap();
    let dup_err = create_and_register_sync(
        Arc::clone(&coord),
        stage_spec(tmp_path.clone(), "sync.bin", 64),
    )
    .err()
    .unwrap()
    .to_string();
    assert!(dup_err.contains("Failed to create file"));
    stage.reg.reserve_bytes_sync(12).unwrap();
    let staged = StagedCacheFile { stage: Some(stage) };
    assert!(tmp_path.exists());
    drop(staged);
    assert!(!tmp_path.exists());
    let state = lock_state(&coord.state);
    assert!(state.active_temps.is_empty());
    assert_eq!(state.in_flight_bytes, 0);
}

#[tokio::test]
async fn cancelled_download_releases_part_and_quota_via_idle_notify() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(cache_with_max_size(dir.path(), 12));
    let coord = DirQuotaCoordinator::for_dir(dir.path()).unwrap();
    let (sent, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (sent_srv, rel_srv) = (Arc::clone(&sent), Arc::clone(&release));
    let srv = tokio::spawn(async move {
        let (mut s, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut buf = [0u8; 512];
        let _ = tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf)).await;
        let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n8\r\n12345678\r\n";
        let _ = s.write_all(head).await;
        sent_srv.notify_one();
        let _ = tokio::time::timeout(Duration::from_secs(5), rel_srv.notified()).await;
    });

    let cache_task = Arc::clone(&cache);
    let task = tokio::spawn(async move {
        let url = format!("http://{addr}/c");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        cache_task
            .cache_file_from_request(&url, "documents", "c.txt", client.get(&url))
            .await
    });
    let five = Duration::from_secs(5);
    tokio::time::timeout(five, sent.notified()).await.unwrap();
    wait_for_part_bytes(&dir.path().join("documents"), 8).await;
    task.abort();
    assert!(task.await.is_err());
    release.notify_one();
    tokio::time::timeout(five, srv).await.unwrap().unwrap();
    coord.wait_until_idle(five).await;
    assert_eq!(count_part_files(&dir.path().join("documents")), 0);
    let ok = cache
        .cache_document_from_bytes(b"0123456789", Some("ok.txt"))
        .await;
    assert!(ok.is_ok());
}
