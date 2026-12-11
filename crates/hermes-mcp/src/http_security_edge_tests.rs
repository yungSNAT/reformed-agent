use std::ffi::OsString;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::auth::{McpAuthProvider, OAuthConfig};
use crate::http_security::{
    authority_has_userinfo, build_pinned_resource_client, build_pinned_resource_client_builder,
    prepare_public_resource_builder, read_bounded_body, validate_configured_http_url,
    BodyReadError, ConfiguredHttpClient, ResourceReadLimits, DEFAULT_RESOURCE_FETCH_CONFIG,
    OAUTH_TOKEN_MAX_BYTES, RESOURCE_CONNECT_TIMEOUT, RESOURCE_MAX_BYTES,
};
use crate::http_security_tests::{
    mk_resource, read_request_head, redirect_reply, url_with_userinfo,
};
use crate::http_security_transport_tests::accept_http_request;
use crate::server::fetch_bounded_resource_response;
use crate::transport::{HttpSseTransport, HttpTransport, McpTransport};
use crate::McpError;

static PROXY_ENV_LOCK: Mutex<()> = Mutex::const_new(());

struct ScopedProxyEnv {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl ScopedProxyEnv {
    fn set(pairs: &[(&'static str, &str)]) -> Self {
        let mut saved = Vec::with_capacity(pairs.len());
        for (key, val) in pairs {
            saved.push((*key, std::env::var_os(key)));
            std::env::set_var(key, val);
        }
        Self { saved }
    }
}

impl Drop for ScopedProxyEnv {
    fn drop(&mut self) {
        for (key, prev) in self.saved.drain(..).rev() {
            match prev {
                Some(val) => std::env::set_var(key, val),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn bare_at_authority(prefix: &str, host_and_path: &str) -> String {
    let mut out = String::from(prefix);
    out.push('@');
    out.push_str(host_and_path);
    out
}

fn set_test_proxy_env(proxy_url: &str) -> (ScopedProxyEnv, ScopedProxyEnv) {
    let outer = ScopedProxyEnv::set(&[("HTTP_PROXY", "http://127.0.0.1:9")]);
    let inner = ScopedProxyEnv::set(&[
        ("HTTP_PROXY", proxy_url),
        ("http_proxy", proxy_url),
        ("HTTPS_PROXY", proxy_url),
        ("https_proxy", proxy_url),
        ("NO_PROXY", ""),
        ("no_proxy", ""),
    ]);
    (outer, inner)
}

async fn assert_https_connect_via_proxy(clients: &ConfiguredHttpClient, proxy: &TcpListener) {
    let https_url = reqwest::Url::parse("https://mcp.invalid/api").unwrap();
    let (https_res, proxy_head) = tokio::join!(
        clients.for_url(&https_url).get(https_url.clone()).send(),
        async {
            let (mut s, head) = read_request_head(proxy).await;
            s.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            head
        }
    );
    assert!(https_res.is_err());
    assert!(proxy_head.starts_with("CONNECT mcp.invalid:443"));
}

#[tokio::test]
async fn configured_http_client_bypasses_proxy_for_loopback_and_localhost_but_proxies_https() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let target_port = target.local_addr().unwrap().port();
    let _env = set_test_proxy_env(&proxy_url);

    let clients = ConfiguredHttpClient::new(Duration::from_secs(5));
    let mut transport = HttpTransport::new(
        &format!("http://localhost:{target_port}/mcp"),
        Some("loopback-secret".into()),
    );
    let oauth = OAuthConfig::new(
        "cid",
        "csec",
        "about:blank",
        format!("http://127.0.0.1:{target_port}/token"),
    );

    let ok_json = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
    let ok_tok = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 22\r\nConnection: close\r\n\r\n{\"access_token\":\"tok\"}";
    let (sent, ()) = tokio::join!(transport.send(json!({"id": 1})), async {
        let (mut s, head) = accept_http_request(&target).await;
        assert!(head.contains("authorization: bearer loopback-secret"));
        s.write_all(ok_json).await.unwrap();
    });
    sent.unwrap();
    let (tok, ()) = tokio::join!(oauth.get_token(), async {
        let (mut s, _) = accept_http_request(&target).await;
        s.write_all(ok_tok).await.unwrap();
    });
    assert_eq!(tok.unwrap(), "tok");
    assert!(
        tokio::time::timeout(Duration::from_millis(80), proxy.accept())
            .await
            .is_err()
    );
    assert_https_connect_via_proxy(&clients, &proxy).await;
}

#[tokio::test]
async fn http_sse_stalled_4xx_body_and_stalled_legacy_sse_respect_single_deadline() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());

    let mut sse_body_stall = HttpSseTransport::new(&url, None);
    sse_body_stall.sse_read_timeout = Duration::from_millis(80);
    let (res1, ()) = tokio::join!(sse_body_stall.send(json!({"id": 1})), async {
        let (mut s, head) = accept_http_request(&server).await;
        assert!(head.starts_with("post /mcp "), "{head}");
        tokio::spawn(async move {
            let _ = s
                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 50\r\n\r\nerr")
                .await;
            tokio::time::sleep(Duration::from_millis(250)).await;
        });
    });
    assert!(matches!(res1, Err(McpError::ConnectionError(m)) if m.contains("timed out")));
    assert!(
        tokio::time::timeout(Duration::from_millis(120), server.accept())
            .await
            .is_err()
    );

    let mut sse_legacy_stall = HttpSseTransport::new(&url, None);
    sse_legacy_stall.sse_read_timeout = Duration::from_millis(90);
    let (res2, ()) = tokio::join!(sse_legacy_stall.send(json!({"id": 2})), async {
        let (mut s1, _) = accept_http_request(&server).await;
        s1.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let (s2, head2) = accept_http_request(&server).await;
        assert!(head2.starts_with("get /mcp/sse "), "{head2}");
        tokio::spawn(async move {
            let _keep = s2;
            tokio::time::sleep(Duration::from_millis(250)).await;
        });
    });
    assert!(matches!(res2, Err(McpError::ConnectionError(m)) if m.contains("timed out")));
    assert!(
        tokio::time::timeout(Duration::from_millis(120), server.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn authority_and_raw_location_reject_bare_at_scheme_relative_and_convert_302() {
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = origin.local_addr().unwrap();
    let origin_base = format!("http://{addr}");
    let sse = HttpSseTransport::new(&format!("{origin_base}/mcp"), None);

    for bad in [
        bare_at_authority("//", &format!("{addr}/msg")),
        bare_at_authority("///", &format!("{addr}/msg")),
        bare_at_authority("http:///", &format!("{addr}/msg")),
        bare_at_authority("http:\\\\", &format!("{addr}/msg")),
        bare_at_authority("http:/", &format!("{addr}/msg")),
        format!("http://{addr}\t/msg"),
    ] {
        assert!(sse.same_origin_endpoint(&bad).is_err(), "{bad}");
    }
    for ok_rel in ["/msg?email=a@b.com", "/cb?next=https://example.com"] {
        let resolved = sse.same_origin_endpoint(ok_rel).unwrap();
        assert!(!authority_has_userinfo(
            ok_rel,
            &reqwest::Url::parse(&resolved).unwrap()
        ));
    }
    assert!(validate_configured_http_url(
        &bare_at_authority("http:///", &format!("{addr}/mcp")),
        "test"
    )
    .is_err());

    let mut transport = HttpTransport::new(&format!("{origin_base}/mcp"), None);
    for loc in [
        url_with_userinfo("http", "", None, &format!("{addr}/moved")),
        bare_at_authority("//", &format!("{addr}/moved")),
        bare_at_authority("http:///", &format!("{addr}/moved")),
    ] {
        let reply = redirect_reply("307 Temporary Redirect", &loc, "");
        let (res, ()) = tokio::join!(transport.send(json!({"id": 1})), async {
            let (mut s, _) = accept_http_request(&origin).await;
            s.write_all(reply.as_bytes()).await.unwrap();
        });
        assert!(matches!(
            res,
            Err(McpError::ConnectionError(ref m)) if m.contains("307")
        ));
    }

    let ok_reply = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
    let r302 = redirect_reply("302 Found", &format!("{origin_base}/done"), "");
    let (res302, ()) = tokio::join!(transport.send(json!({"id": 2})), async {
        let (mut s1, _) = accept_http_request(&origin).await;
        s1.write_all(r302.as_bytes()).await.unwrap();
        let (mut s2, h2) = accept_http_request(&origin).await;
        assert!(h2.starts_with("get /done "), "{h2}");
        s2.write_all(ok_reply).await.unwrap();
    });
    res302.unwrap();
}

#[tokio::test]
async fn expired_deadline_fails_closed_for_auth_bounded_body_and_sse_post_body() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());

    let cfg = OAuthConfig::new("cid", "csec", "about:blank", &url);
    let client = build_pinned_resource_client(None, RESOURCE_CONNECT_TIMEOUT);
    let auth_err = cfg
        .fetch_token_with_limits(&client, Duration::ZERO, OAUTH_TOKEN_MAX_BYTES)
        .await
        .unwrap_err();
    assert!(matches!(auth_err, McpError::Auth(m) if m.contains("timed out")));

    let mut sse = HttpSseTransport::new(&url, None);
    sse.sse_read_timeout = Duration::ZERO;
    let sse_err = sse.send(json!({"id": 1})).await.unwrap_err();
    assert!(matches!(sse_err, McpError::ConnectionError(m) if m.contains("timed out")));

    let (mut resp, ()) = tokio::join!(async { client.get(&url).send().await.unwrap() }, async {
        let (mut s, _) = accept_http_request(&server).await;
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });
    let body_err = read_bounded_body(&mut resp, 64, Instant::now())
        .await
        .unwrap_err();
    assert!(matches!(body_err, BodyReadError::Timeout));
}

#[tokio::test]
async fn legacy_sse_overflow_resets_stream_and_never_replays_oversized_event() {
    let mut sse = HttpSseTransport::new("http://127.0.0.1:9999/mcp", None);
    sse.max_message_bytes = 24;
    sse.legacy_bytes = b"data: 01234567890123456789012345\n\ndata: ok\n\n".to_vec();
    let deadline = Instant::now() + Duration::from_secs(5);
    let err = sse.next_legacy_event(deadline).await.unwrap_err();
    assert!(matches!(err, McpError::Protocol { code: -32600, .. }));
    assert!(sse.legacy_bytes.is_empty());
    assert!(sse.next_legacy_event(deadline).await.unwrap().is_none());

    sse.legacy_bytes = b"data: 012345678901234567890123456789".to_vec();
    let partial_err = sse.next_legacy_event(deadline).await.unwrap_err();
    assert!(matches!(
        partial_err,
        McpError::Protocol { code: -32600, .. }
    ));
    assert!(sse.legacy_bytes.is_empty());
}

struct CountingResolver {
    calls: Arc<AtomicUsize>,
    fallback: SocketAddr,
}

impl reqwest::dns::Resolve for CountingResolver {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let addr = self.fallback;
        Box::pin(async move {
            let addrs: reqwest::dns::Addrs = Box::new(std::iter::once(addr));
            Ok(addrs)
        })
    }
}

async fn fetch_resource_text(client: &reqwest::Client, url: &str) -> String {
    let limits = ResourceReadLimits {
        deadline: Instant::now() + Duration::from_secs(5),
        max_bytes: RESOURCE_MAX_BYTES,
    };
    let parsed = reqwest::Url::parse(url).unwrap();
    let out = fetch_bounded_resource_response(client, parsed, &mk_resource(url), limits)
        .await
        .unwrap();
    out[0]["text"].as_str().unwrap().to_string()
}

async fn serve_plain_text(listener: &TcpListener, expected_host: &str, body: &str) {
    let (mut s, head) = read_request_head(listener).await;
    assert!(head.to_ascii_lowercase().contains(expected_host), "{head}");
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(reply.as_bytes()).await.unwrap();
}

#[tokio::test]
async fn pinned_resource_client_prevents_dns_rebinding_and_preserves_host_header() {
    let (_, _) = prepare_public_resource_builder(
        "https://rebind.example/doc",
        DEFAULT_RESOURCE_FETCH_CONFIG,
        Instant::now() + Duration::from_secs(5),
        |_, _| async { Ok(vec!["93.184.216.34:443".parse().unwrap()]) },
    )
    .await
    .unwrap();

    let server_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_b = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (addr_a, addr_b) = (
        server_a.local_addr().unwrap(),
        server_b.local_addr().unwrap(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let resolver = Arc::new(CountingResolver {
        calls: Arc::clone(&calls),
        fallback: addr_b,
    });
    let client = build_pinned_resource_client_builder(
        Some(("rebind.example", &[addr_a])),
        RESOURCE_CONNECT_TIMEOUT,
    )
    .dns_resolver(resolver)
    .build()
    .unwrap();

    let pinned_url = format!("http://rebind.example:{}/doc", addr_a.port());
    let host_a = format!("host: rebind.example:{}", addr_a.port());
    let (res, ()) = tokio::join!(
        fetch_resource_text(&client, &pinned_url),
        serve_plain_text(&server_a, &host_a, "from-pinned-a")
    );
    assert_eq!(res, "from-pinned-a");
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let unpinned_url = format!("http://unpinned.example:{}/doc", addr_b.port());
    let host_b = format!("host: unpinned.example:{}", addr_b.port());
    let (ctrl, ()) = tokio::join!(
        fetch_resource_text(&client, &unpinned_url),
        serve_plain_text(&server_b, &host_b, "from-other")
    );
    assert_eq!(ctrl, "from-other");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn http_probe_refused_sse_post_eof_overflow_and_error_body_cap() {
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_url = format!("http://{}/mcp", dead.local_addr().unwrap());
    drop(dead);
    let mut t_dead = HttpTransport::new(&dead_url, None);
    assert!(matches!(
        t_dead.start().await,
        Err(McpError::ConnectionError(_))
    ));

    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let serve = async {
        let (mut s1, _) = accept_http_request(&server).await;
        s1.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        let (mut s2, _) = accept_http_request(&server).await;
        s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 32\r\nConnection: close\r\n\r\ndata: 01234567890123456789012345").await.unwrap();
        let (mut s3, _) = accept_http_request(&server).await;
        s3.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 32\r\nConnection: close\r\n\r\n01234567890123456789012345678901").await.unwrap();
        let (mut s4, _) = accept_http_request(&server).await;
        s4.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\nno")
            .await
            .unwrap();
        let (s5, _) = accept_http_request(&server).await;
        drop(s5);
    };
    let run = async {
        let mut sse = HttpSseTransport::new(&url, None);
        sse.max_message_bytes = 16;
        sse.send(json!({"id": 1})).await.unwrap();
        let over = sse.send(json!({"id": 2})).await.unwrap_err();
        assert!(matches!(over, McpError::Protocol { code: -32600, .. }));
        let err500 = sse.send(json!({"id": 3})).await.unwrap_err();
        assert!(matches!(err500, McpError::ConnectionError(ref m) if m.contains("500")));
        let mut sse2 = HttpSseTransport::new(&url, None);
        let err404 = sse2.send(json!({"id": 4})).await.unwrap_err();
        assert!(matches!(err404, McpError::ResourceNotFound(ref m) if m.contains("404")));
    };
    tokio::join!(serve, run);
}
