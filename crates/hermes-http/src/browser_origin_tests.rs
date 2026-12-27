// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use axum::{middleware, Router};
use hermes_config::GatewayConfig;
use tower::ServiceExt;

use super::*;
use crate::dashboard_oidc::{DashboardAuthConfig, DashboardAuthMode};
use crate::security::{request_guard, RateLimiter};
use crate::{router_with_security, HttpSecurity, HttpServerState};

fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for &(name, value) in pairs {
        map.append(name, HeaderValue::from_static(value));
    }
    map
}

fn allowlist() -> Vec<String> {
    vec![
        "https://app.example.com".to_string(),
        "http://127.0.0.1:8080".to_string(),
    ]
}

#[test]
fn only_exact_origins_enter_the_allowlist() {
    let parsed = parse_allowed_origins_env_value(Some(
        " *, https://App.Example.com/, https://a.example/path, https://*.example, ftp://bad.example, http://127.0.0.1:8080, , https://app.example.com ",
    ));
    assert_eq!(parsed, allowlist());
    assert!(parse_allowed_origins_env_value(None).is_empty());
    assert_eq!(
        parse_allowed_origin("https://example.com:443").as_deref(),
        Some("https://example.com")
    );
    for suffix in ["?x=1", "#frag"] {
        assert!(parse_allowed_origin(&format!("https://example.com{suffix}")).is_none());
    }
    for userinfo in ["user", ":word", "user:word"] {
        let raw = format!("https://{userinfo}@evil.example");
        assert!(parse_allowed_origin(&raw).is_none(), "{raw}");
    }
}

#[test]
fn an_allowlist_admits_listed_origins_only() {
    let allowed = allowlist();
    let check = |pairs: &[(&'static str, &'static str)]| origin_allowed(&headers(pairs), &allowed);
    let listed = ("origin", "https://app.example.com");
    let evil = ("origin", "https://evil.example");
    let cross_site = ("sec-fetch-site", "cross-site");

    assert!(check(&[]));
    assert!(check(&[listed]));
    assert!(check(&[cross_site, listed]));
    assert!(!check(&[cross_site]));
    assert!(!check(&[cross_site, evil]));
    assert!(!check(&[listed, evil]));
    assert!(!check(&[("sec-fetch-site", "same-origin"), cross_site]));
    // A matching `Host` does not stand in for the allowlist.
    assert!(!check(&[
        ("host", "evil.example:8787"),
        ("origin", "http://evil.example:8787"),
    ]));
}

#[test]
fn without_an_allowlist_the_origin_must_match_the_host() {
    let check = |host: &'static str, origin: &'static str| {
        origin_allowed(&headers(&[("host", host), ("origin", origin)]), &[])
    };
    assert!(check("127.0.0.1:8787", "http://127.0.0.1:8787"));
    assert!(check("127.0.0.1:8787", "https://127.0.0.1:8787"));
    assert!(check("Api.Example", "https://api.example"));
    assert!(!check("127.0.0.1:8787", "http://127.0.0.1:3000"));
    assert!(!check("127.0.0.1:8787", "http://evil.example"));
    assert!(!check("127.0.0.1:8787", "null"));
    for host in [
        "user@127.0.0.1",
        "@127.0.0.1",
        "127.0.0.1/",
        "127.0.0.1\\",
        "127.0 .0.1",
        "",
    ] {
        assert!(!check(host, "http://127.0.0.1"), "{host:?}");
    }

    let origin = ("origin", "http://127.0.0.1:8787");
    assert!(!origin_allowed(&headers(&[origin]), &[]));
    assert!(!origin_allowed(
        &headers(&[
            origin,
            ("host", "127.0.0.1:8787"),
            ("sec-fetch-site", "cross-site"),
        ]),
        &[]
    ));
    let mut not_text = HeaderMap::new();
    not_text.insert("origin", HeaderValue::from_bytes(b"\xff").unwrap());
    assert!(!origin_allowed(&not_text, &[]));
}

#[test]
fn a_server_without_sign_in_answers_only_hosts_another_site_cannot_claim() {
    let check = |host: &'static str, allowed: &[String]| {
        open_request_allowed(&headers(&[("host", host)]), allowed)
    };
    for host in [
        "127.0.0.1:8787",
        "[::1]:8787",
        "192.0.2.7",
        "localhost:8787",
        "LOCALHOST",
    ] {
        assert!(check(host, &[]), "{host}");
    }
    for host in [
        "evil.example:8787",
        "localhost.evil.example",
        "127.0.0.1.evil.example",
        "user@127.0.0.1",
        "",
    ] {
        assert!(!check(host, &[]), "{host}");
        assert!(!check(host, &allowlist()), "{host}");
    }
    assert!(check("app.example.com", &allowlist()));
    assert!(!check("app.example.com:8787", &allowlist()));

    assert!(open_request_allowed(&HeaderMap::new(), &[]));
    let two_hosts = headers(&[("host", "127.0.0.1"), ("host", "evil.example")]);
    assert!(!open_request_allowed(&two_hosts, &[]));
    let other_page = headers(&[("host", "127.0.0.1"), ("origin", "http://evil.example")]);
    assert!(!open_request_allowed(&other_page, &[]));
}

/// A server that was opted in to run without sign-in.
fn open_security() -> HttpSecurity {
    HttpSecurity {
        api_key: None,
        metrics_require_auth: false,
        rate_limit_per_minute: 0,
        allowed_ips: None,
        allowed_origins: Vec::new(),
        allow_unauthenticated: true,
        dashboard_auth: DashboardAuthConfig {
            mode: DashboardAuthMode::None,
            oidc: None,
            basic: None,
            config_error: None,
        },
    }
}

fn guarded_router(security: HttpSecurity) -> Router {
    let security = Arc::new(security);
    let rate = Arc::new(RateLimiter::new(0));
    Router::new()
        .route("/v1/rpc", get(|| async { "rpc" }))
        .route("/v1/ws/{session_id}", get(|| async { "ws" }))
        .layer(middleware::from_fn(move |req, next| {
            request_guard(Arc::clone(&security), Arc::clone(&rate), req, next)
        }))
}

async fn status_with(app: &Router, path: &str, headers: &[(&str, &str)]) -> StatusCode {
    let mut request = Request::builder().uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::empty()).unwrap();
    app.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn a_server_without_sign_in_refuses_pages_from_other_sites_on_every_route() {
    let mut closed = open_security();
    closed.allow_unauthenticated = false;
    assert_eq!(
        status_with(&guarded_router(closed), "/v1/rpc", &[]).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let app = guarded_router(open_security());
    let own = ("host", "127.0.0.1:8787");
    let rebound = ("host", "evil.example:8787");
    for path in ["/v1/rpc", "/v1/ws/s1"] {
        for (headers, expected) in [
            (vec![], StatusCode::OK),
            (vec![own], StatusCode::OK),
            (
                vec![own, ("origin", "http://127.0.0.1:8787")],
                StatusCode::OK,
            ),
            (
                vec![own, ("origin", "http://evil.example")],
                StatusCode::FORBIDDEN,
            ),
            (vec![rebound], StatusCode::FORBIDDEN),
            (
                vec![rebound, ("origin", "http://evil.example:8787")],
                StatusCode::FORBIDDEN,
            ),
        ] {
            assert_eq!(
                status_with(&app, path, &headers).await,
                expected,
                "{path} {headers:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_server_with_a_key_checks_the_origin_of_websockets_only() {
    let mut security = open_security();
    security.api_key = Some(Arc::from("machine-secret"));
    let app = guarded_router(security);
    let key = ("authorization", "Bearer machine-secret");
    let host = ("host", "api.example:8787");
    let same = ("origin", "http://api.example:8787");
    let other = ("origin", "http://evil.example");
    for (path, origin, expected) in [
        ("/v1/rpc", other, StatusCode::OK),
        ("/v1/ws/s1", same, StatusCode::OK),
        ("/v1/ws/s1", other, StatusCode::FORBIDDEN),
    ] {
        assert_eq!(
            status_with(&app, path, &[key, host, origin]).await,
            expected,
            "{path} {origin:?}"
        );
    }
}

#[tokio::test]
async fn router_denies_unlisted_cors_and_cross_origin_ws() {
    let home = tempfile::tempdir().unwrap();
    let config = GatewayConfig {
        home_dir: Some(home.path().to_string_lossy().into_owned()),
        ..GatewayConfig::default()
    };
    let state = HttpServerState::build(config).await.unwrap();
    let mut security = open_security();
    // A wildcard set in code must not reach the CORS layer, which panics on it.
    security.allowed_origins = vec!["*".to_string(), "https://allowed.example".to_string()];
    let app = router_with_security(state, security);
    for (origin, expected) in [
        ("https://evil.example", None),
        ("https://allowed.example", Some("https://allowed.example")),
    ] {
        let preflight = Request::builder()
            .method(Method::OPTIONS)
            .uri("/v1/rpc")
            .header("origin", origin)
            .header("access-control-request-method", "POST")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(preflight).await.unwrap();
        let granted = response.headers().get("access-control-allow-origin");
        assert_eq!(granted.and_then(|v| v.to_str().ok()), expected);
    }
    let upgrade = Request::builder()
        .uri("/v1/ws/s1")
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "AAAAAAAAAAAAAAAAAAAAAA==")
        .header("origin", "https://evil.example")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(upgrade).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}
