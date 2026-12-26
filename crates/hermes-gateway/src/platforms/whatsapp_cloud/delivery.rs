// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Outbound Graph API calls: recipients, partial delivery and error mapping.

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use reqwest::{Response, StatusCode};
use serde_json::{json, Value};

use hermes_core::errors::GatewayError;

use crate::relay::http_guard::{read_bounded_json, SMALL_HTTP_BODY_MAX_BYTES};

use super::WhatsAppCloudAdapter;

/// Meta error codes for its app, account, throughput, spam, pair and template limits.
const RATE_LIMIT_CODES: [i64; 6] = [4, 80007, 130_429, 131_048, 131_056, 131_064];
/// Maximum image or document caption length accepted by Meta.
const MAX_CAPTION_CHARS: usize = 1024;

/// Report whether `id` is a business-scoped user ID, such as `US.13491208655302741918`.
///
/// Meta uses one for a person whose phone number it cannot share.
fn is_business_scoped_id(id: &str) -> bool {
    matches!(id.as_bytes(), [a, b, b'.', _, ..] if a.is_ascii_uppercase() && b.is_ascii_uppercase())
}

/// Build the link and optional caption of an image or document message.
pub(super) fn media_content(link: &str, caption: Option<&str>) -> Result<Value, GatewayError> {
    let mut content = json!({ "link": link.trim() });
    if let Some(caption) = caption.map(str::trim).filter(|c| !c.is_empty()) {
        if caption.chars().count() > MAX_CAPTION_CHARS {
            return Err(GatewayError::SendFailed(format!(
                "WhatsApp Cloud caption exceeds {MAX_CAPTION_CHARS} characters"
            )));
        }
        content["caption"] = json!(caption);
    }
    Ok(content)
}

/// Build a message of type `kind` for a phone number or a business-scoped user ID.
///
/// A number without its `+` is refused, because Meta would put the business number's own country
/// code in front of it and could deliver the message to a stranger.
pub(super) fn message_body(
    chat_id: &str,
    kind: &str,
    content: Value,
) -> Result<Value, GatewayError> {
    let recipient = if is_business_scoped_id(chat_id) {
        "recipient"
    } else if chat_id.starts_with('+') {
        "to"
    } else {
        return Err(GatewayError::SendFailed(
            "WhatsApp Cloud recipient must be a phone number starting with '+' and its country \
             code, or a business-scoped user ID"
                .into(),
        ));
    };
    let mut body = json!({
        "messaging_product": "whatsapp",
        "recipient_type": "individual",
        "type": kind
    });
    body[recipient] = json!(chat_id);
    body[kind] = content;
    Ok(body)
}

impl WhatsAppCloudAdapter {
    pub(super) async fn post_graph_json(
        &self,
        body: &Value,
        label: &str,
    ) -> Result<(), GatewayError> {
        let resp = self
            .client
            .post(&self.messages_url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .header(CONTENT_TYPE, "application/json")
            .json(body)
            .send()
            .await
            .map_err(|e| classify_transport_error(label, e))?;
        check_response(resp, label).await
    }
}

/// Add the delivered count to an error, so a caller knows a retry would repeat messages.
pub(super) fn after_partial_delivery(
    error: GatewayError,
    delivered: usize,
    total: usize,
) -> GatewayError {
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
        other => GatewayError::SendFailed(format!("WhatsApp Cloud send: {other}; {progress}")),
    }
}

#[derive(Clone, Copy)]
enum TransportErrorKind {
    Timeout,
    Connect,
    Other,
}

fn classify_transport_kind(label: &str, kind: TransportErrorKind) -> GatewayError {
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

/// Map a Graph API reply by its error code first, as Meta advises, then by its HTTP status.
async fn check_response(resp: Response, label: &str) -> Result<(), GatewayError> {
    let status = resp.status();
    let retry_after_secs = resp
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let body: Value = match read_bounded_json(resp, SMALL_HTTP_BODY_MAX_BYTES).await {
        Ok(body) => body,
        // Meta can report an error under a success status, so an unreadable reply proves nothing.
        Err(_) if status.is_success() => {
            return Err(GatewayError::SendFailed(format!(
                "{label}: the reply could not be read; the message may have been delivered"
            )));
        }
        // The status alone decides.
        Err(_) => Value::Null,
    };
    let error = &body["error"];
    if status.is_success() && error.is_null() {
        return Ok(());
    }
    let code = error["code"].as_i64();
    if status == StatusCode::TOO_MANY_REQUESTS
        || code.is_some_and(|code| RATE_LIMIT_CODES.contains(&code))
    {
        return Err(GatewayError::RateLimited { retry_after_secs });
    }
    // Meta's codes for a bad token or a missing permission.
    let denied = matches!(code, Some(0 | 3 | 10 | 190 | 200..=299 | 131_005));
    let code = code.map_or_else(String::new, |code| format!(" (Meta error {code})"));
    let message = format!("{label}: HTTP {status}{code}");
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN || denied {
        return Err(GatewayError::Auth(message));
    }
    Err(GatewayError::SendFailed(message))
}

#[cfg(test)]
#[path = "delivery_tests.rs"]
mod tests;
