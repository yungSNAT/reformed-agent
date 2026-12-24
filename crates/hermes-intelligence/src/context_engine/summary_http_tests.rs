use std::net::SocketAddr;
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::summary_http::{self, SummaryEndpoint};
use super::{ContextEngine, DefaultContextEngine};

static SUMMARY_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct SummaryEnvGuard {
    key: &'static str,
    prev: Option<String>,
}

impl SummaryEnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, prev }
    }
}

impl Drop for SummaryEnvGuard {
    fn drop(&mut self) {
        if let Some(prev) = &self.prev {
            std::env::set_var(self.key, prev);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

enum StubReply {
    Fixed(&'static str, String, Vec<u8>),
    Chunked(Vec<Vec<u8>>),
    Raw(Vec<u8>),
}

impl StubReply {
    fn encode(self) -> Vec<u8> {
        match self {
            Self::Fixed(status, headers, body) => [
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes(),
                body,
            ]
            .concat(),
            Self::Chunked(parts) => {
                let mut wire = Vec::from(
                    &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                        [..],
                );
                for part in parts {
                    wire.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
                    wire.extend_from_slice(&part);
                    wire.extend_from_slice(b"\r\n");
                }
                wire.extend_from_slice(b"0\r\n\r\n");
                wire
            }
            Self::Raw(raw) => raw,
        }
    }
}

async fn start_summary_stub(replies: Vec<StubReply>) -> (SocketAddr, JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind summary stub");
    let addr = listener.local_addr().expect("stub addr");
    let task = tokio::spawn(async move {
        let mut served = 0;
        for reply in replies {
            let Ok(Ok((mut conn, _))) =
                tokio::time::timeout(Duration::from_secs(5), listener.accept()).await
            else {
                break;
            };
            let mut req = [0_u8; 2048];
            let _ = tokio::time::timeout(Duration::from_secs(2), conn.read(&mut req)).await;
            let _ = conn.write_all(&reply.encode()).await;
            let _ = conn.shutdown().await;
            served += 1;
        }
        served
    });
    (addr, task)
}

#[test]
fn validate_summary_endpoint_accepts_https_and_canonical_loopback() {
    let https = summary_http::validate_summary_endpoint("https://summary.example/v1?mode=short")
        .expect("https endpoint valid");
    assert_eq!(
        https,
        SummaryEndpoint {
            url: reqwest::Url::parse("https://summary.example/v1?mode=short").expect("parse"),
            loopback: false,
            localhost_port: None,
        }
    );

    let local_v4 = summary_http::validate_summary_endpoint("http://127.0.0.1:8787/sum")
        .expect("canonical ipv4 loopback");
    assert!(local_v4.loopback);
    assert_eq!(local_v4.localhost_port, None);

    for url in ["http://[::1]/sum", "http://[::1]:8787/sum"] {
        let local_v6 =
            summary_http::validate_summary_endpoint(url).expect("canonical ipv6 loopback");
        assert!(local_v6.loopback);
    }

    let localhost = summary_http::validate_summary_endpoint("http://localhost:8787/sum")
        .expect("canonical localhost loopback");
    assert!(localhost.loopback);
    assert_eq!(localhost.localhost_port, Some(8787));
}

#[test]
fn validate_summary_endpoint_rejects_malformed_userinfo_and_non_canonical_urls() {
    let user = "sum_user";
    let token = "sum_secret";
    let with_creds = format!("https://{user}:{token}@summary.example/v1");
    let cases = [
        "https://summary.example/\r\n",
        "summary.example/v1",
        "ftp://summary.example/v1",
        "https:///missing-host",
        "https://evil.example\\good.example",
        with_creds.as_str(),
        "http://[::1/unclosed",
        "http://[::1]junk:8080",
        "http://192.0.2.1/sum",
        "http://bad]host:8080",
        "http://:8080/sum",
        "https://summary.example:99999/v1",
        "https://summary.example/v1#frag",
        "http://summary.example/v1",
        "http://127.1:8080/sum",
        "http://2130706433:8080/sum",
        "http://0x7f000001:8080/sum",
        "http://localhost.:8080/sum",
        "http://sub.localhost:8080/sum",
        "http://[::ffff:127.0.0.1]:8080/sum",
        "https://127.1:8443/sum",
        "https://2130706433:8443/sum",
        "https://[0:0:0:0:0:0:0:1]:8443/sum",
        "https://[::ffff:127.0.0.1]:8443/sum",
        "https://localhost.:8443/sum",
        "https://sub.localhost:8443/sum",
    ];
    for candidate in cases {
        assert!(
            summary_http::validate_summary_endpoint(candidate).is_err(),
            "expected rejection for {candidate}"
        );
    }
}

#[test]
fn summary_client_builders_handle_remote_loopback_and_invalid_config() {
    let https =
        summary_http::validate_summary_endpoint("https://summary.example/v1").expect("https valid");
    let local_v4 =
        summary_http::validate_summary_endpoint("http://127.0.0.1:8787/sum").expect("local valid");
    assert!(
        summary_http::finalize_summary_client(summary_http::summary_client_builder(
            &https,
            Duration::from_secs(5),
        ))
        .is_some()
    );
    assert!(
        summary_http::finalize_summary_client(summary_http::summary_client_builder(
            &local_v4,
            Duration::from_secs(5),
        ))
        .is_some()
    );
    assert!(
        summary_http::finalize_summary_client(reqwest::Client::builder().user_agent("\n"))
            .is_none()
    );
}

#[tokio::test]
async fn summary_endpoint_accepts_the_exact_limit_for_fixed_and_chunked_json() {
    assert_eq!(summary_http::MAX_SUMMARY_JSON_BYTES, 4_194_304);
    let body = br#"{"summary":"ok"}"#;
    let (addr, server) = start_summary_stub(vec![
        StubReply::Fixed("200 OK", String::new(), body.to_vec()),
        StubReply::Chunked(vec![body[..8].to_vec(), body[8..].to_vec()]),
    ])
    .await;
    let url = format!("http://{addr}/sum");
    for _ in 0..2 {
        let summary = summary_http::request_summary_with_limits(
            &url,
            &json!({}),
            Duration::from_secs(2),
            body.len(),
        )
        .await;
        assert_eq!(summary.as_deref(), Some("ok"));
    }
    assert_eq!(server.await.expect("stub join"), 2);
}

#[tokio::test]
async fn summary_endpoint_blocks_redirects_and_caps_response_bodies() {
    let sink = TcpListener::bind("127.0.0.1:0").await.expect("bind sink");
    let sink_addr = sink.local_addr().expect("sink addr");
    let sink_task = tokio::spawn(async move {
        tokio::time::timeout(Duration::from_millis(250), sink.accept())
            .await
            .is_ok()
    });
    let replies = vec![
        StubReply::Fixed(
            "302 Found",
            format!("Location: http://{sink_addr}/steal\r\n"),
            b"moved".to_vec(),
        ),
        StubReply::Fixed(
            "200 OK",
            "Content-Type: application/json\r\n".into(),
            vec![b' '; 64],
        ),
        StubReply::Chunked(vec![
            b"{\"summary\":\"".to_vec(),
            b"0123456789abcdef0123456789abcdef\"}".to_vec(),
        ]),
        StubReply::Raw(
            b"HTTP/1.1 200 OK\r\nContent-Length: 24\r\nConnection: close\r\n\r\n{".to_vec(),
        ),
    ];
    let (addr, server) = start_summary_stub(replies).await;
    let url = format!("http://localhost:{}/summarize", addr.port());
    let payload = json!({"messages": [], "removed_count": 1, "removed_tokens": 10});

    for _ in 0..4 {
        assert!(summary_http::request_summary_with_limits(
            &url,
            &payload,
            Duration::from_secs(2),
            32,
        )
        .await
        .is_none());
    }
    assert_eq!(server.await.expect("stub join"), 4);
    assert!(
        !sink_task.await.expect("sink join"),
        "redirect target must never be hit"
    );
}

#[tokio::test]
async fn summary_endpoint_handles_errors_invalid_json_and_valid_summary() {
    let hdr = "Content-Type: application/json\r\n";
    let replies = vec![
        StubReply::Fixed("500 Internal Server Error", "".into(), b"short".to_vec()),
        StubReply::Fixed(
            "500 Internal Server Error",
            "".into(),
            b"0123456789abcdefOVER".to_vec(),
        ),
        StubReply::Fixed("200 OK", hdr.into(), b"not-json".to_vec()),
        StubReply::Fixed("200 OK", hdr.into(), b"{}".to_vec()),
        StubReply::Fixed("200 OK", hdr.into(), b"{\"summary\":\"  \"}".to_vec()),
        StubReply::Fixed(
            "200 OK",
            hdr.into(),
            b"{\"summary\":\" concise \"}".to_vec(),
        ),
    ];
    let (addr, server) = start_summary_stub(replies).await;
    let url = format!("http://localhost:{}/summarize", addr.port());
    let payload = json!({"messages": [], "removed_count": 1, "removed_tokens": 10});
    let timeout = Duration::from_secs(2);

    assert!(summary_http::request_summary_with_limits(
        "http://remote.example/sum",
        &payload,
        timeout,
        32,
    )
    .await
    .is_none());
    for _ in 0..5 {
        assert!(
            summary_http::request_summary_with_limits(&url, &payload, timeout, 64)
                .await
                .is_none()
        );
    }
    let summary = summary_http::request_summary_with_limits(&url, &payload, timeout, 64).await;
    assert_eq!(summary.as_deref(), Some("concise"));
    assert_eq!(server.await.expect("stub join"), 6);
}

#[tokio::test]
async fn context_engine_uses_loopback_summary_and_falls_back_on_blocked_url() {
    let _lock = SUMMARY_ENV_LOCK.lock().await;
    let (addr, server) = start_summary_stub(vec![StubReply::Fixed(
        "200 OK",
        "Content-Type: application/json\r\n".into(),
        br#"{"summary":"Remote bullet summary"}"#.to_vec(),
    )])
    .await;
    let messages = [
        json!({"role": "user", "content": "alpha ".repeat(40)}),
        json!({"role": "assistant", "content": "beta ".repeat(40)}),
        json!({"role": "user", "content": "recent question"}),
        json!({"role": "assistant", "content": "recent answer"}),
    ];
    let mut engine = DefaultContextEngine::new();
    engine.use_llm_summary = true;

    let _timeout = SummaryEnvGuard::set("HERMES_CONTEXT_SUMMARY_TIMEOUT_SECS", "5");
    {
        let _url = SummaryEnvGuard::set(
            "HERMES_CONTEXT_SUMMARY_URL",
            &format!("http://localhost:{}/summarize", addr.port()),
        );
        let compressed = engine
            .compress(&messages, 20)
            .await
            .expect("compress via loopback");
        assert_eq!(compressed[0]["content"], "Remote bullet summary");
    }
    {
        let _url = SummaryEnvGuard::set("HERMES_CONTEXT_SUMMARY_URL", "   ");
        assert!(summary_http::request_summary_from_env(&messages, 2, 100)
            .await
            .is_none());
    }
    {
        let _url =
            SummaryEnvGuard::set("HERMES_CONTEXT_SUMMARY_URL", "http://untrusted.example/sum");
        let fallback = engine
            .compress(&messages, 20)
            .await
            .expect("fallback compress");
        assert!(fallback[0]["content"]
            .as_str()
            .expect("summary string")
            .contains("[Context compressed:"));
    }
    assert_eq!(server.await.expect("stub join"), 1);
}
