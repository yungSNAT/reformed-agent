use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::time::Instant;

use super::token_cache::default_token_type;
use super::token_cache::parse_token_response;
use super::*;

fn sample_token_response(token: &str, expires_in: Option<u64>) -> OAuthTokenResponse {
    OAuthTokenResponse {
        access_token: token.to_string(),
        token_type: default_token_type(),
        expires_in,
        refresh_token: None,
        scope: None,
    }
}

async fn read_one_http_request(stream: &mut tokio::net::TcpStream) {
    let mut buf = [0u8; 2048];
    let _ = stream.read(&mut buf).await;
}

#[tokio::test(start_paused = true)]
async fn token_deadline_includes_waiting_for_an_inflight_request() {
    let cfg = OAuthConfig::new("fixture", "fixture", "about:blank", "invalid");
    let _held = cfg.token_cache.lock().await;
    let start = Instant::now();
    let result = tokio::time::timeout(OAUTH_TOTAL_TIMEOUT + Duration::from_secs(1), async {
        tokio::join!(cfg.get_token(), cfg.get_token())
    })
    .await
    .expect("both callers must time out even if the previous fetch holds the lock");
    assert_eq!(start.elapsed(), OAUTH_TOTAL_TIMEOUT);
    for error in [result.0, result.1] {
        assert!(matches!(error, Err(McpError::Auth(m)) if m.contains("timed out")));
    }
}

#[tokio::test]
async fn token_endpoint_queries_stay_out_of_debug_and_transport_errors() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/token?key=fixture-query",
        listener.local_addr().unwrap()
    );
    let cfg = OAuthConfig::new("fixture", "fixture", &url, &url);
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_one_http_request(&mut stream).await;
    });
    let error = cfg.get_token().await.expect_err("closed connection");
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("token request reached the server")
        .unwrap();
    assert!(!error.to_string().contains("fixture-query"));
    assert!(!format!("{cfg:?}").contains("fixture-query"));
}

async fn run_cached_fetch(
    cfg: &OAuthConfig,
    fetches: &Arc<AtomicUsize>,
    now: Instant,
    token: &'static str,
    expires_in: Option<u64>,
) -> String {
    let counter = Arc::clone(fetches);
    cfg.get_token_with(
        move || now,
        Duration::from_secs(60),
        move || async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(sample_token_response(token, expires_in))
        },
    )
    .await
    .expect("cached token fetch succeeds")
}

async fn serve_cached_tokens(listener: TcpListener, hits: Arc<AtomicUsize>) {
    for idx in 1..=2 {
        let (mut stream, _) = listener.accept().await.expect("accept request");
        read_one_http_request(&mut stream).await;
        hits.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(35)).await;
        let body = format!(r#"{{"access_token":"cached-{idx}","expires_in":3600}}"#);
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream
            .write_all(reply.as_bytes())
            .await
            .expect("write token reply");
    }
}

mod rejection;

#[tokio::test]
async fn oauth_config_caches_and_single_flights_concurrent_get_token() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("read local addr");
    let token_url = format!("http://{addr}/token");
    let hits = Arc::new(AtomicUsize::new(0));
    let server = tokio::spawn(serve_cached_tokens(listener, Arc::clone(&hits)));

    let cfg = Arc::new(OAuthConfig::new(
        "cid",
        "super-secret",
        "about:blank",
        token_url,
    ));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let c = Arc::clone(&cfg);
        handles.push(tokio::spawn(async move {
            c.get_token().await.expect("concurrent get_token succeeds")
        }));
    }
    for handle in handles {
        assert_eq!(handle.await.expect("join concurrent task"), "cached-1");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(cfg.get_token().await.expect("cache hit"), "cached-1");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    cfg.invalidate_cached_token().await;
    assert_eq!(cfg.get_token().await.expect("refresh hit"), "cached-2");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    server.await.expect("server task finishes");
}

#[tokio::test]
async fn oauth_cache_enforces_skew_boundary() {
    let cfg = OAuthConfig::new(
        "cid",
        "csec",
        "about:blank",
        "https://auth.example.com/token",
    );
    let t0 = Instant::now();
    let fetches = Arc::new(AtomicUsize::new(0));

    assert_eq!(
        run_cached_fetch(&cfg, &fetches, t0, "tok-1", Some(120)).await,
        "tok-1"
    );
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
    let t59 = t0 + Duration::from_secs(59);
    assert_eq!(
        run_cached_fetch(&cfg, &fetches, t59, "unused", Some(120)).await,
        "tok-1"
    );
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
    let t60 = t0 + Duration::from_secs(60);
    assert_eq!(
        run_cached_fetch(&cfg, &fetches, t60, "tok-2", Some(60)).await,
        "tok-2"
    );
    assert_eq!(fetches.load(Ordering::SeqCst), 2);
    assert_eq!(
        run_cached_fetch(&cfg, &fetches, t60, "tok-3", Some(0)).await,
        "tok-3"
    );
    assert_eq!(fetches.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn oauth_cache_handles_default_and_clamped_ttls() {
    let cfg = OAuthConfig::new(
        "cid",
        "csec",
        "about:blank",
        "https://auth.example.com/token",
    );
    let t1 = Instant::now();
    let fetches = Arc::new(AtomicUsize::new(0));

    assert_eq!(
        run_cached_fetch(&cfg, &fetches, t1, "tok-default", None).await,
        "tok-default"
    );
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
    let t239 = t1 + Duration::from_secs(239);
    assert_eq!(
        run_cached_fetch(&cfg, &fetches, t239, "unused", None).await,
        "tok-default"
    );
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
    let t240 = t1 + Duration::from_secs(240);
    assert_eq!(
        run_cached_fetch(&cfg, &fetches, t240, "tok-huge", Some(u64::MAX)).await,
        "tok-huge"
    );
    assert_eq!(fetches.load(Ordering::SeqCst), 2);
    let refresh = t240 + Duration::from_secs(2_592_000 - 60);
    assert_eq!(
        run_cached_fetch(
            &cfg,
            &fetches,
            refresh - Duration::from_secs(1),
            "unused",
            None
        )
        .await,
        "tok-huge"
    );
    assert_eq!(
        run_cached_fetch(&cfg, &fetches, refresh, "renewed", None).await,
        "renewed"
    );
    assert_eq!(fetches.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn an_expired_token_request_stops_before_transport() {
    let url = reqwest::Url::parse("about:blank").unwrap();
    let error = send_token_request(&reqwest::Client::new(), url, &[], Instant::now())
        .await
        .expect_err("the expired deadline takes precedence over the invalid transport");
    assert!(matches!(error, McpError::Auth(m) if m == "Token request timed out"));
}

#[tokio::test]
async fn oauth_cache_redacts_debug_and_compares_config_fields() {
    let base = OAuthConfig::new(
        "cid",
        "very-secret-pw",
        "https://a.example/auth",
        "https://a.example/tok",
    )
    .with_scope("read")
    .with_audience("aud-1");
    let now = Instant::now();
    let tok = base
        .get_token_with(
            move || now,
            Duration::from_secs(60),
            || async { Ok(sample_token_response("base-tok", Some(3600))) },
        )
        .await
        .expect("fetch base token");
    assert_eq!(tok, "base-tok");

    let debug_str = format!("{base:?}");
    assert!(!debug_str.contains("very-secret-pw"), "{debug_str}");
    assert!(debug_str.contains(REDACTED_SECRET), "{debug_str}");

    let fresh_same = OAuthConfig::new(
        "cid",
        "very-secret-pw",
        "https://a.example/auth",
        "https://a.example/tok",
    )
    .with_scope("read")
    .with_audience("aud-1");
    assert_eq!(base, fresh_same);
    for changed in [
        OAuthConfig {
            client_id: "other".into(),
            ..base.clone()
        },
        OAuthConfig {
            client_secret: "other".into(),
            ..base.clone()
        },
        OAuthConfig {
            auth_url: "https://b.example/auth".into(),
            ..base.clone()
        },
        OAuthConfig {
            token_url: "https://b.example/tok".into(),
            ..base.clone()
        },
        OAuthConfig {
            scopes: vec![],
            ..base.clone()
        },
        OAuthConfig {
            audience: None,
            ..base.clone()
        },
    ] {
        assert_ne!(base, changed);
    }
}

#[tokio::test]
async fn oauth_cache_invalidates_when_any_config_field_changes() {
    let base = OAuthConfig::new(
        "cid",
        "pw",
        "https://a.example/auth",
        "https://a.example/tok",
    )
    .with_scope("read")
    .with_audience("aud-1");
    let now = Instant::now();
    let skew = Duration::from_secs(60);
    let _ = base
        .get_token_with(
            move || now,
            skew,
            || async { Ok(sample_token_response("base-tok", Some(3600))) },
        )
        .await
        .expect("populate cache");

    let mutations: [fn(&mut OAuthConfig); 5] = [
        |c| c.client_id = "other-cid".into(),
        |c| c.client_secret = "other-sec".into(),
        |c| c.token_url = "https://b.example/tok".into(),
        |c| c.scopes.push("write".into()),
        |c| c.audience = Some("aud-2".into()),
    ];
    for mutate in mutations {
        let mut cloned = base.clone();
        mutate(&mut cloned);
        let refreshed = cloned
            .get_token_with(
                move || now,
                skew,
                || async { Ok(sample_token_response("fresh-tok", Some(3600))) },
            )
            .await
            .expect("refresh after config mutation");
        assert_eq!(refreshed, "fresh-tok");
    }
}

#[tokio::test]
async fn oauth_token_validation_rejects_control_chars_whitespace_and_oversized_tokens() {
    for raw in [
        r#"{"access_token":"tok\r\nX-Injected: 1"}"#,
        r#"{"access_token":"tok with space"}"#,
    ] {
        assert!(matches!(
            parse_token_response(raw.as_bytes()),
            Err(McpError::Auth(m)) if m.contains("invalid access_token")
        ));
    }

    let cfg = OAuthConfig::new(
        "cid",
        "csec",
        "about:blank",
        "https://auth.example.com/token",
    );
    let now = Instant::now();
    let skew = Duration::from_secs(60);
    let max_ok = "a".repeat(MAX_OAUTH_TOKEN_LEN);
    let over = "a".repeat(MAX_OAUTH_TOKEN_LEN + 1);
    for bad in ["", "tok\r\ninject", "tok space", over.as_str()] {
        let bad_owned = bad.to_string();
        let err = cfg
            .get_token_with(
                move || now,
                skew,
                move || async move { Ok(sample_token_response(&bad_owned, Some(3600))) },
            )
            .await
            .expect_err("cache rejects invalid token");
        assert!(matches!(err, McpError::Auth(_)));
    }
    let accepted = cfg
        .get_token_with(
            move || now,
            skew,
            move || async move { Ok(sample_token_response(&max_ok, Some(3600))) },
        )
        .await
        .expect("max-length token accepted");
    assert_eq!(accepted.len(), MAX_OAUTH_TOKEN_LEN);
}

#[tokio::test]
async fn oauth_non_2xx_error_body_reads_enforce_size_and_timeout_limits() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("read local addr");
    let token_url = format!("http://{addr}/token");
    let cfg = OAuthConfig::new("cid", "csec", "about:blank", token_url);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .expect("build test client");

    let server = tokio::spawn(async move {
        let (mut s1, _) = listener.accept().await.expect("accept first");
        read_one_http_request(&mut s1).await;
        let body = "secret-error-payload-exceeding-limit";
        let r1 = format!(
            "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        s1.write_all(r1.as_bytes()).await.expect("write 403 reply");

        let (mut s2, _) = listener.accept().await.expect("accept second");
        read_one_http_request(&mut s2).await;
        s2.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 100\r\n\r\npart")
            .await
            .expect("write stalled 502 reply");
        tokio::time::sleep(Duration::from_millis(250)).await;
    });

    let err_over = cfg
        .fetch_token_with_limits(&client, Duration::from_secs(5), 10)
        .await
        .expect_err("oversized 403 fails");
    assert!(
        matches!(&err_over, McpError::Auth(m) if m.contains("exceeded 10 byte limit") && !m.contains("secret-error")),
        "{err_over}"
    );

    let err_stall = cfg
        .fetch_token_with_limits(&client, Duration::from_millis(80), 1024)
        .await
        .expect_err("stalled 502 times out");
    assert!(matches!(&err_stall, McpError::Auth(m) if m.contains("timed out")));
    server.await.expect("server task finishes");
}
