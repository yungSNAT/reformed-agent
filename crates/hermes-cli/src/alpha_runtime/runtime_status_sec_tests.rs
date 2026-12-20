use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

fn build_userinfo_url(scheme: &str, user: &str, secret: Option<&str>, host: &str) -> String {
    let mut out = format!("{scheme}://{user}");
    if let Some(pw) = secret {
        out.push(':');
        out.push_str(pw);
    }
    out.push('@');
    out.push_str(host);
    out
}

async fn bind_loopback_counter() -> (TcpListener, std::net::SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener local addr");
    (listener, addr, Arc::new(AtomicUsize::new(0)))
}

async fn spawn_one_shot_http(raw_response: Vec<u8>) -> (String, Arc<AtomicUsize>) {
    let (listener, addr, hits) = bind_loopback_counter().await;
    let task_hits = Arc::clone(&hits);
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            task_hits.fetch_add(1, Ordering::SeqCst);
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf).await;
            let _ = stream.write_all(&raw_response).await;
            let _ = stream.shutdown().await;
        }
    });
    (format!("http://{addr}"), hits)
}

async fn spawn_redirect_chain(hops: usize) -> (String, Arc<AtomicUsize>) {
    let (listener, addr, hits) = bind_loopback_counter().await;
    let task_hits = Arc::clone(&hits);
    tokio::spawn(async move {
        for idx in 0..=hops {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            task_hits.fetch_add(1, Ordering::SeqCst);
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf).await;
            let reply = if idx < hops {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{addr}/hop/{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    idx + 1
                )
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_string()
            };
            let _ = stream.write_all(reply.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    (format!("http://{addr}/hop/0"), hits)
}

#[test]
fn parse_endpoint_url_accepts_plain_http_to_any_host_and_flags_loopback() {
    let cases = [
        ("https://agentskills.io/api/v1/skills", false),
        ("http://10.0.0.1:8075", false),
        ("http://contextlattice:8075", false),
        ("http://sub.localhost:8075", false),
        ("http://[::2]:8075", false),
        ("http://example.com:8075/base?x=1#frag", false),
        ("https://127.0.0.1:8443/health", true),
        ("http://127.4.5.6:8075/base", true),
        ("http://LOCALHOST:8075", true),
        ("http://localhost.:8075", true),
        ("http://[::ffff:127.0.0.1]:8075", true),
        ("http://[::1]:8075", true),
    ];
    for (raw, expected_loopback) in cases {
        let parsed = crate::http_client::parse_endpoint_url(raw);
        let Ok((url, is_loopback)) = parsed else {
            panic!("expected valid URL for {raw}: {parsed:?}");
        };
        assert_eq!(is_loopback, expected_loopback, "{raw}");
        assert!(url.host_str().is_some(), "{raw}");
    }
}

const REJECTED_ENDPOINT_URLS: &[&str] = &[
    "",
    "not-a-url",
    "ftp://127.0.0.1:8075",
    "file:///etc/hosts",
    "http://127.0.0.1:8075\r\nX-Test: 1",
    "http://127.0.0.1:8075/a\\b",
    " https://agentskills.io/api",
    "\u{1}https://agentskills.io/api",
];

#[test]
fn parse_endpoint_url_rejects_credentials_smuggling_and_other_schemes() {
    let mut bad: Vec<String> = REJECTED_ENDPOINT_URLS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    bad.push(build_userinfo_url(
        "http",
        "alice",
        Some("pw"),
        "127.0.0.1:8075",
    ));
    bad.push(build_userinfo_url("https", "alice", None, "agentskills.io"));
    bad.push(build_userinfo_url("http", "", Some("pw"), "10.0.0.1:8075"));

    for raw in &bad {
        assert!(
            crate::http_client::parse_endpoint_url(raw).is_err(),
            "expected invalid URL to be rejected: {raw:?}"
        );
    }
}

#[test]
fn resolve_contextlattice_base_url_defaults_and_falls_back_to_memmcp_env() {
    let _lock = crate::test_env_lock::lock();
    let _env = crate::test_env_lock::EnvGuard::capture(&[
        "CONTEXTLATTICE_ORCHESTRATOR_URL",
        "MEMMCP_ORCHESTRATOR_URL",
    ]);
    std::env::remove_var("CONTEXTLATTICE_ORCHESTRATOR_URL");
    std::env::remove_var("MEMMCP_ORCHESTRATOR_URL");
    assert_eq!(resolve_contextlattice_base_url(), "http://127.0.0.1:8075");

    std::env::set_var("MEMMCP_ORCHESTRATOR_URL", "http://127.0.0.1:9090///");
    assert_eq!(resolve_contextlattice_base_url(), "http://127.0.0.1:9090");
}

#[test]
fn map_client_err_formats_io_error() {
    let Err(err) = reqwest::Client::builder().user_agent("\n").build() else {
        panic!("newline user-agent must fail client build");
    };
    let mapped = crate::http_client::map_client_err(err);
    assert!(matches!(
        mapped,
        AgentError::Io(ref msg) if msg.contains("HTTP client init failed:")
    ));
}

#[tokio::test]
async fn contextlattice_status_blocks_redirects_without_following() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[
        "CONTEXTLATTICE_ORCHESTRATOR_URL",
        "MEMMCP_ORCHESTRATOR_URL",
        "HTTP_PROXY",
        "ALL_PROXY",
    ]);
    let (target_url, target_hits) =
        spawn_one_shot_http(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec()).await;
    let redirect_reply =
        format!("HTTP/1.1 302 Found\r\nLocation: {target_url}/health\r\nContent-Length: 0\r\n\r\n");
    let (base_url, first_hits) = spawn_one_shot_http(redirect_reply.into_bytes()).await;

    std::env::set_var("CONTEXTLATTICE_ORCHESTRATOR_URL", &base_url);
    let status = contextlattice_status().await;
    assert!(
        status.health_line.contains("unhealthy") && status.health_line.contains("redirect blocked"),
        "{}",
        status.health_line
    );
    assert_eq!(first_hits.load(Ordering::SeqCst), 1);
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn contextlattice_status_localhost_bypasses_proxy_and_reports_healthy() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[
        "CONTEXTLATTICE_ORCHESTRATOR_URL",
        "MEMMCP_ORCHESTRATOR_URL",
        "HTTP_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
    ]);
    let (proxy_url, proxy_hits) = spawn_one_shot_http(
        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n".to_vec(),
    )
    .await;
    let (loopback_url, server_hits) =
        spawn_one_shot_http(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec()).await;
    let localhost_url = loopback_url.replace("127.0.0.1", "localhost");

    std::env::set_var("HTTP_PROXY", &proxy_url);
    std::env::set_var("ALL_PROXY", &proxy_url);
    std::env::remove_var("NO_PROXY");
    std::env::set_var("CONTEXTLATTICE_ORCHESTRATOR_URL", &localhost_url);

    let status = contextlattice_status().await;
    assert_eq!(
        status.health_line,
        format!("contextlattice: healthy ({localhost_url})")
    );
    assert_eq!(server_hits.load(Ordering::SeqCst), 1);
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn contextlattice_status_caps_oversized_and_truncated_health_bodies() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[
        "CONTEXTLATTICE_ORCHESTRATOR_URL",
        "MEMMCP_ORCHESTRATOR_URL",
    ]);

    let oversized_body = vec![b'a'; 20 * 1024];
    let mut oversized_reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
        oversized_body.len()
    )
    .into_bytes();
    oversized_reply.extend_from_slice(&oversized_body);
    let (oversized_url, _) = spawn_one_shot_http(oversized_reply).await;
    std::env::set_var("CONTEXTLATTICE_ORCHESTRATOR_URL", &oversized_url);
    let oversized_status = contextlattice_status().await;
    assert_eq!(
        oversized_status.health_line,
        "contextlattice: unhealthy (response exceeds size limit)"
    );

    let truncated_reply = b"HTTP/1.1 200 OK\r\nContent-Length: 1024\r\n\r\nshort".to_vec();
    let (truncated_url, _) = spawn_one_shot_http(truncated_reply).await;
    std::env::set_var("CONTEXTLATTICE_ORCHESTRATOR_URL", &truncated_url);
    let truncated_status = contextlattice_status().await;
    assert!(
        truncated_status
            .health_line
            .starts_with("contextlattice: unreachable ("),
        "{}",
        truncated_status.health_line
    );
}

#[tokio::test]
async fn contextlattice_status_rejects_userinfo_without_leaking() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[
        "CONTEXTLATTICE_ORCHESTRATOR_URL",
        "MEMMCP_ORCHESTRATOR_URL",
    ]);

    let cred_url = build_userinfo_url("http", "operator", Some("hidden-pw"), "127.0.0.1:8075");
    std::env::set_var("CONTEXTLATTICE_ORCHESTRATOR_URL", &cred_url);
    let cred_status = contextlattice_status().await;
    assert!(cred_status
        .health_line
        .starts_with("contextlattice: unreachable ("));
    assert!(!cred_status.health_line.contains("hidden-pw"));
    assert!(!cred_status.preflight_line.contains("hidden-pw"));
    assert!(cred_status
        .preflight_line
        .contains("<invalid-url>/memory/write"));
    for suffix in ["?token=synthetic", "#synthetic"] {
        std::env::set_var(
            "CONTEXTLATTICE_ORCHESTRATOR_URL",
            format!("http://127.0.0.1/{suffix}"),
        );
        let status = contextlattice_status().await;
        assert!(status.preflight_line.contains("<invalid-url>"));
        assert!(!status.health_line.contains("synthetic"));
        assert!(!status.preflight_line.contains("synthetic"));
    }
}

#[tokio::test]
async fn contextlattice_status_probes_plain_http_on_a_non_loopback_host() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[
        "CONTEXTLATTICE_ORCHESTRATOR_URL",
        "MEMMCP_ORCHESTRATOR_URL",
        "HTTP_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
    ]);
    // A non-loopback client honours HTTP_PROXY, so the stand-in proxy receives
    // the probe without any name lookup for the self-hosted host.
    let (proxy_url, proxy_hits) =
        spawn_one_shot_http(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec()).await;
    std::env::set_var("HTTP_PROXY", &proxy_url);
    std::env::set_var("ALL_PROXY", &proxy_url);
    std::env::set_var("NO_PROXY", "");
    let lan_url = "http://contextlattice.invalid:8075";
    std::env::set_var("CONTEXTLATTICE_ORCHESTRATOR_URL", lan_url);

    let status = contextlattice_status().await;
    assert_eq!(
        status.health_line,
        format!("contextlattice: healthy ({lan_url})")
    );
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn contextlattice_probe_reports_unreachable_for_closed_port_and_limited_client_caps_hops() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[
        "CONTEXTLATTICE_ORCHESTRATOR_URL",
        "MEMMCP_ORCHESTRATOR_URL",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
    ]);
    std::env::remove_var("HTTP_PROXY");
    std::env::remove_var("HTTPS_PROXY");
    std::env::remove_var("ALL_PROXY");

    let closed = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind temp port");
    let closed_addr = closed.local_addr().expect("closed local addr");
    drop(closed);
    std::env::set_var(
        "CONTEXTLATTICE_ORCHESTRATOR_URL",
        format!("http://{closed_addr}"),
    );
    let down = contextlattice_status().await;
    assert!(down
        .health_line
        .starts_with("contextlattice: unreachable ("));

    let limited = reqwest::redirect::Policy::limited(5);
    let client = crate::http_client::build_http_client(limited, false, (15, 60))
        .expect("build limited redirect client");

    let (ok_url, ok_hits) = spawn_redirect_chain(5).await;
    let ok_resp = client.get(&ok_url).send().await.expect("5 hops allowed");
    assert!(ok_resp.status().is_success());
    assert_eq!(ok_hits.load(Ordering::SeqCst), 6);

    let (too_many_url, too_many_hits) = spawn_redirect_chain(6).await;
    let too_many = client.get(&too_many_url).send().await;
    assert!(too_many.is_err(), "6 hops must exceed limit of 5");
    assert_eq!(too_many_hits.load(Ordering::SeqCst), 6);
}
