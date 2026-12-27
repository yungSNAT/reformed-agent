// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Real [`MessagingBackend`] implementation backed by a running [`Gateway`].
//!
//! It bridges the `send_message` agent tool (declared in `hermes-tools`) to
//! the live platform adapters in `hermes-gateway`, so a wired tool call sends
//! a real message instead of returning a "pending" envelope.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;

use hermes_core::ToolError;
use hermes_tools::tools::messaging::MessagingBackend;

use crate::gateway::Gateway;

// ---------------------------------------------------------------------------
// GatewayMessagingBackend
// ---------------------------------------------------------------------------

/// [`MessagingBackend`] that forwards to a live [`Gateway::send_message`].
///
/// `platform` must match a registered adapter (`telegram`, `discord`,
/// `slack`, `email`, ...) — otherwise the underlying gateway returns an
/// error which is propagated as [`ToolError::ExecutionFailed`].
pub struct GatewayMessagingBackend {
    gateway: Arc<Gateway>,
}

impl GatewayMessagingBackend {
    pub fn new(gateway: Arc<Gateway>) -> Self {
        Self { gateway }
    }
}

#[async_trait]
impl MessagingBackend for GatewayMessagingBackend {
    async fn send(
        &self,
        platform: &str,
        recipient: &str,
        message: &str,
        thread_id: Option<&str>,
    ) -> Result<String, ToolError> {
        self.gateway
            .send_message_explicit(platform, recipient, message, None, thread_id)
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("gateway send failed: {}", e)))?;
        let mut response = json!({
            "type": "messaging_result",
            "platform": platform,
            "recipient": recipient,
            "status": "sent",
        });
        if let Some(thread_id) = thread_id {
            response["thread_id"] = json!(thread_id);
        }
        Ok(response.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn messaging_backend_maps_gateway_error() {
        let gateway = Arc::new(Gateway::new(
            Arc::new(crate::session::SessionManager::new(
                crate::session::SessionConfig::default(),
            )),
            crate::dm::DmManager::with_pair_behavior(),
            crate::gateway::GatewayConfig::default(),
        ));
        let backend = GatewayMessagingBackend::new(gateway);
        let err = backend
            .send("unregistered-platform", "chat-1", "hi", None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("gateway send failed:"));
    }
}
