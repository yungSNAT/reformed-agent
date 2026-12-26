// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::retry::{
    compute_retry_delay, exponential_backoff, is_retryable_graph_status,
    is_retryable_transport_error, is_token_fresh, parse_retry_after_header, sleep_if_nonzero,
};
use super::*;
use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub(super) fn oauth_provider(authority_url: String) -> MicrosoftGraphTokenProvider {
    MicrosoftGraphTokenProvider {
        client: Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap(),
        config: MicrosoftGraphAuthConfig {
            direct_access_token: None,
            tenant_id: Some("tenant-1".into()),
            client_id: Some("client-1".into()),
            client_secret: Some("secret-1".into()),
            scope: "https://graph.microsoft.com/.default".into(),
            authority_url,
        },
        cache: Arc::default(),
    }
}

pub(super) fn direct_provider(token: &str) -> MicrosoftGraphTokenProvider {
    MicrosoftGraphTokenProvider {
        client: Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap(),
        config: MicrosoftGraphAuthConfig {
            direct_access_token: Some(token.into()),
            tenant_id: None,
            client_id: None,
            client_secret: None,
            scope: String::new(),
            authority_url: String::new(),
        },
        cache: Arc::default(),
    }
}

pub(super) fn fast_client(
    provider: MicrosoftGraphTokenProvider,
    base_url: String,
) -> MicrosoftGraphClient {
    MicrosoftGraphClient::new(provider, base_url)
        .with_retry_policy(DEFAULT_GRAPH_MAX_RETRIES, Duration::ZERO)
}

pub(super) async fn spawn_raw_http_server(
    responses: Vec<Option<Vec<u8>>>,
) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let handle = tokio::spawn(async move {
        for response in responses {
            let Ok(Ok((mut socket, _))) =
                tokio::time::timeout(Duration::from_secs(2), listener.accept()).await
            else {
                break;
            };
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0_u8; 2048];
            let _ = socket.read(&mut buf).await;
            if let Some(raw) = response {
                let _ = socket.write_all(&raw).await;
                let _ = socket.shutdown().await;
            }
        }
    });
    (format!("http://{addr}"), hits, handle)
}

#[test]
fn retry_helpers_cover_status_backoff_and_token_freshness() {
    assert_eq!(DEFAULT_TOKEN_SKEW_SECONDS, 120);
    assert_eq!(DEFAULT_GRAPH_MAX_RETRIES, 3);
    for status in [
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::BAD_GATEWAY,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::GATEWAY_TIMEOUT,
    ] {
        assert!(is_retryable_graph_status(status), "{status}");
    }
    for status in [
        StatusCode::OK,
        StatusCode::BAD_REQUEST,
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
    ] {
        assert!(!is_retryable_graph_status(status), "{status}");
    }
    let base = Duration::from_millis(500);
    for (attempt, expected) in [
        (0, Duration::from_millis(500)),
        (1, Duration::from_secs(1)),
        (2, Duration::from_secs(2)),
        (3, Duration::from_secs(4)),
        (4, Duration::from_secs(8)),
        (40, Duration::from_secs(8)),
    ] {
        assert_eq!(exponential_backoff(base, attempt), expected, "{attempt}");
    }
    assert_eq!(exponential_backoff(Duration::ZERO, 40), Duration::ZERO);

    let now: Timestamp = "2026-12-21T12:00:00Z".parse().unwrap();
    let skew = SignedDuration::from_secs(DEFAULT_TOKEN_SKEW_SECONDS);
    assert!(!is_token_fresh(now + skew, now));
    assert!(is_token_fresh(
        now + skew + SignedDuration::from_nanos(1),
        now
    ));
    assert!(!is_token_fresh(now - skew, now));
}

#[test]
fn retry_after_header_parses_seconds_dates_and_caps_delays() {
    let now: Timestamp = "2026-12-21T12:00:00Z".parse().unwrap();
    let header_with = |val: &str| {
        let mut map = HeaderMap::new();
        map.insert(RETRY_AFTER, HeaderValue::from_str(val).unwrap());
        map
    };
    assert_eq!(parse_retry_after_header(&HeaderMap::new(), now), None);
    for (raw, expected) in [
        ("   ", None),
        ("0", Some(Duration::ZERO)),
        ("1.5", Some(Duration::from_millis(1_500))),
        ("180", Some(Duration::from_secs(60))),
        ("-1", None),
        ("NaN", None),
        ("inf", None),
        ("-inf", None),
        ("not-a-date", None),
        (
            "Mon, 21 Dec 2026 12:00:05 GMT",
            Some(Duration::from_secs(5)),
        ),
        (
            "Mon, 21 Dec 2026 12:05:00 GMT",
            Some(Duration::from_secs(60)),
        ),
        ("Mon, 21 Dec 2026 11:59:50 GMT", Some(Duration::ZERO)),
    ] {
        assert_eq!(
            parse_retry_after_header(&header_with(raw), now),
            expected,
            "{raw}"
        );
    }
}

#[test]
fn compute_retry_delay_prefers_retry_after_over_backoff() {
    let now: Timestamp = "2026-12-21T12:00:00Z".parse().unwrap();
    let mut with_retry_after = HeaderMap::new();
    with_retry_after.insert(RETRY_AFTER, HeaderValue::from_static("3"));
    let base = Duration::from_millis(500);
    assert_eq!(
        compute_retry_delay(Some(&with_retry_after), 0, base, now),
        Duration::from_secs(3)
    );
    assert_eq!(
        compute_retry_delay(None, 2, base, now),
        Duration::from_secs(2)
    );
}

#[tokio::test(start_paused = true)]
async fn sleep_if_nonzero_advances_clock_only_for_positive_delays() {
    let start = tokio::time::Instant::now();
    sleep_if_nonzero(Duration::ZERO).await;
    assert_eq!(start.elapsed(), Duration::ZERO);
    sleep_if_nonzero(Duration::from_millis(50)).await;
    assert_eq!(start.elapsed(), Duration::from_millis(50));
}

#[tokio::test]
async fn transport_error_classifier_skips_builder_errors_and_retries_io_errors() {
    let builder_err = Client::new().get("file:///graph").send().await.unwrap_err();
    assert!(!is_retryable_transport_error(&builder_err));

    let client = MicrosoftGraphClient::new(direct_provider("tok"), "file:///graph")
        .with_retry_policy(1, Duration::from_secs(60));
    let res = tokio::time::timeout(Duration::from_secs(2), client.get_json("/m", &[]))
        .await
        .expect("builder error should not retry with backoff");
    assert!(matches!(
        res,
        Err(TeamsPipelineError::Graph { status: 0, message })
            if message.starts_with("Graph request failed:")
    ));

    let (url, _, handle) = spawn_raw_http_server(vec![None]).await;
    let io_err = Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{url}/eof"))
        .send()
        .await
        .unwrap_err();
    handle.await.unwrap();
    assert!(is_retryable_transport_error(&io_err));
}

#[tokio::test]
async fn token_provider_enforces_120_second_refresh_skew() {
    let server = MockServer::start().await;
    for (token, expires_in) in [("fresh-120", 120), ("fresh-600", 600)] {
        Mock::given(method("POST"))
            .and(path("/tenant-1/oauth2/v2.0/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"access_token": token, "expires_in": expires_in})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
    }

    let provider = oauth_provider(server.uri());
    *provider.cache.lock().await = Some(CachedGraphToken {
        access_token: "still-fresh".into(),
        expires_at: Timestamp::now() + SignedDuration::from_secs(125),
    });
    assert_eq!(
        provider.get_access_token(false).await.unwrap(),
        "still-fresh"
    );

    *provider.cache.lock().await = Some(CachedGraphToken {
        access_token: "within-120s-skew".into(),
        expires_at: Timestamp::now() + SignedDuration::from_secs(115),
    });
    assert_eq!(provider.get_access_token(false).await.unwrap(), "fresh-120");
    assert_eq!(provider.get_access_token(false).await.unwrap(), "fresh-600");
    assert_eq!(provider.get_access_token(false).await.unwrap(), "fresh-600");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn token_provider_clear_cache_and_negative_expiry_clamp() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tenant-1/oauth2/v2.0/token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token": "after-clear", "expires_in": -10})),
        )
        .expect(1)
        .mount(&server)
        .await;

    let provider = oauth_provider(server.uri());
    *provider.cache.lock().await = Some(CachedGraphToken {
        access_token: "cached".into(),
        expires_at: Timestamp::now() + SignedDuration::from_secs(600),
    });
    // Non-matching eviction preserves a newer token refreshed concurrently.
    provider.clear_cache_if_matches("older-token").await;
    assert_eq!(
        provider.cache.lock().await.as_ref().unwrap().access_token,
        "cached"
    );
    provider.clear_cache_if_matches("cached").await;
    assert!(provider.cache.lock().await.is_none());

    *provider.cache.lock().await = Some(CachedGraphToken {
        access_token: "cached-again".into(),
        expires_at: Timestamp::now() + SignedDuration::from_secs(600),
    });
    provider.clear_cache().await;
    assert!(provider.cache.lock().await.is_none());

    let before = Timestamp::now();
    assert_eq!(
        provider.get_access_token(false).await.unwrap(),
        "after-clear"
    );
    let after = Timestamp::now();
    let cached = provider.cache.lock().await.clone().unwrap();
    assert!(cached.expires_at >= before && cached.expires_at <= after);
}

#[tokio::test]
async fn graph_client_retries_401_once_with_forced_token_refresh() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tenant-1/oauth2/v2.0/token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token": "refreshed-token", "expires_in": 600})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me"))
        .and(header("authorization", "Bearer stale-token"))
        .respond_with(ResponseTemplate::new(401).set_body_string("token revoked"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me"))
        .and(header("authorization", "Bearer refreshed-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .expect(1)
        .mount(&server)
        .await;

    let provider = oauth_provider(server.uri());
    *provider.cache.lock().await = Some(CachedGraphToken {
        access_token: "stale-token".into(),
        expires_at: Timestamp::now() + SignedDuration::from_secs(600),
    });
    let client = fast_client(provider, format!("{}/v1.0", server.uri()));
    assert_eq!(
        client.get_json("/me", &[]).await.unwrap(),
        json!({"ok": true})
    );
    let cached = client.token_provider().cache.lock().await.clone().unwrap();
    assert_eq!(cached.access_token, "refreshed-token");
}

#[tokio::test]
async fn graph_client_stops_retrying_persistent_401() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tenant-1/oauth2/v2.0/token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token": "still-denied", "expires_in": 600})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/denied"))
        .respond_with(ResponseTemplate::new(401).set_body_string("denied"))
        .expect(2)
        .mount(&server)
        .await;

    let provider = oauth_provider(server.uri());
    *provider.cache.lock().await = Some(CachedGraphToken {
        access_token: "old".into(),
        expires_at: Timestamp::now() + SignedDuration::from_secs(600),
    });
    let client = fast_client(provider, format!("{}/v1.0", server.uri()));
    assert!(matches!(
        client.get_json("/denied", &[]).await,
        Err(TeamsPipelineError::Graph { status: 401, .. })
    ));
}

#[tokio::test]
async fn graph_client_skips_401_retry_for_static_token_or_zero_retries() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tenant-1/oauth2/v2.0/token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token": "unused", "expires_in": 600})),
        )
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/static"))
        .respond_with(ResponseTemplate::new(401).set_body_string("static expired"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/no-retry"))
        .respond_with(ResponseTemplate::new(401).set_body_string("expired"))
        .expect(1)
        .mount(&server)
        .await;

    let static_client = fast_client(direct_provider("fixed"), format!("{}/v1.0", server.uri()));
    assert!(matches!(
        static_client.get_json("/static", &[]).await,
        Err(TeamsPipelineError::Graph { status: 401, .. })
    ));

    let zero_provider = oauth_provider(server.uri());
    *zero_provider.cache.lock().await = Some(CachedGraphToken {
        access_token: "cached".into(),
        expires_at: Timestamp::now() + SignedDuration::from_secs(600),
    });
    let zero_client = MicrosoftGraphClient::new(zero_provider, format!("{}/v1.0", server.uri()))
        .with_retry_policy(0, Duration::ZERO);
    assert!(matches!(
        zero_client.get_json("/no-retry", &[]).await,
        Err(TeamsPipelineError::Graph { status: 401, .. })
    ));
}

#[tokio::test]
async fn graph_client_retries_429_with_retry_after_and_503() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1.0/flaky"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "0.005")
                .set_body_string("slow down"),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/flaky"))
        .respond_with(ResponseTemplate::new(503).set_body_string("unavailable"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/flaky"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"recovered": true})))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    let client = fast_client(direct_provider("direct"), format!("{}/v1.0", server.uri()));
    assert_eq!(
        client.get_json("/flaky", &[]).await.unwrap(),
        json!({"recovered": true})
    );
}

#[tokio::test]
async fn graph_client_caps_5xx_retries_and_skips_400() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1.0/always-502"))
        .respond_with(ResponseTemplate::new(502).set_body_string("bad gateway"))
        .expect(4)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/bad-request"))
        .respond_with(ResponseTemplate::new(400).set_body_string("invalid query"))
        .expect(1)
        .mount(&server)
        .await;

    let client = fast_client(direct_provider("direct"), format!("{}/v1.0", server.uri()));
    assert!(matches!(
        client.get_json("/always-502", &[]).await,
        Err(TeamsPipelineError::Graph { status: 502, message }) if message == "bad gateway"
    ));
    assert!(matches!(
        client.get_json("/bad-request", &[]).await,
        Err(TeamsPipelineError::Graph { status: 400, message }) if message == "invalid query"
    ));
}

#[tokio::test]
async fn graph_client_retries_transient_transport_errors_up_to_max_retries() {
    let ok_body = br#"{"status":"ok"}"#;
    let mut full_ok = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        ok_body.len()
    )
    .into_bytes();
    full_ok.extend_from_slice(ok_body);

    let (base_url, hits, handle) = spawn_raw_http_server(vec![None, None, Some(full_ok)]).await;
    let client = fast_client(direct_provider("direct"), base_url);
    assert_eq!(
        client.get_json("/recover", &[]).await.unwrap(),
        json!({"status": "ok"})
    );
    assert_eq!(hits.load(Ordering::SeqCst), 3);
    handle.await.unwrap();

    let (fail_url, fail_hits, fail_handle) =
        spawn_raw_http_server(vec![None, None, None, None]).await;
    let fail_client = fast_client(direct_provider("direct"), fail_url);
    assert!(matches!(
        fail_client.get_json("/down", &[]).await,
        Err(TeamsPipelineError::Graph { status: 0, message })
            if message.starts_with("Graph request failed:")
    ));
    assert_eq!(fail_hits.load(Ordering::SeqCst), 4);
    fail_handle.await.unwrap();
}
