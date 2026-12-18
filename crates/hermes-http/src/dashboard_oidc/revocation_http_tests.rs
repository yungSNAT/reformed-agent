//! Loopback HTTP transport tests for RFC 7009 OIDC token revocation.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::http_client::{
    compute_deadline, revoke_token, revoke_validated_token, OidcHttpPolicy,
};
use super::super::http_tests::{make_oidc_config, spawn_raw_http_once};
use super::super::validate::{validate_revocation_endpoint_url, RevocationRequest};
use super::super::OidcProviderMetadata;

struct CapturedRevocation {
    content_type: String,
    accept: String,
    user_agent: String,
    form: HashMap<String, String>,
}

struct StalledDnsResolver {
    calls: Arc<AtomicUsize>,
}

impl reqwest::dns::Resolve for StalledDnsResolver {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(std::future::pending())
    }
}

fn metadata_with_revocation(issuer: &str, revocation: Option<String>) -> OidcProviderMetadata {
    OidcProviderMetadata {
        issuer: issuer.to_string(),
        authorization_endpoint: format!("{issuer}/authorize"),
        token_endpoint: format!("{issuer}/token"),
        jwks_uri: format!("{issuer}/jwks"),
        revocation_endpoint: revocation,
    }
}

fn sample_revocation_req<'a>() -> RevocationRequest<'a> {
    RevocationRequest {
        token: "tok-1",
        token_type_hint: Some("refresh_token"),
        client_id: "dash-client",
        client_secret: None,
    }
}

fn header_value(headers: &axum::http::HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

async fn spawn_revocation_server(
    status: StatusCode,
) -> (
    String,
    Arc<Mutex<Vec<CapturedRevocation>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback revocation server");
    let origin = format!(
        "http://{}",
        listener.local_addr().expect("revocation local addr")
    );
    let captured: Arc<Mutex<Vec<CapturedRevocation>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);
    let router = axum::Router::new().route(
        "/revoke",
        axum::routing::post(
            move |headers: axum::http::HeaderMap,
                  axum::Form(form): axum::Form<HashMap<String, String>>| {
                let sink = Arc::clone(&sink);
                async move {
                    sink.lock()
                        .expect("revocation capture lock")
                        .push(CapturedRevocation {
                            content_type: header_value(&headers, "content-type"),
                            accept: header_value(&headers, "accept"),
                            user_agent: header_value(&headers, "user-agent"),
                            form,
                        });
                    status
                }
            },
        ),
    );
    let srv = tokio::spawn(async move {
        axum::serve(listener, router)
            .await
            .expect("revocation server runs");
    });
    (origin, captured, srv)
}

fn assert_captured_revocations(captured: &Mutex<Vec<CapturedRevocation>>) {
    let calls = captured.lock().expect("captured lock");
    assert_eq!(calls.len(), 3);
    assert!(calls[0]
        .content_type
        .starts_with("application/x-www-form-urlencoded"));
    assert_eq!(calls[0].accept, "application/json");
    assert_eq!(calls[0].user_agent, "reformed-agent");
    assert_eq!(calls[0].form["token"], "refresh-token-canary");
    assert_eq!(calls[0].form["token_type_hint"], "refresh_token");
    assert_eq!(calls[0].form["client_id"], "dash-client");
    assert_eq!(calls[0].form["client_secret"], "oidc-client-secret-canary");
    assert_eq!(calls[1].form["token"], "access-token-canary");
    assert!(!calls[1].form.contains_key("token_type_hint"));
    assert!(!calls[1].form.contains_key("client_secret"));
    assert_eq!(calls[2].form["client_secret"], "meta-sec");
}

#[tokio::test]
async fn revocation_posts_rfc7009_form_and_accepts_200_and_204() {
    let (origin, captured, srv) = spawn_revocation_server(StatusCode::OK).await;
    let meta = metadata_with_revocation(&origin, Some(format!("{origin}/revoke")));
    let cfg = make_oidc_config(origin.clone(), HashSet::new());
    cfg.revoke_refresh_token(&meta, "refresh-token-canary")
        .await
        .expect("config revoke_refresh_token succeeds on 200");
    let mut public_cfg = make_oidc_config(origin.clone(), HashSet::new());
    public_cfg.client_secret = None;
    public_cfg
        .revoke_token(&meta, "access-token-canary", None)
        .await
        .expect("public revoke_token without hint succeeds");
    meta.revoke_refresh_token("meta-refresh-canary", "meta-client", Some("meta-sec"))
        .await
        .expect("metadata revoke_refresh_token succeeds");
    assert_captured_revocations(&captured);
    srv.abort();
    let _ = srv.await;

    let (origin_204, _, srv_204) = spawn_revocation_server(StatusCode::NO_CONTENT).await;
    let meta_204 = metadata_with_revocation(&origin_204, Some(format!("{origin_204}/revoke")));
    meta_204
        .revoke_refresh_token("tok-204", "dash-client", None)
        .await
        .expect("revocation accepts HTTP 204");
    let partner_policy = OidcHttpPolicy::default();
    let deadline = compute_deadline(partner_policy.total_timeout).expect("deadline valid");
    let allowed = HashSet::from([origin_204.clone()]);
    revoke_token(
        "http://127.0.0.1:8787",
        &allowed,
        Some(&format!("{origin_204}/revoke")),
        &sample_revocation_req(),
        &partner_policy,
        deadline,
    )
    .await
    .expect("allowlisted cross-origin revocation succeeds");
    srv_204.abort();
    let _ = srv_204.await;
}

#[tokio::test]
async fn revocation_fails_closed_on_missing_and_remote_http_endpoints() {
    let missing = metadata_with_revocation("https://issuer.example", None);
    let cfg = make_oidc_config("https://issuer.example".into(), HashSet::new());
    assert_eq!(
        cfg.revoke_refresh_token(&missing, "tok")
            .await
            .expect_err("missing revocation_endpoint fails closed"),
        "OIDC revocation_endpoint is not configured"
    );
    assert_eq!(
        missing
            .revoke_refresh_token("tok", "dash-client", None)
            .await
            .expect_err("metadata missing revocation_endpoint fails closed"),
        "OIDC revocation_endpoint is not configured"
    );
    let remote = metadata_with_revocation(
        "https://issuer.example",
        Some("http://remote.example/revoke".into()),
    );
    assert_eq!(
        remote
            .revoke_refresh_token("tok", "dash-client", None)
            .await
            .expect_err("remote HTTP revocation fails closed"),
        "OIDC revocation_endpoint URL must use HTTPS outside loopback"
    );
}

#[tokio::test]
async fn revocation_fails_closed_on_issuer_mismatch_and_unapproved_origin() {
    let trap = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind origin trap");
    let trap_origin = format!("http://{}", trap.local_addr().expect("trap local addr"));
    let cross = metadata_with_revocation(
        "http://127.0.0.1:8787",
        Some(format!("{trap_origin}/revoke")),
    );
    let local_cfg = make_oidc_config("http://127.0.0.1:8787".into(), HashSet::new());
    assert_eq!(
        local_cfg
            .revoke_refresh_token(&cross, "tok")
            .await
            .expect_err("unapproved cross-origin blocked"),
        "OIDC revocation_endpoint origin is not allowed"
    );
    let https_cfg = make_oidc_config("https://issuer.example".into(), HashSet::new());
    assert_eq!(
        https_cfg
            .revoke_refresh_token(&cross, "tok")
            .await
            .expect_err("issuer mismatch blocked"),
        "OIDC discovery issuer mismatch"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err(),
        "origin trap must receive zero connections"
    );
}

#[tokio::test]
async fn metadata_revoke_enforces_issuer_downgrade_and_origin_with_zero_hits() {
    let trap = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind metadata revocation trap");
    let trap_origin = format!("http://{}", trap.local_addr().expect("trap local addr"));
    let trap_revoke = Some(format!("{trap_origin}/revoke"));

    let downgrade = metadata_with_revocation("https://idp.example", trap_revoke.clone());
    assert_eq!(
        downgrade
            .revoke_refresh_token("tok", "dash-client", Some("sec"))
            .await
            .expect_err("HTTPS issuer rejects loopback HTTP downgrade"),
        "OIDC revocation_endpoint URL must use HTTPS"
    );
    let cross_origin = metadata_with_revocation("http://127.0.0.1:8787", trap_revoke.clone());
    assert_eq!(
        cross_origin
            .revoke_refresh_token("tok", "dash-client", Some("sec"))
            .await
            .expect_err("unapproved cross-origin metadata revocation blocked"),
        "OIDC revocation_endpoint origin is not allowed"
    );
    let bad_issuer = metadata_with_revocation("http://remote.example", trap_revoke);
    assert_eq!(
        bad_issuer
            .revoke_refresh_token("tok", "dash-client", Some("sec"))
            .await
            .expect_err("invalid issuer on metadata revocation blocked"),
        "OIDC issuer URL must use HTTPS outside loopback"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err(),
        "metadata trap must receive zero connections"
    );
}

async fn revoke_same_origin(origin: &str, policy: &OidcHttpPolicy) -> Result<(), String> {
    let deadline = compute_deadline(policy.total_timeout).expect("deadline valid");
    let url = format!("{origin}/revoke");
    revoke_token(
        origin,
        &HashSet::new(),
        Some(&url),
        &sample_revocation_req(),
        policy,
        deadline,
    )
    .await
}

#[tokio::test]
async fn revocation_rejects_redirect_with_zero_target_hits() {
    let trap = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind redirect trap");
    let trap_origin = format!("http://{}", trap.local_addr().expect("trap local addr"));
    let r307 = format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: {trap_origin}/steal\r\nContent-Length: 0\r\n\r\n"
    );
    let (redir_origin, redir_srv) = spawn_raw_http_once(r307.into_bytes()).await;
    assert_eq!(
        revoke_same_origin(&redir_origin, &OidcHttpPolicy::default())
            .await
            .expect_err("307 redirect rejected"),
        "OIDC revocation redirect rejected (HTTP 307)"
    );
    let _ = redir_srv.await;
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err(),
        "redirect trap must receive zero connections"
    );
}

#[tokio::test]
async fn revocation_formats_oauth_and_raw_errors_without_leaks() {
    let policy = OidcHttpPolicy::default();
    let oauth_json =
        br#"{"error":"unsupported_token_type","error_description":"desc-secret-canary"}"#;
    let r400 = [
        format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            oauth_json.len()
        )
        .into_bytes(),
        oauth_json.to_vec(),
    ]
    .concat();
    let (u1, s1) = spawn_raw_http_once(r400).await;
    let err1 = revoke_same_origin(&u1, &policy)
        .await
        .expect_err("400 OAuth error fails");
    assert_eq!(
        err1,
        "OIDC revocation rejected (HTTP 400: unsupported_token_type)"
    );
    assert!(!err1.contains("desc-secret-canary"));
    let _ = s1.await;

    let r500 =
        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 18\r\n\r\nbody-secret-canary";
    let (u2, s2) = spawn_raw_http_once(r500.to_vec()).await;
    let err2 = revoke_same_origin(&u2, &policy)
        .await
        .expect_err("500 raw error fails");
    assert_eq!(err2, "OIDC revocation rejected (HTTP 500)");
    assert!(!err2.contains("body-secret-canary"));
    let _ = s2.await;
}

#[tokio::test]
async fn revocation_enforces_content_length_error_body_cap() {
    let policy = OidcHttpPolicy {
        max_revocation_error_bytes: 96,
        ..OidcHttpPolicy::default()
    };
    let exact_body = format!("{{\"error\":\"{}\"}}", "x".repeat(84));
    assert_eq!(exact_body.len(), 96);
    let r400_exact = format!(
        "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\n\r\n{exact_body}",
        exact_body.len()
    );
    let (u1, s1) = spawn_raw_http_once(r400_exact.into_bytes()).await;
    assert_eq!(
        revoke_same_origin(&u1, &policy)
            .await
            .expect_err("exact-cap 400 rejects with status"),
        "OIDC revocation rejected (HTTP 400)"
    );
    let _ = s1.await;

    let r400_cl = format!(
        "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\n\r\n",
        policy.max_revocation_error_bytes + 1
    );
    let (u2, s2) = spawn_raw_http_once(r400_cl.into_bytes()).await;
    assert_eq!(
        revoke_same_origin(&u2, &policy)
            .await
            .expect_err("oversized Content-Length rejected"),
        "OIDC revocation response exceeded size limit"
    );
    let _ = s2.await;
}

#[tokio::test]
async fn revocation_enforces_chunked_error_body_cap() {
    let cap = 96;
    let policy = OidcHttpPolicy {
        max_revocation_error_bytes: cap,
        ..OidcHttpPolicy::default()
    };
    let mut chunk_over = format!(
        "HTTP/1.1 500 Internal Server Error\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
        cap + 1
    )
    .into_bytes();
    chunk_over.extend(vec![b'e'; cap + 1]);
    chunk_over.extend_from_slice(b"\r\n0\r\n\r\n");
    let (url, srv) = spawn_raw_http_once(chunk_over).await;
    assert_eq!(
        revoke_same_origin(&url, &policy)
            .await
            .expect_err("oversized chunked error body rejected"),
        "OIDC revocation response exceeded size limit"
    );
    let _ = srv.await;
}

#[tokio::test]
async fn revocation_sanitizes_transport_and_chunk_errors_without_url() {
    let policy = OidcHttpPolicy::default();
    let deadline = compute_deadline(policy.total_timeout).expect("deadline valid");
    let req = sample_revocation_req();
    let non_tls = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind non-tls listener");
    let non_tls_addr = non_tls.local_addr().expect("non-tls local addr");
    let non_tls_srv = tokio::spawn(async move {
        let (mut sock, _) = non_tls.accept().await.expect("accept non-tls");
        let _ = sock.write_all(b"NOT-TLS\r\n").await;
        let _ = sock.shutdown().await;
    });
    let https_issuer = format!("https://{non_tls_addr}");
    let transport_url = format!("{https_issuer}/revoke?canary=url-secret-canary");
    let err = revoke_token(
        &https_issuer,
        &HashSet::new(),
        Some(&transport_url),
        &req,
        &policy,
        deadline,
    )
    .await
    .expect_err("non-TLS handshake fails");
    assert!(err.starts_with("OIDC revocation request failed: "), "{err}");
    assert!(!err.contains("url-secret-canary"));
    assert!(!err.contains(&non_tls_addr.to_string()));
    let _ = non_tls_srv.await;

    let trunc =
        b"HTTP/1.1 500 Internal Server Error\r\nTransfer-Encoding: chunked\r\n\r\n10\r\nabc";
    let (trunc_url, trunc_srv) = spawn_raw_http_once(trunc.to_vec()).await;
    let trunc_ep =
        validate_revocation_endpoint_url(&format!("{trunc_url}/revoke?canary=chunk-url-canary"))
            .expect("valid loopback revocation URL");
    let trunc_err = revoke_validated_token(&trunc_ep, &req, &policy, deadline)
        .await
        .expect_err("truncated error body fails");
    assert!(
        trunc_err.starts_with("OIDC revocation request failed: "),
        "{trunc_err}"
    );
    assert!(!trunc_err.contains("chunk-url-canary"));
    let _ = trunc_srv.await;
}

#[tokio::test]
async fn revocation_enforces_total_deadline_timeout() {
    let stall = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stalled listener");
    let stall_addr = stall.local_addr().expect("stalled local addr");
    let stall_srv = tokio::spawn(async move {
        let (mut sock, _) = stall.accept().await.expect("accept stalled");
        let mut buf = [0u8; 256];
        let _ = sock.read(&mut buf).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    let policy = OidcHttpPolicy {
        total_timeout: Duration::from_millis(150),
        ..OidcHttpPolicy::default()
    };
    let issuer = format!("http://{stall_addr}");
    assert_eq!(
        revoke_same_origin(&issuer, &policy)
            .await
            .expect_err("stalled server hits revocation deadline"),
        "OIDC revocation timed out"
    );
    stall_srv.abort();
    let _ = stall_srv.await;
}

#[tokio::test]
async fn revocation_enforces_dns_connect_timeout() {
    let calls = Arc::new(AtomicUsize::new(0));
    let policy = OidcHttpPolicy {
        total_timeout: Duration::from_secs(4),
        connect_timeout: Duration::from_millis(80),
        dns_resolver: Some(Arc::new(StalledDnsResolver {
            calls: Arc::clone(&calls),
        })),
        force_no_proxy: true,
        ..OidcHttpPolicy::default()
    };
    let deadline = compute_deadline(policy.total_timeout).expect("dns deadline");
    assert_eq!(
        revoke_token(
            "https://stalled-oidc.invalid",
            &HashSet::new(),
            Some("https://stalled-oidc.invalid/revoke"),
            &sample_revocation_req(),
            &policy,
            deadline,
        )
        .await
        .expect_err("DNS stall hits connect timeout"),
        "OIDC revocation timed out"
    );
    assert!(calls.load(Ordering::SeqCst) >= 1);
}
