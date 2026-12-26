// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Failed iLink calls, and whether the message may still have arrived.

use std::time::Duration;

use hermes_core::errors::GatewayError;
use serde_json::Value;

use super::EP_SEND_MESSAGE;
use crate::adapter::{build, BasePlatformAdapter};
use crate::platforms::unconfirmed::{may_have_arrived, never_arrived, unconfirmed_send};

/// Shorter than the 15 s send deadline. That deadline alone would not show whether a request
/// that ran out of time had connected.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Build the client for iLink calls.
pub(super) fn client(base: &BasePlatformAdapter) -> Result<reqwest::Client, GatewayError> {
    let builder = base.proxied_client_builder()?;
    build(builder.connect_timeout(CONNECT_TIMEOUT))
}

/// Map a failure that came once iLink could have acted on the request.
fn after_connecting(endpoint: &str, reason: String) -> GatewayError {
    if endpoint == EP_SEND_MESSAGE {
        unconfirmed_send(&reason)
    } else {
        GatewayError::ConnectionFailed(reason)
    }
}

/// Map a request that got no reply.
pub(super) fn request_error(endpoint: &str, error: &reqwest::Error) -> GatewayError {
    let reason = format!("weixin POST {endpoint}: {error}");
    if never_arrived(error) {
        GatewayError::ConnectionFailed(reason)
    } else {
        after_connecting(endpoint, reason)
    }
}

/// Read the JSON reply to a request.
///
/// Any reply with a failure status is a refusal. That includes a proxy's gateway timeout, after
/// which the message may still arrive, because a lost message is worse than a repeated one.
pub(super) async fn read_reply(
    endpoint: &str,
    reply: reqwest::Response,
) -> Result<Value, GatewayError> {
    let status = reply.status();
    let text = reply.text().await.map_err(|e| format!("weixin read: {e}"));
    if !status.is_success() {
        let text = text.unwrap_or_else(|reason| reason);
        return Err(GatewayError::ConnectionFailed(format!(
            "weixin POST {endpoint}: {status} [{text}]"
        )));
    }
    let text = text.map_err(|reason| after_connecting(endpoint, reason))?;
    serde_json::from_str(&text)
        .map_err(|e| after_connecting(endpoint, format!("weixin JSON {endpoint}: {e} [{text}]")))
}

/// Map a failed caption, which goes out before its file.
///
/// The caption may have arrived but the file was never sent, so it still needs its fallback.
pub(super) fn caption_error(error: GatewayError) -> GatewayError {
    if may_have_arrived(&error) {
        GatewayError::SendFailed("weixin caption not confirmed; the file was not sent".into())
    } else {
        error
    }
}

#[cfg(test)]
#[path = "delivery_tests.rs"]
mod tests;
