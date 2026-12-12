use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use http_body_util::BodyExt;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;

use super::http_client::{client_build_error, compute_deadline, OidcHttpPolicy};
use super::validate::validate_endpoint_url;
use super::*;

struct StalledResolver {
    calls: Arc<AtomicUsize>,
}

impl reqwest::dns::Resolve for StalledResolver {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(std::future::pending())
    }
}

fn expected_request_len(req: &[u8]) -> Option<usize> {
    let header_end = req.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let content_len = String::from_utf8_lossy(&req[..header_end])
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    Some(header_end + content_len)
}

async fn drain_http_request(sock: &mut tokio::net::TcpStream) {
    let mut req = Vec::new();
    let mut buf = [0u8; 64];
    loop {
        let n = sock.read(&mut buf).await.unwrap();
        req.extend_from_slice(&buf[..n]);
        if n == 0 || expected_request_len(&req).is_some_and(|need| req.len() >= need) {
            break;
        }
    }
}

pub(super) async fn spawn_raw_http_once(
    response: Vec<u8>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        drain_http_request(&mut sock).await;
        let _ = sock.write_all(&response).await;
        let _ = sock.shutdown().await;
    });
    (format!("http://{addr}"), handle)
}

async fn spawn_stalled_http_once(
    prefix: Vec<u8>,
    release: Arc<Notify>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        drain_http_request(&mut sock).await;
        if !prefix.is_empty() {
            let _ = sock.write_all(&prefix).await;
            let _ = sock.flush().await;
        }
        release.notified().await;
        let _ = sock.shutdown().await;
    });
    (format!("http://{addr}"), handle)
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
    let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_url = format!("http://{}", trap.local_addr().unwrap());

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
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err()
    );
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

#[tokio::test]
async fn body_cap_accepts_exact_content_length_discovery() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}/", listener.local_addr().unwrap());
    let valid_json = serde_json::to_vec(&json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}auth"),
        "token_endpoint": format!("{issuer}token"),
        "jwks_uri": format!("{issuer}jwks"),
    }))
    .unwrap();
    let exact_len = valid_json.len();
    let resp = [
        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {exact_len}\r\n\r\n")
            .into_bytes(),
        valid_json,
    ]
    .concat();
    let srv = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        drain_http_request(&mut sock).await;
        let _ = sock.write_all(&resp).await;
        let _ = sock.shutdown().await;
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
    let _ = srv.await;
}

#[tokio::test]
async fn body_caps_reject_oversized_content_length_chunked_and_invalid_json() {
    let cap = 32;
    let mut chunk_over = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
        cap + 1
    )
    .into_bytes();
    chunk_over.extend(vec![b'x'; cap + 1]);
    chunk_over.extend_from_slice(b"\r\n0\r\n\r\n");
    let policy = OidcHttpPolicy {
        max_discovery_bytes: cap,
        ..OidcHttpPolicy::default()
    };
    let deadline = compute_deadline(policy.total_timeout).unwrap();
    for (resp, expected) in [
        (
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", cap + 1).into_bytes(),
            "OIDC discovery response exceeded size limit",
        ),
        (chunk_over, "OIDC discovery response exceeded size limit"),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\n{bad-json-canary".to_vec(),
            "OIDC discovery response invalid",
        ),
    ] {
        let (url, srv) = spawn_raw_http_once(resp).await;
        let err = discover_oidc_metadata_with_policy(&url, &HashSet::new(), &policy, deadline)
            .await
            .unwrap_err();
        assert_eq!(err, expected);
        assert!(!err.contains("bad-json-canary"));
        let _ = srv.await;
    }
}

#[tokio::test]
async fn client_build_error_and_deadline_overflow_fail_closed() {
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
}

#[tokio::test]
async fn dns_stall_trips_connect_timeout_before_total_deadline() {
    let calls = Arc::new(AtomicUsize::new(0));
    let dns_policy = OidcHttpPolicy {
        total_timeout: Duration::from_secs(4),
        connect_timeout: Duration::from_millis(80),
        dns_resolver: Some(Arc::new(StalledResolver {
            calls: Arc::clone(&calls),
        })),
        force_no_proxy: true,
        ..OidcHttpPolicy::default()
    };
    let d = compute_deadline(dns_policy.total_timeout).unwrap();
    let started = Instant::now();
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
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(calls.load(Ordering::SeqCst) >= 1);
}

fn slow_discovery_json(iss: &str) -> serde_json::Value {
    json!({
        "issuer": iss,
        "authorization_endpoint": format!("{iss}/auth"),
        "token_endpoint": format!("{iss}/token"),
        "jwks_uri": format!("{iss}/jwks"),
    })
}

async fn slow_jwks_reply(
    hits: Arc<AtomicUsize>,
    rel: Arc<Notify>,
    done: Arc<Notify>,
) -> axum::Json<serde_json::Value> {
    hits.fetch_add(1, Ordering::SeqCst);
    rel.notified().await;
    let resp = axum::Json(json!({"keys": []}));
    done.notify_one();
    resp
}

async fn spawn_slow_callback_idp(
    delays: [Duration; 2],
    jwks_rel: Arc<Notify>,
    jwks_done: Arc<Notify>,
) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let (iss_ref, jwks_hits) = (issuer.clone(), Arc::new(AtomicUsize::new(0)));
    let hits_ref = Arc::clone(&jwks_hits);
    let router = axum::Router::new()
        .route(
            "/.well-known/openid-configuration",
            axum::routing::get(move || {
                let iss = iss_ref.clone();
                async move {
                    tokio::time::sleep(delays[0]).await;
                    axum::Json(slow_discovery_json(&iss))
                }
            }),
        )
        .route(
            "/token",
            axum::routing::post(move || async move {
                tokio::time::sleep(delays[1]).await;
                axum::Json(json!({"id_token": "delayed-token"}))
            }),
        )
        .route(
            "/jwks",
            axum::routing::get(move || {
                slow_jwks_reply(
                    Arc::clone(&hits_ref),
                    Arc::clone(&jwks_rel),
                    Arc::clone(&jwks_done),
                )
            }),
        );
    let srv = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (issuer, jwks_hits, srv)
}

fn callback_test_login() -> LoginCookie {
    LoginCookie {
        state: "s".into(),
        nonce: "n".into(),
        code_verifier: "v".into(),
        return_to: "/".into(),
        exp: i64::MAX,
    }
}

#[tokio::test]
async fn cumulative_callback_delays_expire_at_token_exchange() {
    let policy = OidcHttpPolicy {
        total_timeout: Duration::from_millis(600),
        ..OidcHttpPolicy::default()
    };
    let (iss, _, srv) = spawn_slow_callback_idp(
        [Duration::from_millis(320), Duration::from_millis(500)],
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
    )
    .await;
    let resp = complete_oidc_callback(
        &make_oidc_config(iss, HashSet::new()),
        &callback_test_login(),
        "c",
        &policy,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&body).contains("OIDC token exchange timed out"));
    srv.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
}

#[tokio::test]
async fn cumulative_callback_delays_expire_at_jwks_retrieval() {
    let policy = OidcHttpPolicy {
        total_timeout: Duration::from_millis(600),
        ..OidcHttpPolicy::default()
    };
    let (jwks_rel, jwks_done) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (iss, jwks_hits, srv) = spawn_slow_callback_idp(
        [Duration::from_millis(180), Duration::from_millis(180)],
        Arc::clone(&jwks_rel),
        Arc::clone(&jwks_done),
    )
    .await;
    let resp = complete_oidc_callback(
        &make_oidc_config(iss, HashSet::new()),
        &callback_test_login(),
        "c",
        &policy,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&body).contains("OIDC JWKS timed out"));
    assert_eq!(jwks_hits.load(Ordering::SeqCst), 1);
    jwks_rel.notify_one();
    tokio::time::timeout(Duration::from_secs(2), jwks_done.notified())
        .await
        .unwrap();
    tokio::task::yield_now().await;
    srv.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
}

#[tokio::test]
async fn header_and_chunk_stalls_respect_deadlines_and_confirm_first_chunk() {
    let short = OidcHttpPolicy {
        total_timeout: Duration::from_millis(200),
        ..OidcHttpPolicy::default()
    };
    let h_rel = Arc::new(Notify::new());
    let (h_url, h_srv) = spawn_stalled_http_once(Vec::new(), Arc::clone(&h_rel)).await;
    let d1 = compute_deadline(short.total_timeout).unwrap();
    assert_eq!(
        discover_oidc_metadata_with_policy(&h_url, &HashSet::new(), &short, d1)
            .await
            .unwrap_err(),
        "OIDC discovery timed out"
    );
    h_rel.notify_one();
    tokio::time::timeout(Duration::from_secs(2), h_srv)
        .await
        .unwrap()
        .unwrap();

    let seen = Arc::new(AtomicBool::new(false));
    let chunk_policy = OidcHttpPolicy {
        total_timeout: Duration::from_millis(250),
        first_chunk_seen: Some(Arc::clone(&seen)),
        ..OidcHttpPolicy::default()
    };
    let c_rel = Arc::new(Notify::new());
    let prefix = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{\r\n".to_vec();
    let (c_url, c_srv) = spawn_stalled_http_once(prefix, Arc::clone(&c_rel)).await;
    let d2 = compute_deadline(chunk_policy.total_timeout).unwrap();
    assert_eq!(
        discover_oidc_metadata_with_policy(&c_url, &HashSet::new(), &chunk_policy, d2)
            .await
            .unwrap_err(),
        "OIDC discovery timed out"
    );
    assert!(seen.load(Ordering::SeqCst));
    c_rel.notify_one();
    tokio::time::timeout(Duration::from_secs(2), c_srv)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn truncated_stream_and_post_eof_recheck_fail_closed() {
    let trunc = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\nabc".to_vec();
    let (t_url, t_srv) = spawn_raw_http_once(trunc).await;
    let d1 = compute_deadline(Duration::from_secs(5)).unwrap();
    assert_eq!(
        discover_oidc_metadata_with_policy(&t_url, &HashSet::new(), &OidcHttpPolicy::default(), d1)
            .await
            .unwrap_err(),
        "OIDC discovery request failed"
    );
    tokio::time::timeout(Duration::from_secs(2), t_srv)
        .await
        .unwrap()
        .unwrap();

    let ok_resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".to_vec();
    let (e_url, e_srv) = spawn_raw_http_once(ok_resp).await;
    let eof = Arc::new(AtomicBool::new(false));
    let post_eof = OidcHttpPolicy {
        total_timeout: Duration::from_millis(250),
        post_eof_pause: Some(Duration::from_millis(450)),
        eof_reached: Some(Arc::clone(&eof)),
        ..OidcHttpPolicy::default()
    };
    let d2 = compute_deadline(post_eof.total_timeout).unwrap();
    assert_eq!(
        discover_oidc_metadata_with_policy(&e_url, &HashSet::new(), &post_eof, d2)
            .await
            .unwrap_err(),
        "OIDC discovery timed out"
    );
    assert!(eof.load(Ordering::SeqCst));
    tokio::time::timeout(Duration::from_secs(2), e_srv)
        .await
        .unwrap()
        .unwrap();
}
