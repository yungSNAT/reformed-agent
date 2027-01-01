// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashSet;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::cache_tests::{cache_with_limits, tracker_snapshot, write_with_mtime};
use super::*;

fn no_proxy_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client")
}

async fn read_http_headers(stream: &mut BufReader<TcpStream>) {
    let mut line = String::new();
    loop {
        line.clear();
        if stream.read_line(&mut line).await.expect("read req") == 0 || line == "\r\n" {
            break;
        }
    }
}

#[tokio::test]
async fn failed_writes_leak_zero_bytes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cache = cache_with_limits(tmp.path(), 64, 1, 64);

    let blocked = tmp.path().join("documents");
    std::fs::write(&blocked, b"file").expect("block documents dir");
    let err = cache
        .cache_document_from_bytes(b"12345678", Some("a.pdf"))
        .await
        .unwrap_err();
    assert!(err
        .to_string()
        .contains("Failed to create cache subdirectory"));
    assert_eq!(tracker_snapshot(&cache).2, 0);
    std::fs::remove_file(&blocked).expect("unblock documents dir");

    let too_long = "x".repeat(4096);
    let err = cache
        .write_bytes_to_cache("audio", b"12345678", &too_long)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Failed to create file"));
    assert_eq!(tracker_snapshot(&cache).2, 0);
}

#[tokio::test]
async fn commit_errors_clean_temp_and_leak_zero_bytes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cache = cache_with_limits(tmp.path(), 64, 1, 64);

    let dir_dest = tmp.path().join("images/dir-dest");
    std::fs::create_dir_all(&dir_dest).expect("create dir dest");
    let tmp_a = tmp.path().join("images/.a.part");
    std::fs::write(&tmp_a, b"data").expect("write tmp_a");
    let res = cache.size_tracker.try_reserve(4, 64).expect("reserve");
    let replace_err = cache
        .commit_downloaded_file(TempFileGuard::new(tmp_a.clone()), &dir_dest, 4, Some(res))
        .await
        .unwrap_err();
    assert!(replace_err
        .to_string()
        .contains("Failed to replace existing cached file"));
    assert_eq!(tracker_snapshot(&cache).2, 0);
    assert!(
        !tmp_a.exists(),
        "replace error must remove temp file before returning"
    );

    let existing_dest = tmp.path().join("images/existing.bin");
    std::fs::write(&existing_dest, b"12345").expect("write existing dest");
    let stats = scan_dir_async(tmp.path().to_path_buf(), None, HashSet::new())
        .await
        .expect("scan");
    cache.size_tracker.apply_scan(stats.remaining_bytes, false);
    assert_eq!(tracker_snapshot(&cache).1, 5);

    let res = cache.size_tracker.try_reserve(4, 64).expect("reserve");
    let move_err = cache
        .commit_downloaded_file(
            TempFileGuard::new(tmp.path().join("images/.missing.part")),
            &existing_dest,
            4,
            Some(res),
        )
        .await
        .unwrap_err();
    assert!(move_err.to_string().contains("Failed to move cached file"));
    assert_eq!(
        (tracker_snapshot(&cache).1, tracker_snapshot(&cache).2),
        (0, 0)
    );
}

async fn spawn_stalled_download_server() -> (
    String,
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!(
        "http://{}/stalled.bin",
        listener.local_addr().expect("addr")
    );
    let (sent_tx, sent_rx) = tokio::sync::oneshot::channel();
    let (hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut stream = BufReader::new(stream);
        read_http_headers(&mut stream).await;
        let s = stream.get_mut();
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 32\r\n\r\npartial-")
            .await
            .expect("write partial");
        s.flush().await.expect("flush partial");
        let _ = sent_tx.send(());
        let _ = hold_rx.await;
    });
    (url, sent_rx, hold_tx, server)
}

#[tokio::test]
async fn dropped_download_releases_reservation_and_removes_part_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cache = cache_with_limits(tmp.path(), 64, 1, 64);
    let (url, sent_rx, hold_tx, server) = spawn_stalled_download_server().await;
    let client = no_proxy_client();
    let mut download =
        Box::pin(cache.cache_file_from_request(&url, "images", "stalled.bin", client.get(&url)));
    let timed_out = tokio::select! {
        _ = &mut download => false,
        _ = async {
            let _ = sent_rx.await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        } => true,
    };
    assert!(
        timed_out,
        "download should still be waiting for remaining bytes"
    );
    drop(download);
    drop(hold_tx);
    let _ = server.await;

    assert_eq!(
        tracker_snapshot(&cache).2,
        0,
        "in_flight_bytes must be 0 after drop"
    );
    for _ in 0..50 {
        let leftover = std::fs::read_dir(tmp.path().join("images"))
            .expect("read images")
            .count();
        if leftover == 0 && cache.size_tracker.snapshot_active_temp_files().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        std::fs::read_dir(tmp.path().join("images"))
            .expect("read")
            .count(),
        0
    );
    assert!(cache.size_tracker.snapshot_active_temp_files().is_empty());
}

async fn mount_download_versions(server: &MockServer) {
    for (route, body) in [
        ("/v1", b"123456".as_slice()),
        ("/v2", b"1234567890".as_slice()),
        ("/v3", b"ok".as_slice()),
        ("/healed", b"123456789012".as_slice()),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(server)
            .await;
    }
}

#[tokio::test]
async fn download_overwrites_and_content_length_self_heal_keep_bytes_exact() {
    let server = MockServer::start().await;
    mount_download_versions(&server).await;
    let client = no_proxy_client();
    let tmp = tempfile::tempdir().expect("tempdir");
    let cache = cache_with_limits(tmp.path(), 20, 1, 64);

    let v1_url = format!("{}/v1", server.uri());
    let dest = cache
        .cache_file_from_request(&v1_url, "images", "asset.bin", client.get(&v1_url))
        .await
        .expect("download v1");
    assert_eq!(tracker_snapshot(&cache).1, 6);

    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
    for (route, prev, expected) in [("/v2", b"123456".as_slice(), 10), ("/v3", b"1234567890", 2)] {
        write_with_mtime(&dest, prev, old);
        let url = format!("{}{route}", server.uri());
        cache
            .cache_file_from_request(&url, "images", "asset.bin", client.get(&url))
            .await
            .expect("overwrite");
        assert_eq!(tracker_snapshot(&cache).1, expected);
    }

    let filler = cache
        .cache_document_from_bytes(&[b'f'; 14], Some("filler.pdf"))
        .await
        .expect("filler");
    std::fs::remove_file(&filler.path).expect("delete filler externally");
    let healed_url = format!("{}/healed", server.uri());
    cache
        .cache_file_from_request(&healed_url, "images", "healed.bin", client.get(&healed_url))
        .await
        .expect("content-length recount should self-heal stale-high counter");
    assert_eq!(tracker_snapshot(&cache).1, 14);
    assert_eq!(cache.calculate_cache_size().await.expect("disk"), 14);
}

async fn spawn_chunked_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind chunked");
    let url = format!(
        "http://{}/chunked.bin",
        listener.local_addr().expect("addr")
    );
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept chunked");
        let mut stream = BufReader::new(stream);
        read_http_headers(&mut stream).await;
        let s = stream.get_mut();
        s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\n12345678\r\n")
            .await
            .expect("chunk 1");
        s.flush().await.expect("flush 1");
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = s.write_all(b"c\r\n123456789012\r\n0\r\n\r\n").await;
        let _ = s.flush().await;
    });
    (url, task)
}

#[tokio::test]
async fn chunked_download_recount_excludes_part_file_and_enforces_cap() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cache = cache_with_limits(tmp.path(), 20, 1, 64);

    let keep = cache
        .cache_document_from_bytes(b"ok", Some("keep.pdf"))
        .await
        .expect("keep");
    assert!(keep.path.is_file());
    let filler = cache
        .cache_document_from_bytes(&[b'f'; 14], Some("filler.pdf"))
        .await
        .expect("filler");
    assert_eq!(tracker_snapshot(&cache).1, 16);
    std::fs::remove_file(&filler.path).expect("delete filler externally");

    let (url, server_task) = spawn_chunked_server().await;
    let err = cache
        .cache_file_from_request(&url, "images", "chunked.bin", no_proxy_client().get(&url))
        .await
        .unwrap_err();
    let _ = server_task.await;
    assert!(
        err.to_string().contains("Cache size limit exceeded")
            && err.to_string().contains("current=2, incoming=20, max=20"),
        "unexpected chunked error: {err}"
    );
    assert_eq!(
        (tracker_snapshot(&cache).1, tracker_snapshot(&cache).2),
        (2, 0)
    );
}
