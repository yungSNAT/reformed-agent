//! LINE Messaging API pure-Rust platform adapter.
//!
//! Verified on recorded fixtures only (not live-tested against LINE's production API).
//! Prefers free single-use reply tokens (`POST /v2/bot/message/reply`, 50 s TTL) and
//! falls back to metered push (`POST /v2/bot/message/push`), verifying inbound webhooks
//! with constant-time `X-Line-Signature` (base64 HMAC-SHA256).

pub mod webhook;

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex, RwLock};
use tracing::info;

use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};

use crate::adapter::{
    build_no_redirect_probe_client, AdapterProxyConfig, BasePlatformAdapter,
    DEFAULT_PROBE_CONNECT_TIMEOUT, DEFAULT_PROBE_REQUEST_TIMEOUT,
};
use crate::gateway::IncomingMessage;
use crate::platforms::helpers::split_long_message;

use self::webhook::{
    parse_line_events, strip_markdown_preserving_urls, verify_line_signature, LineInboundEvent,
};

pub const DEFAULT_LINE_API_BASE: &str = "https://api.line.me";
pub const MAX_LINE_BUBBLE_CHARS: usize = 4500;
pub const LINE_MAX_MESSAGES_PER_CALL: usize = 5;
pub const LINE_REPLY_TOKEN_TTL: Duration = Duration::from_secs(50);
const MAX_DEDUP_IDS: usize = 2000;

/// Configuration for the LINE Messaging API adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LineConfig {
    pub channel_access_token: String,
    pub channel_secret: String,
    #[serde(default = "default_line_api_base")]
    pub api_base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_channel: Option<String>,
    #[serde(default)]
    pub allowed_users: Vec<String>,
    #[serde(default)]
    pub allowed_groups: Vec<String>,
    #[serde(default)]
    pub allowed_rooms: Vec<String>,
    #[serde(default)]
    pub allow_all_users: bool,
    #[serde(default)]
    pub proxy: AdapterProxyConfig,
}

fn default_line_api_base() -> String {
    DEFAULT_LINE_API_BASE.to_owned()
}

fn extra_str(extra: &HashMap<String, Value>, key: &str) -> Option<String> {
    extra
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extra_csv_or_list(extra: &HashMap<String, Value>, key: &str) -> Vec<String> {
    match extra.get(key) {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        Some(Value::String(csv)) => csv
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

impl LineConfig {
    /// Build a `LineConfig` from `config.yaml` (`platforms.line`).
    #[must_use]
    pub fn from_platform_config(platform: &hermes_config::PlatformConfig) -> Self {
        let extra = &platform.extra;
        let channel_access_token = platform
            .token
            .clone()
            .or_else(|| extra_str(extra, "channel_access_token"))
            .or_else(|| std::env::var("LINE_CHANNEL_ACCESS_TOKEN").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        let channel_secret = extra_str(extra, "channel_secret")
            .or_else(|| std::env::var("LINE_CHANNEL_SECRET").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        let allowed_users = platform
            .allowed_users
            .iter()
            .map(|u| u.trim().to_owned())
            .filter(|u| !u.is_empty())
            .collect();
        Self {
            channel_access_token,
            channel_secret,
            api_base_url: extra_str(extra, "api_base_url").unwrap_or_else(default_line_api_base),
            home_channel: extra_str(extra, "home_channel")
                .or_else(|| std::env::var("LINE_HOME_CHANNEL").ok())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            allowed_users,
            allowed_groups: extra_csv_or_list(extra, "allowed_groups"),
            allowed_rooms: extra_csv_or_list(extra, "allowed_rooms"),
            allow_all_users: extra
                .get("allow_all_users")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            proxy: AdapterProxyConfig::default(),
        }
    }
}

fn is_loopback_host(host: &str) -> bool {
    let bare = host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host.trim());
    bare.eq_ignore_ascii_case("localhost")
        || bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn validate_line_base_url(raw: &str) -> Result<Url, GatewayError> {
    let trimmed = raw.trim();
    if raw.bytes().any(|b| b.is_ascii_control()) || trimmed.is_empty() {
        return Err(GatewayError::Platform(
            "LINE API base URL must not be empty or contain control characters".into(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| GatewayError::Platform("Invalid LINE API base URL".into()))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| GatewayError::Platform("LINE API base URL requires a host".into()))?;
    let scheme_ok =
        parsed.scheme() == "https" || (parsed.scheme() == "http" && is_loopback_host(host));
    if !scheme_ok || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(GatewayError::Platform(
            "LINE API base URL must be HTTPS or loopback HTTP without userinfo".into(),
        ));
    }
    Ok(parsed)
}

/// Pure-Rust LINE Messaging API platform adapter.
pub struct LineAdapter {
    base: BasePlatformAdapter,
    config: LineConfig,
    api_base: String,
    client: Client,
    reply_tokens: Mutex<HashMap<String, (String, Instant)>>,
    seen_ids: Mutex<VecDeque<String>>,
    inbound_tx: RwLock<Option<mpsc::Sender<IncomingMessage>>>,
}

impl LineAdapter {
    /// Construct a validated LINE Messaging API adapter.
    pub fn new(config: LineConfig) -> Result<Self, GatewayError> {
        let base =
            BasePlatformAdapter::new(&config.channel_access_token).with_proxy(config.proxy.clone());
        base.validate_token()?;
        if config.channel_secret.trim().is_empty() {
            return Err(GatewayError::Auth(
                "LINE channel_secret must not be empty".into(),
            ));
        }
        let parsed = validate_line_base_url(&config.api_base_url)?;
        let api_base = parsed.as_str().trim_end_matches('/').to_owned();
        let (ct, rt) = (DEFAULT_PROBE_CONNECT_TIMEOUT, DEFAULT_PROBE_REQUEST_TIMEOUT);
        let client = build_no_redirect_probe_client(&api_base, ct, rt)?;
        Ok(Self {
            base,
            config,
            api_base,
            client,
            reply_tokens: Mutex::new(HashMap::new()),
            seen_ids: Mutex::new(VecDeque::new()),
            inbound_tx: RwLock::new(None),
        })
    }

    #[must_use]
    pub fn config(&self) -> &LineConfig {
        &self.config
    }

    pub async fn set_inbound_sender(&self, tx: mpsc::Sender<IncomingMessage>) {
        *self.inbound_tx.write().await = Some(tx);
    }

    /// Stash a single-use reply token with a 50-second TTL for `chat_id`.
    pub async fn stash_reply_token(&self, chat_id: &str, token: String) {
        self.reply_tokens.lock().await.insert(
            chat_id.to_owned(),
            (token, Instant::now() + LINE_REPLY_TOKEN_TTL),
        );
    }

    async fn take_valid_reply_token(&self, chat_id: &str) -> Option<String> {
        let (token, expires_at) = self.reply_tokens.lock().await.remove(chat_id)?;
        (Instant::now() < expires_at).then_some(token)
    }

    /// Verify `X-Line-Signature`, parse LINE webhook events and forward authorised ones.
    pub async fn handle_webhook_payload(
        &self,
        raw_body: &[u8],
        signature_header: Option<&str>,
    ) -> Result<usize, GatewayError> {
        if !verify_line_signature(raw_body, signature_header, &self.config.channel_secret) {
            return Err(GatewayError::Auth("Invalid LINE webhook signature".into()));
        }
        let payload: Value = serde_json::from_slice(raw_body)
            .map_err(|_| GatewayError::Platform("Invalid LINE webhook JSON".into()))?;
        let Some(tx) = self.inbound_tx.read().await.clone() else {
            return Ok(0);
        };
        let mut forwarded = 0;
        for event in parse_line_events(&payload) {
            if !self.is_event_allowed(&event) {
                continue;
            }
            if let Some(id) = event.incoming.message_id.as_deref() {
                if self.is_duplicate(id).await {
                    continue;
                }
            }
            if let Some(token) = event.reply_token {
                self.stash_reply_token(&event.incoming.chat_id, token).await;
            }
            tx.send(event.incoming)
                .await
                .map_err(|_| GatewayError::Platform("LINE inbound channel closed".into()))?;
            forwarded += 1;
        }
        Ok(forwarded)
    }

    fn is_event_allowed(&self, event: &LineInboundEvent) -> bool {
        if self.config.allow_all_users {
            return true;
        }
        let list = match event.source_type.as_str() {
            "group" => &self.config.allowed_groups,
            "room" => &self.config.allowed_rooms,
            _ => &self.config.allowed_users,
        };
        list.is_empty() || list.iter().any(|id| id == &event.incoming.chat_id)
    }

    async fn is_duplicate(&self, id: &str) -> bool {
        let mut seen = self.seen_ids.lock().await;
        if seen.iter().any(|existing| existing == id) {
            return true;
        }
        if seen.len() >= MAX_DEDUP_IDS {
            seen.pop_front();
        }
        seen.push_back(id.to_owned());
        false
    }

    async fn post_line_messages(
        &self,
        chat_id: &str,
        messages: &[Value],
    ) -> Result<(), GatewayError> {
        for batch in messages.chunks(LINE_MAX_MESSAGES_PER_CALL) {
            let (endpoint, body) = match self.take_valid_reply_token(chat_id).await {
                Some(reply_token) => (
                    format!("{}/v2/bot/message/reply", self.api_base),
                    json!({"replyToken": reply_token, "messages": batch}),
                ),
                None => (
                    format!("{}/v2/bot/message/push", self.api_base),
                    json!({"to": chat_id, "messages": batch}),
                ),
            };
            let resp = self
                .client
                .post(&endpoint)
                .header(
                    AUTHORIZATION,
                    format!("Bearer {}", self.config.channel_access_token),
                )
                .header(CONTENT_TYPE, "application/json")
                .json(&body)
                .send()
                .await
                .map_err(|e| classify_transport_error("LINE send", e))?;
            if !resp.status().is_success() {
                return Err(classify_status_error(resp, "LINE send"));
            }
        }
        Ok(())
    }
}

fn classify_transport_flags(label: &str, is_timeout: bool, is_connect: bool) -> GatewayError {
    let kind = if is_timeout {
        "request timed out"
    } else if is_connect {
        "connection failed"
    } else {
        "server closed connection before replying"
    };
    let message = format!("{label}: {kind}");
    if is_connect {
        GatewayError::ConnectionFailed(message)
    } else {
        GatewayError::SendFailed(message)
    }
}

fn classify_transport_error(label: &str, err: reqwest::Error) -> GatewayError {
    classify_transport_flags(label, err.is_timeout(), err.is_connect())
}

fn classify_status_error(resp: reqwest::Response, label: &str) -> GatewayError {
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

#[async_trait]
impl PlatformAdapter for LineAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        info!("LINE adapter starting (base: {})", self.api_base);
        self.base.mark_running();
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        info!("LINE adapter stopping");
        self.base.mark_stopped();
        self.reply_tokens.lock().await.clear();
        Ok(())
    }

    async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        let rendered = if matches!(parse_mode, Some(ParseMode::Plain)) {
            text.to_owned()
        } else {
            strip_markdown_preserving_urls(text)
        };
        let messages: Vec<Value> = split_long_message(&rendered, MAX_LINE_BUBBLE_CHARS)
            .into_iter()
            .map(|chunk| json!({"type": "text", "text": chunk}))
            .collect();
        self.post_line_messages(chat_id, &messages).await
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
        let mut messages = Vec::new();
        if let Some(cap) = caption.map(str::trim).filter(|c| !c.is_empty()) {
            messages.push(json!({"type": "text", "text": cap}));
        }
        messages.push(json!({
            "type": "image",
            "originalContentUrl": image_url,
            "previewImageUrl": image_url,
        }));
        self.post_line_messages(chat_id, &messages).await
    }

    async fn send_file(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        let text = match caption.map(str::trim).filter(|c| !c.is_empty()) {
            Some(c) => format!("{c}\n[Attachment: {file_path}]"),
            None => format!("[Attachment: {file_path}]"),
        };
        self.send_message(chat_id, &text, Some(ParseMode::Plain))
            .await
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    fn platform_name(&self) -> &str {
        "line"
    }
}

#[cfg(test)]
#[path = "line/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "line/conformance_tests.rs"]
mod conformance_tests;
