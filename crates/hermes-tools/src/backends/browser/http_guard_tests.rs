use std::net::SocketAddr;
use std::time::Duration;

use reqwest::Client;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::http_guard::{self, BoundedHttpBody, MAX_IMAGE_DOWNLOAD_REDIRECTS};

pub(crate) fn raw_http_reply(status_line: &str, extra_headers: &str, body: &[u8]) -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\n{extra_headers}Connection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(body);
    response
}

pub(crate) fn chunked_http_reply(status_line: &str, chunks: &[&[u8]]) -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 {status_line}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    for chunk in chunks {
        response.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        response.extend_from_slice(chunk);
        response.extend_from_slice(b"\r\n");
    }
    response.extend_from_slice(b"0\r\n\r\n");
    response
}

pub(crate) async fn spawn_raw_http_server(
    responses: Vec<Vec<u8>>,
) -> (SocketAddr, JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback server");
    let addr = listener.local_addr().expect("loopback addr");
    let handle = tokio::spawn(async move {
        let mut served = 0;
        for payload in responses {
            let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(Duration::from_secs(5), listener.accept()).await
            else {
                break;
            };
            let mut req_buf = [0_u8; 4096];
            let _ = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut req_buf)).await;
            let _ = stream.write_all(&payload).await;
            let _ = stream.shutdown().await;
            served += 1;
        }
        served
    });
    (addr, handle)
}

pub(crate) async fn spawn_counting_sink() -> (SocketAddr, JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind sink listener");
    let addr = listener.local_addr().expect("sink addr");
    let handle = tokio::spawn(async move {
        let accepted = tokio::time::timeout(Duration::from_millis(250), listener.accept()).await;
        usize::from(accepted.is_ok())
    });
    (addr, handle)
}

#[test]
fn validate_endpoint_url_accepts_https_and_canonical_loopback() {
    let remote = http_guard::validate_endpoint_url("https://api.example.com/v1", false)
        .expect("remote https endpoint");
    assert!(!remote.loopback.is_loopback);
    assert_eq!(remote.loopback.localhost_port, None);

    let with_query = http_guard::validate_endpoint_url("https://cdn.example.com/a.png?sig=1", true)
        .expect("query allowed for image downloads");
    assert_eq!(with_query.url.query(), Some("sig=1"));

    let v4 = http_guard::validate_endpoint_url("http://127.0.0.1:8080", false)
        .expect("canonical ipv4 loopback");
    assert!(v4.loopback.is_loopback);
    assert_eq!(v4.loopback.localhost_port, None);

    let v6 = http_guard::validate_endpoint_url("http://[::1]:8080", false)
        .expect("canonical ipv6 loopback");
    assert!(v6.loopback.is_loopback);

    let localhost = http_guard::validate_endpoint_url("http://localhost:9222/api", false)
        .expect("canonical localhost loopback");
    assert!(localhost.loopback.is_loopback);
    assert_eq!(localhost.loopback.localhost_port, Some(9222));
}

#[test]
fn validate_endpoint_url_rejects_invalid_and_non_canonical_urls() {
    let user = "fixture_user";
    let secret = "fixture_token";
    let with_userinfo = format!("https://{user}:{secret}@api.example.com/v1");
    let cases = [
        "https://api.example.com/\r\n",
        "api.example.com/v1",
        "ftp://api.example.com/v1",
        "https:///missing-host",
        "https://evil.example\\good.example",
        with_userinfo.as_str(),
        "http://bad]host:8080",
        "http://[::1]trailing:8080",
        "http://:8080/path",
        "http://[::1/bad",
        "https://api.example.com/#frag",
        "https://api.example.com/?unexpected=1",
        "http://api.example.com/v1",
        "http://127.1:8080",
        "http://2130706433:8080",
        "http://0x7f000001:8080",
        "http://localhost.:8080",
        "http://sub.localhost:8080",
        "http://[::ffff:127.0.0.1]:8080",
        "https://127.1:8443/v1",
        "https://2130706433:8443/v1",
        "https://[0:0:0:0:0:0:0:1]:8443/v1",
        "https://[::ffff:127.0.0.1]:8443/v1",
        "https://localhost.:8443/v1",
        "https://sub.localhost:8443/v1",
    ];
    for candidate in cases {
        let err = http_guard::validate_endpoint_url(candidate, false)
            .expect_err("candidate must be rejected");
        assert!(!err.is_empty(), "empty error for {candidate}");
    }
    let scheme_err = http_guard::validate_endpoint_url("secretscheme://example.com/v1", false)
        .expect_err("bad scheme rejected");
    assert!(!scheme_err.contains("secretscheme"), "{scheme_err}");
}

#[test]
fn inspect_cdp_discovery_url_handles_valid_and_rejected_forms() {
    let user = "cdp_u";
    let pass = "cdp_p";
    let remote_http_creds = format!("http://{user}:{pass}@remote.example:9222/json/version");
    let parsed_remote = reqwest::Url::parse(&remote_http_creds).expect("parse remote cdp url");
    assert!(http_guard::inspect_cdp_discovery_url(&remote_http_creds, &parsed_remote).is_err());

    let local_http_creds = format!("http://{user}:{pass}@127.0.0.1:9222/json/version");
    let parsed_local = reqwest::Url::parse(&local_http_creds).expect("parse local cdp url");
    let target = http_guard::inspect_cdp_discovery_url(&local_http_creds, &parsed_local)
        .expect("loopback credentials permitted");
    assert!(target.is_loopback);

    let parsed_ok =
        reqwest::Url::parse("http://localhost:9222/json/version").expect("parse localhost");
    assert!(http_guard::inspect_cdp_discovery_url("http://localhost:9222\n", &parsed_ok).is_err());
    assert!(http_guard::inspect_cdp_discovery_url("localhost:9222", &parsed_ok).is_err());
    assert!(http_guard::inspect_cdp_discovery_url("http:///json/version", &parsed_ok).is_err());
    assert!(
        http_guard::inspect_cdp_discovery_url("http://a\\b:9222/json/version", &parsed_ok).is_err()
    );
}

#[test]
fn client_builders_and_redirect_policy_enforce_invariants() {
    let failed = http_guard::finalize_client(Client::builder().user_agent("\n"));
    assert!(http_guard::require_client(&failed).is_err());
    assert!(http_guard::build_api_client("ftp://bad", Duration::from_secs(2)).is_err());
    let base_client = Client::new();

    let remote = http_guard::validate_endpoint_url("https://api.example.com", false)
        .expect("remote endpoint");
    let loopback = http_guard::validate_endpoint_url("http://127.0.0.1:9999", false)
        .expect("loopback endpoint");
    let _r = http_guard::cloud_close_client(&base_client, &remote, Duration::from_secs(2)).unwrap();
    let _l =
        http_guard::cloud_close_client(&base_client, &loopback, Duration::from_secs(2)).unwrap();
    let _img_remote =
        http_guard::build_image_download_client(&remote, Duration::from_secs(2)).unwrap();

    assert!(http_guard::check_image_redirect_target(
        MAX_IMAGE_DOWNLOAD_REDIRECTS,
        false,
        "https://cdn.example.com/pic.png"
    )
    .is_ok());
    assert!(http_guard::check_image_redirect_target(
        MAX_IMAGE_DOWNLOAD_REDIRECTS + 1,
        true,
        "http://127.0.0.1:8080/a.png"
    )
    .is_err());
    for bad in [
        "http://127.0.0.1:8080/internal.png",
        "https://169.254.169.254/latest.png",
        "https://10.0.0.1/a.png",
        "https://100.64.0.1/a.png",
        "https://0.0.0.0/a.png",
        "https://[::]/a.png",
        "https://[fe80::1]/a.png",
        "https://[fc00::1]/a.png",
        "https://[::ffff:169.254.169.254]/a.png",
    ] {
        assert!(
            http_guard::check_image_redirect_target(1, false, bad).is_err(),
            "{bad}"
        );
    }
    assert!(http_guard::check_image_redirect_target(1, true, "http://example.com/a.png").is_err());
}

#[tokio::test]
async fn public_dns_filter_blocks_non_public_and_empty_addr_sets() {
    use reqwest::dns::Resolve;
    use std::net::IpAddr;

    assert!(http_guard::filter_public_addrs(Vec::new()).is_err());
    let pub_addr = SocketAddr::new("93.184.216.34".parse::<IpAddr>().unwrap(), 443);
    assert_eq!(
        http_guard::filter_public_addrs(vec![pub_addr]).unwrap(),
        vec![pub_addr]
    );
    for ip in [
        "127.0.0.1",
        "10.0.0.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "224.0.0.1",
        "255.255.255.255",
        "::1",
        "::",
        "ff02::1",
        "fc00::1",
        "fe80::1",
        "::ffff:127.0.0.1",
    ] {
        let addr = SocketAddr::new(ip.parse::<IpAddr>().unwrap(), 443);
        assert!(http_guard::filter_public_addrs(vec![pub_addr, addr]).is_err(), "{ip}");
    }

    let resolver = http_guard::PublicOnlyDnsResolver;
    assert!(resolver
        .resolve("127.0.0.1".parse().unwrap())
        .await
        .is_err());
    let ok: Vec<SocketAddr> = resolver
        .resolve("93.184.216.34".parse().unwrap())
        .await
        .expect("public literal allowed")
        .collect();
    assert_eq!(ok.len(), 1);
}

#[tokio::test]
async fn bounded_readers_enforce_exact_content_length_and_chunked_limits() {
    let responses = vec![
        raw_http_reply("200 OK", "", b"0123456789abcdef"),
        raw_http_reply("200 OK", "", b"0123456789abcdefX"),
        chunked_http_reply("200 OK", &[b"01234567", b"89abcdef", b"Z"]),
    ];
    let (addr, server) = spawn_raw_http_server(responses).await;
    let url = format!("http://{addr}/item");
    let client = http_guard::build_api_client(&url, Duration::from_secs(5)).unwrap();

    let exact = http_guard::read_bounded_status_body(
        client.get(&url).send().await.expect("exact send"),
        16,
        16,
        "test read",
    )
    .await
    .expect("exact size allowed");
    assert!(matches!(exact, BoundedHttpBody::Success(ref b) if b == b"0123456789abcdef"));

    let cl_err = http_guard::read_bounded_bytes(
        client.get(&url).send().await.expect("cl send"),
        16,
        "test read",
    )
    .await
    .expect_err("oversized content-length rejected");
    assert!(cl_err.contains("exceeded 16-byte limit"), "{cl_err}");

    let chunked_err = http_guard::read_bounded_bytes(
        client.get(&url).send().await.expect("chunked send"),
        16,
        "test read",
    )
    .await
    .expect_err("oversized chunked body rejected");
    assert!(
        chunked_err.contains("exceeded 16-byte limit"),
        "{chunked_err}"
    );
    assert_eq!(server.await.expect("server join"), 3);
}

#[tokio::test]
async fn bounded_readers_handle_truncated_streams_and_error_bodies() {
    let responses = vec![
        b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\nhi".to_vec(),
        raw_http_reply("500 Internal Server Error", "", b"short-err"),
        raw_http_reply("500 Internal Server Error", "", b"0123456789abcdefOVER"),
    ];
    let (addr, server) = spawn_raw_http_server(responses).await;
    let url = format!("http://{addr}/item");
    let client = http_guard::build_api_client(&url, Duration::from_secs(5)).unwrap();

    let trunc_err = http_guard::read_bounded_bytes(
        client.get(&url).send().await.expect("trunc send"),
        16,
        "test read",
    )
    .await
    .expect_err("truncated stream rejected");
    assert!(trunc_err.starts_with("test read:"), "{trunc_err}");

    let short_err = http_guard::read_bounded_status_body(
        client.get(&url).send().await.expect("short err send"),
        16,
        16,
        "test read",
    )
    .await
    .expect("short error read");
    assert!(
        matches!(short_err, BoundedHttpBody::HttpError { ref body, .. } if body == "short-err")
    );

    let clipped = http_guard::read_bounded_error_body(
        client.get(&url).send().await.expect("clipped err send"),
        16,
    )
    .await;
    assert_eq!(clipped, "0123456789abcdef...[truncated]");
    assert_eq!(server.await.expect("server join"), 3);
}

#[tokio::test]
async fn image_download_client_follows_valid_redirect_and_blocks_excess_or_disallowed() {
    let (addr, server) = spawn_raw_http_server(vec![
        raw_http_reply("302 Found", "Location: /final.png\r\n", b""),
        raw_http_reply("200 OK", "Content-Type: image/png\r\n", b"img-ok"),
        raw_http_reply("302 Found", "Location: http://example.com/bad.png\r\n", b""),
    ])
    .await;
    let url = format!("http://{addr}/start.png");
    let endpoint = http_guard::validate_endpoint_url(&url, true).expect("loopback image url");
    let client =
        http_guard::build_image_download_client(&endpoint, Duration::from_secs(5)).unwrap();

    let resp = client.get(&url).send().await.expect("followed valid hop");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body = http_guard::read_bounded_bytes(resp, 64, "img")
        .await
        .expect("read redirected body");
    assert_eq!(body, b"img-ok");

    let blocked = client.get(&url).send().await.expect_err("blocked redirect");
    assert!(blocked.is_redirect(), "{blocked}");
    assert_eq!(server.await.expect("server join"), 3);
}
