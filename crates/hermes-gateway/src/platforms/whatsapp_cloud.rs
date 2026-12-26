// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Meta WhatsApp Business Cloud API pure-Rust platform adapter.
//!
//! Send-only for now: the CLI has no route that passes webhooks to
//! [`WhatsAppCloudAdapter::handle_webhook_payload`]. Verified on recorded fixtures only (not
//! live-tested against Meta's Graph API). Files are sent by HTTPS link only; local files are
//! refused.
//!
//! Sends messages via Graph API `POST /{api_version}/{phone_number_id}/messages`
//! and verifies inbound webhooks with constant-time `X-Hub-Signature-256`.

mod delivery;
pub mod webhook;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;

use async_trait::async_trait;
use reqwest::header::HeaderValue;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex, RwLock};
use tracing::info;

use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};

use crate::adapter::{
    describe_secret, AdapterProxyConfig, BasePlatformAdapter, DEFAULT_PROBE_CONNECT_TIMEOUT,
    DEFAULT_PROBE_REQUEST_TIMEOUT,
};
use crate::gateway::IncomingMessage;
use crate::platforms::helpers::split_long_message;

use self::delivery::{after_partial_delivery, media_content, message_body};
use self::webhook::{
    parse_webhook_messages, validate_graph_base_url, validate_media_url, validate_segment,
    verify_hub_signature,
};

/// Default Meta Graph API endpoint origin.
pub const DEFAULT_GRAPH_API_BASE: &str = "https://graph.facebook.com";
/// Default Meta Graph API version segment.
pub const DEFAULT_API_VERSION: &str = "v26.0";
/// Maximum text message length accepted by Meta WhatsApp Cloud API.
pub const MAX_WHATSAPP_CLOUD_CHARS: usize = 4096;
/// Maximum raw webhook payload size accepted before HMAC verification and parsing.
/// Meta sends payloads of up to 3 MB.
pub const MAX_WEBHOOK_BODY_BYTES: usize = 3 * 1024 * 1024;
const MAX_WAMID_CACHE: usize = 5000;

/// Configuration for the Meta WhatsApp Cloud API adapter.
#[derive(Clone, Deserialize)]
pub struct WhatsAppCloudConfig {
    pub access_token: String,
    pub phone_number_id: String,
    #[serde(default = "default_graph_api_base")]
    pub api_base_url: String,
    #[serde(default = "default_api_version")]
    pub api_version: String,
    #[serde(default)]
    pub app_secret: Option<String>,
    #[serde(default)]
    pub verify_token: Option<String>,
    #[serde(default)]
    pub waba_id: Option<String>,
    /// Phone numbers with their country code, or the business-scoped user IDs of people whose
    /// phone number Meta does not share. List a person's number as well as their ID: Meta includes
    /// the number once it can share it, and the number is then the only one checked.
    #[serde(default)]
    pub allowed_users: Vec<String>,
    #[serde(default)]
    pub allow_all_users: bool,
    #[serde(default)]
    pub proxy: AdapterProxyConfig,
}

impl fmt::Debug for WhatsAppCloudConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WhatsAppCloudConfig")
            .field("access_token", &describe_secret(&self.access_token))
            .field("phone_number_id", &self.phone_number_id)
            .field("api_base_url", &self.api_base_url)
            .field("api_version", &self.api_version)
            .field(
                "app_secret",
                &self.app_secret.as_deref().map(describe_secret),
            )
            .field(
                "verify_token",
                &self.verify_token.as_deref().map(describe_secret),
            )
            .field("waba_id", &self.waba_id)
            .field("allowed_users", &self.allowed_users.len())
            .field("allow_all_users", &self.allow_all_users)
            .finish_non_exhaustive()
    }
}

fn default_graph_api_base() -> String {
    DEFAULT_GRAPH_API_BASE.to_owned()
}
fn default_api_version() -> String {
    DEFAULT_API_VERSION.to_owned()
}

fn extra_str(extra: &HashMap<String, Value>, key: &str) -> Option<String> {
    extra
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extra_or_env(extra: &HashMap<String, Value>, key: &str, env: &str) -> Option<String> {
    extra_str(extra, key)
        .or_else(|| std::env::var(env).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

impl WhatsAppCloudConfig {
    /// Build a `WhatsAppCloudConfig` from `config.yaml` (`platforms.whatsapp_cloud`).
    #[must_use]
    pub fn from_platform_config(platform: &hermes_config::PlatformConfig) -> Self {
        let extra = &platform.extra;
        let access_token = platform
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| extra_or_env(extra, "access_token", "WHATSAPP_CLOUD_ACCESS_TOKEN"))
            .unwrap_or_default();
        Self {
            access_token,
            phone_number_id: extra_or_env(
                extra,
                "phone_number_id",
                "WHATSAPP_CLOUD_PHONE_NUMBER_ID",
            )
            .unwrap_or_default(),
            api_base_url: extra_str(extra, "api_base_url").unwrap_or_else(default_graph_api_base),
            api_version: extra_or_env(extra, "api_version", "WHATSAPP_CLOUD_API_VERSION")
                .unwrap_or_else(default_api_version),
            app_secret: extra_or_env(extra, "app_secret", "WHATSAPP_CLOUD_APP_SECRET"),
            verify_token: extra_or_env(extra, "verify_token", "WHATSAPP_CLOUD_VERIFY_TOKEN"),
            waba_id: extra_or_env(extra, "waba_id", "WHATSAPP_CLOUD_WABA_ID"),
            allowed_users: platform
                .allowed_users
                .iter()
                .map(|u| u.trim().to_owned())
                .filter(|u| !u.is_empty())
                .collect(),
            allow_all_users: extra
                .get("allow_all_users")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            proxy: AdapterProxyConfig::default(),
        }
    }
}

#[derive(Default)]
struct DedupCache {
    order: VecDeque<String>,
    set: HashSet<String>,
}

impl DedupCache {
    fn remember(&mut self, wamid: String) {
        if self.order.len() >= MAX_WAMID_CACHE {
            if let Some(evicted) = self.order.pop_front() {
                self.set.remove(&evicted);
            }
        }
        self.set.insert(wamid.clone());
        self.order.push_back(wamid);
    }
}

/// Pure-Rust Meta WhatsApp Business Cloud API adapter.
pub struct WhatsAppCloudAdapter {
    base: BasePlatformAdapter,
    config: WhatsAppCloudConfig,
    messages_url: String,
    auth_header: HeaderValue,
    client: Client,
    inbound_tx: RwLock<Option<mpsc::Sender<IncomingMessage>>>,
    seen_wamids: Mutex<DedupCache>,
}

impl WhatsAppCloudAdapter {
    /// Construct a validated WhatsApp Cloud API adapter.
    pub fn new(mut config: WhatsAppCloudConfig) -> Result<Self, GatewayError> {
        let token = config.access_token.trim().to_owned();
        let base = BasePlatformAdapter::new(&token).with_proxy(config.proxy.clone());
        base.validate_token()?;
        let mut auth_header = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
            GatewayError::Auth("WhatsApp Cloud token contains invalid header characters".into())
        })?;
        auth_header.set_sensitive(true);
        let base_url = validate_graph_base_url(&config.api_base_url)?;
        let version = validate_segment(&config.api_version, "api_version")?;
        let phone_id = validate_segment(&config.phone_number_id, "phone_number_id")?;
        let api_base = base_url.as_str().trim_end_matches('/').to_owned();
        let messages_url = format!("{api_base}/{version}/{phone_id}/messages");
        let (ct, rt) = (DEFAULT_PROBE_CONNECT_TIMEOUT, DEFAULT_PROBE_REQUEST_TIMEOUT);
        let client = base.build_probe_client_for_url(&messages_url, ct, rt)?;
        config.access_token = token;
        config.api_base_url = api_base;
        config.api_version = version;
        config.phone_number_id = phone_id;
        config.allowed_users = config
            .allowed_users
            .into_iter()
            .map(|u| u.trim().trim_start_matches('+').to_owned())
            .filter(|u| !u.is_empty())
            .collect();
        Ok(Self {
            base,
            config,
            messages_url,
            auth_header,
            client,
            inbound_tx: RwLock::new(None),
            seen_wamids: Mutex::new(DedupCache::default()),
        })
    }

    /// Return the adapter configuration.
    #[must_use]
    pub fn config(&self) -> &WhatsAppCloudConfig {
        &self.config
    }

    /// Attach the inbound gateway channel sender.
    pub async fn set_inbound_sender(&self, tx: mpsc::Sender<IncomingMessage>) {
        *self.inbound_tx.write().await = Some(tx);
    }

    /// Mark an inbound WhatsApp message as read and display Meta's typing indicator.
    pub async fn mark_read_with_typing(&self, wamid: &str) -> Result<(), GatewayError> {
        let body = json!({
            "messaging_product": "whatsapp",
            "status": "read",
            "message_id": wamid,
            "typing_indicator": { "type": "text" }
        });
        self.post_graph_json(&body, "WhatsApp Cloud read receipt")
            .await
    }

    fn verify_and_parse_webhook(
        &self,
        raw_body: &[u8],
        signature_header: Option<&str>,
    ) -> Result<Value, GatewayError> {
        if raw_body.len() > MAX_WEBHOOK_BODY_BYTES {
            return Err(GatewayError::Platform(
                "WhatsApp Cloud webhook payload exceeds maximum size".into(),
            ));
        }
        let secret = self
            .config
            .app_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                GatewayError::Auth("WhatsApp Cloud app_secret is required for webhooks".into())
            })?;
        if !verify_hub_signature(raw_body, signature_header, secret) {
            return Err(GatewayError::Auth(
                "Invalid WhatsApp Cloud webhook signature".into(),
            ));
        }
        serde_json::from_slice(raw_body)
            .map_err(|_| GatewayError::Platform("Invalid WhatsApp Cloud webhook JSON".into()))
    }

    /// Verify a webhook and return how many messages entered the inbound queue.
    /// Deduplication covers queue admission, not downstream processing.
    /// The queue must fit the new messages in a batch. Reserve every slot before
    /// sending so a failed retry cannot duplicate a message without an ID.
    pub async fn handle_webhook_payload(
        &self,
        raw_body: &[u8],
        signature_header: Option<&str>,
    ) -> Result<usize, GatewayError> {
        let payload = self.verify_and_parse_webhook(raw_body, signature_header)?;
        let Some(tx) = self.inbound_tx.read().await.clone() else {
            return Err(GatewayError::Platform(
                "WhatsApp Cloud inbound queue unavailable".into(),
            ));
        };
        let msgs = parse_webhook_messages(
            &payload,
            self.config.waba_id.as_deref(),
            Some(&self.config.phone_number_id),
        );
        let mut seen = self.seen_wamids.lock().await;
        let mut pending = Vec::new();
        let mut ids = HashSet::new();
        for msg in msgs {
            if !self.is_sender_allowed(&msg.user_id) {
                continue;
            }
            if let Some(id) = &msg.message_id {
                if seen.set.contains(id) || !ids.insert(id.clone()) {
                    continue;
                }
            }
            let permit = tx.try_reserve().map_err(|err| {
                GatewayError::Platform(format!("WhatsApp Cloud inbound queue: {err}"))
            })?;
            pending.push((permit, msg));
        }
        let forwarded = pending.len();
        for (permit, msg) in pending {
            if let Some(id) = msg.message_id.clone() {
                seen.remember(id);
            }
            permit.send(msg);
        }
        Ok(forwarded)
    }

    fn is_sender_allowed(&self, sender: &str) -> bool {
        self.config.allow_all_users || self.config.allowed_users.iter().any(|u| u == sender)
    }
}

#[async_trait]
impl PlatformAdapter for WhatsAppCloudAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        info!(
            "WhatsApp Cloud adapter starting (phone_number_id: {})",
            self.config.phone_number_id
        );
        self.base.mark_running();
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        info!("WhatsApp Cloud adapter stopping");
        *self.inbound_tx.write().await = None;
        self.base.mark_stopped();
        Ok(())
    }

    async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        _parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        let chunks = split_long_message(text, MAX_WHATSAPP_CLOUD_CHARS);
        for (delivered, chunk) in chunks.iter().enumerate() {
            let body = message_body(chat_id, "text", json!({ "body": chunk }))?;
            self.post_graph_json(&body, "WhatsApp Cloud send")
                .await
                .map_err(|error| after_partial_delivery(error, delivered, chunks.len()))?;
        }
        Ok(())
    }

    async fn edit_message(
        &self,
        _chat_id: &str,
        _message_id: &str,
        _text: &str,
    ) -> Result<(), GatewayError> {
        Ok(())
    }

    async fn send_image_url(
        &self,
        chat_id: &str,
        image_url: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        validate_media_url(image_url)?;
        let body = message_body(chat_id, "image", media_content(image_url, caption)?)?;
        self.post_graph_json(&body, "WhatsApp Cloud image send")
            .await
    }

    async fn send_file(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        validate_media_url(file_path)?;
        let body = message_body(chat_id, "document", media_content(file_path, caption)?)?;
        self.post_graph_json(&body, "WhatsApp Cloud document send")
            .await
    }

    fn splits_long_messages(&self) -> bool {
        true
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    fn platform_name(&self) -> &str {
        "whatsapp_cloud"
    }
}

#[cfg(test)]
#[path = "whatsapp_cloud/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "whatsapp_cloud/conformance_tests.rs"]
mod conformance_tests;
