use std::net::{IpAddr, SocketAddr};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use axum::middleware;
use axum::routing::get;
use axum::Router;
use tower::ServiceExt;

use super::*;
use crate::dashboard_oidc::{DashboardAuthConfig, DashboardAuthMode};

const ALLOWED_IPS_ENV_CASE: &str = "HERMES_SECURITY_ALLOWED_IPS_TEST_CASE";
const ALLOWED_IPS_MARKER: &str = "security_allowed_ips_env_ok";

fn request_with_peer(path: &str, peer: Option<SocketAddr>) -> Request<Body> {
    let mut builder = Request::builder().method(Method::GET).uri(path);
    if let Some(addr) = peer {
        builder = builder.extension(ConnectInfo(addr));
    }
    builder.body(Body::empty()).expect("build test request")
}

fn security_with_allowlist(allowed_ips: Option<Vec<IpAddr>>, rate_limit: u32) -> HttpSecurity {
    HttpSecurity {
        api_key: None,
        metrics_require_auth: false,
        rate_limit_per_minute: rate_limit,
        allowed_ips,
        dashboard_auth: DashboardAuthConfig {
            mode: DashboardAuthMode::None,
            oidc: None,
            config_error: None,
        },
    }
}

fn guarded_router(security: HttpSecurity, rate: RateLimiter) -> Router {
    let security = Arc::new(security);
    let rate = Arc::new(rate);
    Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/metrics", get(|| async { "metrics" }))
        .route("/v1/rpc", get(|| async { "rpc" }))
        .layer(middleware::from_fn(
            move |req: Request<Body>, next: Next| {
                request_guard(Arc::clone(&security), Arc::clone(&rate), req, next)
            },
        ))
}

#[test]
fn client_key_uses_ip_without_ephemeral_port_and_falls_back_to_unknown() {
    let peer_a: SocketAddr = "203.0.113.5:50001".parse().expect("parse ipv4 socket a");
    let peer_b: SocketAddr = "203.0.113.5:50002".parse().expect("parse ipv4 socket b");
    let peer_v6: SocketAddr = "[2001:db8::1]:44321".parse().expect("parse ipv6 socket");

    assert_eq!(
        client_key(&request_with_peer("/v1/rpc", Some(peer_a))),
        "203.0.113.5"
    );
    assert_eq!(
        client_key(&request_with_peer("/v1/rpc", Some(peer_b))),
        "203.0.113.5"
    );
    assert_eq!(
        client_key(&request_with_peer("/v1/rpc", Some(peer_v6))),
        "2001:db8::1"
    );
    assert_eq!(client_key(&request_with_peer("/v1/rpc", None)), "unknown");
}

#[tokio::test]
async fn same_ip_across_different_ephemeral_ports_hits_rate_limit() {
    let security = security_with_allowlist(None, 1);
    let app = guarded_router(security, RateLimiter::new(1));

    let port_one: SocketAddr = "203.0.113.5:51001".parse().expect("parse port one");
    let port_two: SocketAddr = "203.0.113.5:51002".parse().expect("parse port two");

    let first = app
        .clone()
        .oneshot(request_with_peer("/v1/rpc", Some(port_one)))
        .await
        .expect("first request succeeds");
    assert_eq!(first.status(), StatusCode::OK);

    let second = app
        .oneshot(request_with_peer("/v1/rpc", Some(port_two)))
        .await
        .expect("second request returns response");
    assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn rate_limiter_evicts_expired_buckets_and_fails_closed_when_saturated() {
    let disabled = RateLimiter::with_max_keys(0, 1);
    assert!(disabled.allow("any-client".to_string()).await);

    let limiter = RateLimiter::with_max_keys(2, 2);
    let base = Instant::now();
    let active = base + Duration::from_secs(30);
    let after_first_expiry = base + Duration::from_secs(61);

    assert!(limiter.allow_at("ip-a".to_string(), base).await);
    assert!(limiter.allow_at("ip-a".to_string(), base).await);
    assert!(!limiter.allow_at("ip-a".to_string(), base).await);

    assert!(limiter.allow_at("ip-b".to_string(), active).await);
    assert!(!limiter.allow_at("ip-c".to_string(), active).await);

    assert!(
        limiter
            .allow_at("ip-c".to_string(), after_first_expiry)
            .await
    );

    let buckets = limiter.inner.lock().await;
    assert_eq!(buckets.len(), 2);
    assert!(!buckets.contains_key("ip-a"));
    assert!(buckets.contains_key("ip-b"));
    assert!(buckets.contains_key("ip-c"));
}

#[tokio::test]
async fn rate_limiter_zero_capacity_fails_closed_for_unseen_keys() {
    let limiter = RateLimiter::with_max_keys(5, 0);
    assert!(!limiter.allow("203.0.113.9".to_string()).await);
}

#[test]
fn policy_admin_checks_require_exact_constant_time_match() {
    let cfg = PolicyGuardConfig {
        admin_key: Some(Arc::from("policy-admin-fixture")),
        require_admin: true,
        allowed_actors: Vec::new(),
        export_require_admin: true,
    };
    let header_name = HeaderName::from_static("x-hermes-policy-admin");

    let mut valid = HeaderMap::new();
    valid.insert(
        header_name.clone(),
        HeaderValue::from_static(" policy-admin-fixture "),
    );
    assert_eq!(cfg.check_mutation_admin(&valid), Ok(()));
    assert_eq!(cfg.check_export_admin(&valid), Ok(()));

    for bad in [
        "policy-admin-fixturx",
        "policy-admin-fixtur",
        "policy-admin-fixture-extra",
        "   ",
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(
            header_name.clone(),
            HeaderValue::from_str(bad).expect("valid header value"),
        );
        assert!(
            cfg.check_mutation_admin(&headers).is_err(),
            "mutation must reject {bad:?}"
        );
        assert!(
            cfg.check_export_admin(&headers).is_err(),
            "export must reject {bad:?}"
        );
    }
    let empty = HeaderMap::new();
    assert!(cfg.check_mutation_admin(&empty).is_err());
    assert!(cfg.check_export_admin(&empty).is_err());
}

#[test]
fn allowed_ips_parser_fails_closed_on_non_empty_invalid_input() {
    assert_eq!(parse_allowed_ips_env_value(None), None);
    assert_eq!(parse_allowed_ips_env_value(Some("")), None);
    assert_eq!(parse_allowed_ips_env_value(Some("  \t\n  ")), None);
    assert_eq!(
        parse_allowed_ips_env_value(Some("10.0.0.0/8")),
        Some(Vec::new())
    );
    assert_eq!(
        parse_allowed_ips_env_value(Some("127.0.0.999")),
        Some(Vec::new())
    );

    let loopback: IpAddr = "127.0.0.1".parse().expect("parse loopback");
    assert_eq!(
        parse_allowed_ips_env_value(Some("127.0.0.1, 10.0.0.0/8")),
        Some(vec![loopback])
    );
}

#[tokio::test]
async fn empty_allowlist_denies_non_health_routes_with_403() {
    let security = security_with_allowlist(parse_allowed_ips_env_value(Some("10.0.0.0/8")), 0);
    let peer: SocketAddr = "127.0.0.1:41234".parse().expect("parse peer");
    assert!(!ip_allowed(
        &security,
        &request_with_peer("/v1/rpc", Some(peer))
    ));
    assert!(!ip_allowed(&security, &request_with_peer("/v1/rpc", None)));

    let app = guarded_router(security, RateLimiter::new(0));
    let rpc = app
        .clone()
        .oneshot(request_with_peer("/v1/rpc", Some(peer)))
        .await
        .expect("rpc response");
    assert_eq!(rpc.status(), StatusCode::FORBIDDEN);

    let metrics = app
        .clone()
        .oneshot(request_with_peer("/metrics", Some(peer)))
        .await
        .expect("metrics response");
    assert_eq!(metrics.status(), StatusCode::FORBIDDEN);

    let health = app
        .oneshot(request_with_peer("/health", Some(peer)))
        .await
        .expect("health response");
    assert_eq!(health.status(), StatusCode::OK);
}

#[test]
fn allowed_ips_from_env_fails_closed_in_isolated_subprocess() {
    if let Ok(case) = std::env::var(ALLOWED_IPS_ENV_CASE) {
        match case.as_str() {
            "unset" | "whitespace" => assert_eq!(parse_allowed_ips_from_env(), None),
            "invalid" => assert_eq!(parse_allowed_ips_from_env(), Some(Vec::new())),
            other => panic!("unexpected env test case: {other}"),
        }
        println!("{ALLOWED_IPS_MARKER}");
        return;
    }

    let exe = std::env::current_exe().expect("resolve current test binary");
    let (_, module) = module_path!().split_once("::").expect("split module path");
    let filter = format!("{module}::allowed_ips_from_env_fails_closed_in_isolated_subprocess");
    for (case, value) in [
        ("unset", None),
        ("whitespace", Some("   ")),
        ("invalid", Some("10.0.0.0/8")),
    ] {
        let mut cmd = Command::new(&exe);
        cmd.env_remove("HERMES_HTTP_ALLOWED_IPS")
            .env(ALLOWED_IPS_ENV_CASE, case)
            .args(["--exact", &filter, "--nocapture"]);
        if let Some(raw) = value {
            cmd.env("HERMES_HTTP_ALLOWED_IPS", raw);
        }
        let output = cmd.output().expect("spawn isolated env child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains(ALLOWED_IPS_MARKER),
            "case {case} failed:\n{stdout}\n{stderr}"
        );
    }
}
