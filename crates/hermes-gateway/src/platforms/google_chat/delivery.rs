// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Outbound Google Chat API calls: threading, pacing and error mapping.

use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use reqwest::{Method, Response, StatusCode};
use serde_json::{json, Value};
use tokio::time::Instant;
use uuid::Uuid;

use hermes_core::errors::GatewayError;

use super::format::validate_thread_name;
use super::GoogleChatAdapter;
use crate::relay::http_guard::{read_bounded_json, SMALL_HTTP_BODY_MAX_BYTES};

/// Google allows each space 1 write per second, shared by all of its Chat apps.
pub(super) const WRITE_INTERVAL: Duration = Duration::from_secs(1);
const SEND_LABEL: &str = "Google Chat send";

/// Build a message body whose text Google reads as Chat markup, whatever the app's default is.
///
/// The text may quote other people, so it must not be able to notify everyone in the space.
pub(super) fn text_body(text: &str) -> Value {
    let text = text.replace("<users/all>", "@all");
    json!({"text": text, "markupSyntax": "MARKUP_SYNTAX_CHAT"})
}

/// Choose the thread for a message, checking that a given one belongs to `space`.
fn message_thread(
    space: &str,
    thread_id: Option<&str>,
    parts: usize,
) -> Result<Option<Value>, GatewayError> {
    let Some(thread) = thread_id else {
        // Without a shared key, each part would start its own thread.
        return Ok((parts > 1).then(|| json!({"threadKey": Uuid::new_v4().to_string()})));
    };
    let valid = validate_thread_name(thread)?;
    if !valid.starts_with(&format!("{space}/threads/")) {
        return Err(GatewayError::Platform(
            "Google Chat thread does not match target space".into(),
        ));
    }
    Ok(Some(json!({"name": valid})))
}

/// Read which thread Google put a message in, or `None` if its reply does not say.
async fn reply_thread(space: &str, reply: Response) -> Option<Value> {
    let message: Value = read_bounded_json(reply, SMALL_HTTP_BODY_MAX_BYTES)
        .await
        .ok()?;
    message_thread(space, message["thread"]["name"].as_str(), 1).ok()?
}

impl GoogleChatAdapter {
    pub(super) async fn post_chunks(
        &self,
        space: &str,
        chunks: &[String],
        thread_id: Option<&str>,
    ) -> Result<(), GatewayError> {
        let mut url = format!("{}/{space}/messages", self.api_base);
        let mut thread = message_thread(space, thread_id, chunks.len())?;
        if thread.is_some() {
            url.push_str("?messageReplyOption=REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD");
        }
        let mut last_reply = None;
        for (delivered, chunk) in chunks.iter().enumerate() {
            // Google starts a new thread if the named one is gone. Later parts must follow it.
            if let (Some(_), Some(reply)) = (thread_id, last_reply.take()) {
                thread = reply_thread(space, reply).await.or(thread);
            }
            let mut body = text_body(chunk);
            if let Some(thread) = &thread {
                body["thread"] = thread.clone();
            }
            let reply = self
                .send_authed_request(space, Method::POST, &url, Some(&body), SEND_LABEL)
                .await
                .map_err(|error| after_partial_delivery(error, delivered, chunks.len()))?;
            last_reply = Some(reply);
        }
        Ok(())
    }

    /// Reserve the next free write to `space`, then wait for it.
    async fn wait_to_write(&self, space: &str) {
        let now = Instant::now();
        let slot = {
            let mut next_writes = self.next_writes.lock().await;
            next_writes.retain(|_, next| !next.saturating_duration_since(now).is_zero());
            let next = next_writes.entry(space.to_owned()).or_insert(now);
            let slot = *next;
            *next += self.write_interval;
            slot
        };
        tokio::time::sleep_until(slot).await;
    }

    pub(super) async fn send_authed_request(
        &self,
        space: &str,
        method: Method,
        url: &str,
        body: Option<&Value>,
        label: &str,
    ) -> Result<Response, GatewayError> {
        let mut req = self
            .client
            .request(method, url)
            .header(AUTHORIZATION, self.auth_header.clone());
        if let Some(payload) = body {
            req = req.header(CONTENT_TYPE, "application/json").json(payload);
        }
        self.wait_to_write(space).await;
        let resp = req
            .send()
            .await
            .map_err(|e| classify_transport_error(label, e))?;
        if !resp.status().is_success() {
            return Err(classify_status_error(resp, label));
        }
        Ok(resp)
    }
}

/// Add the delivered count to an error, so a caller knows a retry would repeat messages.
fn after_partial_delivery(error: GatewayError, delivered: usize, total: usize) -> GatewayError {
    if delivered == 0 {
        return error;
    }
    let progress = format!("{delivered} of {total} messages already delivered");
    match error {
        GatewayError::Auth(reason) => GatewayError::Auth(format!("{reason}; {progress}")),
        // `ConnectionFailed` means safe to retry, which stops being true once a part is delivered.
        GatewayError::ConnectionFailed(reason) | GatewayError::SendFailed(reason) => {
            GatewayError::SendFailed(format!("{reason}; {progress}"))
        }
        other => GatewayError::SendFailed(format!("{SEND_LABEL}: {other}; {progress}")),
    }
}

#[derive(Clone, Copy)]
pub(super) enum TransportErrorKind {
    Timeout,
    Connect,
    Other,
}

pub(super) fn classify_transport_kind(label: &str, kind: TransportErrorKind) -> GatewayError {
    let reason = match kind {
        TransportErrorKind::Timeout => {
            "no reply before the deadline; the message may have been delivered"
        }
        TransportErrorKind::Connect => "connection failed",
        TransportErrorKind::Other => "request failed before replying",
    };
    let message = format!("{label}: {reason}");
    if matches!(kind, TransportErrorKind::Connect) {
        GatewayError::ConnectionFailed(message)
    } else {
        GatewayError::SendFailed(message)
    }
}

pub(super) fn classify_transport_error(label: &str, err: reqwest::Error) -> GatewayError {
    // A connect timeout matches both checks, and nothing was sent, so test for it first.
    let kind = if err.is_connect() {
        TransportErrorKind::Connect
    } else if err.is_timeout() {
        TransportErrorKind::Timeout
    } else {
        TransportErrorKind::Other
    };
    classify_transport_kind(label, kind)
}

fn classify_status_error(resp: Response, label: &str) -> GatewayError {
    let status = resp.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        let retry_after_secs = resp
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        return GatewayError::RateLimited { retry_after_secs };
    }
    if status == StatusCode::UNAUTHORIZED {
        return GatewayError::Auth(format!(
            "{label}: HTTP {status}; the access token is invalid or has expired. Reformed Agent \
             does not renew it, so set a new one and restart the gateway"
        ));
    }
    if status == StatusCode::FORBIDDEN {
        return GatewayError::Auth(format!("{label}: HTTP {status}"));
    }
    if status == StatusCode::NOT_FOUND && label == SEND_LABEL {
        return GatewayError::SendFailed(format!("{label}: chat not found (HTTP {status})"));
    }
    GatewayError::SendFailed(format!("{label}: HTTP {status}"))
}

#[cfg(test)]
#[path = "delivery_tests.rs"]
mod tests;
