// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashMap;

use hermes_mcp::{McpError, McpTransport, StdioTransport};
use serde_json::json;

#[tokio::test]
async fn stdio_transport_send_requires_started_process() {
    let mut transport = StdioTransport::new("echo", &[], &HashMap::new(), false);
    let err = transport
        .send(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .await
        .expect_err("send before start must fail");
    assert!(matches!(err, McpError::ConnectionError(_)));
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_transport_send_fails_when_child_closes_stdin() {
    use std::time::Duration;

    let mut transport = StdioTransport::new("true", &[], &HashMap::new(), false);
    transport.start().await.expect("start short-lived child");
    for _ in 0..250 {
        if transport.server_gone() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(transport.server_gone(), "child should exit promptly");
    let err = transport
        .send(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .await
        .expect_err("writing to exited child stdin must fail");
    assert!(matches!(err, McpError::ConnectionError(_)));
    transport.close().await.unwrap();
}
