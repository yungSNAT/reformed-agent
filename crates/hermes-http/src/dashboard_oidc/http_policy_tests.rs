use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use serde_json::json;
use tokio::net::TcpListener;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::http_client::OidcHttpPolicy;
use super::http_tests::{make_oidc_config, spawn_counting_trap};
use super::*;

#[derive(Clone, Default)]
struct CaptureLayer(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureLayer {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        self.0.lock().unwrap().push(format!("{event:?}"));
    }
}

async fn spawn_localhost_discovery() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let iss_clone = issuer.clone();
    let router = axum::Router::new().route(
        "/.well-known/openid-configuration",
        axum::routing::get(move || {
            let iss = iss_clone.clone();
            async move {
                axum::Json(json!({
                    "issuer": iss,
                    "authorization_endpoint": format!("{iss}/authorize"),
                    "token_endpoint": format!("{iss}/token"),
                    "jwks_uri": format!("{iss}/jwks"),
                }))
            }
        }),
    );
    let srv = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (issuer, srv)
}

async fn run_proxy_child(
    test_name: &str,
    proxy_url: &str,
    issuer: &str,
    https_target: &str,
) -> std::process::Output {
    let exe = std::env::current_exe().unwrap(); // nosemgrep: rust.lang.security.current-exe.current-exe
    let (_, module) = module_path!().split_once("::").unwrap();
    tokio::process::Command::new(&exe)
        .args([
            "--exact",
            &format!("{module}::{test_name}"),
            "--color=never",
        ])
        .envs([
            ("HTTP_PROXY", proxy_url),
            ("HTTPS_PROXY", proxy_url),
            ("ALL_PROXY", proxy_url),
            ("http_proxy", proxy_url),
            ("https_proxy", proxy_url),
            ("all_proxy", proxy_url),
            ("HERMES_HTTP_OIDC_PROXY_TEST_ISSUER", issuer),
            ("HERMES_HTTP_OIDC_PROXY_TEST_HTTPS", https_target),
        ])
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .await
        .unwrap()
}

#[tokio::test]
async fn loopback_http_and_https_and_localhost_bypass_proxy_in_subprocess() {
    if let Ok(issuer) = std::env::var("HERMES_HTTP_OIDC_PROXY_TEST_ISSUER") {
        assert_eq!(
            discover_oidc_metadata(&issuer).await.unwrap().issuer,
            issuer
        );
        let https_local = std::env::var("HERMES_HTTP_OIDC_PROXY_TEST_HTTPS").unwrap();
        assert_eq!(
            discover_oidc_metadata(&https_local).await.unwrap_err(),
            "OIDC discovery request failed"
        );
        return;
    }

    let (proxy_url, proxy_hits, proxy_srv) = spawn_counting_trap().await;
    let closed_port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (localhost_issuer, idp_srv) = spawn_localhost_discovery().await;
    let out = run_proxy_child(
        "loopback_http_and_https_and_localhost_bypass_proxy_in_subprocess",
        &proxy_url,
        &localhost_issuer,
        &format!("https://127.0.0.1:{closed_port}"),
    )
    .await;
    assert!(out.status.success());
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 0);
    idp_srv.abort();
    proxy_srv.abort();
    let _ = idp_srv.await;
    let _ = proxy_srv.await;
}

async fn spawn_partner_token_jwks(issuer: &str) -> (String, tokio::task::JoinHandle<()>) {
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

    let pkcs8 =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .unwrap();
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref()).unwrap();
    let point = pair.public_key().as_ref();
    let jwks_val = json!({"keys": [{
        "kty": "EC", "kid": "k1", "crv": "P-256",
        "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
        "y": URL_SAFE_NO_PAD.encode(&point[33..65]),
    }]});
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some("k1".into());
    let id_token = encode(
        &header,
        &json!({
            "iss": issuer, "sub": "user-cross", "aud": "dash-client",
            "nonce": "nonce-1", "exp": jiff::Timestamp::now().as_second() + 300,
        }),
        &EncodingKey::from_ec_der(pkcs8.as_ref()),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new()
        .route(
            "/token",
            axum::routing::post(move || {
                let tok = id_token.clone();
                async move { axum::Json(json!({"id_token": tok})) }
            }),
        )
        .route(
            "/jwks",
            axum::routing::get(move || {
                let j = jwks_val.clone();
                async move { axum::Json(j) }
            }),
        );
    let srv = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (origin, srv)
}

async fn spawn_cross_origin_discovery(evil_url: String) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let iss_ref = issuer.clone();
    let router = axum::Router::new().route(
        "/.well-known/openid-configuration",
        axum::routing::get(move || {
            let (iss, evil) = (iss_ref.clone(), evil_url.clone());
            async move {
                axum::Json(json!({
                    "issuer": iss,
                    "authorization_endpoint": format!("{iss}/authorize"),
                    "token_endpoint": format!("{evil}/token"),
                    "jwks_uri": format!("{evil}/jwks"),
                }))
            }
        }),
    );
    let srv = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (issuer, srv)
}

#[tokio::test]
async fn unapproved_cross_origin_blocks_secrets_and_tracing_stays_clean() {
    let (evil_url, evil_hits, evil_srv) = spawn_counting_trap().await;
    let (disc_issuer, disc_srv) = spawn_cross_origin_discovery(evil_url).await;
    let cfg = make_oidc_config(disc_issuer, HashSet::new());
    let login = LoginCookie {
        state: "state-canary".into(),
        nonce: "nonce-1".into(),
        code_verifier: "verifier-secret-canary".into(),
        return_to: "/\\evil.example".into(),
        exp: jiff::Timestamp::now().as_second() + 300,
    };
    let captured = CaptureLayer::default();
    let subscriber = tracing_subscriber::registry().with(captured.clone());
    let policy = OidcHttpPolicy::default();
    let login_resp =
        oidc_login_with_policy(&cfg, &OidcLoginParams { return_to: None }, &policy).await;
    assert_eq!(login_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let resp = complete_oidc_callback(&cfg, &login, "auth-code-canary", &policy)
        .with_subscriber(subscriber)
        .await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(evil_hits.load(Ordering::SeqCst), 0);
    let logs = captured.0.lock().unwrap().join("\n");
    for canary in [
        "oidc-client-secret-canary",
        "verifier-secret-canary",
        "auth-code-canary",
        "state-canary",
    ] {
        assert!(!logs.contains(canary));
    }
    disc_srv.abort();
    evil_srv.abort();
    let _ = disc_srv.await;
    let _ = evil_srv.await;
}

#[tokio::test]
async fn approved_cross_origin_partner_completes_callback_with_sanitized_return_to() {
    let issuer = "http://127.0.0.1:8787".to_string();
    let (partner_origin, partner_srv) = spawn_partner_token_jwks(&issuer).await;
    let mut cfg = make_oidc_config(issuer.clone(), HashSet::from([partner_origin.clone()]));
    cfg.authorization_endpoint = Some(format!("{issuer}/authorize"));
    cfg.token_endpoint = Some(format!("{partner_origin}/token"));
    cfg.jwks_uri = Some(format!("{partner_origin}/jwks"));
    let login = LoginCookie {
        state: "s1".into(),
        nonce: "nonce-1".into(),
        code_verifier: "verifier-1".into(),
        return_to: "/\\evil.example".into(),
        exp: jiff::Timestamp::now().as_second() + 300,
    };
    let ok_resp = complete_oidc_callback(&cfg, &login, "code-1", &OidcHttpPolicy::default()).await;
    assert_eq!(ok_resp.status(), StatusCode::FOUND);
    assert_eq!(ok_resp.headers()[axum::http::header::LOCATION], "/");

    partner_srv.abort();
    let _ = partner_srv.await;
    let bad_gw = complete_oidc_callback(&cfg, &login, "code-1", &OidcHttpPolicy::default()).await;
    assert_eq!(bad_gw.status(), StatusCode::BAD_GATEWAY);
}

fn run_origins_env_child(case: &str, origins: &str) -> std::process::Output {
    let exe = std::env::current_exe().unwrap(); // nosemgrep: rust.lang.security.current-exe.current-exe
    let (_, module) = module_path!().split_once("::").unwrap();
    let test_name =
        format!("{module}::allowed_endpoint_origins_env_parses_and_rejects_invalid_entries");
    let mut cmd = std::process::Command::new(&exe);
    for key in [
        "HERMES_DASHBOARD_OIDC_AUTHORIZATION_ENDPOINT",
        "HERMES_DASHBOARD_OIDC_TOKEN_ENDPOINT",
        "HERMES_DASHBOARD_OIDC_JWKS_URI",
        "HERMES_DASHBOARD_OIDC_REDIRECT_URI",
    ] {
        cmd.env_remove(key);
    }
    cmd.args(["--exact", &test_name, "--color=never"])
        .envs([
            ("HERMES_DASHBOARD_OIDC_ISSUER", "https://issuer.example"),
            ("HERMES_DASHBOARD_OIDC_CLIENT_ID", "dash"),
            ("HERMES_DASHBOARD_SESSION_SECRET", "0123456789abcdef"),
            ("HERMES_DASHBOARD_OIDC_ALLOWED_ENDPOINT_ORIGINS", origins),
            ("HERMES_HTTP_OIDC_ORIGINS_ENV_CASE", case),
        ])
        .output()
        .unwrap()
}

#[test]
fn allowed_endpoint_origins_env_parses_and_rejects_invalid_entries() {
    if let Ok(case) = std::env::var("HERMES_HTTP_OIDC_ORIGINS_ENV_CASE") {
        if case == "valid" {
            let cfg = DashboardOidcConfig::from_env().unwrap();
            assert!(cfg
                .allowed_endpoint_origins
                .contains("https://partner.example"));
        } else {
            assert_eq!(
                DashboardOidcConfig::from_env().unwrap_err(),
                "OIDC allowed_endpoint_origin URL is invalid"
            );
        }
        return;
    }
    for (case, origins) in [
        ("valid", "https://partner.example,https://cdn.example/"),
        ("padded", " https://partner.example "),
    ] {
        assert!(run_origins_env_child(case, origins).status.success());
    }
}
