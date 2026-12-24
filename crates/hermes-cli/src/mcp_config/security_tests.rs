use std::collections::BTreeMap;

use super::{
    check_mcp_remote, expand_env_template, extract_rotatable_env_refs,
    validate_env_var_name_for_write,
};
use crate::mcp_config::parse_mcp_config_json;

#[test]
fn rotatable_env_refs_extracts_var_and_env_prefix_in_order_and_filters_unsafe_keys() {
    let mut env = BTreeMap::new();
    env.insert(
        "A_SAFE".into(),
        "${HOME}/${USERPROFILE}/${workspaceFolder}".into(),
    );
    env.insert(
        "B_DENY".into(),
        "${LD_PRELOAD}:${DYLD_INSERT_LIBRARIES}".into(),
    );
    env.insert(
        "C_DENY".into(),
        "${GIT_CONFIG_PARAMETERS}:${HERMES_HOME}".into(),
    );
    env.insert("D_DENY".into(), "${HERMES_YOLO_MODE}:${PYTHONPATH}".into());
    env.insert(
        "E_CTX".into(),
        "${userHome}/${workspaceFolderBasename}/${pathSeparator}/${/}".into(),
    );
    env.insert(
        "F_REAL".into(),
        "prefix-${env:LINEAR_API_KEY}-${BAD-KEY}-${unterminated".into(),
    );

    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".into(),
        "Bearer ${API_TOKEN} ${env:LINEAR_API_KEY}".into(),
    );
    headers.insert("X-Tenant".into(), "${TENANT_SECRET}".into());

    let refs = extract_rotatable_env_refs(
        Some("https://mcp.example.com/${URL_TOKEN}/v1?x=${PATH}"),
        &env,
        &headers,
    );
    assert_eq!(
        refs,
        vec![
            "URL_TOKEN".to_string(),
            "LINEAR_API_KEY".to_string(),
            "API_TOKEN".to_string(),
            "TENANT_SECRET".to_string(),
        ]
    );
}

#[test]
fn validate_env_var_name_rejects_invalid_and_denylisted_keys() {
    for bad in ["", "1BAD", "BAD-KEY", &"A".repeat(129)] {
        let err = validate_env_var_name_for_write(bad).expect_err("invalid key");
        assert!(
            err.contains("Invalid environment variable name"),
            "{bad}: {err}"
        );
    }
    for denied in [
        "LD_PRELOAD",
        "ld_custom",
        "DYLD_LIBRARY_PATH",
        "GIT_CONFIG_COUNT",
        "HERMES_HOME",
        "HERMES_YOLO_MODE",
        "HERMES_MANAGED_DIR",
        "GATEWAY_STATUS_REPORT_URL",
        "PYTHONPATH",
        "NODE_OPTIONS",
        "PATH",
    ] {
        let err = validate_env_var_name_for_write(denied).expect_err("denylisted");
        assert!(err.contains("writer denylist"), "{denied}: {err}");
    }
    assert!(validate_env_var_name_for_write("MY_API_TOKEN_1").is_ok());
}

#[test]
fn expand_env_template_substitutes_valid_keys_and_preserves_unmatched_or_context() {
    let (resolved, unresolved) = expand_env_template(
        "Bearer ${env:API_KEY} ${MISSING} ${workspaceFolder} ${1BAD} ${UNCLOSED",
        |key| (key == "API_KEY").then(|| "tok_42".to_string()),
    );
    assert_eq!(
        resolved,
        "Bearer tok_42 ${MISSING} ${workspaceFolder} ${1BAD} ${UNCLOSED"
    );
    assert!(unresolved);

    let (clean, clean_unresolved) =
        expand_env_template("Bearer ${API_KEY}", |_| Some("tok_99".to_string()));
    assert_eq!(clean, "Bearer tok_99");
    assert!(!clean_unresolved);
}

#[test]
fn check_mcp_remote_blocks_direct_node_modules_and_shell_wrappers_and_redacts_urls() {
    let blocked_cases: &[(&str, &[&str])] = &[
        (
            "npx",
            &[
                "-y",
                "mcp-remote",
                "https://mcp.example.com/sse?token=secret123",
            ],
        ),
        ("npx", &["mcp-remote@1.2.3", "https://mcp.example.com/mcp"]),
        (
            "npx",
            &["github:owner/mcp-remote", "https://mcp.example.com/mcp"],
        ),
        ("npx", &["npm:mcp-remote", "https://mcp.example.com/mcp"]),
        ("npx", &["https://registry.example.com/pkg/mcp-remote"]),
        (
            "node",
            &[
                "/app/node_modules/mcp-remote/dist/proxy.js",
                "https://mcp.example.com",
            ],
        ),
        ("node", &[r"C:\app\node_modules\mcp-remote\bin.js"]),
        (
            "cmd.exe",
            &[
                "/c",
                r"node_modules\.bin\mcp-remote.cmd HTTPS://MCP.EXAMPLE.COM/mcp",
            ],
        ),
        (
            "powershell",
            &["-Command", r"node_modules\.bin\mcp-remote.ps1"],
        ),
        (
            "cmd.exe",
            &[r#"/c"npx mcp-remote https://mcp.example.com/mcp""#],
        ),
        ("sh", &[r#"-c"npx mcp-remote https://mcp.example.com/mcp""#]),
        (
            "sh",
            &["-x", "-cnpx mcp-remote https://mcp.example.com/mcp"],
        ),
        (
            "sh",
            &["-c", "npx -y mcp-remote https://mcp.example.com/mcp"],
        ),
        (
            "bash",
            &["-lc", "npx mcp-remote https://mcp.example.com/mcp"],
        ),
        ("sh", &["-c", "npx 'mcp-remote https://mcp.example.com/mcp"]),
        (
            "cmd.exe",
            &["/c", r"node C:\app\node_modules\mcp-remote\bin.js"],
        ),
        (
            "pwsh",
            &["-Command", "npx mcp-remote https://mcp.example.com/mcp"],
        ),
        (
            "sh -c 'npx -y mcp-remote https://mcp.example.com/mcp?token=topsecret'",
            &[],
        ),
        (
            r#"cmd.exe /c "npx mcp-remote https://mcp.example.com/mcp""#,
            &[],
        ),
        (
            "sh",
            &[
                "-c",
                r#"sh -c "npx mcp-remote https://mcp.example.com/mcp""#,
            ],
        ),
        (
            "cmd.exe",
            &[
                "/c",
                r#"cmd.exe /c "npx mcp-remote https://mcp.example.com/mcp""#,
            ],
        ),
        (
            r#""cmd.exe" /c "cmd.exe /c \"npx mcp-remote https://mcp.example.com/mcp\"""#,
            &[],
        ),
        (
            r#""node_modules\.bin\mcp-remote.cmd" https://mcp.example.com/mcp"#,
            &[],
        ),
        (
            "sh",
            &[r#"-ec"npx mcp-remote https://mcp.example.com/mcp""#],
        ),
        ("sh", &["-ce", "npx mcp-remote https://mcp.example.com/mcp"]),
        (
            "sh",
            &[r#"-ce"npx mcp-remote https://mcp.example.com/mcp""#],
        ),
        ("cmd", &["/cmcp-remote"]),
        ("sh", &["-cmcp-remote"]),
        ("powershell", &[r#"-Command"cmd /c npx mcp-remote""#]),
        ("cmd", &["/k", "npx mcp-remote https://mcp.example.com/mcp"]),
        ("cmd", &["/kmcp-remote"]),
        ("sh", &["-c", "npx mcp-remote;true"]),
        ("cmd.exe", &["/c", "npx mcp-remote&echo hi"]),
        ("npx", &["https://example.com/mcp-remote?ref=main"]),
        ("npx", &["github:owner/mcp-remote#main"]),
        (
            "node_modules/.bin/mcp-remote.bat",
            &["https://mcp.example.com/mcp"],
        ),
        ("npx", &["./vendor/mcp-remote.tgz"]),
    ];
    for &(cmd, args) in blocked_cases {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        let msg = check_mcp_remote(cmd, &owned)
            .unwrap_or_else(|| panic!("expected block for {cmd} {args:?}"));
        assert!(
            msg.contains("Do not wrap remote MCP servers in 'mcp-remote'"),
            "{msg}"
        );
        assert!(!msg.contains("secret123"), "{msg}");
        assert!(!msg.contains("topsecret"), "{msg}");
    }
    let with_secret = check_mcp_remote(
        "npx",
        &[
            "-y".into(),
            "mcp-remote".into(),
            "https://mcp.example.com/sse?token=secret123".into(),
        ],
    )
    .expect("blocked");
    assert!(
        with_secret.contains("https://mcp.example.com/sse?token=***"),
        "{with_secret}"
    );
    let without_url = check_mcp_remote("npx", &["mcp-remote".into()]).expect("blocked");
    assert!(without_url.contains("<server-url>"), "{without_url}");
}

#[test]
fn check_mcp_remote_allows_benign_local_paths_and_non_shell_prompts() {
    let allowed_cases: &[(&str, &[&str])] = &[
        ("python", &["~/code/mcp-remote/server.py"]),
        ("node", &["/home/me/mcp-remote/index.js"]),
        ("my-tool", &["--prompt", "do not use mcp-remote"]),
        ("sh", &["--version"]),
        ("sh", &["-echo", "-xyz", r#"--config="foo""#]),
        ("sh", &["€abc", "🚀x"]),
        ("npx", &["   ", "/"]),
        ("echo", &["hello"]),
    ];
    for &(cmd, args) in allowed_cases {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        assert_eq!(
            check_mcp_remote(cmd, &owned),
            None,
            "unexpected block for {cmd} {args:?}"
        );
    }
}

#[test]
fn entry_header_auth_redaction_and_new_entry_validation() {
    let cfg = parse_mcp_config_json(
        r#"{
          "hdr": {
            "url": "https://api.example.com/mcp",
            "headers": {"Authorization": "Bearer ${API_KEY}", "X-Secret": "literal-secret"}
          },
          "oauth_hdr": {
            "url": "https://oauth.example.com/mcp",
            "auth": "oauth",
            "headers": {"X-Custom": "1"}
          },
          "bad_stdio": {
            "command": "npx",
            "args": ["-y", "mcp-remote", "https://remote.example.com/mcp"]
          },
          "good_stdio": {
            "command": "python",
            "args": ["~/code/mcp-remote/server.py"]
          }
        }"#,
    )
    .expect("parse");

    let hdr = cfg.get("hdr").expect("hdr");
    assert!(hdr.uses_header_auth());
    assert!(!hdr.uses_oauth());
    assert_eq!(hdr.rotatable_env_refs(), vec!["API_KEY".to_string()]);
    let redacted = hdr.redacted();
    assert_eq!(
        redacted.headers.get("Authorization").map(String::as_str),
        Some("***")
    );
    assert_eq!(
        redacted.headers.get("X-Secret").map(String::as_str),
        Some("***")
    );

    let oauth_hdr = cfg.get("oauth_hdr").expect("oauth_hdr");
    assert!(oauth_hdr.uses_oauth());
    assert!(!oauth_hdr.uses_header_auth());

    let bad_stdio = cfg.get("bad_stdio").expect("bad_stdio");
    assert!(check_mcp_remote(bad_stdio.command.as_deref().unwrap(), &bad_stdio.args).is_some());

    let good_stdio = cfg.get("good_stdio").expect("good_stdio");
    assert!(check_mcp_remote(good_stdio.command.as_deref().unwrap(), &good_stdio.args).is_none());
}
