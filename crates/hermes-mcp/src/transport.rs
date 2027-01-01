// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! MCP Transport Layer
//!
//! Provides transport abstraction for MCP communication:
//! - **StdioTransport**: Communicates via stdin/stdout with a child process (JSON-RPC)
//! - **HttpTransport**: Communicates via HTTP/SSE with a remote MCP server
//!
//! The transport layer handles:
//! - Newline-delimited JSON and legacy Content-Length stdio framing
//! - Connection lifecycle (start, send, receive, close)
//! - Error handling and connection lifecycle

#[cfg(test)]
use std::collections::HashMap;
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::BufReader;
#[cfg(test)]
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
#[cfg(test)]
use tokio::process::Child;

use crate::McpError;

mod error_sanitize;
mod http;
mod http_sse;
mod http_sse_legacy;
mod modern_http;
mod sandbox_policy;
mod server;
mod sse_framing;
mod stdio;

pub use http::HttpTransport;
pub use http_sse::HttpSseTransport;
pub use server::ServerStdioTransport;
pub use stdio::StdioTransport;

pub(crate) use sandbox_policy::max_message_bytes_from_env;
#[cfg(test)]
pub(crate) use sse_framing::read_http_sse_post_body;

use sse_framing::{is_event_stream, sse_event_fields, SseResponseFinder};
use stdio::{
    read_content_length_message, read_stdio_line, sniff_content_length_framing,
    write_framed_message,
};

#[cfg(all(test, windows))]
use sandbox_policy::program_for;
#[cfg(test)]
use sandbox_policy::{
    command_allowed_by_profile, is_inherited_env_key, mcp_max_message_bytes, mcp_stderr_log_at,
    parse_sandbox_profile, resolve_windows_program, sandbox_cwd, sandbox_cwd_from,
    sanitize_child_env, McpSandboxProfile, DEFAULT_MCP_MAX_MESSAGE_BYTES_RELAXED,
    DEFAULT_MCP_MAX_MESSAGE_BYTES_STRICT,
};
#[cfg(test)]
use sse_framing::http_reply_messages;

pub(crate) fn valid_modern_response_envelope(reply: &Value) -> bool {
    reply["jsonrpc"] == "2.0"
        && reply.get("method").is_none()
        && match (reply.get("result"), reply.get("error")) {
            (Some(_), None) => true,
            (None, Some(error)) => error["code"].is_i64() && error["message"].is_string(),
            _ => false,
        }
}

const MCP_PROTOCOL_VERSION_HEADER: &str = "MCP-Protocol-Version";

fn classify_http_status_error(status: reqwest::StatusCode, body: &str) -> McpError {
    let safe_body = error_sanitize::sanitize_http_rejection_body(body);
    let msg = format!("HTTP error {}: {}", status, safe_body);
    match status.as_u16() {
        401 => McpError::Auth(msg),
        403 => McpError::Forbidden(msg),
        404 => McpError::ResourceNotFound(msg),
        400 | 422 => McpError::InvalidParams(msg),
        501 | 503 => McpError::NotConfigured(msg),
        _ => McpError::ConnectionError(msg),
    }
}

fn enforce_message_size(content_length: usize, max_message_bytes: usize) -> Result<(), McpError> {
    if content_length > max_message_bytes {
        return Err(McpError::Protocol {
            code: -32600,
            message: format!(
                "MCP message exceeds limit: {} bytes > {} bytes",
                content_length, max_message_bytes
            ),
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// McpTransport trait
// ---------------------------------------------------------------------------

/// Transport trait for MCP communication.
///
/// Implementations handle the low-level details of sending and receiving
/// JSON-RPC messages over different transport mechanisms.
#[async_trait]
pub trait McpTransport: Send + Sync {
    /// Start the transport connection.
    async fn start(&mut self) -> Result<(), McpError>;

    /// Set the protocol version selected during initialize for transports
    /// that send it on subsequent requests.
    fn set_negotiated_protocol_version(&mut self, _version: &'static str) {}

    /// Probe an opted-in HTTP endpoint before starting the legacy handshake.
    async fn probe_modern_http(&mut self, _message: Value) -> Result<Option<Value>, McpError> {
        Ok(None)
    }

    /// Send a JSON-RPC message.
    async fn send(&mut self, message: Value) -> Result<(), McpError>;

    /// Receive a JSON-RPC message.
    async fn receive(&mut self) -> Result<Value, McpError>;

    /// Whether the server is known to be gone, so that only a new transport
    /// can reach it.
    fn server_gone(&mut self) -> bool {
        false
    }

    /// Close the transport connection.
    async fn close(&mut self) -> Result<(), McpError>;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(super) mod tests;

#[cfg(test)]
mod framing_tests;

#[cfg(test)]
mod stdio_gone_tests;

#[cfg(test)]
mod transport_mutants_tests;
