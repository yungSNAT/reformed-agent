// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashMap;

use serde_json::json;
use tokio::io::AsyncReadExt;

use crate::{McpError, McpTransport, ServerStdioTransport, StdioTransport};

#[tokio::test]
async fn stdio_transport_send_requires_started_process() {
    let mut transport = StdioTransport::new("echo", &[], &HashMap::new(), false);
    let err = transport
        .send(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .await
        .expect_err("send before start must fail");
    assert!(matches!(err, McpError::ConnectionError(_)));
}

#[tokio::test]
async fn server_stdio_send_writes_framed_message_to_pipe() {
    let (mut client, server_side) = tokio::io::duplex(256);
    let (input, output) = tokio::io::split(server_side);
    let mut server = ServerStdioTransport::with_io(input, output);
    server.start().await.unwrap();
    server
        .send(json!({"jsonrpc": "2.0", "id": 1, "result": {}}))
        .await
        .unwrap();
    drop(server);
    let mut received = String::new();
    client.read_to_string(&mut received).await.unwrap();
    assert!(received.contains("\"id\":1"), "{received:?}");
}
