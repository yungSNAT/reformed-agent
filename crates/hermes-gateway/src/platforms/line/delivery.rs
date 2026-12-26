// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Outbound LINE Messaging API calls: batching, reply-token fallback and error mapping.
//!
//! Pushes carry no retry key, so a resend after a timeout or 5xx can duplicate a message.

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use reqwest::{Response, StatusCode};
use serde_json::{json, Value};

use hermes_core::errors::GatewayError;

use crate::platforms::helpers::split_long_message;

use super::{LineAdapter, LINE_MAX_MESSAGES_PER_CALL, MAX_LINE_BUBBLE_CHARS};

const SEND_LABEL: &str = "LINE send";

/// Build text bubbles, leaving out blank chunks because LINE rejects the whole call for one.
pub(super) fn text_messages(text: &str) -> Vec<Value> {
    split_long_message(text, MAX_LINE_BUBBLE_CHARS)
        .into_iter()
        .filter(|chunk| !chunk.trim().is_empty())
        .map(|chunk| json!({"type": "text", "text": chunk}))
        .collect()
}

impl LineAdapter {
    pub(super) async fn post_line_messages(
        &self,
        chat_id: &str,
        messages: &[Value],
    ) -> Result<(), GatewayError> {
        if chat_id.trim().is_empty() || chat_id.bytes().any(|b| b.is_ascii_control()) {
            return Err(GatewayError::Platform("Invalid LINE chat_id".into()));
        }
        let mut delivered = 0;
        for batch in messages.chunks(LINE_MAX_MESSAGES_PER_CALL) {
            self.post_batch(chat_id, batch)
                .await
                .map_err(|error| after_partial_delivery(error, delivered, messages.len()))?;
            delivered += batch.len();
        }
        Ok(())
    }

    async fn post_batch(&self, chat_id: &str, batch: &[Value]) -> Result<(), GatewayError> {
        if let Some(reply_token) = self.take_valid_reply_token(chat_id).await {
            let body = json!({"replyToken": reply_token, "messages": batch});
            let response = self.post_json("reply", &body).await?;
            // LINE answers 400 for a used or expired token without delivering anything.
            // After any other failure the reply may have arrived, so do not send it again.
            if response.status() != StatusCode::BAD_REQUEST {
                return check_status(response);
            }
        }
        let body = json!({"to": chat_id, "messages": batch});
        check_status(self.post_json("push", &body).await?)
    }

    async fn post_json(&self, operation: &str, body: &Value) -> Result<Response, GatewayError> {
        self.client
            .post(format!("{}/v2/bot/message/{operation}", self.api_base))
            .header(AUTHORIZATION, self.auth_header.clone())
            .header(CONTENT_TYPE, "application/json")
            .json(body)
            .send()
            .await
            .map_err(|error| classify_transport_error(SEND_LABEL, error))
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

fn check_status(response: Response) -> Result<(), GatewayError> {
    if response.status().is_success() {
        return Ok(());
    }
    Err(classify_status_error(response, SEND_LABEL))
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
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return GatewayError::Auth(format!("{label}: HTTP {status}"));
    }
    GatewayError::SendFailed(format!("{label}: HTTP {status}"))
}

#[cfg(test)]
mod tests {
    use hermes_core::errors::SendErrorKind;

    use super::*;

    #[test]
    fn a_partly_delivered_message_is_not_safe_to_retry() {
        let refused = || GatewayError::ConnectionFailed("LINE send: connection failed".into());
        let error = after_partial_delivery(refused(), 5, 6);
        assert_ne!(error.send_error_kind(), SendErrorKind::Transient);
        assert_eq!(
            error.to_string(),
            "Send failed: LINE send: connection failed; 5 of 6 messages already delivered"
        );
        let error = after_partial_delivery(refused(), 0, 6);
        assert_eq!(error.send_error_kind(), SendErrorKind::Transient);
        assert!(!error.to_string().contains("already delivered"));
    }
}
