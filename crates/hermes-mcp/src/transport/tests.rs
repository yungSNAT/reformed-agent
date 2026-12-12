use super::*;

#[tokio::test]
async fn server_stdio_reports_closed_input_and_broken_output() {
    let (output, reader) = tokio::io::duplex(64);
    drop(reader);
    let mut transport = ServerStdioTransport::with_io(tokio::io::empty(), output);
    transport.start().await.unwrap();
    let initialize = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
    assert_eq!(transport.probe_modern_http(initialize).await.unwrap(), None);

    assert!(matches!(
        transport.receive().await,
        Err(McpError::ConnectionClosed)
    ));
    let response = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {}});
    assert!(matches!(
        transport.send(response).await,
        Err(McpError::ConnectionError(message)) if message.contains("Write message failed")
    ));
    transport.close().await.unwrap();
    transport.start().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn stdio_line_read_retains_partial_and_pipelined_messages() {
    let (mut writer, reader) = tokio::io::duplex(32);
    let mut reader = BufReader::new(reader);
    let mut pending = Vec::new();
    writer.write_all(b"{\"id\":").await.unwrap();
    assert!(tokio::time::timeout(
        Duration::from_millis(1),
        read_stdio_line(&mut reader, &mut pending, 8),
    )
    .await
    .is_err());
    writer.write_all(b"1}\r\n{\"id\":2}\n").await.unwrap();
    for id in [1, 2] {
        let value = read_stdio_line(&mut reader, &mut pending, 8).await.unwrap();
        assert_eq!(value["id"], id);
    }

    writer.write_all(b"1234567890123").await.unwrap();
    assert!(read_stdio_line(&mut reader, &mut pending, 8).await.is_err());
}

#[cfg(target_os = "linux")]
fn proc_stat_is_zombie(stat: &str) -> bool {
    stat.rsplit_once(") ")
        .is_some_and(|(_, rest)| rest.starts_with('Z'))
}

#[cfg(target_os = "linux")]
#[test]
fn proc_stat_reads_the_state_after_the_last_closing_parenthesis() {
    assert!(proc_stat_is_zombie("7 (worker) name) Z 1"));
    assert!(!proc_stat_is_zombie("7 (worker) Z 1) S 1"));
    assert!(!proc_stat_is_zombie("7"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn dropping_started_stdio_transport_stops_child() {
    let mut transport = StdioTransport::new("sleep", &["30".to_string()], &HashMap::new(), false);
    transport.start().await.expect("start sleep");
    let pid = transport
        .child
        .as_ref()
        .and_then(Child::id)
        .expect("child pid");
    // Gone, or a zombie awaiting reaping, once the kill lands.
    let stopped = || match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => proc_stat_is_zombie(&stat),
        Err(_) => true,
    };
    assert!(!stopped(), "MCP child {pid} stopped before transport drop");
    drop(transport);

    for _ in 0..50 {
        if stopped() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("stdio MCP child {pid} still running after its transport was dropped");
}

// The child reads part of a frame larger than any pipe buffer, then exits: the send fails
// after bytes were written, and what was written stops short of the closing newline.
#[cfg(unix)]
#[tokio::test]
async fn a_stdio_send_failing_after_a_partial_write_leaves_the_frame_unfinished() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received");
    let args = [
        format!("of={}", received.display()),
        "bs=1000".to_string(),
        "count=70".to_string(),
    ];
    let mut transport =
        StdioTransport::new("dd", &args, &HashMap::new(), false).with_standard_framing();
    transport.start().await.unwrap();

    let frame = serde_json::json!({ "pad": "x".repeat(200_000) });
    assert!(transport.send(frame).await.is_err());

    let bytes = std::fs::read(&received).unwrap();
    assert!(!bytes.is_empty());
    assert!(!bytes.contains(&b'\n'));
}

#[test]
fn test_stdio_transport_new() {
    let env = HashMap::new();
    let transport = StdioTransport::new("echo", &[], &env, false);
    assert_eq!(transport.command, "echo");
    assert!(transport.args.is_empty());
    assert!(!transport.suppress_interactive_oauth);
    assert!(!transport.started);
}

#[test]
fn stdio_transport_marks_background_discovery_noninteractive() {
    let mut env = HashMap::new();
    env.insert("PATH".to_string(), "/bin".to_string());
    let manual = StdioTransport::new("echo", &[], &env, false);
    let background = StdioTransport::new("echo", &[], &env, true);

    assert!(!manual
        .effective_child_env(McpSandboxProfile::Balanced)
        .contains_key("HERMES_MCP_SUPPRESS_INTERACTIVE_OAUTH"));

    let child_env = background.effective_child_env(McpSandboxProfile::Balanced);
    assert_eq!(
        child_env
            .get("HERMES_MCP_BACKGROUND_DISCOVERY")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(
        child_env
            .get("HERMES_MCP_SUPPRESS_INTERACTIVE_OAUTH")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(
        child_env.get("MCP_NONINTERACTIVE").map(String::as_str),
        Some("1")
    );
}

fn path_entries(env: &HashMap<String, String>) -> Vec<&String> {
    env.iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value)
        .collect()
}

#[test]
fn stdio_child_inherits_path_and_no_other_hermes_variable() {
    let transport = StdioTransport::new("echo", &[], &HashMap::new(), false);
    let env = transport.effective_child_env(McpSandboxProfile::Balanced);

    let parent_path = std::env::var("PATH").expect("the test runs with a PATH");
    assert_eq!(path_entries(&env), vec![&parent_path]);
    let foreign: Vec<_> = env.keys().filter(|k| !is_inherited_env_key(k)).collect();
    assert!(
        foreign.is_empty(),
        "variables outside the inherited set: {foreign:?}"
    );
}

#[test]
fn stdio_child_inherits_no_sensitive_name() {
    assert!(is_inherited_env_key("XDG_CONFIG_HOME"));
    assert!(!is_inherited_env_key("XDG_SESSION_COOKIE"));
    assert!(!is_inherited_env_key("XDG_SESSION_ID"));
}

#[test]
fn stdio_child_configured_path_replaces_the_inherited_one() {
    let mut configured = HashMap::new();
    configured.insert("PATH".to_string(), "/configured/bin".to_string());
    let transport = StdioTransport::new("echo", &[], &configured, false);
    let env = transport.effective_child_env(McpSandboxProfile::Balanced);

    assert_eq!(path_entries(&env), vec!["/configured/bin"]);
}

/// Folders for the program lookup tests: `a` holds `probe.js`, `b` holds
/// `probe.bat` and `probe.cmd`, and `near`, under the working directory,
/// holds `probe.cmd`.
#[cfg(windows)]
fn lookup_dirs() -> [tempfile::TempDir; 3] {
    let dirs = [
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir_in(".").unwrap(),
    ];
    std::fs::write(dirs[0].path().join("probe.js"), "").unwrap();
    std::fs::write(dirs[1].path().join("probe.bat"), "").unwrap();
    std::fs::write(dirs[1].path().join("probe.cmd"), "").unwrap();
    std::fs::write(dirs[2].path().join("probe.cmd"), "").unwrap();
    dirs
}

#[cfg(windows)]
fn find_probe(path: String, pathext: &str) -> std::io::Result<PathBuf> {
    let env = HashMap::from([
        ("Path".to_string(), path),
        ("PATHEXT".to_string(), pathext.to_string()),
    ]);
    program_for("probe", &env)
}

/// The returned name takes PATHEXT's case; Windows paths ignore case.
#[cfg(windows)]
fn assert_same_path(found: PathBuf, expected: PathBuf) {
    assert!(
        found
            .to_string_lossy()
            .eq_ignore_ascii_case(&expected.to_string_lossy()),
        "found {found:?}, expected {expected:?}"
    );
}

/// A bare name resolves only to a file `Command` can start, in the
/// server's own `PATHEXT` order rather than the parent's.
#[cfg(windows)]
#[test]
fn program_lookup_follows_the_servers_pathext_and_skips_scripts() {
    let [a, b, _near] = lookup_dirs();
    let path = format!("{};{}", a.path().display(), b.path().display());

    // `.js` is in Windows' default PATHEXT but `Command` cannot start it.
    let found = find_probe(path.clone(), ".JS;.BAT;.CMD").unwrap();
    assert_same_path(found, b.path().join("probe.bat"));
    let found = find_probe(path, ".CMD;.BAT").unwrap();
    assert_same_path(found, b.path().join("probe.cmd"));
}

#[cfg(windows)]
#[test]
fn program_lookup_treats_an_empty_pathext_as_unset() {
    let [_a, b, _near] = lookup_dirs();

    let found = find_probe(b.path().display().to_string(), "").unwrap();
    assert_same_path(found, b.path().join("probe.bat"));
}

/// A relative entry would run a file planted in the working directory.
#[cfg(windows)]
#[test]
fn program_lookup_skips_relative_path_entries() {
    let [_a, b, near] = lookup_dirs();
    let near_name = near.path().file_name().unwrap().to_string_lossy();

    let found = find_probe(format!("{near_name};{}", b.path().display()), ".CMD").unwrap();
    assert_same_path(found, b.path().join("probe.cmd"));
}

/// A bare name found nowhere the lookup allows is refused, rather than
/// handed to `Command`, whose own search takes any `.exe` on the parent's
/// `PATH` or beside Hermes.
#[cfg(windows)]
#[test]
fn program_lookup_refuses_a_name_it_cannot_find() {
    let [_a, b, near] = lookup_dirs();
    std::fs::write(near.path().join("probe.exe"), "").unwrap();
    std::fs::write(b.path().join("probe.exe"), "").unwrap();
    let near_name = near
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // Only a relative entry holds the program.
    let found = find_probe(near_name, ".EXE");
    assert_eq!(
        found.map_err(|e| e.kind()),
        Err(std::io::ErrorKind::NotFound)
    );
    // The server's PATHEXT does not admit the `.exe` that is there.
    let found = find_probe(b.path().display().to_string(), ".COM");
    assert_eq!(
        found.map_err(|e| e.kind()),
        Err(std::io::ErrorKind::NotFound)
    );
}

/// `npx` is `npx.cmd` on Windows, which Rust's `Command` does not find by
/// its bare name; the script also reports the `SystemRoot` it was given.
#[cfg(windows)]
#[tokio::test]
async fn stdio_transport_starts_a_cmd_script_named_without_its_extension() {
    let bin = tempfile::tempdir().unwrap();
    let marker = bin.path().join("started.txt");
    std::fs::write(
        bin.path().join("hermes-mcp-probe.cmd"),
        format!("@echo %SystemRoot%> \"{}\"\r\n", marker.display()),
    )
    .unwrap();
    // Node installs an extensionless shell script beside `npx.cmd`.
    std::fs::write(bin.path().join("hermes-mcp-probe"), "#!/bin/sh\n").unwrap();
    let mut configured = HashMap::new();
    configured.insert("PATH".to_string(), bin.path().display().to_string());
    let mut transport = StdioTransport::new("hermes-mcp-probe", &[], &configured, false);

    transport.start().await.expect("start the .cmd server");
    let mut written = None;
    // `>` creates the file before `echo` writes to it, so an empty read
    // means the script has not finished yet.
    for _ in 0..100 {
        written = std::fs::read_to_string(&marker)
            .ok()
            .filter(|text| !text.is_empty());
        if written.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    transport.close().await.unwrap();

    let written = written.expect("the .cmd server ran");
    assert!(
        !written.trim().is_empty() && !written.contains('%'),
        "the server had no SystemRoot: {written:?}"
    );
}

#[test]
fn test_http_transport_new() {
    let transport = HttpTransport::new("http://localhost:8080/mcp", None);
    assert_eq!(transport.url, "http://localhost:8080/mcp");
    assert!(transport.auth_token.is_none());
    assert!(!transport.started);
}

#[test]
fn test_http_transport_with_auth() {
    let transport = HttpTransport::new(
        "http://localhost:8080/mcp",
        Some("secret-token".to_string()),
    );
    assert_eq!(transport.auth_token, Some("secret-token".to_string()));
}

#[test]
fn test_http_transport_uses_the_negotiated_protocol_header() {
    let mut transport = HttpTransport::new("http://localhost:8080/mcp", None);
    transport.set_negotiated_protocol_version("2025-06-18");
    let url = reqwest::Url::parse("http://localhost:8080/mcp/message").expect("url");
    let req = transport
        .build_request(reqwest::Method::POST, &url, None)
        .build()
        .expect("build request");
    assert_eq!(
        req.headers()
            .get("MCP-Protocol-Version")
            .and_then(|v| v.to_str().ok()),
        Some("2025-06-18")
    );
}

#[test]
fn test_http_sse_transport_omits_the_protocol_header_before_negotiation() {
    let transport = HttpSseTransport::new("http://localhost:8080/mcp", None);
    let url = reqwest::Url::parse("http://localhost:8080/mcp/message").expect("url");
    let req = transport
        .build_request(reqwest::Method::POST, &url, None)
        .build()
        .expect("build request");
    assert!(!req.headers().contains_key(MCP_PROTOCOL_VERSION_HEADER));
}

#[test]
fn http_reply_messages_reads_every_sse_event() {
    let body = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n: comment\ndata: {\"jsonrpc\":\"2.0\",\ndata: \"id\":3,\"result\":{}}\n";
    let messages = http_reply_messages(body, true).expect("sse body");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["method"], "notifications/progress");
    assert_eq!(messages[1]["id"], 3);
}

#[test]
fn http_reply_messages_reads_a_json_object_or_batch() {
    let one =
        http_reply_messages("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}", false).expect("object");
    assert_eq!(one.len(), 1);
    let batch = http_reply_messages("[{\"id\":1},{\"id\":2}]", false).expect("batch");
    assert_eq!(batch.len(), 2);
    assert!(http_reply_messages("not json", false).is_err());
}

#[test]
fn streamable_http_posts_to_the_url_with_headers_and_session() {
    let mut transport = HttpSseTransport::new("https://catalogue.example/mcp", None)
        .with_headers([("x-consumer-api-key".to_string(), "k".to_string())]);
    assert_eq!(transport.post_url(), "https://catalogue.example/mcp");
    transport.session_id = Some("s-1".to_string());
    let post_url = reqwest::Url::parse(&transport.post_url()).expect("url");
    let req = transport
        .build_request(reqwest::Method::POST, &post_url, None)
        .build()
        .expect("build request");
    let header = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok());
    assert_eq!(header("x-consumer-api-key"), Some("k"));
    assert_eq!(header("mcp-session-id"), Some("s-1"));
    assert_eq!(
        header("accept"),
        Some("application/json, text/event-stream")
    );

    transport.legacy_sse = true;
    assert_eq!(
        transport.post_url(),
        "https://catalogue.example/mcp/message"
    );
}

#[test]
fn test_endpoint_url() {
    let transport = HttpTransport::new("http://localhost:8080/mcp/", None);
    assert_eq!(
        transport.endpoint_url("/message"),
        "http://localhost:8080/mcp/message"
    );
    assert_eq!(
        transport.endpoint_url("message"),
        "http://localhost:8080/mcp/message"
    );
}

#[test]
fn test_classify_http_status_error_forbidden() {
    let e = classify_http_status_error(reqwest::StatusCode::FORBIDDEN, "no capability");
    assert!(matches!(e, McpError::Forbidden(_)));
}

#[test]
fn test_classify_http_status_error_not_configured() {
    let e = classify_http_status_error(reqwest::StatusCode::SERVICE_UNAVAILABLE, "not configured");
    assert!(matches!(e, McpError::NotConfigured(_)));
}

#[test]
fn only_a_strict_server_starts_in_the_agent_home_by_default() {
    assert_eq!(
        sandbox_cwd(McpSandboxProfile::Strict),
        Some(hermes_config::hermes_home())
    );
    assert_eq!(sandbox_cwd(McpSandboxProfile::Balanced), None);
}

#[test]
fn test_parse_sandbox_profile() {
    for (input, expected, label) in [
        ("strict", McpSandboxProfile::Strict, "strict"),
        ("relaxed", McpSandboxProfile::Relaxed, "relaxed"),
        ("something-else", McpSandboxProfile::Balanced, "balanced"),
    ] {
        let profile = parse_sandbox_profile(input);
        assert_eq!(profile, expected);
        assert_eq!(profile.as_str(), label);
    }
}

#[test]
fn test_command_allowed_by_profile() {
    let allowlist = vec!["python3".to_string()];
    assert!(command_allowed_by_profile(
        McpSandboxProfile::Balanced,
        "python3",
        &allowlist
    ));
    assert!(!command_allowed_by_profile(
        McpSandboxProfile::Balanced,
        "/bin/sh",
        &[]
    ));
    assert!(command_allowed_by_profile(
        McpSandboxProfile::Relaxed,
        "/bin/sh",
        &[]
    ));
    assert!(command_allowed_by_profile(
        McpSandboxProfile::Relaxed,
        "fixture-mcp",
        &[]
    ));
    assert!(!command_allowed_by_profile(
        McpSandboxProfile::Strict,
        "node",
        &[]
    ));
}

#[test]
fn balanced_profile_blocks_windows_and_posix_shells_by_any_spelling() {
    for command in [
        "cmd",
        "CMD.EXE",
        "powershell",
        "pwsh",
        "pwsh.exe",
        "/usr/bin/pwsh",
        "Bash.exe",
        "/bin/dash",
        "ksh",
        "tcsh",
        "csh",
        "C:/Windows/System32/cmd.exe/.",
        "..",
        "",
        "wsl",
        "wsl.exe",
        "busybox",
        "rbash",
        // A case-insensitive file system folds the long s to `s`.
        "ba\u{17f}h",
    ] {
        assert!(
            !command_allowed_by_profile(McpSandboxProfile::Balanced, command, &[]),
            "{command} should be blocked"
        );
    }
    #[cfg(windows)]
    for command in [
        "POWERS~1.EXE",
        "cmd.exe.",
        r"C:\Windows\System32\cmd.exe",
        "C:/Windows/System32/cmd.exe",
        r"C:\Windows\System32\WindowsPowerShell\v1.0\PowerShell.exe",
        // Windows drops `.` and resolves `..` after a file name.
        r"C:\Windows\System32\cmd.exe\.",
        r"C:\Windows\System32\cmd.exe\x\..",
        r"C:\Windows\System32\cmd.exe\..\cmd.exe\.",
        r"C:\Program Files\PowerShell\7\pwsh.exe\x\..",
        r"C:\Windows\System32\cmd.exe\...",
        r"C:\Windows\System32\wsl.exe",
        "C:cmd.exe",
        "C:",
        r"tools\C:",
        r"C:\Windows\System32\cmd.exe\. .",
        r"C:\Windows\System32\cmd.exe\ .",
        r"C:\Windows\System32\cmd.exe\. \..",
        r"C:\Windows\System32\cmd.exe\.. \..",
        r"C:\Windows\System32\cmd.exe\ . \..",
        r"C:\Windows\System32\cmd.exe\...\..",
    ] {
        assert!(
            !command_allowed_by_profile(McpSandboxProfile::Balanced, command, &[]),
            "{command} should be blocked"
        );
    }
    for command in ["node", "node.exe", "uvx"] {
        assert!(
            command_allowed_by_profile(McpSandboxProfile::Balanced, command, &[]),
            "{command} should be allowed"
        );
    }
    #[cfg(windows)]
    for command in [
        r"C:\Program Files\nodejs\node.exe",
        r"C:\Windows\System32\...\..\Windows\System32\node.exe",
    ] {
        assert!(
            command_allowed_by_profile(McpSandboxProfile::Balanced, command, &[]),
            "{command} should be allowed"
        );
    }
    #[cfg(not(windows))]
    {
        assert!(command_allowed_by_profile(
            McpSandboxProfile::Balanced,
            "/tmp/.../node",
            &[]
        ));
        assert!(command_allowed_by_profile(
            McpSandboxProfile::Balanced,
            "/tmp/worker~1",
            &[]
        ));
        assert!(!command_allowed_by_profile(
            McpSandboxProfile::Strict,
            r"/tmp/other\node",
            &["node".to_string()]
        ));
    }
    let allowlist = vec!["pwsh".to_string()];
    for command in [
        "pwsh",
        "pwsh.exe",
        #[cfg(windows)]
        r"C:\Program Files\PowerShell\7\pwsh.exe",
        #[cfg(not(windows))]
        "/usr/local/bin/pwsh.exe",
    ] {
        assert!(
            command_allowed_by_profile(McpSandboxProfile::Balanced, command, &allowlist),
            "{command} should be allowlisted"
        );
    }
}

#[test]
fn test_sanitize_child_env_balanced_removes_secrets() {
    let mut env = HashMap::new();
    env.insert("PATH".to_string(), "/usr/bin".to_string());
    env.insert("OPENAI_API_KEY".to_string(), "secret".to_string());
    env.insert("CUSTOM_FLAG".to_string(), "1".to_string());
    let sanitized = sanitize_child_env(&env, McpSandboxProfile::Balanced);
    assert!(sanitized.contains_key("PATH"));
    assert!(sanitized.contains_key("CUSTOM_FLAG"));
    assert!(!sanitized.contains_key("OPENAI_API_KEY"));
}

#[test]
fn test_sanitize_child_env_strict_allows_whitelist_only() {
    let mut env = HashMap::new();
    env.insert("PATH".to_string(), "/usr/bin".to_string());
    env.insert("HOME".to_string(), "/tmp".to_string());
    env.insert("CUSTOM_FLAG".to_string(), "1".to_string());
    env.insert("MCP_ENDPOINT".to_string(), "x".to_string());
    let sanitized = sanitize_child_env(&env, McpSandboxProfile::Strict);
    assert!(sanitized.contains_key("PATH"));
    assert!(sanitized.contains_key("HOME"));
    assert!(sanitized.contains_key("MCP_ENDPOINT"));
    assert!(!sanitized.contains_key("CUSTOM_FLAG"));
}

#[test]
fn relaxed_child_environment_preserves_fixture_values() {
    let env = HashMap::from([
        ("LANG".to_string(), "C".to_string()),
        ("MCP_REGION".to_string(), "fixture".to_string()),
        ("CUSTOM_FLAG".to_string(), "1".to_string()),
    ]);
    assert_eq!(sanitize_child_env(&env, McpSandboxProfile::Relaxed), env);
}

#[test]
fn test_enforce_message_size() {
    assert!(enforce_message_size(128, 256).is_ok());
    let err = enforce_message_size(257, 256).expect_err("must fail");
    assert!(matches!(err, McpError::Protocol { .. }));
}

/// Reads one HTTP request from `listener`, body included, and answers
/// `reply`; returns the request's head, lower-cased. The reply says
/// `Connection: close`, as the connection is dropped after it: a client
/// that pooled it could send its next request there and fail. The whole
/// request is read first, as dropping a connection with unread bytes
/// resets it, and the client can then fail before reading the reply.
/// Either failure leaves the next `answer_once` waiting for a connection
/// that never comes.
async fn answer_once(listener: &tokio::net::TcpListener, reply: String) -> String {
    answer_once_with_body(listener, reply).await.0
}

pub(crate) async fn answer_once_with_body(
    listener: &tokio::net::TcpListener,
    reply: String,
) -> (String, String) {
    use tokio::io::AsyncWriteExt;
    let (mut stream, _) = listener.accept().await.expect("accept");
    let request = read_request(&mut stream).await;
    let reply = reply.replacen("\r\n", "\r\nConnection: close\r\n", 1);
    stream
        .write_all(reply.as_bytes())
        .await
        .expect("write reply");
    request
}

#[tokio::test]
async fn modern_http_discovers_and_mirrors_a_nested_parameter_on_a_scoped_stream() {
    use crate::{McpClient, McpServerConfig};
    use serde_json::json;
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let mut config = McpServerConfig::http(url);
    config.modern_http = Some(true);
    let mut client = McpClient::new(config);
    let responder = async {
        let head = answer_once(
                &server,
                json_reply(r#"{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{}}}}"#),
            )
            .await;
        assert!(head.starts_with("post /mcp "));
        assert!(head.contains("mcp-method: server/discover\r\n"));
        assert!(head.contains("mcp-protocol-version: 2026-07-28\r\n"));
        assert!(!head.contains("mcp-session-id"));
        let head = answer_once(
                &server,
                json_reply(r#"{"jsonrpc":"2.0","id":2,"result":{"resultType":"complete","tools":[{"name":"valid","inputSchema":{"type":"object","properties":{"options":{"type":"object","properties":{"region":{"type":"string","x-mcp-header":"Region"}}}}}},{"name":"invalid","inputSchema":{"type":"object","properties":{"value":{"type":"number","x-mcp-header":"Value"}}}},{"name":"null-schema","inputSchema":null}]}}"#),
            )
            .await;
        assert!(head.contains("mcp-method: tools/list\r\n"));

        let events = concat!(
                ": ready\r\n\r\n",
                "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"resultType\":\"complete\"}}\r\n\r\n",
                "data: {\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"resultType\":\"complete\",\"content\":[{\"type\":\"text\",\"text\":\"synthetic\"}]}}\r\n\r\n"
            );
        let head = answer_once(
                &server,
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{events}", events.len()),
            )
            .await;
        assert!(head.contains("mcp-method: tools/call\r\n"));
        assert!(head.contains("mcp-name: valid\r\n"));
        assert!(head.contains("mcp-param-region: local\r\n"));
    };
    let exercise = async {
        client.connect().await.unwrap();
        assert_eq!(client.cached_tools().len(), 1);
        assert_eq!(client.cached_tools()[0].name, "valid");
        let output = client
            .call_tool("valid", json!({"options": {"region": "local"}}))
            .await
            .unwrap();
        assert_eq!(output, "synthetic");
        client.disconnect().await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(exercise, responder);
    })
    .await
    .expect("loopback protocol fixture timed out");
}

#[tokio::test]
async fn modern_http_keeps_version_refusals_authoritative() {
    use crate::{McpClient, McpServerConfig};
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let mut config = McpServerConfig::http(url);
    config.modern_http = Some(true);
    let mut client = McpClient::new(config);
    let body = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32022,"message":"synthetic private diagnostic","data":{"supported":["2025-11-25"]}}}"#;
    let response = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len(),
        );
    let (result, head) = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(client.connect(), answer_once(&server, response))
    })
    .await
    .expect("discovery should fail promptly");
    assert!(head.contains("mcp-method: server/discover\r\n"));
    let error = result.expect_err("incompatible modern version");
    assert!(matches!(error, McpError::Protocol { code: -32022, .. }));
    assert!(!error.to_string().contains("synthetic private diagnostic"));
}

#[test]
fn modern_http_accepts_only_https_or_loopback_without_url_credentials() {
    for endpoint in [
        "http://example.invalid/mcp",
        "https://synthetic@example.invalid/mcp",
    ] {
        assert!(HttpSseTransport::new(endpoint, None)
            .with_modern_http(true)
            .is_err());
    }
    for endpoint in [
        "http://127.0.0.1:5050/mcp",
        "http://[::1]/mcp",
        "https://example.invalid/mcp",
    ] {
        assert!(HttpSseTransport::new(endpoint, None)
            .with_modern_http(true)
            .is_ok());
    }
}

#[tokio::test]
async fn redirects_stay_within_the_origin() {
    let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let first_url = format!("http://{}", first.local_addr().unwrap());
    let other_url = format!("http://{}", other.local_addr().unwrap());
    let redirect = |to: &str| {
        format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n")
    };
    let ok = "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n".to_string();
    let message = serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"});

    // Within the origin the redirect is followed, header and all.
    let mut transport = HttpSseTransport::new(&format!("{first_url}/mcp"), None)
        .with_headers([("x-consumer-api-key".to_string(), "k".to_string())]);
    let server = async {
        answer_once(&first, redirect(&format!("{first_url}/moved"))).await;
        answer_once(&first, ok.clone()).await
    };
    let (sent, followed) = tokio::join!(transport.send(message.clone()), server);
    sent.expect("same-origin redirect followed");
    assert!(followed.starts_with("post /moved"), "{followed}");
    assert!(followed.contains("x-consumer-api-key: k"), "{followed}");

    // To another origin it is not, so the key never leaves.
    // (Were it followed, the other origin would never answer and the
    // send would wait; the timeout turns that into a failure.)
    let (sent, _) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            transport.send(message),
            answer_once(&first, redirect(&format!("{other_url}/mcp")))
        )
    })
    .await
    .expect("the redirect to the other origin was followed");
    assert!(sent.is_err(), "the 307 itself is the answer");
    let reached = tokio::time::timeout(Duration::from_millis(300), other.accept()).await;
    assert!(reached.is_err(), "the other origin was contacted");

    // Nor without configured headers: the session id stays home too.
    let mut transport = HttpSseTransport::new(&format!("{first_url}/mcp"), None);
    transport.session_id = Some("s-1".to_string());
    let (sent, _) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            transport.send(serde_json::json!({"jsonrpc": "2.0", "method": "ping"})),
            answer_once(&first, redirect(&format!("{other_url}/mcp")))
        )
    })
    .await
    .expect("the redirect to the other origin was followed");
    assert!(sent.is_err(), "the 307 itself is the answer");
    let reached = tokio::time::timeout(Duration::from_millis(300), other.accept()).await;
    assert!(reached.is_err(), "the other origin was contacted");
}

fn json_reply(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

mod http_transport_contract;

// Each stub closes the connection after one reply, so it says so: a
// client that pooled it would otherwise send the next request into a
// closed socket.
const NOT_FOUND: &str = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

#[tokio::test]
async fn legacy_retry_failure_keeps_early_notifications_available() {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let first = serde_json::json!({"jsonrpc":"2.0","method":"notifications/message","params":{"data":"first"}});
    let second = serde_json::json!({"jsonrpc":"2.0","method":"notifications/message","params":{"data":"second"}});
    let event = format!(
        "event: message\ndata: {}\n\n",
        serde_json::json!([first, second])
    );
    let opening = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{event}",
            event.len()
        );
    let stub = tokio::spawn(async move {
        for (route, response) in [
                ("post /mcp ", NOT_FOUND),
                ("get /mcp/sse ", opening.as_str()),
                (
                    "post /mcp/message ",
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 11\r\nConnection: close\r\n\r\nunavailable",
                ),
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (head, _) = read_request(&mut stream).await;
                assert!(head.starts_with(route), "{head}");
                stream.write_all(response.as_bytes()).await.unwrap();
            }
    });
    let mut transport = HttpSseTransport::new(&url, None);
    tokio::time::timeout(Duration::from_secs(5), async {
            let error = transport
                .send(serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
                .await
                .unwrap_err();
            assert!(matches!(
                error,
                McpError::NotConfigured(message) if message.contains("503") && message.ends_with("unavailable")
            ));
            assert_eq!(transport.receive().await.unwrap(), first);
            assert_eq!(transport.receive().await.unwrap(), second);
            assert!(matches!(
                transport.receive().await,
                Err(McpError::ConnectionError(message)) if message.contains("No pending response")
            ));
            stub.await.unwrap();
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn invalid_http_reply_encoding_does_not_block_the_next_reply() {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let replies: [(&str, &[u8]); 3] = [
        ("text/event-stream", b"data: \xff\n\n"),
        ("application/json", b"{\"result\":\"\xff\"}"),
        (
            "application/json",
            br#"{"jsonrpc":"2.0","id":3,"result":{"tools":[]}}"#,
        ),
    ];
    let stub = tokio::spawn(async move {
        for (index, (media_type, reply)) in replies.into_iter().enumerate() {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (head, body) = read_request(&mut stream).await;
            assert!(head.starts_with("post /mcp "), "{head}");
            let request: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(request["id"], index + 1);
            let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {media_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.len()
                );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(reply).await.unwrap();
        }
    });
    let mut transport = HttpSseTransport::new(&url, None);
    tokio::time::timeout(Duration::from_secs(5), async {
        for id in [1, 2] {
            let error = transport
                .send(serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/list"}))
                .await
                .unwrap_err();
            assert!(matches!(
                error,
                McpError::Protocol { code: -32700, message }
                    if message.starts_with("Invalid UTF-8 in response")
            ));
        }
        transport
            .send(serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}))
            .await
            .unwrap();
        assert_eq!(
            transport.receive().await.unwrap(),
            serde_json::json!({"jsonrpc":"2.0","id":3,"result":{"tools":[]}})
        );
        stub.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn buffered_legacy_messages_report_encoding_and_json_errors() {
    for (bytes, expected) in [
        (
            b"event: message\ndata: \xff\n\n".as_slice(),
            "Invalid UTF-8 in event stream",
        ),
        (
            b"event: message\ndata: {\n\n".as_slice(),
            "Invalid JSON in event stream",
        ),
    ] {
        let mut transport = HttpSseTransport::new("http://127.0.0.1:1/mcp", None);
        transport.legacy_bytes.extend_from_slice(bytes);
        assert!(matches!(
            transport.receive().await,
            Err(McpError::Protocol { code: -32700, message }) if message.starts_with(expected)
        ));
    }
}

#[tokio::test]
async fn the_first_post_goes_to_the_url_even_where_sse_would_answer() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let mut transport = HttpSseTransport::new(&url, None);
    // The server answers any GET with 200, as one serving both kinds would.
    let (started, probe) = tokio::join!(
        transport.start(),
        answer_once(
            &server,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 0\r\n\r\n"
                .to_string()
        )
    );
    started.expect("start");
    assert!(probe.starts_with("get /mcp "), "{probe}");
    let (sent, head) = tokio::join!(
        transport.send(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"})),
        answer_once(
            &server,
            json_reply(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#)
        )
    );
    sent.expect("streamable reply");
    assert!(head.starts_with("post /mcp "), "{head}");
    assert!(!transport.legacy_sse);
    assert_eq!(transport.receive().await.unwrap()["id"], 1);
    // Settled: a later 404 is an error, not a reason to probe /sse.
    let (sent, _) = tokio::join!(
        transport.send(serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "ping"})),
        answer_once(&server, NOT_FOUND.to_string())
    );
    assert!(sent.is_err());
    let probed = tokio::time::timeout(Duration::from_millis(300), server.accept()).await;
    assert!(probed.is_err(), "a settled transport probed /sse");
}

#[tokio::test]
async fn an_unavailable_legacy_endpoint_preserves_the_first_post_error() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let mut transport = HttpSseTransport::new(&url, None);
    let initialize = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
    let script = async {
        let first = answer_once(&server, NOT_FOUND.to_string()).await;
        let probe = answer_once(
            &server,
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_string(),
        )
        .await;
        (first, probe)
    };
    let (sent, (first, probe)) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(transport.send(initialize), script)
    })
    .await
    .expect("the client attempts the legacy endpoint");

    assert!(first.starts_with("post /mcp "), "{first}");
    assert!(probe.starts_with("get /mcp/sse "), "{probe}");
    assert!(matches!(sent, Err(McpError::ResourceNotFound(message)) if message.contains("404")));
    assert!(!transport.legacy_sse);
}

#[tokio::test]
async fn legacy_stream_delivers_an_initial_notification_and_reports_eof() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let mut transport = HttpSseTransport::new(&url, None);
    let notification =
        serde_json::json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
    let events = format!("event: message\ndata: {notification}\n\n");
    let script = async {
        let first = answer_once(&listener, NOT_FOUND.to_string()).await;
        let probe = answer_once(
                &listener,
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{events}",
                    events.len()
                ),
            )
            .await;
        let retry = answer_once(
            &listener,
            "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n".to_string(),
        )
        .await;
        (first, probe, retry)
    };
    let initialize = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
    tokio::time::timeout(Duration::from_secs(10), async {
        let (sent, (first, probe, retry)) = tokio::join!(transport.send(initialize), script);
        sent.unwrap();
        assert!(first.starts_with("post /mcp "), "{first}");
        assert!(probe.starts_with("get /mcp/sse "), "{probe}");
        assert!(retry.starts_with("post /mcp/message "), "{retry}");
        assert_eq!(transport.receive().await.unwrap(), notification);
        assert!(matches!(
            transport.receive().await,
            Err(McpError::ConnectionError(message)) if message.contains("No pending response")
        ));
    })
    .await
    .expect("the legacy stream delivers a notification and closes");
}

#[tokio::test]
async fn a_legacy_post_refusal_preserves_its_status_and_body() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let mut transport = HttpSseTransport::new(&url, None);
    let initialize = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
    let body = "unsupported protocol version";
    let script = async {
        let first = answer_once(&server, NOT_FOUND.to_string()).await;
        let probe = answer_once(
                &server,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nmcp-message-endpoint: /mcp/message\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
            )
            .await;
        let posted = answer_once(
                &server,
                format!(
                    "HTTP/1.1 422 Unprocessable Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
            )
            .await;
        (first, probe, posted)
    };
    let (sent, (first, probe, posted)) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(transport.send(initialize), script)
    })
    .await
    .expect("the client retries the request at the legacy message endpoint");

    assert!(first.starts_with("post /mcp "), "{first}");
    assert!(probe.starts_with("get /mcp/sse "), "{probe}");
    assert!(posted.starts_with("post /mcp/message "), "{posted}");
    assert!(matches!(sent, Err(McpError::InvalidParams(message))
            if message.contains("422") && message.contains(body)));
}

#[tokio::test]
async fn an_older_server_is_found_after_a_404_and_its_endpoint_kept_in_origin() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let sse = |endpoint: &str| {
        format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nmcp-message-endpoint: {endpoint}\r\nContent-Length: 0\r\n\r\n"
            )
    };
    let initialize = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});

    let mut transport = HttpSseTransport::new(&url, None);
    let script = async {
        let first = answer_once(&server, NOT_FOUND.to_string()).await;
        let probe = answer_once(&server, sse("/mcp/message")).await;
        let posted = answer_once(
            &server,
            json_reply(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#),
        )
        .await;
        (first, probe, posted)
    };
    // Bounded: a client that fails early leaves the script waiting for
    // a connection for good.
    let (sent, (first, probe, posted)) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(transport.send(initialize.clone()), script)
    })
    .await
    .expect("the exchange with the stub waited");
    sent.expect("legacy reply");
    assert!(first.starts_with("post /mcp "), "{first}");
    assert!(probe.starts_with("get /mcp/sse "), "{probe}");
    assert!(posted.starts_with("post /mcp/message "), "{posted}");
    assert_eq!(transport.receive().await.unwrap()["id"], 1);

    // An endpoint on another origin is refused before anything is sent.
    let other_endpoint = format!("http://{}/steal", other.local_addr().unwrap());
    let mut transport = HttpSseTransport::new(&url, Some("token".to_string()));
    let script = async {
        answer_once(&server, NOT_FOUND.to_string()).await;
        answer_once(&server, sse(&other_endpoint)).await
    };
    let (sent, _) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(transport.send(initialize), script)
    })
    .await
    .expect("the exchange with the stub waited");
    let err = sent.expect_err("endpoint on another origin");
    assert!(err.to_string().contains("another origin"), "{err}");
    let reached = tokio::time::timeout(Duration::from_millis(300), other.accept()).await;
    assert!(reached.is_err(), "the other origin was contacted");
}

#[tokio::test]
async fn an_sse_reply_left_open_returns_at_its_response() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let held = tokio::spawn(async move {
        let (mut stream, _) = server.accept().await.expect("accept");
        let mut buf = vec![0; 8192];
        let _ = stream.read(&mut buf).await;
        let events = concat!(
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{}}\n\n",
        );
        stream
            .write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n{events}")
                    .as_bytes(),
            )
            .await
            .expect("write");
        // The stream stays open until the test finishes.
        let _ = done_rx.await;
    });
    let mut transport = HttpSseTransport::new(&url, None);
    tokio::time::timeout(
        Duration::from_secs(5),
        transport.send(serde_json::json!({"jsonrpc": "2.0", "id": 7, "method": "tools/list"})),
    )
    .await
    .expect("send waited for the stream to close")
    .expect("sse reply");
    assert_eq!(
        transport.receive().await.unwrap()["method"],
        "notifications/progress"
    );
    assert_eq!(transport.receive().await.unwrap()["id"], 7);
    drop(done_tx);
    held.await.unwrap();
}

#[test]
fn an_sse_response_ends_at_its_own_event_whatever_the_line_endings() {
    let response = "data: {\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{}}";
    for ending in ["\n\n", "\r\n\r\n", "\r\n\n", "\r\r"] {
        let progress = format!("data: {{\"jsonrpc\":\"2.0\",\"method\":\"p\"}}{ending}");
        let head = format!("{progress}{response}{ending}");
        // What follows: half of a 2-byte character, then a large event.
        let mut body = head.clone().into_bytes();
        body.extend_from_slice(&"\u{e9}".as_bytes()[..1]);
        body.extend_from_slice(format!("data: {}", "x".repeat(4096)).as_bytes());
        let end = SseResponseFinder::default()
            .find(&body)
            .unwrap()
            .expect("response found");
        // At the blank line's end (a CRLF one ends at its CR).
        assert!(
            end <= head.len() && head.len() - end <= 1,
            "{ending:?}: {end}"
        );
        let messages =
            http_reply_messages(std::str::from_utf8(&body[..end]).unwrap(), true).unwrap();
        assert_eq!(messages.len(), 2, "{ending:?}");
        assert_eq!(messages[1]["id"], 3, "{ending:?}");

        // Arriving a byte at a time, so every split falls somewhere,
        // including between a CR and its LF: the same end.
        let mut finder = SseResponseFinder::default();
        let found = (0..=body.len()).find_map(|k| finder.find(&body[..k]).unwrap());
        assert_eq!(found, Some(end), "{ending:?}");
    }
    // Not complete yet: nothing found.
    let partial = b"data: {\"jsonrpc\":\"2.0\",\"method\":\"p\"}\n\ndata: {\"id\":";
    assert_eq!(SseResponseFinder::default().find(partial).unwrap(), None);
}

#[test]
fn sse_response_reports_invalid_text_as_a_protocol_error() {
    let response = b"data: \xff\n\n";
    assert!(matches!(
        SseResponseFinder::default().find(response),
        Err(McpError::Protocol { code: -32700, message })
            if message.contains("Invalid UTF-8 in response")
    ));
}

#[tokio::test]
async fn the_older_kind_is_tried_after_any_4xx_but_an_authentication_refusal() {
    let sse = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 0\r\n\r\n";
    let initialize = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
    for (status, tries_older) in [
        ("400 Bad Request", true),
        ("405 Method Not Allowed", true),
        ("406 Not Acceptable", true),
        ("415 Unsupported Media Type", true),
        ("401 Unauthorized", false),
        ("403 Forbidden", false),
    ] {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", server.local_addr().unwrap());
        let refused = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
        let mut transport = HttpSseTransport::new(&url, None);
        if tries_older {
            let script = async {
                answer_once(&server, refused).await;
                let probe = answer_once(&server, sse.to_string()).await;
                let posted = answer_once(
                    &server,
                    json_reply(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#),
                )
                .await;
                (probe, posted)
            };
            let (sent, (probe, posted)) = tokio::join!(transport.send(initialize.clone()), script);
            sent.expect(status);
            assert!(probe.starts_with("get /mcp/sse "), "{status}: {probe}");
            assert!(
                posted.starts_with("post /mcp/message "),
                "{status}: {posted}"
            );
        } else {
            let (sent, _) = tokio::join!(
                transport.send(initialize.clone()),
                answer_once(&server, refused)
            );
            assert!(sent.is_err(), "{status}");
            let probed = tokio::time::timeout(Duration::from_millis(300), server.accept()).await;
            assert!(probed.is_err(), "{status} probed /sse");
        }
    }
}

#[tokio::test]
async fn an_open_sse_reply_with_a_split_character_after_its_response_is_read() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let held = tokio::spawn(async move {
        let (mut stream, _) = server.accept().await.expect("accept");
        let mut buf = vec![0; 8192];
        let _ = stream.read(&mut buf).await;
        let mut reply = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n".to_vec();
        reply.extend_from_slice(b"data: {\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{}}\r\r");
        reply.extend_from_slice(&"\u{e9}".as_bytes()[..1]);
        stream.write_all(&reply).await.expect("write");
        let _ = done_rx.await;
    });
    let mut transport = HttpSseTransport::new(&url, None);
    tokio::time::timeout(
        Duration::from_secs(5),
        transport.send(serde_json::json!({"jsonrpc": "2.0", "id": 9, "method": "tools/list"})),
    )
    .await
    .expect("send waited for the stream to close")
    .expect("sse reply");
    assert_eq!(transport.receive().await.unwrap()["id"], 9);
    drop(done_tx);
    held.await.unwrap();
}

/// Reads one HTTP request, body included: its head, lower-cased, and its
/// body.
pub(crate) async fn read_request(stream: &mut tokio::net::TcpStream) -> (String, String) {
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    let mut buf = vec![0; 8192];
    loop {
        let n = stream.read(&mut buf).await.expect("read request");
        bytes.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&bytes).to_string();
        if let Some(end) = text.find("\r\n\r\n") {
            let head = text[..end].to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |v| v.trim().parse::<usize>().expect("length"));
            if n == 0 || bytes.len() >= end + 4 + length {
                return (head, text[end + 4..].to_string());
            }
        }
        assert!(n > 0, "connection closed mid-request");
    }
}

#[tokio::test]
async fn client_uses_the_negotiated_version_for_subsequent_http_requests() {
    use crate::client::{McpClient, McpServerConfig};
    use tokio::io::AsyncWriteExt;

    for version in ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"] {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", server.local_addr().unwrap());
        let stub = tokio::spawn(async move {
            for method in ["", "initialize", "notifications/initialized", "tools/list"] {
                let (mut stream, _) = server.accept().await.unwrap();
                let (head, body) = read_request(&mut stream).await;
                let (status, reply) = if method.is_empty() {
                    assert!(head.starts_with("get /mcp "));
                    ("405 Method Not Allowed", String::new())
                } else {
                    let request: Value = serde_json::from_str(&body).expect("JSON request");
                    assert_eq!(request["method"], method);
                    let headers: Vec<_> = head
                        .lines()
                        .filter_map(|line| line.strip_prefix("mcp-protocol-version:"))
                        .map(str::trim)
                        .collect();
                    match method {
                        "initialize" => {
                            assert_eq!(request["params"]["protocolVersion"], "2025-11-25");
                            assert!(headers.is_empty(), "no version was negotiated yet");
                            (
                                "200 OK",
                                serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": request["id"],
                                    "result": {
                                        "protocolVersion": version,
                                        "capabilities": {"tools": {}},
                                        "serverInfo": {"name": "loopback-stub"}
                                    }
                                })
                                .to_string(),
                            )
                        }
                        "notifications/initialized" => {
                            assert_eq!(headers, [version]);
                            ("202 Accepted", String::new())
                        }
                        _ => {
                            assert_eq!(headers, [version]);
                            (
                                "200 OK",
                                serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": request["id"],
                                    "result": {"tools": []}
                                })
                                .to_string(),
                            )
                        }
                    }
                };
                let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let config: McpServerConfig = serde_json::from_value(serde_json::json!({
            "url": url,
            "headers": {"Mcp-Protocol-Version": "ignored-override"}
        }))
        .unwrap();
        let result = McpClient::new(config).connect().await;
        tokio::time::timeout(Duration::from_secs(5), stub)
            .await
            .expect("server did not receive the complete handshake")
            .expect("server rejected the client's handshake");
        result.expect("connect to loopback server");
    }
}

/// An older HTTP+SSE server as the 2024-11-05 specification describes
/// it: the GET stream's first event names the message endpoint, each
/// POST is answered `202 Accepted`, and its reply comes as a `message`
/// event on the held stream.
#[tokio::test]
async fn an_older_server_replying_on_its_held_stream_is_read() {
    let (mut transport, stub) =
        older_server("text/event-stream", ENDPOINT, OlderStream::Replies).await;
    let exchange = async {
        transport
            .send(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}))
            .await
            .expect("initialize sent");
        let first = transport.receive().await.expect("initialize answered");
        transport
            .send(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await
            .expect("notification sent");
        transport
            .send(serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
            .await
            .expect("tools/list sent");
        let second = transport.receive().await.expect("tools/list answered");
        (first, second)
    };
    let (first, second) = tokio::time::timeout(Duration::from_secs(10), exchange)
        .await
        .expect("the exchange waited");
    assert!(transport.legacy_sse);
    assert_eq!(first["id"], 1);
    assert_eq!(first["result"]["posted"], 1);
    assert_eq!(second["id"], 2);
    assert_eq!(second["result"]["posted"], 3);
    stub.abort();
}

/// How the older server stub writes its held event stream.
#[derive(Clone, Copy, PartialEq)]
enum OlderStream {
    /// Names its endpoint, then sends each reply as an event.
    Replies,
    /// Names its endpoint, then holds each reply until the next and
    /// writes the 2 events at once.
    RepliesInPairs,
    /// Sends a comment every 20 ms and never names its endpoint.
    PingsBeforeEndpoint,
    /// Names its endpoint, then sends a comment every 20 ms and no reply.
    PingsInsteadOfReplies,
    /// Names its endpoint, then writes one event 40 bytes at a time and
    /// never ends it.
    UnendingEvent,
}

/// An older HTTP+SSE server on `server` whose stream has `content_type`
/// and names `endpoint`, answering each POST there `202 Accepted`.
fn spawn_older_server(
    server: tokio::net::TcpListener,
    content_type: &'static str,
    endpoint: &'static str,
    kind: OlderStream,
) -> tokio::task::JoinHandle<()> {
    use tokio::io::AsyncWriteExt;
    tokio::spawn(async move {
        let (replies, to_stream) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let mut to_stream = Some(to_stream);
        let mut posted = 0;
        loop {
            let (mut stream, _) = server.accept().await.expect("accept");
            let (head, body) = read_request(&mut stream).await;
            if head.starts_with("get /mcp/sse ") {
                let mut to_stream = to_stream.take().expect("one event stream");
                tokio::spawn(async move {
                    let mut opening =
                        format!("HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\n\r\n");
                    if kind != OlderStream::PingsBeforeEndpoint {
                        opening.push_str(": a comment first\r\n\r\n");
                        opening.push_str(&format!("event: endpoint\r\ndata: {endpoint}\r\n\r\n"));
                    }
                    stream
                        .write_all(opening.as_bytes())
                        .await
                        .expect("write stream head");
                    let event = |reply: Value| format!("event: message\ndata: {reply}\n\n");
                    match kind {
                        OlderStream::Replies => {
                            while let Some(reply) = to_stream.recv().await {
                                let _ = stream.write_all(event(reply).as_bytes()).await;
                            }
                        }
                        OlderStream::RepliesInPairs => {
                            while let (Some(a), Some(b)) =
                                (to_stream.recv().await, to_stream.recv().await)
                            {
                                let both = event(a) + &event(b);
                                let _ = stream.write_all(both.as_bytes()).await;
                            }
                        }
                        OlderStream::PingsBeforeEndpoint | OlderStream::PingsInsteadOfReplies => {
                            while stream.write_all(b": ping\n\n").await.is_ok() {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                        }
                        OlderStream::UnendingEvent => {
                            let _ = stream.write_all(b"data: ").await;
                            while stream.write_all(&[b'x'; 40]).await.is_ok() {
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                        }
                    }
                });
            } else if head.starts_with("post /mcp/messages?session_id=s1 ") {
                let message: Value = serde_json::from_str(&body).expect("posted json");
                posted += 1;
                if let Some(id) = message.get("id") {
                    let _ = replies.send(serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {"posted": posted}}));
                }
                stream
                        .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 8\r\nConnection: close\r\n\r\nAccepted")
                        .await
                        .expect("write 202");
            } else {
                stream
                    .write_all(NOT_FOUND.as_bytes())
                    .await
                    .expect("write 404");
            }
        }
    })
}

/// Sends initialize, the initialized notification and tools/list, then
/// reads 2 replies.
async fn exchange_three(transport: &mut HttpSseTransport) -> Result<(Value, Value), McpError> {
    transport
        .send(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}))
        .await?;
    transport
        .send(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await?;
    transport
        .send(serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .await?;
    Ok((transport.receive().await?, transport.receive().await?))
}

async fn older_server(
    content_type: &'static str,
    endpoint: &'static str,
    kind: OlderStream,
) -> (HttpSseTransport, tokio::task::JoinHandle<()>) {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let stub = spawn_older_server(server, content_type, endpoint, kind);
    (HttpSseTransport::new(&url, None), stub)
}

const ENDPOINT: &str = "/mcp/messages?session_id=s1";

#[tokio::test]
async fn an_older_server_whose_content_type_is_in_another_case_is_read() {
    let (mut transport, stub) = older_server(
        "Text/Event-Stream; charset=utf-8",
        ENDPOINT,
        OlderStream::Replies,
    )
    .await;
    let (first, second) =
        tokio::time::timeout(Duration::from_secs(10), exchange_three(&mut transport))
            .await
            .expect("the exchange waited")
            .expect("the exchange");
    assert_eq!(first["id"], 1);
    assert_eq!(second["id"], 2);
    stub.abort();
}

#[tokio::test]
async fn older_server_events_are_held_to_the_size_limit_one_by_one() {
    let (mut transport, stub) =
        older_server("text/event-stream", ENDPOINT, OlderStream::RepliesInPairs).await;
    // Each event is about 70 bytes; the 2 written together are not.
    transport.max_message_bytes = 100;
    let (first, second) =
        tokio::time::timeout(Duration::from_secs(10), exchange_three(&mut transport))
            .await
            .expect("the exchange waited")
            .expect("2 events under the limit, read in one chunk");
    assert_eq!(first["id"], 1);
    assert_eq!(second["id"], 2);
    stub.abort();
}

#[tokio::test]
async fn an_older_server_event_that_never_ends_is_refused_once_over_the_limit() {
    let (mut transport, stub) =
        older_server("text/event-stream", ENDPOINT, OlderStream::UnendingEvent).await;
    // Each chunk is under the limit; the event they add up to is not.
    transport.max_message_bytes = 100;
    let refused = tokio::time::timeout(Duration::from_secs(10), exchange_three(&mut transport))
        .await
        .expect("the exchange waited");
    assert!(
        matches!(refused, Err(McpError::Protocol { code: -32600, .. })),
        "{refused:?}"
    );
    stub.abort();
}

#[tokio::test]
async fn an_older_server_event_over_the_size_limit_is_refused() {
    let (mut transport, stub) =
        older_server("text/event-stream", ENDPOINT, OlderStream::Replies).await;
    transport.max_message_bytes = 60;
    let refused = tokio::time::timeout(Duration::from_secs(10), exchange_three(&mut transport))
        .await
        .expect("the exchange waited");
    assert!(refused.is_err(), "{refused:?}");
    stub.abort();
}

#[tokio::test]
async fn comments_do_not_extend_the_wait_for_an_older_server_endpoint() {
    let (mut transport, stub) = older_server(
        "text/event-stream",
        ENDPOINT,
        OlderStream::PingsBeforeEndpoint,
    )
    .await;
    transport.connect_timeout = Duration::from_millis(300);
    let sent = tokio::time::timeout(
        Duration::from_secs(5),
        transport.send(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"})),
    )
    .await;
    assert!(sent.is_ok(), "comments held the endpoint wait open");
    stub.abort();
}

#[tokio::test]
async fn comments_do_not_extend_the_wait_for_an_older_server_reply() {
    let (mut transport, stub) = older_server(
        "text/event-stream",
        ENDPOINT,
        OlderStream::PingsInsteadOfReplies,
    )
    .await;
    transport.sse_read_timeout = Duration::from_millis(300);
    transport
        .send(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}))
        .await
        .expect("initialize sent");
    let received = tokio::time::timeout(Duration::from_secs(5), transport.receive())
        .await
        .expect("comments held the reply wait open");
    assert!(received.is_err(), "{received:?}");
    stub.abort();
}

#[tokio::test]
async fn an_older_server_endpoint_on_another_origin_is_refused() {
    let (mut transport, stub) = older_server(
        "text/event-stream",
        "http://elsewhere.invalid/messages",
        OlderStream::Replies,
    )
    .await;
    let sent = tokio::time::timeout(
        Duration::from_secs(10),
        transport.send(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"})),
    )
    .await
    .expect("the send waited");
    assert!(sent.is_err(), "{sent:?}");
    stub.abort();
    let _ = stub.await;
    tokio::task::yield_now().await;
}

#[test]
fn max_message_bytes_default_per_sandbox_profile() {
    assert_eq!(
        mcp_max_message_bytes(McpSandboxProfile::Strict),
        DEFAULT_MCP_MAX_MESSAGE_BYTES_STRICT
    );
    assert_eq!(
        mcp_max_message_bytes(McpSandboxProfile::Relaxed),
        DEFAULT_MCP_MAX_MESSAGE_BYTES_RELAXED
    );
}

#[test]
fn sandbox_cwd_stderr_fallback_and_server_stdio_default() {
    assert_eq!(
        sandbox_cwd_from(McpSandboxProfile::Balanced, Some(" /tmp/mcp-cwd ")),
        Some(PathBuf::from("/tmp/mcp-cwd"))
    );
    assert_eq!(
        sandbox_cwd_from(McpSandboxProfile::Balanced, Some("   ")),
        None
    );

    let dir = tempfile::tempdir().unwrap();
    let blocking_file = dir.path().join("not-a-dir");
    std::fs::write(&blocking_file, b"x").unwrap();
    let _ = mcp_stderr_log_at(&blocking_file.join("mcp-stderr.log"), "demo");

    let _ = ServerStdioTransport::default();
}

#[cfg(windows)]
#[test]
fn windows_program_for_accepts_explicit_startable_extension() {
    let bin = tempfile::tempdir().unwrap();
    let shim = bin.path().join("hermes-mcp-explicit.cmd");
    std::fs::write(&shim, "@echo ok\r\n").unwrap();
    let mut configured = HashMap::new();
    configured.insert("PATH".to_string(), bin.path().display().to_string());
    assert_eq!(
        program_for("hermes-mcp-explicit.cmd", &configured).unwrap(),
        shim
    );
    assert_eq!(
        program_for(shim.to_str().unwrap(), &configured).unwrap(),
        shim
    );
}

#[tokio::test]
async fn stdio_framing_skips_other_headers_and_surfaces_flush_errors() {
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::{AsyncWrite, AsyncWriteExt};

    struct FailFlushWriter;
    impl AsyncWrite for FailFlushWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Err(std::io::Error::other("flush boom")))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    let mut writer = FailFlushWriter;
    writer.shutdown().await.unwrap();
    let mut server = ServerStdioTransport::with_io(std::io::Cursor::new(Vec::<u8>::new()), writer);
    let err = server
        .send(serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {}}))
        .await
        .unwrap_err();
    assert!(matches!(err, McpError::ConnectionError(m) if m.contains("Flush failed")));

    let raw = b"Content-Type: application/vscode-jsonrpc\r\nContent-Length: 2\r\n\r\n{}";
    let mut reader = BufReader::new(&raw[..]);
    let msg = read_content_length_message(&mut reader, 1024)
        .await
        .unwrap();
    assert_eq!(msg, serde_json::json!({}));
}

#[tokio::test]
async fn read_request_handles_split_tcp_packets() {
    use tokio::io::AsyncWriteExt;
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let client = tokio::spawn(async move {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(b"POST /mcp ").await.unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
        stream
            .write_all(b"HTTP/1.1\r\nContent-Length: 4\r\n\r\n")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
        stream.write_all(b"body").await.unwrap();
    });
    let (mut accepted, _) = server.accept().await.unwrap();
    let (head, body) = read_request(&mut accepted).await;
    assert!(head.starts_with("post /mcp "));
    assert_eq!(body, "body");
    client.await.unwrap();
}

#[tokio::test]
async fn http_and_sse_transports_handle_truncated_bodies_and_legacy_edge_cases() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let stub = tokio::spawn(async move {
        let responses = [
                // 1. HttpTransport 500 truncated body
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 100\r\nConnection: close\r\n\r\n",
                // 2. HttpTransport 200 truncated body
                "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n",
                // 3. HttpSseTransport POST 500 truncated body
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 100\r\nConnection: close\r\n\r\n",
                // 4. HttpSseTransport POST 200 truncated body
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\nConnection: close\r\n\r\n",
                // 5. HttpSseTransport POST 404 -> GET /sse closes immediately
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "",
                // 6. HttpSseTransport POST 404 -> GET /sse non-SSE JSON -> fallback POST 500 truncated
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nmcp-message-endpoint: /mcp/msg\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 100\r\nConnection: close\r\n\r\n",
                // 7. switch_to_legacy with first event = message
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":42,\"result\":{}}\n\n",
                // 8. switch_to_legacy with unrecognized first event name
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: custom\ndata: ignored\n\n",
                // 9. switch_to_legacy with truncated SSE body
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 100\r\nConnection: close\r\n\r\n",
            ];
        for response in responses {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await.unwrap();
            if !response.is_empty() {
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        }
    });

    let msg = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});

    let mut http = HttpTransport::new(&url, None);
    assert!(http.send(msg.clone()).await.is_err());
    assert!(http.send(msg.clone()).await.is_err());

    let mut sse = HttpSseTransport::new(&url, None);
    assert!(sse.send(msg.clone()).await.is_err());
    assert!(sse.send(msg.clone()).await.is_err());
    assert!(HttpSseTransport::new(&url, None)
        .send(msg.clone())
        .await
        .is_err());
    assert!(HttpSseTransport::new(&url, None)
        .send(msg.clone())
        .await
        .is_err());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut legacy_msg = HttpSseTransport::new(&url, None);
    assert!(legacy_msg.switch_to_legacy(deadline).await.unwrap());
    assert_eq!(legacy_msg.receive().await.unwrap()["id"], 42);
    assert!(legacy_msg
        .next_legacy_event(deadline)
        .await
        .unwrap()
        .is_none());
    assert!(legacy_msg
        .next_legacy_event(deadline)
        .await
        .unwrap()
        .is_none());

    let mut legacy_custom = HttpSseTransport::new(&url, None);
    assert!(legacy_custom.switch_to_legacy(deadline).await.unwrap());

    let mut legacy_err = HttpSseTransport::new(&url, None);
    assert!(legacy_err.switch_to_legacy(deadline).await.is_err());

    stub.await.unwrap();
}
