// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, COOKIE, SET_COOKIE};
use axum::http::{HeaderValue, Method, Request, StatusCode};
use axum::middleware;
use axum::routing::{get, post};
use axum::{Extension, Router};
use http_body_util::BodyExt;
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;
use zeroize::Zeroizing;

use super::http_handlers::{PasswordLoginRequest, RefreshSessionRequest};
use super::scrypt::{hash_password_with_params, ScryptParams};
use super::{
    basic_exempt_path, password_login, refresh_session_handler, router_auth_logout,
    router_auth_status, BasicAuthProvider, ResolvedBasicAuthSettings, REFRESH_COOKIE,
    SESSION_COOKIE,
};
use crate::dashboard_oidc::cookies::sign_json;
use crate::dashboard_oidc::{
    DashboardAuthConfig, DashboardAuthMode, DashboardOidcConfig, DashboardSessionClaims,
};
use crate::security::{request_guard, HttpSecurity, RateLimiter};

fn fast_hash(input: &str) -> String {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).expect("OS CSPRNG available for test salt");
    let params = ScryptParams {
        n: 16,
        r: 1,
        p: 1,
        dklen: 32,
    };
    hash_password_with_params(input, &salt, params).expect("fast hash")
}

fn login_payload(user: &str, input: &str) -> String {
    serde_json::json!({ "username": user, "password": input }).to_string()
}

fn sample_input() -> &'static str {
    static INPUT: OnceLock<String> = OnceLock::new();
    INPUT.get_or_init(|| {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("OS CSPRNG available for test input");
        hex::encode(bytes)
    })
}

fn build_basic_security(dir: &TempDir, cookie_secure: bool, api_key: Option<&str>) -> HttpSecurity {
    let settings = ResolvedBasicAuthSettings {
        username: "admin".to_string(),
        password_hash: fast_hash(sample_input()),
        secret: Zeroizing::new(b"0123456789abcdef0123456789abcdef".to_vec()),
        ttl_seconds: 600,
        credential_id: String::new(),
        cookie_secure,
    };
    let provider = BasicAuthProvider::new(settings, dir.path().join("dashboard_auth/revoked.json"))
        .expect("provider");
    HttpSecurity {
        api_key: api_key.map(Arc::from),
        metrics_require_auth: false,
        rate_limit_per_minute: 0,
        allowed_ips: None,
        allowed_origins: Vec::new(),
        allow_unauthenticated: false,
        dashboard_auth: DashboardAuthConfig {
            mode: DashboardAuthMode::Basic,
            oidc: None,
            basic: Some(Arc::new(provider)),
            config_error: None,
        },
    }
}

fn build_test_app(security: HttpSecurity) -> Router {
    let security = Arc::new(security);
    let rate = Arc::new(RateLimiter::new(0));
    let sec_guard = Arc::clone(&security);
    let rate_guard = Arc::clone(&rate);
    Router::new()
        .route("/auth/status", get(router_auth_status))
        .route(
            "/auth/logout",
            get(router_auth_logout).post(router_auth_logout),
        )
        .route("/auth/password-login", post(password_login))
        .route("/auth/refresh", post(refresh_session_handler))
        .route("/v1/rpc", get(|| async { "rpc-ok" }))
        .layer(Extension(security))
        .layer(middleware::from_fn(move |req, next| {
            let sec = Arc::clone(&sec_guard);
            let rl = Arc::clone(&rate_guard);
            async move { request_guard(sec, rl, req, next).await }
        }))
}

async fn response_json(response: axum::response::Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).expect("JSON response")
}

fn extract_cookie_pair(response: &axum::response::Response, name: &str) -> String {
    let prefix = format!("{name}=");
    response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|raw| {
            raw.starts_with(&prefix)
                .then(|| raw.split(';').next().unwrap_or("").to_string())
        })
        .unwrap_or_else(|| panic!("missing Set-Cookie {name}"))
}

async fn send_empty(app: &Router, method: Method, uri: &str) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn post_json(app: &Router, uri: &str, body: &str) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(uri)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn send_with_cookie(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: &str,
) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header(COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn login_admin(app: &Router) -> (String, String) {
    let body = login_payload("admin", sample_input());
    let login = post_json(app, "/auth/password-login", &body).await;
    assert_eq!(login.status(), StatusCode::OK);
    (
        extract_cookie_pair(&login, SESSION_COOKIE),
        extract_cookie_pair(&login, REFRESH_COOKIE),
    )
}

#[test]
fn basic_exempt_paths_match_only_auth_endpoints() {
    for path in [
        "/auth/status",
        "/auth/logout",
        "/auth/password-login",
        "/auth/refresh",
    ] {
        assert!(basic_exempt_path(path), "{path} must be exempt");
    }
    for path in ["/v1/rpc", "/auth/oidc/login", "/health", "/"] {
        assert!(!basic_exempt_path(path), "{path} must not be exempt");
    }
}

#[tokio::test]
async fn guard_rejects_unauth_and_allows_bearer_bypass() {
    let dir = TempDir::new().expect("tempdir");
    let machine_key = ["machine", "sample", "key"].join("-");
    let app = build_test_app(build_basic_security(&dir, true, Some(&machine_key)));
    assert_eq!(
        send_empty(&app, Method::GET, "/v1/rpc").await.status(),
        StatusCode::UNAUTHORIZED
    );
    let bearer = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/rpc")
                .header(AUTHORIZATION, format!("Bearer {machine_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bearer.status(), StatusCode::OK);
}

#[tokio::test]
async fn password_login_validates_credentials_and_sets_secure_cookies() {
    let dir = TempDir::new().expect("tempdir");
    let machine_key = ["machine", "sample", "key"].join("-");
    let app = build_test_app(build_basic_security(&dir, true, Some(&machine_key)));
    let bad = post_json(&app, "/auth/password-login", &login_payload("admin", "no")).await;
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);

    let ok = post_json(
        &app,
        "/auth/password-login",
        &login_payload("admin", sample_input()),
    )
    .await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(
        ok.headers().get(CACHE_CONTROL),
        Some(&HeaderValue::from_static("no-store"))
    );
    let cookies: Vec<&str> = ok
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .collect();
    assert_eq!(cookies.len(), 2);
    assert!(cookies.iter().all(|c| c.contains("; Secure")));
    let session = extract_cookie_pair(&ok, SESSION_COOKIE);
    assert_eq!(
        send_with_cookie(&app, Method::GET, "/v1/rpc", &session)
            .await
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn login_status_refresh_and_logout_revoke_whole_session_chain() {
    let dir = TempDir::new().expect("tempdir");
    let app = build_test_app(build_basic_security(&dir, true, None));
    let (session, refresh) = login_admin(&app).await;

    let status =
        response_json(send_with_cookie(&app, Method::GET, "/auth/status", &session).await).await;
    assert_eq!(status["mode"], "basic");
    assert_eq!(status["authenticated"], true);
    assert_eq!(status["supports_password"], true);
    assert_eq!(status["identity"]["sub"], "admin");
    assert!(status["identity"]["expires_at_unix"].as_i64().unwrap() > 1_700_000_000);
    assert_eq!(status["basic"]["provider"], "basic");
    assert_eq!(status["basic"]["username_configured"], true);
    assert_eq!(status["basic"]["session_ttl_seconds"], 600);
    assert_eq!(
        send_with_cookie(&app, Method::GET, "/v1/rpc", &session)
            .await
            .status(),
        StatusCode::OK
    );

    let refreshed = send_with_cookie(&app, Method::POST, "/auth/refresh", &refresh).await;
    assert_eq!(refreshed.status(), StatusCode::OK);
    let rotated = extract_cookie_pair(&refreshed, SESSION_COOKIE);
    assert_ne!(rotated, session);

    // Logout with ONLY refresh cookie revokes the login chain (tests revoke_session).
    let logout = send_with_cookie(&app, Method::POST, "/auth/logout", &refresh).await;
    assert_eq!(logout.status(), StatusCode::OK);
    assert_eq!(logout.headers().get_all(SET_COOKIE).iter().count(), 3);
    for (method, uri, cookie) in [
        (Method::GET, "/v1/rpc", session.as_str()),
        (Method::GET, "/v1/rpc", rotated.as_str()),
        (Method::POST, "/auth/refresh", refresh.as_str()),
    ] {
        assert_eq!(
            send_with_cookie(&app, method, uri, cookie).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
}

#[tokio::test]
async fn logout_with_only_access_cookie_revokes_session() {
    let dir = TempDir::new().expect("tempdir");
    let app = build_test_app(build_basic_security(&dir, true, None));
    let (session, _) = login_admin(&app).await;
    assert_eq!(
        send_with_cookie(&app, Method::POST, "/auth/logout", &session)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        send_with_cookie(&app, Method::GET, "/v1/rpc", &session)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn refresh_accepts_json_body_and_unconfigured_basic_fails_closed() {
    let dir = TempDir::new().expect("tempdir");
    let app = build_test_app(build_basic_security(&dir, false, None));
    let (_, refresh) = login_admin(&app).await;
    let raw_refresh = refresh.split_once('=').unwrap().1;
    let refreshed = post_json(
        &app,
        "/auth/refresh",
        &format!(r#"{{"refresh_token":"{raw_refresh}"}}"#),
    )
    .await;
    assert_eq!(refreshed.status(), StatusCode::OK);
    assert!(refreshed
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .all(|v| !v.to_str().unwrap().contains("; Secure")));

    let uncfg_app = build_test_app(HttpSecurity {
        api_key: None,
        metrics_require_auth: false,
        rate_limit_per_minute: 0,
        allowed_ips: None,
        allowed_origins: Vec::new(),
        allow_unauthenticated: false,
        dashboard_auth: DashboardAuthConfig {
            mode: DashboardAuthMode::Basic,
            oidc: None,
            basic: None,
            config_error: None,
        },
    });
    assert_eq!(
        send_empty(&uncfg_app, Method::GET, "/v1/rpc")
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        post_json(&uncfg_app, "/auth/password-login", &login_payload("a", "b"))
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        send_empty(&uncfg_app, Method::POST, "/auth/refresh")
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

fn sample_oidc_config() -> DashboardOidcConfig {
    DashboardOidcConfig {
        issuer: "https://idp.example.test".to_string(),
        client_id: "cid".to_string(),
        client_secret: None,
        redirect_uri: "https://app.example.test/auth/oidc/callback".to_string(),
        scopes: vec!["openid".to_string()],
        allowed_emails: HashSet::new(),
        allowed_domains: HashSet::new(),
        allowed_endpoint_origins: HashSet::new(),
        session_ttl_seconds: 3600,
        authorization_endpoint: None,
        token_endpoint: None,
        jwks_uri: None,
        cookie_secure: true,
        session_secret: b"0123456789abcdef".to_vec(),
    }
}

#[tokio::test]
async fn router_status_handles_oidc_and_debug_redacts_request_bodies() {
    let oidc = sample_oidc_config();
    let signed = sign_json(
        &DashboardSessionClaims {
            sub: "oidc-user".to_string(),
            email: Some("oidc@example.test".to_string()),
            name: Some("OIDC User".to_string()),
            iss: oidc.issuer.clone(),
            exp: jiff::Timestamp::now().as_second() + 3600,
        },
        oidc.session_secret(),
    );
    let app = build_test_app(HttpSecurity {
        api_key: None,
        metrics_require_auth: false,
        rate_limit_per_minute: 0,
        allowed_ips: None,
        allowed_origins: Vec::new(),
        allow_unauthenticated: false,
        dashboard_auth: DashboardAuthConfig {
            mode: DashboardAuthMode::Oidc,
            oidc: Some(oidc),
            basic: None,
            config_error: None,
        },
    });
    let cookie = format!("{SESSION_COOKIE}={signed}");
    let body =
        response_json(send_with_cookie(&app, Method::GET, "/auth/status", &cookie).await).await;
    assert_eq!(body["mode"], "oidc");
    assert_eq!(body["authenticated"], true);
    assert_eq!(body["identity"]["sub"], "oidc-user");
    assert_eq!(body["supports_password"], false);
    let oidc_logout = send_empty(&app, Method::POST, "/auth/logout").await;
    assert_eq!(oidc_logout.status(), StatusCode::OK);
    assert!(oidc_logout
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .all(|v| v.to_str().unwrap().contains("; Secure")));
}

#[test]
fn request_body_debug_redacts_secrets() {
    let login_req = PasswordLoginRequest {
        username: "admin".to_string(),
        password: "hidden-input".to_string(),
    };
    let refresh_req = RefreshSessionRequest {
        refresh_token: Some("hidden-refresh".to_string()),
    };
    let login_dbg = format!("{login_req:?}");
    let refresh_dbg = format!("{refresh_req:?}");
    assert!(login_dbg.contains("PasswordLoginRequest") && login_dbg.contains("<redacted>"));
    assert!(refresh_dbg.contains("RefreshSessionRequest") && refresh_dbg.contains("<redacted>"));
    assert!(!login_dbg.contains("hidden-input"));
    assert!(!refresh_dbg.contains("hidden-refresh"));
}

#[tokio::test]
async fn password_login_throttles_repeated_failures_and_caps_concurrency() {
    use std::time::{Duration, Instant};
    use tokio::sync::Mutex;

    static TEST_GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let throttle = Mutex::new(super::http_handlers::LoginFailureThrottle::default());
    let dir = TempDir::new().unwrap();
    let security = build_basic_security(&dir, true, None);
    let user = "throttle-user";
    for _ in 0..5 {
        let resp = super::http_handlers::password_login_with_limits(
            &security,
            "127.0.0.1".to_string(),
            PasswordLoginRequest {
                username: user.to_string(),
                password: "wrong".to_string(),
            },
            &TEST_GATE,
            &throttle,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
    let blocked = super::http_handlers::password_login_with_limits(
        &security,
        "127.0.0.1".to_string(),
        PasswordLoginRequest {
            username: "  THROTTLE-USER ".to_string(),
            password: "wrong".to_string(),
        },
        &TEST_GATE,
        &throttle,
    )
    .await;
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);

    let permit = TEST_GATE.try_acquire().unwrap();
    let busy = super::http_handlers::password_login_with_limits(
        &security,
        "127.0.0.1".to_string(),
        PasswordLoginRequest {
            username: "other-user".to_string(),
            password: "wrong".to_string(),
        },
        &TEST_GATE,
        &throttle,
    )
    .await;
    assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
    drop(permit);

    let now = Instant::now();
    // Per-IP failure cap blocks even distinct usernames.
    let mut ip_table = super::http_handlers::LoginFailureThrottle::default();
    for i in 0..20 {
        ip_table.record_failure("ip:2", format!("ip:2:u:u-{i}"), now);
    }
    assert!(ip_table.is_blocked("ip:2", "ip:2:u:fresh", now));

    // Table expiry and fail-closed cap check.
    let mut table = super::http_handlers::LoginFailureThrottle::default();
    for i in 0..4_096 {
        table.record_failure("ip:1", format!("ip:1:u:old-{i}"), now);
    }
    assert!(table.is_blocked("ip:new", "ip:new:u:a", now));
    assert!(!table.is_blocked("ip:new", "ip:new:u:a", now + Duration::from_secs(61)));
}
