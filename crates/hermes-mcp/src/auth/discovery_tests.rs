use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::time::Instant;

use super::discovery::discover_authorization_server_metadata_with;
use super::discovery::discover_protected_resource_metadata_with;
use super::discovery::fetch_first_metadata;
use super::discovery::parse_candidate_urls;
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

fn sample_as_metadata() -> AuthorizationServerMetadata {
    AuthorizationServerMetadata {
        issuer: "https://auth.example.com/tenant".to_string(),
        authorization_endpoint: Some("https://auth.example.com/authorize".to_string()),
        token_endpoint: "https://auth.example.com/token".to_string(),
        registration_endpoint: Some("https://auth.example.com/register".to_string()),
        code_challenge_methods_supported: vec!["S256".to_string()],
        scopes_supported: vec!["read".to_string()],
        grant_types_supported: vec!["authorization_code".to_string()],
        response_types_supported: vec!["code".to_string()],
    }
}

#[test]
fn protected_resource_candidates_preserve_the_resource_query() {
    let urls =
        protected_resource_metadata_urls("https://mcp.example.com/a%2Fb?tenant=a%2Fb&tenant=+")
            .expect("valid query");
    assert_eq!(urls.len(), 2);
    assert_eq!(
        urls[0].path(),
        "/.well-known/oauth-protected-resource/a%2Fb"
    );
    assert_eq!(urls[1].path(), "/.well-known/oauth-protected-resource");
    for url in urls {
        assert_eq!(url.query(), Some("tenant=a%2Fb&tenant=+"));
    }
    let root = protected_resource_metadata_urls("https://mcp.example.com/?").unwrap();
    assert_eq!(root[0].query(), Some(""));
}

#[test]
fn discovery_url_resolution_follows_rfc9728_and_rfc8414_and_blocks_ssrf() {
    let pr_path =
        protected_resource_metadata_urls("https://mcp.example.com/api/v1/").expect("PR path URLs");
    assert_eq!(
        pr_path.iter().map(reqwest::Url::as_str).collect::<Vec<_>>(),
        vec![
            "https://mcp.example.com/.well-known/oauth-protected-resource/api/v1",
            "https://mcp.example.com/.well-known/oauth-protected-resource",
        ]
    );
    let pr_root =
        protected_resource_metadata_urls("https://mcp.example.com/").expect("PR root URLs");
    assert_eq!(
        pr_root.iter().map(reqwest::Url::as_str).collect::<Vec<_>>(),
        vec!["https://mcp.example.com/.well-known/oauth-protected-resource"]
    );
    assert!(protected_resource_metadata_urls("http://mcp.example.com/api").is_err());
    assert!(protected_resource_metadata_urls("https://169.254.169.254/api").is_err());

    let as_path = authorization_server_metadata_urls(
        "https://auth.example.com/tenant/",
        "https://mcp.example.com/api",
    )
    .expect("AS path URLs");
    assert_eq!(
        as_path.iter().map(reqwest::Url::as_str).collect::<Vec<_>>(),
        vec![
            "https://auth.example.com/.well-known/oauth-authorization-server/tenant",
            "https://auth.example.com/.well-known/openid-configuration/tenant",
            "https://auth.example.com/tenant/.well-known/openid-configuration",
        ]
    );
    let as_root =
        authorization_server_metadata_urls("https://auth.example.com", "https://mcp.example.com")
            .expect("AS root URLs");
    assert_eq!(as_root.len(), 2);
    assert!(
        authorization_server_metadata_urls("http://127.0.0.1:8080", "https://mcp.example.com")
            .is_err()
    );
    assert!(parse_candidate_urls(&["not a valid url".to_string()]).is_err());
}

#[test]
fn protected_resource_metadata_blocks_origin_mismatch_and_ssrf_issuers() {
    let pr = ProtectedResourceMetadata {
        resource: "https://mcp.example.com/api".to_string(),
        authorization_servers: vec![
            "https://auth1.example.com".to_string(),
            "https://auth2.example.com/tenant".to_string(),
        ],
        scopes_supported: vec!["mcp:read".to_string()],
        bearer_methods_supported: vec!["header".to_string()],
    };
    assert_eq!(
        pr.validate_for_server("https://mcp.example.com/api")
            .expect("valid protected resource metadata")
            .as_str(),
        "https://auth1.example.com/"
    );

    for resource in [
        "https://other.example.com/api",
        "https://mcp.example.com/other",
        "https://MCP.EXAMPLE.COM:443/api",
    ] {
        let wrong_res = ProtectedResourceMetadata {
            resource: resource.into(),
            ..pr.clone()
        };
        assert!(wrong_res
            .validate_for_server("https://mcp.example.com/api")
            .is_err());
    }

    let empty_as = ProtectedResourceMetadata {
        authorization_servers: vec![],
        ..pr.clone()
    };
    assert!(empty_as
        .validate_for_server("https://mcp.example.com/api")
        .is_err());

    let ssrf_second = ProtectedResourceMetadata {
        authorization_servers: vec![
            "https://auth1.example.com".to_string(),
            "http://127.0.0.1:8080".to_string(),
        ],
        ..pr
    };
    assert!(ssrf_second
        .validate_for_server("https://mcp.example.com/api")
        .is_err());
}

#[test]
fn authorization_server_metadata_blocks_mixup_weak_pkce_and_ssrf_endpoints() {
    let as_meta = sample_as_metadata();
    let validated = as_meta
        .validate_for_issuer("https://auth.example.com/tenant", "https://mcp.example.com")
        .expect("valid AS metadata");
    assert_eq!(validated.issuer, "https://auth.example.com/tenant");
    assert!(validated.authorization_endpoint.is_some());
    assert!(validated.registration_endpoint.is_some());

    let mut non_interactive = as_meta.clone();
    non_interactive.authorization_endpoint = None;
    non_interactive.registration_endpoint = None;
    non_interactive.code_challenge_methods_supported.clear();
    assert!(non_interactive
        .validate_for_issuer("https://auth.example.com/tenant", "https://mcp.example.com")
        .is_ok());

    let bad_cases: [fn(&mut AuthorizationServerMetadata); 8] = [
        |m| m.issuer = "https://auth.example.com/tenant/".into(),
        |m| m.issuer = "https://evil.example.com/tenant".into(),
        |m| m.code_challenge_methods_supported = vec!["plain".into()],
        |m| m.code_challenge_methods_supported.clear(),
        |m| {
            m.authorization_endpoint = None;
            m.code_challenge_methods_supported = vec!["plain".into()];
        },
        |m| m.token_endpoint = "https://10.0.0.1/token".into(),
        |m| m.authorization_endpoint = Some("http://127.0.0.1:8080/auth".into()),
        |m| m.registration_endpoint = Some("https://idp.internal/register".into()),
    ];
    for mutate in bad_cases {
        let mut candidate = as_meta.clone();
        mutate(&mut candidate);
        assert!(candidate
            .validate_for_issuer("https://auth.example.com/tenant", "https://mcp.example.com")
            .is_err());
    }
}

#[test]
fn discovery_debug_omits_endpoint_queries_and_state() {
    let mut meta = sample_as_metadata();
    meta.token_endpoint.push_str("?key=fixture-query");
    let validated = meta
        .validate_for_issuer(&meta.issuer, "https://mcp.example.com")
        .unwrap();
    let resource = ProtectedResourceMetadata {
        resource: "https://mcp.example.com?key=fixture-query".into(),
        authorization_servers: vec![meta.issuer.clone()],
        scopes_supported: vec![],
        bearer_methods_supported: vec![],
    };
    let pkce = PkcePair::generate();
    let params = AuthorizationUrlParams {
        server_url: &resource.resource,
        authorization_endpoint: "https://auth.example.com/authorize?key=fixture-query",
        client_id: "client",
        redirect_uri: "https://app.example.com/callback",
        pkce: &pkce,
        state: "fixture-state",
        scopes: &[],
    };
    let text = format!("{meta:?} {validated:?} {resource:?} {params:?}");
    for label in [
        "AuthorizationServerMetadata",
        "ValidatedAuthorizationServer",
        "ProtectedResourceMetadata",
        "AuthorizationUrlParams",
    ] {
        assert!(text.contains(label), "missing {label}");
    }
    assert!(!text.contains("fixture-query"));
    assert!(!text.contains("fixture-state"));
}

#[test]
fn build_authorization_url_enforces_pkce_s256_and_resource() {
    let pkce = PkcePair::from_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk")
        .expect("valid verifier");
    let scopes = vec!["read".to_string(), "write".to_string()];
    let url = build_authorization_url(&AuthorizationUrlParams {
        server_url: "https://mcp.example.com/api",
        authorization_endpoint: "https://auth.example.com/authorize?tenant=acme",
        client_id: "client-1",
        redirect_uri: "http://127.0.0.1:80/callback",
        pkce: &pkce,
        state: "state-xyz",
        scopes: &scopes,
    })
    .expect("build authorization URL");
    let pairs: BTreeMap<String, String> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(pairs.get("response_type").map(String::as_str), Some("code"));
    assert_eq!(pairs["redirect_uri"], "http://127.0.0.1:80/callback");
    assert_eq!(
        pairs.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(
        pairs.get("code_challenge").map(String::as_str),
        Some(pkce.challenge())
    );
    assert_eq!(
        pairs.get("resource").map(String::as_str),
        Some("https://mcp.example.com/api")
    );
    assert_eq!(pairs.get("scope").map(String::as_str), Some("read write"));
    assert_eq!(pairs.get("tenant").map(String::as_str), Some("acme"));
}

#[test]
fn build_authorization_url_handles_empty_scopes_and_blocks_collisions() {
    let pkce = PkcePair::from_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk")
        .expect("valid verifier");
    let no_scope = build_authorization_url(&AuthorizationUrlParams {
        server_url: "https://mcp.example.com",
        authorization_endpoint: "https://auth.example.com/authorize",
        client_id: "client-1",
        redirect_uri: "https://app.example.com/callback",
        pkce: &pkce,
        state: "state-xyz",
        scopes: &[],
    })
    .expect("build authorization URL without scopes");
    assert!(!no_scope.as_str().contains("scope="));
    assert!(no_scope
        .query_pairs()
        .any(|(k, v)| k == "resource" && v == "https://mcp.example.com"));

    for (endpoint, state) in [
        ("http://evil.example/authorize", "ok"),
        ("http://127.0.0.1:8080/authorize", "ok"),
        ("https://auth.example.com/authorize?state=injected", "ok"),
        ("https://auth.example.com/authorize", "   "),
    ] {
        let res = build_authorization_url(&AuthorizationUrlParams {
            server_url: "https://mcp.example.com/api",
            authorization_endpoint: endpoint,
            client_id: "client-1",
            redirect_uri: "http://127.0.0.1:43210/callback",
            pkce: &pkce,
            state,
            scopes: &[],
        });
        assert!(res.is_err());
    }
}

async fn serve_sequence(listener: TcpListener, replies: Vec<(String, u64)>) {
    for (reply, sleep_ms) in replies {
        let (mut s, _) = listener.accept().await.expect("accept test request");
        let _ = read_request_head(&mut s).await;
        if sleep_ms > 0 {
            tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
        }
        let _ = s.write_all(reply.as_bytes()).await;
    }
}

#[tokio::test]
async fn public_discovery_uses_a_live_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let body = json!({"resource": base, "authorization_servers": [base]}).to_string();
    let server = tokio::spawn(serve_sequence(
        listener,
        vec![(http_reply("200 OK", &body), 0)],
    ));
    let metadata = discover_protected_resource_metadata(&base).await.unwrap();
    assert_eq!(metadata.resource, base);
    server.await.unwrap();
}

#[tokio::test]
async fn async_discovery_falls_back_across_well_known_candidates_and_oversized_404() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("read local addr");
    let base = format!("http://{addr}");
    let server_url = format!("{base}/mcp");
    let issuer_url = format!("{base}/auth");
    let pr_json =
        json!({"resource": server_url, "authorization_servers": [issuer_url]}).to_string();
    let as_json = json!({
        "issuer": issuer_url,
        "token_endpoint": format!("{base}/token"),
        "code_challenge_methods_supported": ["S256"]
    })
    .to_string();
    let big_404 = "x".repeat(2048);

    let srv = tokio::spawn(serve_sequence(
        listener,
        vec![
            (http_reply("404 Not Found", &big_404), 0),
            (http_reply("200 OK", &pr_json), 0),
            (http_reply("404 Not Found", "{}"), 0),
            (http_reply("200 OK", &as_json), 0),
        ],
    ));

    let dl = Instant::now() + Duration::from_secs(5);
    let noop_dns = |_h: String, _p: u16| async { Ok(vec![]) };
    let pr = discover_protected_resource_metadata_with(&server_url, dl, 256, noop_dns)
        .await
        .expect("fallback past oversized 404 succeeds");
    assert_eq!(pr.authorization_servers, vec![issuer_url.clone()]);
    let as_meta = discover_authorization_server_metadata(&issuer_url, &server_url)
        .await
        .expect("AS metadata discovery succeeds");
    assert_eq!(as_meta.token_endpoint.as_str(), format!("{base}/token"));
    srv.await.expect("server task finishes");
}

#[tokio::test]
async fn async_discovery_rejects_redirects_malformed_json_404_and_timeouts() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("read local addr");
    let base = format!("http://{addr}");
    let redir =
        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1/other\r\nContent-Length: 0\r\n\r\n";
    let srv = tokio::spawn(serve_sequence(
        listener,
        vec![
            (redir.to_string(), 0),
            (http_reply("200 OK", "not-json"), 0),
            (http_reply("404 Not Found", "{}"), 0),
            (http_reply("200 OK", "{}"), 250),
        ],
    ));

    let dl = Instant::now() + Duration::from_secs(5);
    let noop_dns = |_h: String, _p: u16| async { Ok(vec![]) };
    for expected in ["redirect rejected", "Failed to parse", "last status 404"] {
        let err = discover_protected_resource_metadata_with(&base, dl, 1024, noop_dns)
            .await
            .expect_err("expected discovery failure");
        assert!(
            matches!(&err, McpError::Auth(m) if m.contains(expected)),
            "{err}"
        );
    }
    let short_dl = Instant::now() + Duration::from_millis(80);
    let err_to = discover_protected_resource_metadata_with(&base, short_dl, 1024, noop_dns)
        .await
        .expect_err("expected discovery timeout");
    assert!(matches!(&err_to, McpError::Auth(m) if m.contains("timed out")));

    let empty = fetch_first_metadata::<ProtectedResourceMetadata, _, _>(&[], dl, 1024, noop_dns)
        .await
        .expect_err("empty candidate list fails");
    assert!(matches!(&empty, McpError::Auth(m) if m.contains("no metadata endpoints")));
    srv.await.expect("server task finishes");

    assert!(discover_protected_resource_metadata(&base).await.is_err());
    assert!(
        discover_authorization_server_metadata_with(&base, &base, dl, 1024, noop_dns)
            .await
            .is_err()
    );
}
