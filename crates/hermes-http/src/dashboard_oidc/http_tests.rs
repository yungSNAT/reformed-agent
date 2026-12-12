use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::http_client::{client_build_error, compute_deadline, OidcHttpPolicy};
use super::validate::validate_endpoint_url;
use super::*;

struct StalledResolver {
    calls: Arc<AtomicUsize>,
}

impl reqwest::dns::Resolve for StalledResolver {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            std::future::pending::<()>().await;
            unreachable!()
        })
    }
}

pub(super) async fn spawn_raw_http_once(
    response: Vec<u8>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let _ = sock.write_all(&response).await;
            let _ = sock.shutdown().await;
        }
    });
    (format!("http://{addr}"), handle)
}

pub(super) async fn spawn_counting_trap() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>)
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_ref = Arc::clone(&hits);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            hits_ref.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .await;
        }
    });
    (format!("http://{addr}"), hits, handle)
}

pub(super) fn make_oidc_config(
    issuer: String,
    allowed_origins: HashSet<String>,
) -> DashboardOidcConfig {
    DashboardOidcConfig {
        issuer,
        client_id: "dash-client".to_string(),
        client_secret: Some("oidc-client-secret-canary".to_string()),
        redirect_uri: "http://127.0.0.1:8787/auth/oidc/callback".to_string(),
        scopes: vec!["openid".to_string(), "email".to_string()],
        allowed_emails: HashSet::new(),
        allowed_domains: HashSet::new(),
        allowed_endpoint_origins: allowed_origins,
        session_ttl_seconds: 300,
        authorization_endpoint: None,
        token_endpoint: None,
        jwks_uri: None,
        cookie_secure: false,
        session_secret: b"0123456789abcdef-test-secret".to_vec(),
    }
}

#[tokio::test]
async fn discovery_token_and_jwks_reject_307_308_302_redirects_with_zero_target_hits() {
    let (trap_url, trap_hits, trap_srv) = spawn_counting_trap().await;
    let r307 = format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: {trap_url}/evil\r\nContent-Length: 0\r\n\r\n"
    );
    let (disc_url, disc_srv) = spawn_raw_http_once(r307.into_bytes()).await;
    assert_eq!(
        discover_oidc_metadata(&disc_url).await.unwrap_err(),
        "OIDC discovery redirect rejected (HTTP 307)"
    );
    let _ = disc_srv.await;

    let r308 = format!(
        "HTTP/1.1 308 Permanent Redirect\r\nLocation: {trap_url}/steal\r\nContent-Length: 0\r\n\r\n"
    );
    let (tok_url, tok_srv) = spawn_raw_http_once(r308.into_bytes()).await;
    let cfg = make_oidc_config(tok_url.clone(), HashSet::new());
    let policy = OidcHttpPolicy::default();
    let deadline = compute_deadline(policy.total_timeout).unwrap();
    let tok_ep = validate_endpoint_url(&format!("{tok_url}/token"), "token_endpoint").unwrap();
    assert_eq!(
        exchange_code(&cfg, &tok_ep, "code-1", "verifier-1", &policy, deadline)
            .await
            .unwrap_err(),
        "OIDC token exchange redirect rejected (HTTP 308)"
    );
    let _ = tok_srv.await;

    let r302 =
        format!("HTTP/1.1 302 Found\r\nLocation: {trap_url}/jwks\r\nContent-Length: 0\r\n\r\n");
    let (jwks_url, jwks_srv) = spawn_raw_http_once(r302.into_bytes()).await;
    let jwks_ep = validate_endpoint_url(&format!("{jwks_url}/jwks"), "jwks_uri").unwrap();
    assert_eq!(
        verify_id_token("unused", &cfg, &jwks_ep, None, &policy, deadline)
            .await
            .unwrap_err(),
        "OIDC JWKS redirect rejected (HTTP 302)"
    );
    let _ = jwks_srv.await;
    assert_eq!(trap_hits.load(Ordering::SeqCst), 0);
    trap_srv.abort();
    let _ = trap_srv.await;
}

#[tokio::test]
async fn non_2xx_response_reports_numeric_status_without_body_leak() {
    let r500 =
        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 18\r\n\r\nbody-secret-canary";
    let (err_url, err_srv) = spawn_raw_http_once(r500.to_vec()).await;
    let err = discover_oidc_metadata(&err_url).await.unwrap_err();
    assert_eq!(err, "OIDC discovery rejected (HTTP 500)");
    assert!(!err.contains("body-secret-canary"));
    let _ = err_srv.await;
}

async fn write_cap_case(mut sock: tokio::net::TcpStream, mode: &str, exact_body: &[u8]) {
    let mut req = [0u8; 4096];
    let _ = sock.read(&mut req).await;
    match mode {
        "exact" => {
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                exact_body.len()
            );
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(exact_body).await;
        }
        "cl_over" => {
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                exact_body.len() + 1
            );
            let _ = sock.write_all(hdr.as_bytes()).await;
        }
        "chunk_over" => {
            let extra = vec![b'x'; exact_body.len() + 1];
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
                extra.len()
            );
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(&extra).await;
            let _ = sock.write_all(b"\r\n0\r\n\r\n").await;
        }
        _ => {
            let bad = b"{bad-json-canary";
            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", bad.len());
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(bad).await;
        }
    }
    let _ = sock.shutdown().await;
}

#[tokio::test]
async fn body_caps_exact_content_length_chunked_and_invalid_json_are_enforced() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let issuer = format!("http://{addr}/");
    let valid_json = serde_json::to_vec(&json!({
        "issuer": issuer,
        "authorization_endpoint": format!("http://{addr}/auth"),
        "token_endpoint": format!("http://{addr}/token"),
        "jwks_uri": format!("http://{addr}/jwks"),
    }))
    .unwrap();
    let exact_len = valid_json.len();
    let srv = tokio::spawn(async move {
        for mode in ["exact", "cl_over", "chunk_over", "bad_json"] {
            let (sock, _) = listener.accept().await.unwrap();
            write_cap_case(sock, mode, &valid_json).await;
        }
    });

    let policy = OidcHttpPolicy {
        max_discovery_bytes: exact_len,
        ..OidcHttpPolicy::default()
    };
    let deadline = compute_deadline(policy.total_timeout).unwrap();
    let (meta, _) = discover_oidc_metadata_with_policy(&issuer, &HashSet::new(), &policy, deadline)
        .await
        .unwrap();
    assert_eq!(meta.issuer, issuer);

    for expected in [
        "OIDC discovery response exceeded size limit",
        "OIDC discovery response exceeded size limit",
        "OIDC discovery response invalid",
    ] {
        let err = discover_oidc_metadata_with_policy(&issuer, &HashSet::new(), &policy, deadline)
            .await
            .unwrap_err();
        assert_eq!(err, expected);
        assert!(!err.contains("bad-json-canary"));
    }
    let _ = srv.await;
}

#[tokio::test]
async fn deadline_overflow_and_dns_stall_fail_closed() {
    let build_err = reqwest::Client::builder()
        .user_agent("\r\n")
        .build()
        .unwrap_err();
    assert_eq!(
        client_build_error(build_err),
        "OIDC HTTP client initialization failed"
    );
    assert_eq!(
        compute_deadline(Duration::MAX).unwrap_err(),
        "OIDC request deadline overflow"
    );
    let cfg = make_oidc_config("https://issuer.example".to_string(), HashSet::new());
    let overflow = OidcHttpPolicy {
        total_timeout: Duration::MAX,
        ..OidcHttpPolicy::default()
    };
    let login_resp =
        oidc_login_with_policy(&cfg, &OidcLoginParams { return_to: None }, &overflow).await;
    assert_eq!(login_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let dummy_login = LoginCookie {
        state: "s".into(),
        nonce: "n".into(),
        code_verifier: "v".into(),
        return_to: "/".into(),
        exp: i64::MAX,
    };
    let cb_resp = complete_oidc_callback(&cfg, &dummy_login, "c", &overflow).await;
    assert_eq!(cb_resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    let calls = Arc::new(AtomicUsize::new(0));
    let dns_policy = OidcHttpPolicy {
        total_timeout: Duration::from_secs(3),
        connect_timeout: Duration::from_millis(80),
        dns_resolver: Some(Arc::new(StalledResolver {
            calls: Arc::clone(&calls),
        })),
        force_no_proxy: true,
        ..OidcHttpPolicy::default()
    };
    let d = compute_deadline(dns_policy.total_timeout).unwrap();
    assert_eq!(
        discover_oidc_metadata_with_policy(
            "https://stalled-oidc.invalid",
            &HashSet::new(),
            &dns_policy,
            d
        )
        .await
        .unwrap_err(),
        "OIDC discovery timed out"
    );
    assert!(calls.load(Ordering::SeqCst) >= 1);
}

async fn write_timing_case(mut sock: tokio::net::TcpStream, mode: &str, body: &[u8]) {
    let mut req = [0u8; 4096];
    let _ = sock.read(&mut req).await;
    match mode {
        "header_stall" => {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        "stall" => {
            let hdr = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{\r\n";
            let _ = sock.write_all(hdr.as_bytes()).await;
            tokio::time::sleep(Duration::from_millis(250)).await;
            let _ = sock.write_all(b"1\r\n}\r\n0\r\n\r\n").await;
        }
        "truncate" => {
            let hdr = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\nabc";
            let _ = sock.write_all(hdr.as_bytes()).await;
        }
        _ => {
            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(body).await;
        }
    }
    let _ = sock.shutdown().await;
}

#[tokio::test]
async fn chunked_stall_truncated_stream_and_post_eof_recheck_are_enforced() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let issuer = format!("http://{addr}");
    let body = serde_json::to_vec(&json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/a"),
        "token_endpoint": format!("{issuer}/t"),
        "jwks_uri": format!("{issuer}/j"),
    }))
    .unwrap();
    let srv = tokio::spawn(async move {
        for mode in ["header_stall", "stall", "truncate", "fast_eof"] {
            let (sock, _) = listener.accept().await.unwrap();
            write_timing_case(sock, mode, &body).await;
        }
    });

    let short = OidcHttpPolicy {
        total_timeout: Duration::from_millis(80),
        ..OidcHttpPolicy::default()
    };
    for _ in 0..2 {
        let d = compute_deadline(short.total_timeout).unwrap();
        assert_eq!(
            discover_oidc_metadata_with_policy(&issuer, &HashSet::new(), &short, d)
                .await
                .unwrap_err(),
            "OIDC discovery timed out"
        );
    }
    let d2 = compute_deadline(Duration::from_secs(5)).unwrap();
    assert_eq!(
        discover_oidc_metadata_with_policy(
            &issuer,
            &HashSet::new(),
            &OidcHttpPolicy::default(),
            d2
        )
        .await
        .unwrap_err(),
        "OIDC discovery request failed"
    );
    let post_eof = OidcHttpPolicy {
        total_timeout: Duration::from_millis(120),
        post_eof_pause: Some(Duration::from_millis(160)),
        ..OidcHttpPolicy::default()
    };
    let d3 = compute_deadline(post_eof.total_timeout).unwrap();
    assert_eq!(
        discover_oidc_metadata_with_policy(&issuer, &HashSet::new(), &post_eof, d3)
            .await
            .unwrap_err(),
        "OIDC discovery timed out"
    );
    let _ = srv.await;
}
