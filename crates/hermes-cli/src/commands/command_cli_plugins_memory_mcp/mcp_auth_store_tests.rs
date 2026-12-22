use super::*;

async fn mcp(action: &str) -> Result<(), hermes_core::AgentError> {
    let worker = Some("worker".into());
    handle_cli_mcp(Some(action.into()), worker, None, None, None, false).await
}

fn write_worker_server() {
    std::env::set_var("MCP_WORKER_TOKEN", "fixture-token");
    let servers = hermes_config::hermes_home().join("mcp_servers.json");
    std::fs::write(servers, r#"{"worker": {"command": "fixture"}}"#).unwrap();
}

fn assert_owner_only(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    #[cfg(windows)]
    {
        // `(I)` marks an entry inherited from the folder.
        let system = std::path::PathBuf::from(std::env::var_os("SYSTEMROOT").unwrap());
        let icacls = system.join("System32").join("icacls.exe");
        let shown = std::process::Command::new(icacls).arg(path).output();
        let shown = String::from_utf8_lossy(&shown.unwrap().stdout).into_owned();
        assert!(shown.contains("(F)") && !shown.contains("(I)"), "{shown}");
    }
}

fn enter(test: &str) -> bool {
    let module = module_path!().split_once("::").unwrap().1;
    crate::isolated_test_profile::enter(&format!("{module}::{test}"))
}

#[tokio::test]
async fn mcp_login_and_remove_keep_other_tokens_owner_only() {
    if !enter("mcp_login_and_remove_keep_other_tokens_owner_only") {
        return;
    }
    write_worker_server();
    let path = hermes_config::hermes_home().join("mcp_auth.json");
    let tokens =
        || -> serde_json::Value { serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap() };

    mcp("login").await.unwrap();
    assert_eq!(tokens()["worker"]["token"], "fixture-token");
    assert_owner_only(&path);

    // A store that an earlier version left readable is narrowed.
    for action in ["login", "remove"] {
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, r#"{"worker": {}, "other": {"token": "kept"}}"#).unwrap();
        mcp(action).await.unwrap();
        assert_eq!(tokens()["other"]["token"], "kept", "{action}");
        assert_owner_only(&path);
    }
    assert!(tokens().get("worker").is_none());
}

#[tokio::test]
async fn mcp_login_and_remove_leave_a_malformed_token_file_unchanged() {
    if !enter("mcp_login_and_remove_leave_a_malformed_token_file_unchanged") {
        return;
    }
    let path = hermes_config::hermes_home().join("mcp_auth.json");
    for malformed in [r#"{"other": {"token": "kept"},}"#, "[]"] {
        write_worker_server();
        std::fs::write(&path, malformed).unwrap();
        let error = mcp("login").await.unwrap_err().to_string();
        assert!(error.contains("mcp_auth.json"), "{error}");
        assert!(!error.contains("kept"), "{error}");
        mcp("remove").await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), malformed);
    }
}
