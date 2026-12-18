use std::fs;
use std::path::Path;

use hermes_core::AgentError;
use serde_json::{json, Value};

use crate::mcp_config::parse_mcp_config_json;

use super::super::mcp_auth::{
    resolve_bound_mcp_auth_token, store_mcp_auth_token, with_mcp_config_lock_in, McpAuthLookup,
    MCP_AUTH_FILENAME,
};
use super::super::{
    commit_mcp_login_token, handle_mcp_add, handle_mcp_login, handle_mcp_remove,
    has_ambiguous_login_env_key, mcp_login_env_key, prepare_mcp_login, resolve_login_env_token,
    McpCoreArgs,
};
use super::dynamic_token;

const AMBIGUOUS_ENV_CHILD: &str = "HERMES_CLI_MCP_AMBIGUOUS_LOGIN_CHILD";

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).expect("read json")).expect("parse json")
}

fn add_url_args(name: &str, url: &str) -> McpCoreArgs {
    McpCoreArgs {
        selected: None,
        name: Some(name.into()),
        server: None,
        url: Some(url.into()),
        command: None,
        parallel_tools: false,
    }
}

fn add_stdio_args(name: &str, command: &str) -> McpCoreArgs {
    McpCoreArgs {
        selected: None,
        name: Some(name.into()),
        server: None,
        url: None,
        command: Some(command.into()),
        parallel_tools: false,
    }
}

#[cfg(unix)]
fn create_dir_link(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).expect("unix dir symlink");
}

#[cfg(windows)]
fn create_dir_link(target: &Path, link: &Path) {
    let out = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("mklink /J");
    assert!(out.status.success(), "mklink failed: {out:?}");
}

#[test]
fn mcp_login_env_key_collision_fails_closed_and_allows_explicit_prompt() {
    assert_eq!(mcp_login_env_key("foo-bar"), "MCP_FOO_BAR_TOKEN");
    assert_eq!(mcp_login_env_key("foo_bar"), "MCP_FOO_BAR_TOKEN");
    let cfg = parse_mcp_config_json(
        &json!({
            "foo-bar": { "url": "https://a.example/mcp" },
            "foo_bar": { "url": "https://b.example/mcp" },
            "api": { "url": "https://c.example/mcp" },
            "API": { "url": "https://d.example/mcp" },
            "solo": { "url": "https://e.example/mcp" }
        })
        .to_string(),
    )
    .expect("parse colliding config");
    for colliding in ["foo-bar", "foo_bar", "api", "API"] {
        assert!(has_ambiguous_login_env_key(&cfg, colliding), "{colliding}");
    }
    assert!(!has_ambiguous_login_env_key(&cfg, "solo"), "unique server");

    let err = resolve_login_env_token("foo-bar", true, |_| Some("  secret-a  ".into()))
        .expect_err("ambiguous non-empty env var must fail closed");
    assert!(matches!(err, AgentError::Config(_)), "{err}");
    assert!(err.to_string().contains("ambiguous"), "{err}");
    assert!(!err.to_string().contains("secret-a"), "{err}");
    assert_eq!(resolve_login_env_token("foo-bar", true, |_| Some("   ".into())).expect("blank"), None);
    assert_eq!(resolve_login_env_token("foo-bar", true, |_| None).expect("unset"), None);
    assert_eq!(
        resolve_login_env_token("solo", false, |_| Some("  tok-solo  ".into())).expect("unique"),
        Some("tok-solo".into())
    );
    assert_eq!(resolve_login_env_token("solo", false, |_| Some(" ".into())).expect("blank"), None);
    let cred = format!("{}:{}", "demo-user", "demo-secret");
    let url_name = format!("https://{cred}@host.invalid/mcp?token=qtok99");
    let redacted = resolve_login_env_token(&url_name, true, |_| Some("tok".into())).expect_err("url");
    assert!(
        !redacted.to_string().contains("demo-secret") && !redacted.to_string().contains("qtok99")
    );
}

#[tokio::test]
async fn handle_mcp_login_rejects_ambiguous_env_var_end_to_end() {
    if std::env::var_os(AMBIGUOUS_ENV_CHILD).is_some() {
        let dir = tempfile::tempdir().expect("tempdir");
        let servers_path = dir.path().join("mcp_servers.json");
        fs::write(
            &servers_path,
            json!({
                "foo-bar": { "url": "https://a.example/mcp" },
                "foo_bar": { "url": "https://b.example/mcp" }
            })
            .to_string(),
        )
        .expect("write servers");
        let err = handle_mcp_login(dir.path(), Some("foo-bar".into()))
            .await
            .expect_err("handle_mcp_login must fail closed on ambiguous env var");
        assert!(err.to_string().contains("ambiguous"), "{err}");
        assert!(!dir.path().join(MCP_AUTH_FILENAME).exists());
        return;
    }

    let module = module_path!().split_once("::").expect("mod").1;
    let filter = format!("{module}::handle_mcp_login_rejects_ambiguous_env_var_end_to_end");
    let out = tokio::process::Command::new(std::env::current_exe().expect("exe"))
        .args(["--exact", &filter, "--test-threads=1", "--nocapture"])
        .env(AMBIGUOUS_ENV_CHILD, "1")
        .env("MCP_FOO_BAR_TOKEN", dynamic_token("colliding"))
        .output()
        .await
        .expect("run child");
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn mcp_login_commit_rejects_remove_and_readd_with_identical_url() {
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_path = dir.path().join(MCP_AUTH_FILENAME);
    let url = "https://reports-a.example/mcp";
    let (tok_stale, tok_fresh) = (dynamic_token("stale-after-remove"), dynamic_token("fresh"));

    let missing_err = prepare_mcp_login(dir.path(), "reports")
        .await
        .err()
        .expect("missing config must error");
    assert!(missing_err.to_string().contains("No MCP config found"));
    assert!(!dir.path().join(".mcp_servers.lock").exists());

    handle_mcp_add(dir.path(), add_url_args("reports", url)).await.expect("initial add");
    let prepared = prepare_mcp_login(dir.path(), "reports").await.expect("prepare");
    assert!(!prepared.ambiguous_env_key && prepared.generation == 1);

    handle_mcp_remove(dir.path(), Some("reports".into())).await.expect("remove");
    handle_mcp_add(dir.path(), add_url_args("reports", url)).await.expect("re-add");

    let stale_err = commit_mcp_login_token(
        dir.path(), "reports", tok_stale, prepared.server_url.clone(), prepared.generation,
    )
    .await
    .expect_err("re-added server must invalidate in-flight login");
    assert!(stale_err.to_string().contains("changed during login"), "{stale_err}");
    assert!(!auth_path.exists(), "stale login must not create auth file");

    let fresh = prepare_mcp_login(dir.path(), "reports").await.expect("fresh prepare");
    assert_eq!(fresh.generation, 3);
    commit_mcp_login_token(
        dir.path(), "reports", tok_fresh.clone(), fresh.server_url, fresh.generation,
    )
    .await
    .expect("fresh login commits");
    assert_eq!(
        resolve_bound_mcp_auth_token(&auth_path, "reports", url).expect("resolve"),
        McpAuthLookup::Bound { token: tok_fresh, server_url: url.into() }
    );
}

#[tokio::test]
async fn mcp_login_commit_rejects_remove_with_existing_auth_and_readd_same_url() {
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_path = dir.path().join(MCP_AUTH_FILENAME);
    let url = "https://reports-existing.example/mcp";

    handle_mcp_add(dir.path(), add_url_args("reports", url))
        .await
        .expect("add");
    store_mcp_auth_token(&auth_path, "reports", &dynamic_token("old"), Some(url))
        .expect("seed old token");
    let in_flight = prepare_mcp_login(dir.path(), "reports")
        .await
        .expect("prepare");

    handle_mcp_remove(dir.path(), Some("reports".into()))
        .await
        .expect("remove with auth");
    handle_mcp_add(dir.path(), add_url_args("reports", url))
        .await
        .expect("re-add same url");

    assert!(commit_mcp_login_token(
        dir.path(),
        "reports",
        dynamic_token("late"),
        in_flight.server_url,
        in_flight.generation,
    )
    .await
    .is_err());
    assert_eq!(
        resolve_bound_mcp_auth_token(&auth_path, "reports", url).expect("remains retired"),
        McpAuthLookup::Missing
    );
}

#[tokio::test]
async fn mcp_add_succeeds_with_non_dir_stage_path_and_symlinked_profile_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let stage_blocker = dir.path().join("mcp-tokens");
    fs::write(&stage_blocker, b"not-a-dir").expect("plant non-dir stage path");

    handle_mcp_add(dir.path(), add_stdio_args("local-stdio", "echo"))
        .await
        .expect("stdio add must not depend on auth staging directory");
    assert_eq!(
        read_json(&dir.path().join("mcp_servers.json"))["local-stdio"]["command"],
        "echo"
    );
    assert_eq!(fs::read(&stage_blocker).expect("stage untouched"), b"not-a-dir");
    assert!(
        store_mcp_auth_token(
            &dir.path().join(MCP_AUTH_FILENAME),
            "local-stdio",
            &dynamic_token("blocked"),
            None,
        )
        .is_err(),
        "auth writes must still refuse non-dir staging path"
    );

    let real_home = dir.path().join("real-home");
    fs::create_dir(&real_home).expect("mkdir real home");
    let linked_home = dir.path().join("linked-home");
    create_dir_link(&real_home, &linked_home);

    handle_mcp_add(&linked_home, add_stdio_args("sym-stdio", "echo"))
        .await
        .expect("config-only add must work with symlinked profile root");
    assert_eq!(
        read_json(&real_home.join("mcp_servers.json"))["sym-stdio"]["command"],
        "echo"
    );
    assert!(real_home.join(".mcp_servers.lock").is_file());
    assert!(
        store_mcp_auth_token(
            &linked_home.join(MCP_AUTH_FILENAME),
            "sym-stdio",
            &dynamic_token("link-refused"),
            None,
        )
        .is_err(),
        "auth writes must still refuse symlinked profile root"
    );
}

#[tokio::test]
async fn mcp_remove_stdio_server_without_auth_skips_stage_dir_and_bumps_generation() {
    let dir = tempfile::tempdir().expect("tempdir");
    handle_mcp_add(dir.path(), add_stdio_args("stdio-only", "echo"))
        .await
        .expect("add stdio");
    let gen_after_add = with_mcp_config_lock_in(dir.path(), |lock| lock.read_generation())
        .expect("read gen after add");
    assert_eq!(gen_after_add, 1);

    handle_mcp_remove(dir.path(), Some("stdio-only".into()))
        .await
        .expect("remove stdio");
    assert!(
        !dir.path().join("mcp-tokens").exists(),
        "removing config-only server must not create auth staging dir"
    );
    let gen_after_remove = with_mcp_config_lock_in(dir.path(), |lock| lock.read_generation())
        .expect("read gen after remove");
    assert_eq!(gen_after_remove, 2);
}
