// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::path::Path;
use std::time::Duration;

use hermes_core::AgentError;
use tokio::net::TcpListener;

use super::super::{store_mcp_auth_token, MCP_AUTH_FILENAME};
use super::{probe_http, probe_mcp_http_server_with_client, ProbeConfigScope};
use crate::commands::mcp_auth_cli_tests::{
    isolated_mcp_test_env, spawn_auth_capture_server, spawn_capture,
};

#[path = "mcp_auth_probe_headers_edge_tests.rs"]
mod edge_tests;

const LIVE_ENV_CHILD: &str = "HERMES_TEST_PROBE_LIVE_ENV_CHILD";

fn managed_scope(managed: &Path, ignore_user_config: bool) -> ProbeConfigScope {
    ProbeConfigScope {
        ignore_user_config,
        managed_dir_env: Some(managed.as_os_str().to_os_string()),
        managed_scope_dir: Some(managed.to_path_buf()),
    }
}

async fn probe_scoped(
    dir: &Path,
    url: &str,
    allow_auth: bool,
    scope: ProbeConfigScope,
) -> Result<(), AgentError> {
    let auth = dir.join(MCP_AUTH_FILENAME);
    probe_http(dir, &auth, "api", url, allow_auth, Some(scope), None).await
}

async fn probe_api(dir: &Path, url: &str) -> Result<(), AgentError> {
    probe_scoped(dir, url, true, ProbeConfigScope::default()).await
}

async fn assert_no_request(listener: TcpListener) {
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err(),
        "invalid settings must not open a socket"
    );
}

async fn write_server_yaml(dir: &Path, file: &str, name: &str, url: &str, headers: &str) {
    let body =
        format!("mcp_servers:\n  - name: {name}\n    url: \"{url}\"\n    headers:\n{headers}");
    tokio::fs::write(dir.join(file), body)
        .await
        .expect("write yaml");
}

#[tokio::test]
async fn probe_sends_expanded_headers_and_respects_null_cli_layer() {
    let _env = isolated_mcp_test_env().await;
    std::env::set_var("HERMES_TEST_PROBE_KEY", "Expanded-Val-1");

    let dir = tempfile::tempdir().expect("tempdir");
    let (url, server) = spawn_auth_capture_server().await;
    let hdr = "      x-api-key: \"${HERMES_TEST_PROBE_KEY}\"\n";
    write_server_yaml(dir.path(), "config.yaml", "api", &url, hdr).await;
    tokio::fs::write(dir.path().join("cli-config.yaml"), "mcp_servers: null\n")
        .await
        .expect("write cli-config");
    probe_api(dir.path(), &url).await.expect("probe ok");
    let head = server.await.expect("server");
    assert!(head.contains("\r\nx-api-key: Expanded-Val-1\r\n"), "{head}");
}

#[tokio::test]
async fn probe_supports_cli_override_and_managed_precedence_for_same_url() {
    let dir = tempfile::tempdir().expect("tempdir");
    let managed = dir.path().join("managed");
    tokio::fs::create_dir_all(&managed).await.expect("mkdir");
    tokio::fs::write(dir.path().join("config.yaml"), "mcp_servers: []\n")
        .await
        .expect("cfg");

    let (url1, srv1) = spawn_auth_capture_server().await;
    let cli_hdr = "      x-layer: from-cli\n";
    write_server_yaml(dir.path(), "cli-config.yaml", "api", &url1, cli_hdr).await;
    probe_api(dir.path(), &url1).await.expect("cli layer probe");
    let head1 = srv1.await.expect("srv1");
    assert!(head1.contains("\r\nx-layer: from-cli\r\n"), "{head1}");

    let (url2, srv2) = spawn_auth_capture_server().await;
    write_server_yaml(dir.path(), "cli-config.yaml", "api", &url2, cli_hdr).await;
    let mng_hdr = "      x-layer: from-managed\n";
    write_server_yaml(&managed, "config.yaml", "api", &url2, mng_hdr).await;
    let scope = managed_scope(&managed, false);
    probe_scoped(dir.path(), &url2, true, scope)
        .await
        .expect("managed over cli probe");
    let head2 = srv2.await.expect("srv2");
    assert!(
        head2.contains("\r\nx-layer: from-managed\r\n") && !head2.contains("from-cli"),
        "{head2}"
    );
}

#[tokio::test]
async fn probe_ignore_user_config_withholds_user_headers_and_ignores_bad_yaml() {
    let dir = tempfile::tempdir().expect("tempdir");
    let managed = dir.path().join("managed");
    tokio::fs::create_dir_all(&managed).await.expect("mkdir");

    let (url1, srv1) = spawn_auth_capture_server().await;
    let hdr = "      x-user: withheld\n";
    write_server_yaml(dir.path(), "config.yaml", "api", &url1, hdr).await;
    let scope1 = managed_scope(&managed, true);
    probe_scoped(dir.path(), &url1, true, scope1)
        .await
        .expect("ignore user config probe");
    let head1 = srv1.await.expect("srv1");
    assert!(
        !head1.contains("x-user:") && !head1.contains("withheld"),
        "{head1}"
    );

    let (url2, srv2) = spawn_auth_capture_server().await;
    tokio::fs::write(dir.path().join("config.yaml"), "mcp_servers: [unclosed")
        .await
        .expect("corrupt user yaml");
    let scope2 = managed_scope(&managed, true);
    probe_scoped(dir.path(), &url2, true, scope2)
        .await
        .expect("corrupt user yaml ignored");
    let head2 = srv2.await.expect("srv2");
    assert!(head2.contains("GET /mcp "), "{head2}");
}

#[tokio::test]
async fn probe_withholds_headers_for_disabled_and_url_mismatch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_path = dir.path().join(MCP_AUTH_FILENAME);
    let secret = "hdr-secret-guard";
    let hdr = format!("      x-api-key: \"{secret}\"\n");

    let (url_dis, srv_dis) = spawn_auth_capture_server().await;
    write_server_yaml(dir.path(), "config.yaml", "api", &url_dis, &hdr).await;
    store_mcp_auth_token(&auth_path, "api", "oauth-tok-dis", Some(&url_dis)).expect("bind");
    probe_scoped(dir.path(), &url_dis, false, ProbeConfigScope::default())
        .await
        .expect("disabled probe");
    let seen_dis = srv_dis.await.expect("srv_dis");
    assert!(
        !seen_dis.contains("x-api-key:") && !seen_dis.contains(secret),
        "{seen_dis}"
    );
    assert!(
        !seen_dis.contains("authorization:") && !seen_dis.contains("oauth-tok-dis"),
        "{seen_dis}"
    );

    let (addr_mm, srv_mm) = spawn_capture().await;
    let url_mm = format!("http://{addr_mm}/mcp/");
    let cfg_url = format!("http://{addr_mm}/mcp");
    write_server_yaml(dir.path(), "config.yaml", "api", &cfg_url, &hdr).await;
    probe_api(dir.path(), &url_mm)
        .await
        .expect("mismatch probe");
    let seen_mm = srv_mm.await.expect("srv_mm");
    assert!(
        !seen_mm.contains("x-api-key:") && !seen_mm.contains(secret),
        "{seen_mm}"
    );
}

#[tokio::test]
async fn probe_withholds_headers_for_another_name_at_the_same_url() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (url, server) = spawn_auth_capture_server().await;
    let hdr = "      x-tenant: other-tenant\n";
    write_server_yaml(dir.path(), "config.yaml", "other", &url, hdr).await;

    probe_api(dir.path(), &url)
        .await
        .expect("name mismatch probe");
    let seen = server.await.expect("server");
    assert!(!seen.contains("x-tenant:") && !seen.contains("other-tenant"));
}

#[tokio::test]
async fn probe_withholds_headers_for_non_loopback_plain_http() {
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_path = dir.path().join(MCP_AUTH_FILENAME);
    let (addr, server) = spawn_capture().await;
    let remote_url = format!("http://remote-mcp.invalid:{}/mcp", addr.port());
    let secret = "remote-hdr-secret";
    let hdr = format!("      x-api-key: \"{secret}\"\n");
    write_server_yaml(dir.path(), "config.yaml", "api", &remote_url, &hdr).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .resolve("remote-mcp.invalid", addr)
        .build()
        .expect("client");
    probe_mcp_http_server_with_client(&client, &auth_path, "api", &remote_url)
        .await
        .expect("remote probe");
    let seen = server.await.expect("server");
    assert!(
        !seen.contains("x-api-key:") && !seen.contains(secret),
        "{seen}"
    );
}

#[tokio::test]
async fn probe_oauth_token_overrides_configured_authorization_without_duplicate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_path = dir.path().join(MCP_AUTH_FILENAME);

    let (url1, srv1) = spawn_auth_capture_server().await;
    let hdr1 = concat!(
        "      authorization: \"Bearer cfg-tok-1\"\n",
        "      McP-Protocol-Version: ignored-override\n",
        "      x-consumer-api-key: \"ck-1\"\n",
    );
    write_server_yaml(dir.path(), "config.yaml", "api", &url1, hdr1).await;
    store_mcp_auth_token(&auth_path, "api", "oAuth-Tok-1", Some(&url1)).expect("bind");
    probe_api(dir.path(), &url1).await.expect("oauth wins");
    let head1 = srv1.await.expect("srv1");
    assert!(!head1.contains("mcp-protocol-version:") && !head1.contains("ignored-override"));
    assert_eq!(head1.matches("\r\nauthorization:").count(), 1, "{head1}");
    assert!(
        head1.contains("\r\nauthorization: Bearer oAuth-Tok-1\r\n"),
        "{head1}"
    );
    assert!(
        !head1.contains("cfg-tok-1") && head1.contains("\r\nx-consumer-api-key: ck-1\r\n"),
        "{head1}"
    );

    let (url2, srv2) = spawn_auth_capture_server().await;
    let hdr2 = "      Authorization: \"Bearer Cfg-Tok-2\"\n";
    write_server_yaml(dir.path(), "config.yaml", "api", &url2, hdr2).await;
    probe_api(dir.path(), &url2).await.expect("cfg auth sent");
    let head2 = srv2.await.expect("srv2");
    assert!(
        head2.contains("\r\nauthorization: Bearer Cfg-Tok-2\r\n"),
        "{head2}"
    );
}

#[tokio::test]
async fn probe_rejects_invalid_reserved_and_duplicate_headers_without_connecting() {
    let dir = tempfile::tempdir().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/mcp", listener.local_addr().expect("addr"));
    let secret = "sensitive-hdr-leak-check";
    let cases = [
        format!("      \"bad name\": \"{secret}\"\n"),
        format!("      x-key: \"{secret}\\r\\nx-evil: 1\"\n"),
        format!("      host: \"{secret}\"\n"),
        format!("      mcp-session-id: \"{secret}\"\n"),
        format!("      MCP-Protocol-Version: \"{secret}\\r\\nx-evil: 1\"\n"),
        format!("      X-Key: \"{secret}\"\n      x-key: \"other\"\n"),
        format!("      MCP-Protocol-Version: \"{secret}\"\n      mcp-protocol-version: other\n"),
    ];
    for hdr in cases {
        write_server_yaml(dir.path(), "config.yaml", "api", &url, &hdr).await;
        let err = probe_api(dir.path(), &url)
            .await
            .expect_err("invalid header must fail closed");
        assert!(matches!(err, AgentError::Config(_)), "{err}");
        assert!(!err.to_string().contains(secret), "{err}");
    }
    assert_no_request(listener).await;
}

#[tokio::test]
async fn probe_checks_the_header_limit_before_connecting() {
    let dir = tempfile::tempdir().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/mcp", listener.local_addr().expect("addr"));
    let mut headers = (0..64)
        .map(|i| (format!("x-field-{i}"), "fixture".to_owned()))
        .collect::<std::collections::BTreeMap<_, _>>();
    let full = super::build_probe_header_map(&headers, None).expect("at the limit");
    assert_eq!(full.len(), 64);

    headers.insert("x-extra".into(), "private-fixture".into());
    let cfg = serde_json::json!({
        "mcp_servers": [{"name": "api", "url": url, "headers": headers}]
    });
    tokio::fs::write(dir.path().join("gateway.json"), cfg.to_string())
        .await
        .expect("write config");
    let err = probe_api(dir.path(), &url)
        .await
        .expect_err("over the limit");
    assert!(matches!(&err, AgentError::Config(message) if message.contains("64")));
    assert!(!err.to_string().contains("private-fixture"));
    assert_no_request(listener).await;
}

#[tokio::test]
async fn probe_rejects_bad_config_without_leaking() {
    let dir = tempfile::tempdir().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/mcp", listener.local_addr().expect("addr"));
    let secret = "sensitive-cfg-leak-check";
    let bad_yaml = format!("mcp_servers: [unclosed {secret}");
    tokio::fs::write(dir.path().join("config.yaml"), bad_yaml)
        .await
        .expect("corrupt yaml");
    let err = probe_api(dir.path(), &url)
        .await
        .expect_err("corrupt config must fail closed");
    assert!(
        matches!(err, AgentError::Config(_)) && !err.to_string().contains(secret),
        "{err}"
    );

    assert!(err.to_string().contains("config.yaml"), "{err}");

    let cfg = dir.path().join("config.yaml");
    tokio::fs::remove_file(&cfg).await.expect("rm cfg");
    tokio::fs::create_dir(&cfg).await.expect("dir cfg");
    let err = probe_api(dir.path(), &url)
        .await
        .expect_err("unreadable config must fail closed");
    assert!(matches!(err, AgentError::Config(_)), "{err}");
    assert!(err.to_string().contains("config.yaml"), "{err}");
    assert_no_request(listener).await;
}

#[test]
fn invalid_bound_token_requests_sign_in_without_echoing_the_value() {
    let secret = "sensitive-cfg-leak-check";
    let bad_tok = format!("{secret}\r\n");
    let bad_tok_err =
        super::build_probe_header_map(&std::collections::BTreeMap::new(), Some(&bad_tok))
            .expect_err("invalid bound token must fail closed");
    assert!(
        matches!(bad_tok_err, AgentError::Config(_)) && !bad_tok_err.to_string().contains(secret),
        "{bad_tok_err}"
    );

    assert!(
        bad_tok_err.to_string().contains("reformed mcp login"),
        "{bad_tok_err}"
    );
}

#[test]
fn build_probe_header_map_marks_values_sensitive() {
    let mut configured = std::collections::BTreeMap::new();
    configured.insert("x-api-key".to_string(), "k1".to_string());
    configured.insert("authorization".to_string(), "Bearer old".to_string());
    let map = super::build_probe_header_map(&configured, Some("tok")).expect("header map");
    assert_eq!(map.len(), 2, "expected 2 merged probe headers");
    assert!(
        map.values().all(reqwest::header::HeaderValue::is_sensitive),
        "all built probe header values must be marked sensitive"
    );
    assert_eq!(
        map["authorization"], "Bearer tok",
        "bound OAuth token must override configured Authorization"
    );
}
