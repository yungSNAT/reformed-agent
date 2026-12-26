// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Parity contract tests for terminal null/missing command guards and
//! Google Workspace skill credential file mounts.

use std::path::Path;
use std::sync::Arc;

use hermes_core::{ToolError, ToolHandler};
use hermes_environments::local::LocalBackend;
use hermes_tools::tools::credential_files::credential_file_mounts;
use hermes_tools::TerminalHandler;
use serde_json::{json, Value};

fn parse_yaml_frontmatter(content: &str) -> Value {
    let mut lines = content.lines();
    assert_eq!(
        lines.next().map(str::trim),
        Some("---"),
        "SKILL.md must start with YAML frontmatter delimiter"
    );
    let mut block = String::new();
    let mut closed = false;
    for line in lines {
        if line.trim() == "---" {
            closed = true;
            break;
        }
        block.push_str(line);
        block.push('\n');
    }
    assert!(closed, "SKILL.md frontmatter must have a closing delimiter");
    serde_yaml::from_str(&block).expect("valid YAML frontmatter")
}

#[tokio::test]
async fn terminal_tool_null_and_missing_command_return_clean_invalid_params_error() {
    let handler = TerminalHandler::new(Arc::new(LocalBackend::new(60, 1 << 20)));

    for payload in [json!({ "command": null }), json!({})] {
        let err = handler
            .execute(payload.clone())
            .await
            .expect_err("null or missing command must fail cleanly");
        assert!(
            matches!(err, ToolError::InvalidParams(ref msg) if !msg.is_empty()),
            "unexpected error for {payload}: {err:?}"
        );
    }
}

#[test]
fn google_workspace_skill_frontmatter_registers_required_credential_files() {
    let skill_md = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../skills/productivity/google-workspace/SKILL.md");
    let content = std::fs::read_to_string(&skill_md).expect("read google-workspace SKILL.md");
    let frontmatter = parse_yaml_frontmatter(&content);
    let entries = frontmatter
        .get("required_credential_files")
        .and_then(Value::as_array)
        .expect("google-workspace SKILL.md must declare required_credential_files");
    assert!(
        !entries.is_empty(),
        "required_credential_files must not be empty"
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let hermes_home = tmp.path().join(".hermes");
    std::fs::create_dir_all(&hermes_home).expect("create .hermes");
    std::fs::write(hermes_home.join("google_token.json"), "{}").expect("write token");
    std::fs::write(hermes_home.join("google_client_secret.json"), "{}").expect("write secret");

    let (mounts, missing, rejected) =
        credential_file_mounts(&hermes_home, "/root/.hermes", entries);
    assert!(missing.is_empty(), "unexpected missing files: {missing:?}");
    assert!(
        rejected.is_empty(),
        "unexpected rejected files: {rejected:?}"
    );
    let container_paths: Vec<&str> = mounts.iter().map(|m| m.container_path.as_str()).collect();
    assert!(
        container_paths.contains(&"/root/.hermes/google_token.json"),
        "missing google_token mount in {container_paths:?}"
    );
    assert!(
        container_paths.contains(&"/root/.hermes/google_client_secret.json"),
        "missing google_client_secret mount in {container_paths:?}"
    );
}
