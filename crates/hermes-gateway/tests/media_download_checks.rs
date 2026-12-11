//! Media cache downloads: the URL and every redirect hop pass the shared
//! `url_safety` check before the cache connects to them.
//!
//! The check caches `HERMES_ALLOW_PRIVATE_URLS` for the whole process, so
//! these tests live in their own binary, where it is always on: the mock
//! server listens on 127.0.0.1, and the metadata addresses stay refused.

use std::sync::Once;
use std::time::Duration;

use hermes_gateway::media::{MediaCache, MediaCacheConfig};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nimage";

fn cache(dir: &tempfile::TempDir, max_file_size: u64) -> MediaCache {
    static ALLOW_PRIVATE: Once = Once::new();
    ALLOW_PRIVATE.call_once(|| std::env::set_var("HERMES_ALLOW_PRIVATE_URLS", "true"));
    MediaCache::new(&MediaCacheConfig {
        cache_dir: dir.path().to_string_lossy().to_string(),
        max_size: 0,
        ttl_seconds: 0,
        max_file_size,
    })
    .unwrap()
}

async fn redirect_to(server: &MockServer, from: &str, location: &str) {
    Mock::given(method("GET"))
        .and(path(from))
        .respond_with(ResponseTemplate::new(302).insert_header("location", location))
        .mount(server)
        .await;
}

#[tokio::test]
async fn redirects_to_metadata_addresses_are_refused_before_connecting() {
    let server = MockServer::start().await;
    let targets = [
        "http://169.254.169.254/latest/meta-data/",
        "http://168.63.129.16/machine/?comp=goalstate",
        "http://[fd20:ce::254]/computeMetadata/v1/",
        "http://[fd00:ec2::23]/v1/credentials",
        "http://metadata.google.internal/computeMetadata/v1/",
        "http://metadata.google.internal./computeMetadata/v1/",
        // NAT64 and 6to4 forms of 169.254.169.254.
        "http://[64:ff9b::a9fe:a9fe]/latest/meta-data/",
        "http://[2002:a9fe:a9fe::1]/latest/meta-data/",
    ];
    for (i, target) in targets.iter().enumerate() {
        redirect_to(&server, &format!("/hop{i}"), target).await;
    }
    // A redirect through an allowed hop is checked again at the next one.
    redirect_to(&server, "/twice", &format!("{}/hop0", server.uri())).await;

    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir, 0);
    let starts = (0..targets.len())
        .map(|i| format!("/hop{i}"))
        .chain(["/twice".to_string()]);
    for start in starts {
        let url = format!("{}{start}", server.uri());
        let result =
            tokio::time::timeout(Duration::from_secs(5), cache.cache_image(&url, "meta.png")).await;
        let err = match result {
            Ok(Err(err)) => err.to_string(),
            Ok(Ok(path)) => panic!("{url} was cached at {}", path.display()),
            Err(_) => panic!("{url} was followed to an unreachable host"),
        };
        assert!(err.contains("Blocked: redirect"), "{url}: {err}");
        assert!(!err.contains("169.254.169.254") && !err.contains("metadata.google.internal"));
    }
    assert!(!dir.path().join("images/meta.png").exists());
}

#[tokio::test]
async fn redirects_to_allowed_addresses_are_followed() {
    let server = MockServer::start().await;
    redirect_to(&server, "/start", "/real.png").await;
    Mock::given(method("GET"))
        .and(path("/real.png"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .set_body_bytes(PNG),
        )
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let cached = cache(&dir, 0)
        .cache_image(&format!("{}/start", server.uri()), "real.png")
        .await
        .unwrap();
    assert_eq!(std::fs::read(cached).unwrap(), PNG);
}

#[tokio::test]
async fn redirect_limit_caps_at_five_hops() {
    let server = MockServer::start().await;
    for i in 0..6 {
        redirect_to(&server, &format!("/r{i}"), &format!("/r{}", i + 1)).await;
    }
    Mock::given(method("GET"))
        .and(path("/r6"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .set_body_bytes(PNG),
        )
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir, 0);
    // /r1 reaches /r6 in 5 redirects; /r0 needs 6.
    let cached = cache
        .cache_image(&format!("{}/r1", server.uri()), "five.png")
        .await
        .unwrap();
    assert_eq!(std::fs::read(cached).unwrap(), PNG);

    let err = cache
        .cache_image(&format!("{}/r0", server.uri()), "six.png")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("too many redirects"), "{err}");
    assert!(!dir.path().join("images/six.png").exists());
}

#[tokio::test]
async fn cache_file_rejects_oversized_content_length_before_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/big.pdf"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"oversized".as_slice()))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let err = cache(&dir, 4)
        .cache_document(&format!("{}/big.pdf", server.uri()), "big.pdf")
        .await
        .unwrap_err();

    assert!(err.to_string().contains("Content-Length"));
    assert!(!dir.path().join("documents").join("big.pdf").exists());
}

fn cache_with_limits(dir: &tempfile::TempDir, max_size: u64) -> MediaCache {
    static ALLOW_PRIVATE: Once = Once::new();
    ALLOW_PRIVATE.call_once(|| std::env::set_var("HERMES_ALLOW_PRIVATE_URLS", "true"));
    MediaCache::new(&MediaCacheConfig {
        cache_dir: dir.path().to_string_lossy().to_string(),
        max_size,
        ttl_seconds: 0,
        max_file_size: 0,
    })
    .unwrap()
}

fn count_part_files(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "part"))
        .count()
}

async fn spawn_chunk_server(
    first_chunk: &'static [u8],
    tail: Option<&'static [u8]>,
    sent: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut s, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .expect("accept timed out")
            .unwrap();
        let mut buf = [0u8; 512];
        let _ = tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf)).await;
        let _ = s.write_all(first_chunk).await;
        sent.notify_one();
        tokio::time::timeout(Duration::from_secs(5), release.notified())
            .await
            .expect("release timed out");
        if let Some(rest) = tail {
            let _ = s.write_all(rest).await;
        }
    });
    (addr, handle)
}

async fn wait_for_part_bytes(dir: &std::path::Path, min_len: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let ready = std::fs::read_dir(dir).ok().is_some_and(|rd| {
            rd.filter_map(Result::ok).any(|entry| {
                let path = entry.path();
                path.extension().is_some_and(|ext| ext == "part")
                    && std::fs::metadata(&path).is_ok_and(|meta| meta.len() >= min_len)
            })
        });
        if ready {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "part file timeout");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn concurrent_downloads_across_instances_share_cache_quota() {
    use std::sync::Arc;
    use tokio::sync::Notify;

    let dir = tempfile::tempdir().unwrap();
    let mc1 = Arc::new(cache_with_limits(&dir, 16));
    let mc2 = cache_with_limits(&dir, 16);
    let (sent, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n8\r\n12345678\r\n";
    let (a1, srv1) = spawn_chunk_server(
        head,
        Some(b"2\r\n90\r\n0\r\n\r\n"),
        Arc::clone(&sent),
        Arc::clone(&release),
    )
    .await;
    let s2_mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/b"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"abcdefghij".as_slice()))
        .mount(&s2_mock)
        .await;

    let d1 =
        tokio::spawn(async move { mc1.cache_document(&format!("http://{a1}/a"), "a.txt").await });
    tokio::time::timeout(Duration::from_secs(5), sent.notified())
        .await
        .expect("sent timed out");
    wait_for_part_bytes(&dir.path().join("documents"), 8).await;
    let err2 = mc2
        .cache_document(&format!("{}/b", s2_mock.uri()), "b.txt")
        .await
        .unwrap_err()
        .to_string();
    assert!(err2.contains("Cache size limit exceeded"), "{err2}");
    release.notify_one();
    assert!(d1.await.unwrap().is_ok());
    tokio::time::timeout(Duration::from_secs(5), srv1)
        .await
        .expect("srv1 timed out")
        .unwrap();
    assert_eq!(count_part_files(&dir.path().join("documents")), 0);
}

#[tokio::test]
async fn cancelled_download_releases_part_and_quota_and_scan_error_propagates() {
    use std::sync::Arc;
    use tokio::sync::Notify;

    let dir = tempfile::tempdir().unwrap();
    let mc = Arc::new(cache_with_limits(&dir, 12));
    let (sent, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n8\r\n12345678\r\n";
    let (a1, srv) = spawn_chunk_server(head, None, Arc::clone(&sent), Arc::clone(&release)).await;

    let mc_abort = Arc::clone(&mc);
    let task = tokio::spawn(async move {
        mc_abort
            .cache_document(&format!("http://{a1}/c"), "c.txt")
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), sent.notified())
        .await
        .expect("sent timed out");
    wait_for_part_bytes(&dir.path().join("documents"), 8).await;
    task.abort();
    assert!(task.await.is_err());
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), srv)
        .await
        .expect("srv timed out")
        .unwrap();
    assert_eq!(count_part_files(&dir.path().join("documents")), 0);
    assert!(mc
        .cache_document_from_bytes(b"0123456789", Some("ok.txt"))
        .await
        .is_ok());

    let dir2 = tempfile::tempdir().unwrap();
    let mc2 = cache_with_limits(&dir2, 64);
    std::fs::remove_dir_all(dir2.path()).unwrap();
    let scan_err = mc2
        .cache_document_from_bytes(b"hi", Some("e.txt"))
        .await
        .unwrap_err()
        .to_string();
    assert!(scan_err.contains("Failed to read directory"), "{scan_err}");
}
