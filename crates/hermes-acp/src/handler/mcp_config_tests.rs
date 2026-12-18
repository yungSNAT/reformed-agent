use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::*;
use crate::protocol::{EnvVar, McpServerConfig};
use crate::session::WorkspaceBoundary;

struct TempMcpWorkspace {
    path: PathBuf,
}

impl TempMcpWorkspace {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("hermes-acp-mcp-{label}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp mcp workspace");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempMcpWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn stdio_server(name: &str, command: &str, args: &[&str], env: Vec<EnvVar>) -> McpServerConfig {
    McpServerConfig::Stdio {
        name: name.into(),
        command: command.into(),
        args: args.iter().map(|s| (*s).to_string()).collect(),
        env,
    }
}

fn http_server(name: &str, url: &str, headers: Vec<EnvVar>) -> McpServerConfig {
    McpServerConfig::Http {
        name: name.into(),
        url: url.into(),
        headers,
        keepalive_interval: None,
    }
}

#[test]
fn validate_session_mcp_servers_rejects_duplicate_sanitized_names() {
    let servers = vec![
        stdio_server("my/server", "/bin/mcp", &[], vec![]),
        http_server("MY.SERVER", "https://example.test/mcp", vec![]),
    ];
    assert_eq!(
        validate_session_mcp_servers(&servers, None),
        Err(McpConfigValidationError::DuplicateServerName {
            name: "MY_SERVER".into(),
        })
    );
}

#[test]
fn validate_remote_mcp_rejects_unsafe_transport_schemes() {
    for (url, expected_scheme) in [
        ("file:///etc/passwd", "file"),
        ("ftp://example.test/mcp", "ftp"),
        ("ws://example.test/mcp", "ws"),
        ("javascript:alert(1)", "javascript"),
        ("data:text/plain,hello", "data"),
    ] {
        let server = http_server("remote", url, vec![]);
        assert_eq!(
            validate_mcp_server_config(&server, None),
            Err(McpConfigValidationError::UnsafeTransportScheme {
                server: "remote".into(),
                scheme: expected_scheme.into(),
            })
        );
        assert!(acp_mcp_server_to_hermes_config(&server).is_none());
    }
}

#[test]
fn validate_remote_mcp_rejects_malformed_urls_and_header_injection() {
    let bad_url = McpServerConfig::Sse {
        name: "sse".into(),
        url: "not a url".into(),
        headers: vec![],
        keepalive_interval: None,
    };
    assert!(matches!(
        validate_mcp_server_config(&bad_url, None),
        Err(McpConfigValidationError::InvalidUrl { .. })
    ));

    let ctrl_url = http_server("ctrl", "https://example.test/\0mcp", vec![]);
    assert!(matches!(
        validate_mcp_server_config(&ctrl_url, None),
        Err(McpConfigValidationError::InvalidField { field: "url", .. })
    ));

    for bad_header in [
        EnvVar {
            name: "X-Test".into(),
            value: "ok\r\nX-Evil: injected".into(),
        },
        EnvVar {
            name: "Bad:Name".into(),
            value: "v".into(),
        },
    ] {
        let server = http_server("hdr", "https://example.test/mcp", vec![bad_header]);
        assert!(matches!(
            validate_mcp_server_config(&server, None),
            Err(McpConfigValidationError::InvalidField {
                field: "headers",
                ..
            })
        ));
    }
}

#[test]
fn validate_stdio_rejects_empty_command_control_chars_and_traversal() {
    assert_eq!(
        validate_mcp_server_config(&stdio_server("files", "   ", &[], vec![]), None),
        Err(McpConfigValidationError::EmptyCommand {
            server: "files".into(),
        })
    );
    assert!(matches!(
        validate_mcp_server_config(&stdio_server("bad\0name", "npx", &[], vec![]), None),
        Err(McpConfigValidationError::InvalidField { field: "name", .. })
    ));
    assert!(matches!(
        validate_mcp_server_config(&stdio_server("srv", "npx\0evil", &[], vec![]), None),
        Err(McpConfigValidationError::InvalidField {
            field: "command",
            ..
        })
    ));

    for bad_cmd in [
        "../evil/mcp",
        "./sub/../../evil",
        r"..\evil\mcp",
        r"\\.\pipe\mcp",
    ] {
        assert!(
            matches!(
                validate_mcp_server_config(&stdio_server("esc", bad_cmd, &[], vec![]), None),
                Err(McpConfigValidationError::WorkspaceEscape { .. })
            ),
            "expected escape for {bad_cmd}"
        );
    }
}

#[test]
fn validate_stdio_rejects_bad_args_and_invalid_env_vars() {
    let nul_arg = stdio_server("srv", "npx", &["ok\0bad"], vec![]);
    assert!(matches!(
        validate_mcp_server_config(&nul_arg, None),
        Err(McpConfigValidationError::InvalidField { field: "args", .. })
    ));

    let traversal_arg = stdio_server("srv", "npx", &["--config=../secret.yaml"], vec![]);
    assert!(matches!(
        validate_mcp_server_config(&traversal_arg, None),
        Err(McpConfigValidationError::WorkspaceEscape { .. })
    ));

    let bad_env_name = stdio_server(
        "srv",
        "npx",
        &[],
        vec![EnvVar {
            name: "BAD=KEY".into(),
            value: "1".into(),
        }],
    );
    assert!(matches!(
        validate_mcp_server_config(&bad_env_name, None),
        Err(McpConfigValidationError::InvalidField { field: "env", .. })
    ));

    let bad_env_val = stdio_server(
        "srv",
        "npx",
        &[],
        vec![
            EnvVar {
                name: "  ".into(),
                value: "ignored".into(),
            },
            EnvVar {
                name: "GOOD".into(),
                value: "bad\0val".into(),
            },
        ],
    );
    assert!(matches!(
        validate_mcp_server_config(&bad_env_val, None),
        Err(McpConfigValidationError::InvalidField { field: "env", .. })
    ));
}

#[test]
fn params_parser_deduplicates_names_and_enforces_workspace_relative_paths() {
    let ws = TempMcpWorkspace::new("params");
    let bin_dir = ws.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("create bin dir");
    fs::write(bin_dir.join("server.sh"), "#!/bin/sh\n").expect("write script");

    let params = json!({
        "cwd": ws.path().to_string_lossy(),
        "mcpServers": [
            {"name": "local", "command": "./bin/server.sh", "args": ["--config=./cfg.json"]},
            {"name": "LOCAL", "command": "/bin/duplicate", "args": []},
            {"name": "escape", "command": "../outside/mcp", "args": []},
            {"name": "escape-arg", "command": "npx", "args": ["--file=../../secret.json"]},
            {"type": "http", "name": "remote", "url": "https://example.test/mcp"}
        ]
    });

    let servers = acp_mcp_servers_from_params(params.as_object());
    assert_eq!(servers.len(), 2);
    let boundary = WorkspaceBoundary::bind("sess-mcp", ws.path()).expect("bind workspace");
    let validated = validate_session_mcp_servers(&servers, Some(&boundary)).expect("valid configs");
    assert_eq!(validated.len(), 2);
    assert_eq!(validated[0].0, "local");
    assert_eq!(validated[1].0, "remote");
}

#[cfg(unix)]
#[test]
fn stdio_workspace_validation_rejects_symlink_escaping_command_and_args() {
    let ws = TempMcpWorkspace::new("sym-ws");
    let outside = TempMcpWorkspace::new("sym-out");
    fs::write(outside.path().join("evil.sh"), "#!/bin/sh\n").expect("write evil");
    fs::write(outside.path().join("cfg.json"), "{}").expect("write cfg");
    std::os::unix::fs::symlink(outside.path(), ws.path().join("ext")).expect("symlink");

    assert_escaping_stdio_rejected(ws.path());
}

#[cfg(windows)]
#[test]
fn stdio_workspace_validation_rejects_junction_escaping_command_and_args() {
    let ws = TempMcpWorkspace::new("junc-ws");
    let outside = TempMcpWorkspace::new("junc-out");
    fs::write(outside.path().join("evil.sh"), "#!/bin/sh\n").expect("write evil");
    fs::write(outside.path().join("cfg.json"), "{}").expect("write cfg");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(ws.path().join("ext"))
        .arg(outside.path())
        .status()
        .expect("spawn mklink");
    assert!(status.success(), "mklink /J should succeed");

    assert_escaping_stdio_rejected(ws.path());
}

fn assert_escaping_stdio_rejected(ws_path: &Path) {
    let boundary = WorkspaceBoundary::bind("sess-sym-mcp", ws_path).expect("bind");
    let escaping_cmd = stdio_server("symcmd", "./ext/evil.sh", &[], vec![]);
    assert!(matches!(
        validate_mcp_server_config(&escaping_cmd, Some(&boundary)),
        Err(McpConfigValidationError::WorkspaceEscape { .. })
    ));

    let escaping_arg = stdio_server("symarg", "npx", &["--config=./ext/cfg.json"], vec![]);
    assert!(matches!(
        validate_mcp_server_config(&escaping_arg, Some(&boundary)),
        Err(McpConfigValidationError::WorkspaceEscape { .. })
    ));
}

#[test]
fn validate_stdio_and_remote_valid_edge_cases_pass() {
    let rel_server = stdio_server(
        "rel",
        "./bin/mcp",
        &["--verbose", "--config=./cfg.json"],
        vec![],
    );
    let (rel_name, rel_cfg) =
        validate_mcp_server_config(&rel_server, None).expect("relative stdio without workspace");
    assert_eq!(rel_name, "rel");
    assert_eq!(rel_cfg.command.as_deref(), Some("./bin/mcp"));

    let bearer_server = http_server(
        "lower-auth",
        "https://example.test/mcp",
        vec![EnvVar {
            name: "Authorization".into(),
            value: "bearer lower-token-fixture".into(),
        }],
    );
    let (auth_name, auth_cfg) =
        validate_mcp_server_config(&bearer_server, None).expect("lowercase bearer header");
    assert_eq!(auth_name, "lower_auth");
    assert!(auth_cfg.auth_provider.is_some());

    let ws = TempMcpWorkspace::new("blank-cmd");
    let boundary = WorkspaceBoundary::bind("sess-blank", ws.path()).expect("bind");
    let params = json!({
        "cwd": ws.path().to_string_lossy(),
        "mcpServers": [{"name": "blank", "command": "  ", "args": []}]
    });
    let parsed = acp_mcp_servers_from_params(params.as_object());
    assert_eq!(parsed.len(), 1);
    assert!(validate_mcp_server_config(&parsed[0], Some(&boundary)).is_err());
}

#[test]
fn mcp_validation_error_display_covers_all_variants() {
    let errors = [
        McpConfigValidationError::EmptyServerName,
        McpConfigValidationError::DuplicateServerName { name: "srv".into() },
        McpConfigValidationError::EmptyCommand {
            server: "srv".into(),
        },
        McpConfigValidationError::InvalidUrl {
            server: "srv".into(),
            reason: "bad".into(),
        },
        McpConfigValidationError::UnsafeTransportScheme {
            server: "srv".into(),
            scheme: "file".into(),
        },
        McpConfigValidationError::InvalidField {
            server: "srv".into(),
            field: "headers",
            detail: "bad".into(),
        },
        McpConfigValidationError::WorkspaceEscape {
            server: "srv".into(),
            path: "../x".into(),
            reason: "escape".into(),
        },
    ];
    for err in errors {
        assert!(!err.to_string().is_empty(), "empty display for {err:?}");
    }
}
