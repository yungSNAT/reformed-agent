// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tracing::info;

use super::sandbox_policy::{max_message_bytes_from_env, mcp_sse_connect_timeout};
use super::{
    classify_http_status_error, enforce_message_size, McpTransport, MCP_PROTOCOL_VERSION_HEADER,
};
use crate::http_security::{
    read_bounded_body, send_same_origin_request, validate_configured_http_url, BodyReadError,
    ConfiguredHttpClient, RedirectRequest, ERROR_BODY_MAX_BYTES,
};
use crate::McpError;

// ---------------------------------------------------------------------------
// HttpTransport
// ---------------------------------------------------------------------------

/// Transport that communicates via HTTP with a remote MCP server.
///
/// Uses HTTP POST for sending JSON-RPC messages and receives responses
/// directly. For servers supporting SSE (Server-Sent Events), this
/// transport can also handle streaming responses.
pub struct HttpTransport {
    /// The base URL of the MCP server.
    pub(super) url: String,
    /// Optional bearer token for authentication.
    pub(super) auth_token: Option<String>,
    /// HTTP client pair (disables proxies and pins localhost on loopback HTTP).
    pub(crate) client: ConfiguredHttpClient,
    /// Connect/probe timeout for reachability checks.
    pub(crate) connect_timeout: Duration,
    /// Total RPC request/response timeout.
    pub(crate) call_timeout: Duration,
    /// Optional explicit max response size override (defaults to env setting).
    pub(crate) max_message_bytes: Option<usize>,
    /// Whether the transport has been started.
    pub(super) started: bool,
    /// Pending response from the server.
    pending_response: Option<Value>,
    /// Protocol version agreed with the server.
    pub(super) protocol_version: Option<&'static str>,
}

impl HttpTransport {
    /// Create a new HTTP transport for the given URL.
    pub fn new(url: &str, auth_token: Option<String>) -> Self {
        let connect_timeout = mcp_sse_connect_timeout();
        Self {
            url: url.to_string(),
            auth_token,
            client: ConfiguredHttpClient::new(connect_timeout),
            connect_timeout,
            call_timeout: crate::client::mcp_call_timeout_duration(),
            max_message_bytes: None,
            started: false,
            pending_response: None,
            protocol_version: None,
        }
    }

    /// Build the full URL for an MCP endpoint.
    pub(super) fn endpoint_url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    /// Build a request with optional authentication and body.
    pub(super) fn build_request(
        &self,
        method: reqwest::Method,
        url: &reqwest::Url,
        body: Option<&[u8]>,
    ) -> reqwest::RequestBuilder {
        let mut builder = self.client.for_url(url).request(method, url.clone());
        if let Some(payload) = body {
            builder = builder
                .header("Content-Type", "application/json")
                .body(payload.to_vec());
        }
        if let Some(version) = self.protocol_version {
            builder = builder.header(MCP_PROTOCOL_VERSION_HEADER, version);
        }
        if let Some(ref token) = self.auth_token {
            builder = builder.header("Authorization", format!("Bearer {}", token));
        }
        builder
    }

    async fn probe_url(&self, raw_url: &str) -> Result<reqwest::Response, McpError> {
        let url = validate_configured_http_url(raw_url, "MCP HTTP endpoint")?;
        let deadline = tokio::time::Instant::now() + self.connect_timeout;
        send_same_origin_request(
            RedirectRequest {
                url,
                method: reqwest::Method::GET,
                body: None,
                deadline,
            },
            |method, u, _| self.client.for_url(u).request(method, u.clone()),
        )
        .await
    }
}

pub(super) fn check_probe_response(resp: reqwest::Response) -> Result<(), McpError> {
    if resp.status().is_redirection() {
        return Err(McpError::ConnectionError(format!(
            "MCP HTTP probe rejected redirect ({})",
            resp.status()
        )));
    }
    Ok(())
}

pub(super) async fn read_non_success_body(
    response: &mut reqwest::Response,
    max_bytes: usize,
    deadline: tokio::time::Instant,
) -> Result<String, McpError> {
    if response.status().is_redirection() {
        return Ok("redirect blocked".to_string());
    }
    match read_bounded_body(response, max_bytes, deadline).await {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(BodyReadError::Timeout) => Err(McpError::ConnectionError(
            "HTTP response timed out".to_string(),
        )),
        Err(BodyReadError::TooLarge { .. } | BodyReadError::Transport(_)) => {
            Ok("unknown error".to_string())
        }
    }
}

pub(super) fn map_bounded_rpc_body(
    result: Result<Vec<u8>, BodyReadError>,
) -> Result<Vec<u8>, McpError> {
    result.map_err(|err| match err {
        BodyReadError::TooLarge { attempted, limit } => {
            enforce_message_size(attempted, limit).unwrap_err()
        }
        BodyReadError::Timeout => McpError::ConnectionError("HTTP response timed out".to_string()),
        BodyReadError::Transport(e) => {
            McpError::ConnectionError(format!("Failed to read response: {e}"))
        }
    })
}

#[async_trait]
impl McpTransport for HttpTransport {
    fn set_negotiated_protocol_version(&mut self, version: &'static str) {
        self.protocol_version = Some(version);
    }

    async fn start(&mut self) -> Result<(), McpError> {
        if self.started {
            return Err(McpError::ConnectionError(
                "Transport already started".to_string(),
            ));
        }
        validate_configured_http_url(&self.url, "MCP HTTP endpoint")?;
        let health_url = self.endpoint_url("/health");
        validate_configured_http_url(&health_url, "MCP HTTP health endpoint")?;

        match self.probe_url(&health_url).await {
            Ok(resp) => {
                check_probe_response(resp)?;
                info!("MCP HTTP transport connected to: {}", self.url);
                self.started = true;
                Ok(())
            }
            Err(_) => {
                let resp = self.probe_url(&self.url).await.map_err(|e| {
                    McpError::ConnectionError(format!(
                        "Failed to connect to MCP server at {}: {}",
                        self.url, e
                    ))
                })?;
                check_probe_response(resp)?;
                info!("MCP HTTP transport connected to: {}", self.url);
                self.started = true;
                Ok(())
            }
        }
    }

    async fn send(&mut self, message: Value) -> Result<(), McpError> {
        validate_configured_http_url(&self.url, "MCP HTTP endpoint")?;
        let url = validate_configured_http_url(
            &self.endpoint_url("/message"),
            "MCP HTTP message endpoint",
        )?;

        let deadline = tokio::time::Instant::now() + self.call_timeout;
        let max_message_bytes = self
            .max_message_bytes
            .unwrap_or_else(max_message_bytes_from_env);
        let payload = serde_json::to_vec(&message)?;
        let mut response = send_same_origin_request(
            RedirectRequest {
                url,
                method: reqwest::Method::POST,
                body: Some(payload),
                deadline,
            },
            |method, u, b| self.build_request(method, u, b),
        )
        .await?;

        let status = response.status();
        if !status.is_success() {
            let body = read_non_success_body(
                &mut response,
                max_message_bytes.min(ERROR_BODY_MAX_BYTES),
                deadline,
            )
            .await?;
            return Err(classify_http_status_error(status, &body));
        }

        let body = map_bounded_rpc_body(
            read_bounded_body(&mut response, max_message_bytes, deadline).await,
        )?;
        let value: Value = serde_json::from_slice(&body).map_err(|e| McpError::Protocol {
            code: -32700,
            message: format!("Invalid JSON response: {}", e),
        })?;

        self.pending_response = Some(value);
        Ok(())
    }

    async fn receive(&mut self) -> Result<Value, McpError> {
        // For HTTP transport, the response is already stored from send()
        match self.pending_response.take() {
            Some(value) => Ok(value),
            None => Err(McpError::ConnectionError(
                "No pending response. Call send() first.".to_string(),
            )),
        }
    }

    async fn close(&mut self) -> Result<(), McpError> {
        info!("Closing MCP HTTP transport");
        self.started = false;
        self.pending_response = None;
        self.protocol_version = None;
        Ok(())
    }
}
