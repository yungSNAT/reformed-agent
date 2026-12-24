use std::time::Duration;

use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::time::Instant;

use super::registration::register_dynamic_client_with;
use super::*;

async fn read_request_head(stream: &mut tokio::net::TcpStream) -> String {
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).await.unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).to_string()
}

fn http_reply(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn sample_request() -> DynamicClientRegistrationRequest {
    let mut req = DynamicClientRegistrationRequest::public_pkce(
        "Reformed Agent",
        vec!["http://127.0.0.1:4321/callback".to_string()],
    );
    req.scope = Some("mcp:read".to_string());
    req
}

fn sample_response() -> DynamicClientRegistrationResponse {
    DynamicClientRegistrationResponse {
        client_id: "dyn-client-1".into(),
        client_secret: Some("dyn-secret-val".into()),
        client_id_issued_at: Some(1_000),
        client_secret_expires_at: Some(0),
        redirect_uris: vec!["http://127.0.0.1:4321/callback".into()],
        grant_types: vec!["authorization_code".into()],
        response_types: vec!["code".into()],
        token_endpoint_auth_method: Some("client_secret_post".into()),
    }
}

#[test]
fn redirect_uri_validation_rejects_port_zero_degenerate_hosts_and_unsafe_uris() {
    for good in [
        "https://app.example.com/cb",
        "http://127.0.0.1:4321/cb",
        "http://[::1]:4321/cb",
        "http://localhost:4321/cb",
        "http://127.0.0.1:80/cb",
        "http://[::1]:80/cb",
        "http://localhost:080/cb",
    ] {
        assert!(validate_oauth_redirect_uri(good).is_ok(), "{good}");
    }
    for bad in [
        "not-a-url",
        "mailto:user@example.com",
        "https://./cb",
        "http://127.0.0.1/cb",
        "http://127.0.0.1/cb:80",
        "http://[::1]/cb?port=:80",
        "http://localhost:/cb",
        "http://localhost:000/cb",
        "http://example.com:80/cb",
        "http://user@localhost:80/cb",
        "http://localhost\\:80/cb",
        "http://127.0.0.1:0/cb",
        "http://localhost:0/cb",
        "http://[::1]:0/cb",
        "http://app.example.com:8080/cb",
        "https://app.example.com/cb#frag",
        &format!("https://{}:{}@app.example.com/cb", "u", "p"),
    ] {
        assert!(validate_oauth_redirect_uri(bad).is_err(), "{bad}");
    }
}

#[test]
fn registration_request_validation_enforces_boundaries_and_oauth21_rules() {
    let mut exact = sample_request();
    exact.client_name = "a".repeat(MAX_CLIENT_NAME_LEN);
    exact.redirect_uris = (0..MAX_REDIRECT_URIS)
        .map(|i| format!("http://127.0.0.1:{}/cb", 4000 + i))
        .collect();
    exact.scope = Some("s".repeat(MAX_SCOPE_LEN));
    assert!(exact.validate().is_ok());

    let req = sample_request();
    let invalid_mutations: [fn(&mut DynamicClientRegistrationRequest); 12] = [
        |r| r.client_name = " ".into(),
        |r| r.client_name = "a".repeat(MAX_CLIENT_NAME_LEN + 1),
        |r| r.client_name = "bad\x07name".into(),
        |r| r.redirect_uris.clear(),
        |r| {
            r.redirect_uris = (0..=MAX_REDIRECT_URIS)
                .map(|i| format!("http://127.0.0.1:{}/cb", 4000 + i))
                .collect();
        },
        |r| r.grant_types.clear(),
        |r| r.grant_types = vec!["refresh_token".into(), "refresh_token".into()],
        |r| r.response_types = vec!["token".into()],
        |r| r.response_types.clear(),
        |r| r.token_endpoint_auth_method = "private_key_jwt".into(),
        |r| r.scope = Some("   ".into()),
        |r| r.scope = Some("s".repeat(MAX_SCOPE_LEN + 1)),
    ];
    for mutate in invalid_mutations {
        let mut candidate = req.clone();
        mutate(&mut candidate);
        assert!(candidate.validate().is_err());
    }
    let mut ctrl_scope = req;
    ctrl_scope.scope = Some("bad\nscope".into());
    assert!(ctrl_scope.validate().is_err());
}

#[test]
fn registration_debug_omits_redirect_queries() {
    let mut req = sample_request();
    let mut resp = sample_response();
    req.redirect_uris
        .push("https://example.com/?key=fixture-query".into());
    resp.redirect_uris.clone_from(&req.redirect_uris);
    let text = format!("{req:?} {resp:?}");
    assert!(text.contains("DynamicClientRegistrationRequest"));
    assert!(!text.contains("fixture-query"));
}

#[test]
fn registration_response_validation_redacts_secret_and_enforces_boundaries() {
    let req = sample_request();
    let resp = sample_response();
    let debug_str = format!("{resp:?}");
    assert!(!debug_str.contains("dyn-secret-val"), "{debug_str}");
    assert!(debug_str.contains("[REDACTED]"), "{debug_str}");
    assert!(resp.validate_against(&req, 1_500).is_ok());

    let mut exact = resp.clone();
    exact.client_id = "c".repeat(MAX_CLIENT_ID_LEN);
    exact.client_secret = Some("s".repeat(MAX_CLIENT_SECRET_LEN));
    exact.client_secret_expires_at = Some(1_501);
    assert!(exact.validate_against(&req, 1_500).is_ok());

    let mut public_resp = resp.clone();
    public_resp.client_secret = None;
    public_resp.token_endpoint_auth_method = Some("none".into());
    assert!(public_resp.validate_against(&req, 1_500).is_ok());

    let invalid_mutations: [fn(&mut DynamicClientRegistrationResponse); 13] = [
        |r| r.client_id.clear(),
        |r| r.client_id = "c".repeat(MAX_CLIENT_ID_LEN + 1),
        |r| r.client_id = "bad id".into(),
        |r| r.client_id = "bad\x07id".into(),
        |r| r.token_endpoint_auth_method = Some("unknown".into()),
        |r| r.client_secret = None,
        |r| r.client_secret = Some(String::new()),
        |r| r.client_secret = Some("s".repeat(MAX_CLIENT_SECRET_LEN + 1)),
        |r| r.client_secret = Some("bad\rsecret".into()),
        |r| r.client_secret_expires_at = Some(1_500),
        |r| r.redirect_uris = vec!["https://attacker.example/cb".into()],
        |r| r.grant_types = vec!["password".into()],
        |r| r.response_types = vec!["token".into()],
    ];
    for mutate in invalid_mutations {
        let mut candidate = resp.clone();
        mutate(&mut candidate);
        assert!(candidate.validate_against(&req, 1_500).is_err());
    }
}

async fn serve_registration_replies(listener: TcpListener, replies: Vec<(String, u64)>) {
    for (reply, sleep_ms) in replies {
        let (mut s, _) = listener
            .accept()
            .await
            .expect("accept registration request");
        let _ = read_request_head(&mut s).await;
        if sleep_ms > 0 {
            tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
        }
        let _ = s.write_all(reply.as_bytes()).await;
    }
}

#[tokio::test]
async fn async_dynamic_registration_succeeds_over_loopback() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("read local addr");
    let base = format!("http://{addr}");
    let reg_ep = format!("{base}/register");
    let req = DynamicClientRegistrationRequest::public_pkce(
        "Reformed Agent",
        vec!["http://127.0.0.1:4321/cb".into()],
    );
    let ok_body = json!({
        "client_id": "reg-123",
        "redirect_uris": ["http://127.0.0.1:4321/cb"],
        "token_endpoint_auth_method": "none"
    })
    .to_string();
    let srv = tokio::spawn(serve_registration_replies(
        listener,
        vec![(http_reply("201 Created", &ok_body), 0)],
    ));

    let ok = register_dynamic_client(&reg_ep, &base, &req, 1_000)
        .await
        .expect("registration succeeds");
    assert_eq!(ok.client_id, "reg-123");
    srv.await.expect("server task finishes");

    let dl = Instant::now() + Duration::from_secs(5);
    let noop_dns = |_h: String, _p: u16| async { Ok(vec![]) };
    assert!(register_dynamic_client_with(
        "http://evil.example/register",
        "https://mcp.example.com",
        &req,
        1_000,
        dl,
        1024,
        noop_dns,
    )
    .await
    .is_err());
}

#[tokio::test]
async fn async_dynamic_registration_rejects_redirects_errors_and_timeouts() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("local addr"));
    let reg_ep = format!("{base}/register");
    let req = DynamicClientRegistrationRequest::public_pkce(
        "Reformed Agent",
        vec!["http://127.0.0.1:4321/cb".into()],
    );
    let redir = "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1/x\r\nContent-Length: 0\r\n\r\n";
    let bad_400 = http_reply("400 Bad Request", r#"{"error":"invalid_client_metadata"}"#);
    let srv = tokio::spawn(serve_registration_replies(
        listener,
        vec![
            (redir.to_string(), 0),
            (bad_400, 0),
            (http_reply("200 OK", "not-json"), 0),
            (http_reply("200 OK", "{}"), 250),
        ],
    ));
    let dl = Instant::now() + Duration::from_secs(5);
    let noop_dns = |_h: String, _p: u16| async { Ok(vec![]) };
    for expected in ["redirect rejected", "400 Bad Request", "Failed to parse"] {
        let err = register_dynamic_client_with(&reg_ep, &base, &req, 1_000, dl, 1024, noop_dns)
            .await
            .expect_err("expected registration failure");
        assert!(
            matches!(&err, McpError::Auth(m) if m.contains(expected) && !m.contains("invalid_client_metadata"))
        );
    }
    let short_dl = Instant::now() + Duration::from_millis(80);
    let to_err =
        register_dynamic_client_with(&reg_ep, &base, &req, 1_000, short_dl, 1024, noop_dns)
            .await
            .expect_err("expected timeout");
    assert!(matches!(&to_err, McpError::Auth(m) if m.contains("timed out")));
    srv.await.expect("server finishes");
    assert!(
        register_dynamic_client_with(&reg_ep, &base, &req, 1_000, dl, 1024, noop_dns)
            .await
            .is_err()
    );
}
