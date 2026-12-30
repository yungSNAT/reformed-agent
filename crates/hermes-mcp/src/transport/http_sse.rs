// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::VecDeque;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tracing::info;

use super::http::check_probe_response;
use super::modern_http::ModernHttp;
use super::sandbox_policy::{
    max_message_bytes_from_env, mcp_sse_connect_timeout, mcp_sse_read_timeout,
};
use super::sse_framing::{
    http_reply_messages, is_event_stream, read_http_sse_post_body, SseResponseFinder,
};
use super::{McpTransport, MCP_PROTOCOL_VERSION_HEADER};
use crate::http_security::{
    send_same_origin_request, validate_configured_http_url, ConfiguredHttpClient, RedirectRequest,
};
use crate::McpError;

// ---------------------------------------------------------------------------
// HttpSseTransport
// ---------------------------------------------------------------------------

/// Transport for remote MCP servers over HTTP.
///
/// It speaks Streamable HTTP, the transport the MCP specification defines
/// since 2025-03-26: each JSON-RPC message is POSTed to the server's URL with
/// `Accept: application/json, text/event-stream`; the reply is a JSON body,
/// an SSE stream of messages or `202 Accepted` for a notification; and the
/// `Mcp-Session-Id` the server assigns at `initialize` goes back on every
/// later request.
///
/// As the specification's backwards-compatibility section advises, the first
/// POST goes to the URL; only when it fails with a 4xx other than 401 or 403
/// and `<url>/sse` answers is the server treated as the older HTTP+SSE kind this
/// transport spoke before: messages are then POSTed to the endpoint its
/// `mcp-message-endpoint` header or first `endpoint` event names (within the
/// server's origin), else `<url>/message`. That GET's event stream is held
/// open, as such a server may answer a POST with `202 Accepted` and send the
/// reply as a `message` event there.
pub struct HttpSseTransport {
    /// The base URL of the MCP server.
    pub(super) url: String,
    /// Optional bearer token for authentication.
    pub(super) auth_token: Option<String>,
    /// Extra headers sent with every request, such as a hosted server's API
    /// key header.
    pub(super) headers: Vec<(String, String)>,
    /// HTTP client pair (disables proxies and pins localhost on loopback HTTP).
    pub(super) client: ConfiguredHttpClient,
    /// Whether the transport has been started.
    pub(super) started: bool,
    /// Messages from the last POST not yet received, oldest first.
    pub(super) pending: VecDeque<Value>,
    pub(super) modern_http: Option<ModernHttp>,
    /// Whether the server is the older HTTP+SSE kind.
    pub(super) legacy_sse: bool,
    /// Whether a POST has succeeded, settling which kind the server is.
    pub(super) kind_known: bool,
    /// The message endpoint the older kind's SSE response named.
    pub(super) message_endpoint: Option<String>,
    /// The older kind's held GET event stream, its bytes not yet taken as
    /// events, and where the next event starts in them.
    pub(super) legacy_stream: Option<reqwest::Response>,
    pub(crate) legacy_bytes: Vec<u8>,
    pub(super) legacy_events: SseResponseFinder,
    /// The session id a Streamable HTTP server assigned.
    pub(super) session_id: Option<String>,
    /// Protocol version agreed with the server.
    pub(super) protocol_version: Option<&'static str>,
    /// Read timeout for SSE and POST responses; never below the tool call
    /// timeout, so a long call is not cut off by its own HTTP request.
    pub(crate) sse_read_timeout: Duration,
    /// Connect timeout used for initial SSE handshake.
    pub(super) connect_timeout: Duration,
    /// The largest message a reply or event may hold.
    pub(crate) max_message_bytes: usize,
}

impl HttpSseTransport {
    /// Create a new HTTP transport for the given URL.
    pub fn new(url: &str, auth_token: Option<String>) -> Self {
        let connect_timeout = mcp_sse_connect_timeout();
        Self {
            url: url.to_string(),
            auth_token,
            headers: Vec::new(),
            // Redirects are handled manually via `send_same_origin_request` so
            // credentials and raw `Location` headers never leave the origin.
            client: ConfiguredHttpClient::new(connect_timeout),
            started: false,
            pending: VecDeque::new(),
            modern_http: None,
            legacy_sse: false,
            kind_known: false,
            message_endpoint: None,
            legacy_stream: None,
            legacy_bytes: Vec::new(),
            legacy_events: SseResponseFinder::default(),
            session_id: None,
            protocol_version: None,
            sse_read_timeout: mcp_sse_read_timeout()
                .max(crate::client::mcp_call_timeout_duration()),
            connect_timeout,
            max_message_bytes: max_message_bytes_from_env(),
        }
    }

    /// Send these headers with every request.
    pub fn with_headers(mut self, headers: impl IntoIterator<Item = (String, String)>) -> Self {
        self.headers = headers.into_iter().collect();
        self
    }

    pub(crate) fn with_modern_http(mut self, enabled: bool) -> Result<Self, McpError> {
        self.modern_http = enabled.then(|| ModernHttp::new(&self)).transpose()?;
        Ok(self)
    }

    /// Build the full URL for an MCP endpoint.
    pub(super) fn endpoint_url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    /// The URL used for POSTing JSON-RPC messages.
    pub(super) fn post_url(&self) -> String {
        match (&self.message_endpoint, self.legacy_sse) {
            (Some(ep), _) => ep.clone(),
            (None, true) => self.endpoint_url("/message"),
            (None, false) => self.url.clone(),
        }
    }

    /// Add the authentication, configured, session and protocol headers.
    pub(super) fn with_auth(
        &self,
        mut builder: reqwest::RequestBuilder,
    ) -> reqwest::RequestBuilder {
        for (name, value) in &self.headers {
            if !name.eq_ignore_ascii_case(MCP_PROTOCOL_VERSION_HEADER) {
                builder = builder.header(name.as_str(), value.as_str());
            }
        }
        if let Some(ref token) = self.auth_token {
            builder = builder.header("Authorization", format!("Bearer {}", token));
        }
        if let Some(ref session_id) = self.session_id {
            builder = builder.header("Mcp-Session-Id", session_id.as_str());
        }
        if let Some(version) = self.protocol_version {
            builder = builder.header(MCP_PROTOCOL_VERSION_HEADER, version);
        }
        builder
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
        builder = builder.header("Accept", "application/json, text/event-stream");
        self.with_auth(builder)
    }

    pub(super) async fn post(
        &self,
        message: &Value,
        deadline: tokio::time::Instant,
    ) -> Result<reqwest::Response, McpError> {
        let post_url = validate_configured_http_url(&self.post_url(), "MCP HTTP endpoint")?;
        let payload = serde_json::to_vec(message)?;
        send_same_origin_request(
            RedirectRequest {
                url: post_url,
                method: reqwest::Method::POST,
                body: Some(payload),
                deadline,
            },
            |method, u, b| self.build_request(method, u, b),
        )
        .await
    }
}

#[async_trait]
impl McpTransport for HttpSseTransport {
    fn set_negotiated_protocol_version(&mut self, version: &'static str) {
        self.protocol_version = Some(version);
    }

    async fn probe_modern_http(&mut self, message: Value) -> Result<Option<Value>, McpError> {
        let Some(modern) = self.modern_http.as_mut() else {
            return Ok(None);
        };
        let reply = modern.exchange(&message, true).await?;
        if reply.is_none() {
            self.modern_http = None;
        }
        Ok(reply)
    }

    async fn start(&mut self) -> Result<(), McpError> {
        if self.started {
            return Err(McpError::ConnectionError(
                "Transport already started".to_string(),
            ));
        }

        if self.modern_http.is_some() {
            self.started = true;
            return Ok(());
        }
        let url = validate_configured_http_url(&self.url, "MCP HTTP endpoint")?;

        // Reachability only: a Streamable HTTP server need not answer a GET,
        // and the first POST settles which kind the server is.
        let deadline = tokio::time::Instant::now() + self.connect_timeout;
        let resp = send_same_origin_request(
            RedirectRequest {
                url,
                method: reqwest::Method::GET,
                body: None,
                deadline,
            },
            |method, u, _| self.with_auth(self.client.for_url(u).request(method, u.clone())),
        )
        .await
        .map_err(|e| {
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

    async fn send(&mut self, message: Value) -> Result<(), McpError> {
        if let Some(modern) = &mut self.modern_http {
            self.pending.extend(modern.exchange(&message, false).await?);
            return Ok(());
        }
        let deadline = tokio::time::Instant::now() + self.sse_read_timeout;
        let mut response = self.post_with_legacy_fallback(&message, deadline).await?;
        self.kind_known = true;
        if let Some(session_id) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            self.session_id = Some(session_id.to_string());
        }
        if response.status() == reqwest::StatusCode::ACCEPTED {
            // No reply here, whatever the body says (an older server writes
            // "Accepted"); one may follow on the held stream.
            return Ok(());
        }
        let is_sse = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(is_event_stream);

        let bytes =
            read_http_sse_post_body(&mut response, is_sse, self.max_message_bytes, deadline)
                .await?;
        let body = String::from_utf8(bytes).map_err(|e| McpError::Protocol {
            code: -32700,
            message: format!("Invalid UTF-8 in response: {}", e),
        })?;
        if body.trim().is_empty() {
            // 202 Accepted for a notification or a response: nothing to read.
            return Ok(());
        }
        // An older server may send SSE framing without the content type.
        let is_sse = is_sse || body.lines().any(|line| line.starts_with("data:"));
        self.pending.extend(http_reply_messages(&body, is_sse)?);
        Ok(())
    }

    async fn receive(&mut self) -> Result<Value, McpError> {
        // As long as a reply in a POST body may take.
        let deadline = tokio::time::Instant::now() + self.sse_read_timeout;
        loop {
            if let Some(value) = self.pending.pop_front() {
                return Ok(value);
            }
            // The older kind may send its replies on the held stream instead.
            match self.next_legacy_event(deadline).await? {
                Some((name, data)) if name == "message" => self.queue_legacy_message(&data)?,
                Some(_) => {}
                None if self.legacy_stream.is_some() => {
                    return Err(McpError::ConnectionError(format!(
                        "MCP server sent no message on its event stream within {}s",
                        self.sse_read_timeout.as_secs()
                    )))
                }
                None => {
                    return Err(McpError::ConnectionError(
                        "No pending response. Call send() first.".to_string(),
                    ))
                }
            }
        }
    }

    async fn close(&mut self) -> Result<(), McpError> {
        info!("Closing MCP HTTP transport");
        self.started = false;
        self.pending.clear();
        self.legacy_sse = false;
        self.kind_known = false;
        self.message_endpoint = None;
        self.legacy_stream = None;
        self.legacy_bytes.clear();
        self.legacy_events = SseResponseFinder::default();
        self.session_id = None;
        self.protocol_version = None;
        Ok(())
    }
}
