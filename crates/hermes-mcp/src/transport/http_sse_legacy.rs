// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use serde_json::Value;
use tracing::info;

use super::http::read_non_success_body;
use super::http_sse::HttpSseTransport;
use super::sse_framing::{is_event_stream, sse_event_fields, SseResponseFinder};
use super::{classify_http_status_error, enforce_message_size};
use crate::http_security::{
    authority_has_userinfo, remaining_timeout, send_same_origin_request,
    validate_configured_http_url, RedirectRequest, ERROR_BODY_MAX_BYTES,
};
use crate::McpError;

impl HttpSseTransport {
    /// Whether the server is the older HTTP+SSE kind: `<url>/sse` answers.
    /// A message endpoint it names on another origin is refused, as the
    /// credentials would go there.
    pub(super) async fn switch_to_legacy(
        &mut self,
        deadline: tokio::time::Instant,
    ) -> Result<bool, McpError> {
        let _ = remaining_timeout(deadline)?;
        let sse_url = validate_configured_http_url(&self.endpoint_url("/sse"), "MCP SSE endpoint")?;
        let sse_deadline = (tokio::time::Instant::now() + self.connect_timeout).min(deadline);
        let resp = match send_same_origin_request(
            RedirectRequest {
                url: sse_url,
                method: reqwest::Method::GET,
                body: None,
                deadline: sse_deadline,
            },
            |method, u, _| {
                self.with_auth(self.client.for_url(u).request(method, u.clone()))
                    .header("Accept", "text/event-stream")
            },
        )
        .await
        {
            Ok(resp) => resp,
            Err(err) => {
                let _ = remaining_timeout(deadline)?;
                let _ = err;
                return Ok(false);
            }
        };
        if !resp.status().is_success() {
            return Ok(false);
        }
        if let Some(ep) = resp
            .headers()
            .get("mcp-message-endpoint")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            self.message_endpoint = Some(self.same_origin_endpoint(ep)?);
        }
        let is_sse = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(is_event_stream);
        self.legacy_sse = true;
        if is_sse {
            self.legacy_stream = Some(resp);
            // The specification's server names its endpoint in its first event.
            if self.message_endpoint.is_none() {
                let ev_deadline =
                    (tokio::time::Instant::now() + self.connect_timeout).min(deadline);
                if let Some((name, data)) = self.next_legacy_event(ev_deadline).await? {
                    match name.as_str() {
                        "endpoint" => {
                            self.message_endpoint = Some(self.same_origin_endpoint(data.trim())?);
                        }
                        "message" => self.queue_legacy_message(&data)?,
                        _ => {}
                    }
                }
            }
        }
        info!("MCP HTTP+SSE transport connected to: {}", self.url);
        Ok(true)
    }

    fn reset_legacy_stream(&mut self) {
        self.legacy_stream = None;
        self.legacy_bytes.clear();
        self.legacy_events = SseResponseFinder::default();
    }

    /// The name and data of the next event with data on the older kind's
    /// held stream, or `None` once it has ended or `deadline` has passed.
    /// Comments and other events do not extend the deadline.
    pub(crate) async fn next_legacy_event(
        &mut self,
        deadline: tokio::time::Instant,
    ) -> Result<Option<(String, String)>, McpError> {
        loop {
            if let Some(event) = self.legacy_events.next_event(&self.legacy_bytes) {
                // Each event is held to the limit on its own, however the
                // server grouped events into chunks.
                if let Err(err) = enforce_message_size(event.len(), self.max_message_bytes) {
                    self.reset_legacy_stream();
                    return Err(err);
                }
                let bytes = self.legacy_bytes.drain(..event.end).collect();
                self.legacy_events.consume(event.end);
                let text = String::from_utf8(bytes).map_err(|e| McpError::Protocol {
                    code: -32700,
                    message: format!("Invalid UTF-8 in event stream: {}", e),
                })?;
                if let Some(fields) = sse_event_fields(&text) {
                    return Ok(Some(fields));
                }
                continue;
            }
            // What is left is part of one event.
            if let Err(err) = enforce_message_size(self.legacy_bytes.len(), self.max_message_bytes)
            {
                self.reset_legacy_stream();
                return Err(err);
            }
            let Some(stream) = self.legacy_stream.as_mut() else {
                return Ok(None);
            };
            let Ok(chunk) = tokio::time::timeout_at(deadline, stream.chunk()).await else {
                return Ok(None);
            };
            match chunk.map_err(|e| {
                McpError::ConnectionError(format!("Failed to read event stream: {}", e))
            })? {
                Some(chunk) => self.legacy_bytes.extend_from_slice(&chunk),
                None => {
                    self.legacy_stream = None;
                    return Ok(None);
                }
            }
        }
    }

    /// Queue the JSON-RPC message (or batch) an event carried.
    pub(super) fn queue_legacy_message(&mut self, data: &str) -> Result<(), McpError> {
        let message: Value = serde_json::from_str(data).map_err(|e| McpError::Protocol {
            code: -32700,
            message: format!("Invalid JSON in event stream: {}", e),
        })?;
        match message {
            Value::Array(items) => self.pending.extend(items),
            value => self.pending.push_back(value),
        }
        Ok(())
    }

    pub(super) async fn post_with_legacy_fallback(
        &mut self,
        message: &Value,
        deadline: tokio::time::Instant,
    ) -> Result<reqwest::Response, McpError> {
        let error_cap = self.max_message_bytes.min(ERROR_BODY_MAX_BYTES);
        let mut response = self.post(message, deadline).await?;
        let status = response.status();
        if !status.is_success() {
            let body = read_non_success_body(&mut response, error_cap, deadline).await?;
            let fallback = !self.kind_known
                && status.is_client_error()
                && !matches!(status.as_u16(), 401 | 403);
            if !(fallback && self.switch_to_legacy(deadline).await?) {
                return Err(classify_http_status_error(status, &body));
            }
            response = self.post(message, deadline).await?;
            let status = response.status();
            if !status.is_success() {
                let body = read_non_success_body(&mut response, error_cap, deadline).await?;
                return Err(classify_http_status_error(status, &body));
            }
        }
        Ok(response)
    }

    /// `endpoint`, resolved against the server URL, if it keeps its origin.
    pub(crate) fn same_origin_endpoint(&self, endpoint: &str) -> Result<String, McpError> {
        let base = reqwest::Url::parse(&self.url)
            .map_err(|e| McpError::ConnectionError(format!("Invalid MCP server URL: {e}")))?;
        let resolved = base
            .join(endpoint)
            .map_err(|e| McpError::ConnectionError(format!("Invalid MCP message endpoint: {e}")))?;
        if resolved.origin() != base.origin() || authority_has_userinfo(endpoint, &resolved) {
            return Err(McpError::ConnectionError(format!(
                "The MCP server named a message endpoint on another origin ({}); it is not used.",
                resolved.origin().ascii_serialization()
            )));
        }
        Ok(resolved.into())
    }
}
