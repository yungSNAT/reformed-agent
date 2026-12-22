//! LINE Messaging API pure-Rust platform adapter.
//!
//! Verified on recorded fixtures only (not live-tested against LINE's production API).
//! Prefers free single-use reply tokens (`POST /v2/bot/message/reply`, 50 s TTL) and
//! falls back to metered push (`POST /v2/bot/message/push`), verifying inbound webhooks
//! with constant-time `X-Line-Signature` (base64 HMAC-SHA256).

pub mod webhook;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use reqwest::{Client, StatusCode};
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
use crate::dm::DmManager;
use crate::gateway::IncomingMessage;
use crate::platforms::helpers::split_long_message;

use self::webhook::{
    parse_line_events, strip_markdown_preserving_urls, validate_image_url, validate_line_base_url,
    verify_line_signature, LineInboundEvent,
};

/// Default LINE Messaging API endpoint origin.
pub const DEFAULT_LINE_API_BASE: &str = "https://api.line.me";
/// Maximum characters per LINE text message bubble.
pub const MAX_LINE_BUBBLE_CHARS: usize = 4500;
/// Maximum message objects accepted per LINE reply/push API call.
pub const LINE_MAX_MESSAGES_PER_CALL: usize = 5;
/// Validity window of a LINE single-use reply token.
pub const LINE_REPLY_TOKEN_TTL: Duration = Duration::from_secs(50);
/// Maximum raw webhook payload size accepted before HMAC verification and parsing.
pub const MAX_WEBHOOK_BODY_BYTES: usize = 1024 * 1024;
const MAX_REPLY_TOKENS: usize = 2000;
const MAX_DEDUP_IDS: usize = 2000;

/// Configuration for the LINE Messaging API adapter.
#[derive(Clone, Deserialize)]
pub struct LineConfig {
    pub channel_access_token: String,
    pub channel_secret: String,
    #[serde(default = "default_line_api_base")]
    pub api_base_url: String,
    #[serde(default)]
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

impl fmt::Debug for LineConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LineConfig")
            .field(
                "channel_access_token",
                &describe_secret(&self.channel_access_token),
            )
            .field("channel_secret", &describe_secret(&self.channel_secret))
            .field("api_base_url", &self.api_base_url)
            .field("home_channel", &self.home_channel)
            .field("allowed_users", &self.allowed_users)
            .field("allowed_groups", &self.allowed_groups)
            .field("allowed_rooms", &self.allowed_rooms)
            .field("allow_all_users", &self.allow_all_users)
            .field("proxy", &self.proxy)
            .finish()
    }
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
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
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
            home_channel: platform
                .home_channel
                .clone()
                .or_else(|| extra_str(extra, "home_channel"))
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

fn is_dummy_reply_token(token: &str) -> bool {
    token.is_empty()
        || token == "00000000000000000000000000000000"
        || token == "ffffffffffffffffffffffffffffffff"
}

/// Pure-Rust LINE Messaging API platform adapter.
pub struct LineAdapter {
    base: BasePlatformAdapter,
    config: LineConfig,
    api_base: String,
    auth_header: HeaderValue,
    client: Client,
    reply_tokens: Mutex<HashMap<String, (String, Instant)>>,
    seen_ids: Mutex<VecDeque<String>>,
    inbound_tx: RwLock<Option<mpsc::Sender<IncomingMessage>>>,
}

impl LineAdapter {
    /// Construct a validated LINE Messaging API adapter.
    pub fn new(config: LineConfig) -> Result<Self, GatewayError> {
        let token = config.channel_access_token.trim();
        let base = BasePlatformAdapter::new(token).with_proxy(config.proxy.clone());
        base.validate_token()?;
        let mut auth_header = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
            GatewayError::Auth("LINE token contains invalid header characters".into())
        })?;
        auth_header.set_sensitive(true);
        if config.channel_secret.trim().is_empty() {
            return Err(GatewayError::Auth(
                "LINE channel_secret must not be empty".into(),
            ));
        }
        let parsed = validate_line_base_url(&config.api_base_url)?;
        let api_base = parsed.as_str().trim_end_matches('/').to_owned();
        let (ct, rt) = (DEFAULT_PROBE_CONNECT_TIMEOUT, DEFAULT_PROBE_REQUEST_TIMEOUT);
        let client = base.build_probe_client_for_url(&api_base, ct, rt)?;
        Ok(Self {
            base,
            config,
            api_base,
            auth_header,
            client,
            reply_tokens: Mutex::new(HashMap::new()),
            seen_ids: Mutex::new(VecDeque::new()),
            inbound_tx: RwLock::new(None),
        })
    }

    /// Return the adapter configuration.
    #[must_use]
    pub fn config(&self) -> &LineConfig {
        &self.config
    }

    /// Attach the inbound gateway channel sender.
    pub async fn set_inbound_sender(&self, tx: mpsc::Sender<IncomingMessage>) {
        *self.inbound_tx.write().await = Some(tx);
    }

    /// Stash a single-use reply token with a 50-second TTL for `chat_id`.
    pub async fn stash_reply_token(&self, chat_id: &str, token: String) {
        let trimmed = token.trim();
        if is_dummy_reply_token(trimmed) {
            return;
        }
        let now = Instant::now();
        let mut map = self.reply_tokens.lock().await;
        map.retain(|_, (_, expires_at)| *expires_at > now);
        if map.len() >= MAX_REPLY_TOKENS && !map.contains_key(chat_id) {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, (_, exp))| *exp)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(
            chat_id.to_owned(),
            (trimmed.to_owned(), now + LINE_REPLY_TOKEN_TTL),
        );
    }

    async fn take_valid_reply_token(&self, chat_id: &str) -> Option<String> {
        let (token, expires_at) = self.reply_tokens.lock().await.remove(chat_id)?;
        (Instant::now() < expires_at).then_some(token)
    }

    fn verify_and_parse_webhook(
        &self,
        raw_body: &[u8],
        signature_header: Option<&str>,
    ) -> Result<Value, GatewayError> {
        if raw_body.len() > MAX_WEBHOOK_BODY_BYTES {
            return Err(GatewayError::Platform(
                "LINE webhook payload exceeds maximum size".into(),
            ));
        }
        if !verify_line_signature(raw_body, signature_header, &self.config.channel_secret) {
            return Err(GatewayError::Auth("Invalid LINE webhook signature".into()));
        }
        serde_json::from_slice(raw_body)
            .map_err(|_| GatewayError::Platform("Invalid LINE webhook JSON".into()))
    }

    /// Verify `X-Line-Signature`, parse LINE webhook events and forward authorised ones.
    pub async fn handle_webhook_payload(
        &self,
        raw_body: &[u8],
        signature_header: Option<&str>,
    ) -> Result<usize, GatewayError> {
        self.handle_webhook_with_access(raw_body, signature_header, None)
            .await
    }

    /// Verify and enqueue a webhook using the host's current gateway access rules.
    ///
    /// With a manager, it decides direct access. Group and room traffic must also
    /// pass LINE's local chat filter. Without one, the standalone allowlists apply.
    /// Reserve the entire authorised batch before forwarding messages or saving
    /// reply tokens so a full queue cannot cause partial delivery on a retry.
    pub async fn handle_webhook_with_access(
        &self,
        raw_body: &[u8],
        signature_header: Option<&str>,
        access: Option<&DmManager>,
    ) -> Result<usize, GatewayError> {
        let payload = self.verify_and_parse_webhook(raw_body, signature_header)?;
        let Some(tx) = self.inbound_tx.read().await.clone() else {
            return Err(GatewayError::Platform(
                "LINE inbound queue unavailable".into(),
            ));
        };
        let events = parse_line_events(&payload);
        let mut pending = Vec::new();
        let mut ids = HashSet::new();
        let mut seen = self.seen_ids.lock().await;
        for event in events {
            if !self.is_event_allowed(&event, access) {
                continue;
            }
            if let Some(id) = &event.incoming.message_id {
                if seen.contains(id) || !ids.insert(id.clone()) {
                    continue;
                }
            }
            let permit = tx
                .try_reserve()
                .map_err(|err| GatewayError::Platform(format!("LINE inbound queue: {err}")))?;
            pending.push((permit, event));
        }
        let forwarded = pending.len();
        for (permit, event) in pending {
            if let Some(token) = event.reply_token {
                self.stash_reply_token(&event.incoming.chat_id, token).await;
            }
            if let Some(id) = &event.incoming.message_id {
                Self::remember_id(&mut seen, id.clone());
            }
            permit.send(event.incoming);
        }
        Ok(forwarded)
    }

    fn is_event_allowed(&self, event: &LineInboundEvent, access: Option<&DmManager>) -> bool {
        if let Some(manager) = access {
            let msg = &event.incoming;
            if !manager.is_authorized_source("line", &msg.user_id, &msg.chat_id, msg.is_dm) {
                return false;
            }
            if msg.is_dm {
                return true;
            }
        }
        if self.config.allow_all_users {
            return true;
        }
        let list = match event.source_type.as_str() {
            "user" => &self.config.allowed_users,
            "group" => &self.config.allowed_groups,
            "room" => &self.config.allowed_rooms,
            _ => return false,
        };
        list.iter().any(|id| id == &event.incoming.chat_id)
    }

    fn remember_id(seen: &mut VecDeque<String>, id: String) {
        if seen.len() >= MAX_DEDUP_IDS {
            seen.pop_front();
        }
        seen.push_back(id);
    }

    async fn post_line_messages(
        &self,
        chat_id: &str,
        messages: &[Value],
    ) -> Result<(), GatewayError> {
        if chat_id.trim().is_empty() || chat_id.bytes().any(|b| b.is_ascii_control()) {
            return Err(GatewayError::Platform("Invalid LINE chat_id".into()));
        }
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
                .header(AUTHORIZATION, self.auth_header.clone())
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

#[derive(Clone, Copy)]
enum TransportErrorKind {
    Timeout,
    Connect,
    Other,
}

fn classify_transport_kind(label: &str, kind: TransportErrorKind) -> GatewayError {
    let reason = match kind {
        TransportErrorKind::Timeout => "request timed out",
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

fn classify_transport_error(label: &str, err: reqwest::Error) -> GatewayError {
    let kind = if err.is_timeout() {
        TransportErrorKind::Timeout
    } else if err.is_connect() {
        TransportErrorKind::Connect
    } else {
        TransportErrorKind::Other
    };
    classify_transport_kind(label, kind)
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
        *self.inbound_tx.write().await = None;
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
        let rendered = if matches!(parse_mode, Some(ParseMode::Markdown)) {
            strip_markdown_preserving_urls(text)
        } else {
            text.to_owned()
        };
        if rendered.trim().is_empty() {
            return Ok(());
        }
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
        validate_image_url(image_url)?;
        let mut messages = Vec::new();
        if let Some(cap) = caption.map(str::trim).filter(|c| !c.is_empty()) {
            for chunk in split_long_message(cap, MAX_LINE_BUBBLE_CHARS) {
                messages.push(json!({"type": "text", "text": chunk}));
            }
        }
        let url = image_url.trim();
        messages.push(json!({
            "type": "image",
            "originalContentUrl": url,
            "previewImageUrl": url,
        }));
        self.post_line_messages(chat_id, &messages).await
    }

    async fn send_file(
        &self,
        _chat_id: &str,
        _file_path: &str,
        _caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        Err(GatewayError::Platform(
            "LINE does not support local file attachments".into(),
        ))
    }

    fn splits_long_messages(&self) -> bool {
        true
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
