// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::path::PathBuf;
use std::time::Duration;

use hermes_core::AgentError;
use tokio::net::TcpListener;

use super::super::super::{McpAuthLookup, MCP_AUTH_FILENAME};
use super::super::{extract_probe_bound_token, probe_mcp_http_server_in, ProbeConfigScope};
use super::{
    lock_probe_env, managed_scope, probe_api, probe_scoped, spawn_capture, write_server_yaml,
    LIVE_ENV_CHILD,
};

#[tokio::test]
async fn probe_reads_gateway_json_and_ignores_unrelated_yaml_fields() {
    let _env = lock_probe_env().await;
    std::env::set_var("HERMES_TEST_PROBE_KEY", "expanded-val");
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_path = dir.path().join(MCP_AUTH_FILENAME);

    let (addr1, srv1) = spawn_capture().await;
    let url1 = format!("http://{addr1}/mcp");
    let gw = serde_json::json!({
        "mcp_servers": [{ "name": "api", "url": url1, "headers": { "x-json": "${HERMES_TEST_PROBE_KEY}" } }]
    });
    tokio::fs::write(dir.path().join("gateway.json"), gw.to_string())
        .await
        .expect("gateway.json");
    tokio::fs::write(dir.path().join("config.yaml"), "model: other\n")
        .await
        .expect("config.yaml");
    tokio::fs::write(dir.path().join("cli-config.yaml"), "~\n")
        .await
        .expect("cli-config.yaml");
    probe_api(dir.path(), &auth_path, &url1)
        .await
        .expect("gateway.json probe");
    let head1 = srv1.await.expect("srv1");
    assert!(
        head1.contains("\r\nx-json: ${hermes_test_probe_key}\r\n"),
        "{head1}"
    );

    let (addr2, srv2) = spawn_capture().await;
    let url2 = format!("http://{addr2}/mcp");
    let yaml = format!(
        "unrelated_invalid_key: true\nmcp_servers:\n  - name: api\n    url: \"{url2}\"\n    headers:\n      x-yaml: \"${{HERMES_TEST_PROBE_KEY}}\"\n"
    );
    tokio::fs::write(dir.path().join("config.yaml"), yaml)
        .await
        .expect("override yaml");
    probe_api(dir.path(), &auth_path, &url2)
        .await
        .expect("yaml override");
    let head2 = srv2.await.expect("srv2");
    assert!(head2.contains("\r\nx-yaml: expanded-val\r\n"), "{head2}");
    assert!(!head2.contains("x-json:"), "{head2}");
}

#[tokio::test]
async fn probe_managed_layer_supports_merge_keys_without_double_expansion() {
    let _env = lock_probe_env().await;
    std::env::set_var("HERMES_TEST_PROBE_KEY", "${HERMES_TEST_INNER}");
    std::env::set_var("HERMES_TEST_INNER", "must-not-expand");
    let dir = tempfile::tempdir().expect("tempdir");
    let managed = dir.path().join("managed");
    tokio::fs::create_dir_all(&managed).await.expect("mkdir");
    let auth_path = dir.path().join(MCP_AUTH_FILENAME);

    let (addr, srv) = spawn_capture().await;
    let url = format!("http://{addr}/mcp");
    let managed_yaml = format!(
        "base: &base\n  headers:\n    x-layer: \"${{HERMES_TEST_PROBE_KEY}}\"\nmcp_servers:\n  - name: api\n    url: \"{url}\"\n    <<: *base\n"
    );
    tokio::fs::write(managed.join("config.yaml"), managed_yaml)
        .await
        .expect("managed yaml");
    let scope1 = managed_scope(&managed, false);
    probe_scoped(dir.path(), &auth_path, &url, true, scope1)
        .await
        .expect("managed probe");
    let head = srv.await.expect("srv");
    assert!(
        head.contains("\r\nx-layer: ${hermes_test_inner}\r\n") && !head.contains("must-not-expand"),
        "{head}"
    );

    let (addr2, srv2) = spawn_capture().await;
    let url2 = format!("http://{addr2}/mcp");
    let hdr = "      x-user: from-user\n";
    write_server_yaml(dir.path(), "config.yaml", "api", &url2, hdr).await;
    tokio::fs::write(managed.join("config.yaml"), "  \n")
        .await
        .expect("empty managed");
    let scope2 = managed_scope(&managed, false);
    probe_scoped(dir.path(), &auth_path, &url2, true, scope2)
        .await
        .expect("empty managed keeps user");
    let head2 = srv2.await.expect("srv2");
    assert!(head2.contains("\r\nx-user: from-user\r\n"), "{head2}");
}

#[tokio::test]
async fn probe_rejects_bad_managed_dir_states() {
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_path = dir.path().join(MCP_AUTH_FILENAME);
    let file_path = dir.path().join("not-a-dir");
    tokio::fs::write(&file_path, "x").await.expect("file");
    let env_scope = |p: PathBuf| ProbeConfigScope {
        ignore_user_config: false,
        managed_dir_env: Some(p.into_os_string()),
        managed_scope_dir: None,
    };
    let ok_dirs = [
        PathBuf::from(""),
        dir.path().join("missing").join("nested"),
        PathBuf::from("nonexistent-rel-managed-dir-1633"),
    ];
    for ok_dir in ok_dirs {
        let (addr, srv) = spawn_capture().await;
        let url = format!("http://{addr}/mcp");
        probe_scoped(dir.path(), &auth_path, &url, true, env_scope(ok_dir))
            .await
            .expect("empty or missing managed dir allowed");
        let _ = srv.await.expect("srv");
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/mcp", listener.local_addr().expect("addr"));
    for bad_dir in [
        file_path.clone(),
        file_path.join("child"),
        PathBuf::from("x".repeat(300)),
    ] {
        let err = probe_scoped(dir.path(), &auth_path, &url, true, env_scope(bad_dir))
            .await
            .expect_err("bad managed dir must fail closed");
        assert!(matches!(err, AgentError::Config(_)), "{err}");
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err(),
        "bad managed dir must not open a socket"
    );
}

#[tokio::test]
async fn probe_allows_empty_or_null_gateway_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_path = dir.path().join(MCP_AUTH_FILENAME);
    for ok_json in ["{}", r#"{"mcp_servers":null}"#] {
        let (addr, srv) = spawn_capture().await;
        let url = format!("http://{addr}/mcp");
        tokio::fs::write(dir.path().join("gateway.json"), ok_json)
            .await
            .expect("ok json");
        probe_api(dir.path(), &auth_path, &url)
            .await
            .expect("empty or null json ok");
        let _ = srv.await.expect("srv");
    }
}

#[tokio::test]
async fn probe_rejects_bad_json_yaml_and_managed_documents() {
    let dir = tempfile::tempdir().expect("tempdir");
    let managed = dir.path().join("managed");
    tokio::fs::create_dir_all(&managed).await.expect("mkdir");
    let auth_path = dir.path().join(MCP_AUTH_FILENAME);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/mcp", listener.local_addr().expect("addr"));
    for (file, body) in [
        ("gateway.json", "{"),
        ("gateway.json", "[]"),
        ("gateway.json", r#"{"mcp_servers":"bad"}"#),
        ("config.yaml", "- a list\n"),
        ("config.yaml", "mcp_servers: \"bad\"\n"),
    ] {
        tokio::fs::write(dir.path().join("gateway.json"), "{}")
            .await
            .expect("reset");
        tokio::fs::write(dir.path().join(file), body)
            .await
            .expect("write bad");
        let err = probe_api(dir.path(), &auth_path, &url)
            .await
            .expect_err("bad config must fail closed");
        assert!(matches!(err, AgentError::Config(_)), "{file}: {body}");
    }
    tokio::fs::remove_file(dir.path().join("config.yaml"))
        .await
        .expect("rm cfg");
    for body in ["mcp_servers: [unclosed", "mcp_servers: \"bad\"\n"] {
        tokio::fs::write(managed.join("config.yaml"), body)
            .await
            .expect("bad managed");
        let scope = managed_scope(&managed, false);
        let err = probe_scoped(dir.path(), &auth_path, &url, true, scope)
            .await
            .expect_err("bad managed config must fail closed");
        assert!(matches!(err, AgentError::Config(_)), "{body}");
    }
}

async fn run_probe_live_env_child() {
    let dir = tempfile::tempdir().expect("tempdir");
    let empty_managed = tempfile::tempdir().expect("empty managed");
    let managed = dir.path().join("managed");
    tokio::fs::create_dir_all(&managed).await.expect("mkdir");
    let auth_path = dir.path().join(MCP_AUTH_FILENAME);

    std::env::set_var("HERMES_MANAGED_DIR", empty_managed.path());
    std::env::set_var("HERMES_IGNORE_USER_CONFIG", "1");
    let (addr1, srv1) = spawn_capture().await;
    let url1 = format!("http://{addr1}/mcp");
    let user_hdr = "      x-user: withheld\n";
    write_server_yaml(dir.path(), "config.yaml", "api", &url1, user_hdr).await;
    probe_mcp_http_server_in(dir.path(), &auth_path, "api", &url1, true)
        .await
        .expect("ignore user live env");
    let head1 = srv1.await.expect("srv1");
    assert!(!head1.contains("x-user:"), "{head1}");

    std::env::remove_var("HERMES_IGNORE_USER_CONFIG");
    std::env::set_var("HERMES_MANAGED_DIR", &managed);
    let (addr2, srv2) = spawn_capture().await;
    let url2 = format!("http://{addr2}/mcp");
    let cli_hdr = "      x-layer: from-cli\n";
    let mng_hdr = "      x-layer: from-managed\n";
    write_server_yaml(dir.path(), "cli-config.yaml", "api", &url2, cli_hdr).await;
    write_server_yaml(&managed, "config.yaml", "api", &url2, mng_hdr).await;
    probe_mcp_http_server_in(dir.path(), &auth_path, "api", &url2, true)
        .await
        .expect("managed over cli live env");
    let head2 = srv2.await.expect("srv2");
    assert!(
        head2.contains("\r\nx-layer: from-managed\r\n") && !head2.contains("from-cli"),
        "{head2}"
    );

    let file_path = dir.path().join("not-a-dir");
    tokio::fs::write(&file_path, "x").await.expect("file");
    std::env::set_var("HERMES_MANAGED_DIR", &file_path);
    let err = probe_mcp_http_server_in(dir.path(), &auth_path, "api", &url2, true)
        .await
        .expect_err("bad managed dir live env must fail closed");
    assert!(matches!(err, AgentError::Config(_)), "{err}");
}

#[tokio::test]
async fn probe_live_env_reads_managed_dir_and_ignore_user_config() {
    if std::env::var_os(LIVE_ENV_CHILD).is_some() {
        run_probe_live_env_child().await;
        return;
    }
    let module = module_path!().split_once("::").expect("mod").1;
    let filter = format!("{module}::probe_live_env_reads_managed_dir_and_ignore_user_config");
    let out = tokio::time::timeout(
        Duration::from_secs(30),
        tokio::process::Command::new(std::env::current_exe().expect("exe"))
            .args(["--exact", &filter, "--test-threads=1", "--nocapture"])
            .kill_on_drop(true)
            .env(LIVE_ENV_CHILD, "1")
            .output(),
    )
    .await
    .expect("child test timeout")
    .expect("spawn child test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "{stdout}{stderr}"
    );
}

#[test]
fn extract_probe_bound_token_handles_bound_refused_and_error() {
    assert_eq!(
        extract_probe_bound_token(
            "api",
            Ok(McpAuthLookup::Bound {
                token: "tok".into(),
                server_url: "https://example.invalid/mcp".into(),
            })
        ),
        Some("tok".into()),
        "bound lookup must return token"
    );
    assert_eq!(
        extract_probe_bound_token("api", Ok(McpAuthLookup::Missing)),
        None,
        "missing lookup must return None"
    );
    assert_eq!(
        extract_probe_bound_token("api", Ok(McpAuthLookup::UnboundLegacy)),
        None,
        "unbound legacy lookup must return None"
    );
    assert_eq!(
        extract_probe_bound_token("api", Err(AgentError::Config("bad".into()))),
        None,
        "error lookup must return None"
    );
}
