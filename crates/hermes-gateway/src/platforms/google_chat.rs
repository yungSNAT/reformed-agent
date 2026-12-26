// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Google Chat pure-Rust platform adapter.
//!
//! Send-only for now: the CLI has no route that passes events to
//! [`GoogleChatAdapter::handle_event`]. Verified on recorded fixtures only (not live-tested
//! against live Google Chat APIs).
//!
//! Communicates with the Google Chat REST API v1 (`spaces/{space}/messages`,
//! `PATCH ?updateMask=text`, `DELETE`) and normalises HTTP callback and Cloud Pub/Sub
//! inbound event envelopes after checking the bearer token that Google sends with them.
//!
//! The access token is fixed when the adapter is built and is never renewed. Google's access
//! tokens usually last 1 hour, after which each call fails with HTTP 401 until a new token is
//! configured and the gateway restarts.

mod auth;
mod delivery;
pub mod events;
pub mod format;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::HeaderValue;
use reqwest::{Client, Method};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio::time::Instant;
use tracing::info;

use hermes_core::errors::GatewayError;
use hermes_core::traits::{image_fallback_text, ParseMode, PlatformAdapter};

use crate::adapter::{
    describe_secret, AdapterProxyConfig, BasePlatformAdapter, DEFAULT_PROBE_CONNECT_TIMEOUT,
    DEFAULT_PROBE_REQUEST_TIMEOUT,
};
use crate::gateway::IncomingMessage;
use crate::markdown_split;
use crate::platforms::helpers::split_long_message;

use self::auth::{rejected, TokenVerifier};
use self::delivery::{text_body, WRITE_INTERVAL};
use self::events::parse_chat_event;
use self::format::{
    format_message, resolve_message_name, validate_api_base_url, validate_space_name,
};

pub const DEFAULT_GOOGLE_CHAT_API_BASE: &str = "https://chat.googleapis.com/v1";
pub const MAX_GOOGLE_CHAT_CHARS: usize = 4000;
const MAX_DEDUP_IDS: usize = 1000;

/// Configuration for the Google Chat platform adapter.
#[derive(Clone, Deserialize)]
pub struct GoogleChatConfig {
    /// OAuth access token. It expires, usually after 1 hour, and is not renewed.
    pub access_token: String,
    #[serde(default = "default_api_base")]
    pub api_base_url: String,
    #[serde(default)]
    pub home_space: Option<String>,
    #[serde(default)]
    pub allowed_users: Vec<String>,
    #[serde(default)]
    pub allow_all_users: bool,
    /// Audience of the tokens Google sends with events: the Chat app's endpoint URL or its
    /// Google Cloud project number, whichever the app's Authentication Audience setting uses.
    /// Every event is refused without it.
    #[serde(default)]
    pub inbound_audience: Option<String>,
    /// Service account named in tokens issued for an endpoint URL. Defaults to
    /// `chat@system.gserviceaccount.com`. Set it for a Pub/Sub push subscription.
    #[serde(default)]
    pub inbound_service_account: Option<String>,
    #[serde(default)]
    pub proxy: AdapterProxyConfig,
}

impl fmt::Debug for GoogleChatConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleChatConfig")
            .field("access_token", &describe_secret(&self.access_token))
            .field("api_base_url", &self.api_base_url)
            .field("home_space", &self.home_space)
            .field("allowed_users", &self.allowed_users)
            .field("allow_all_users", &self.allow_all_users)
            .field("inbound_audience", &self.inbound_audience)
            .field("inbound_service_account", &self.inbound_service_account)
            .field("proxy", &self.proxy)
            .finish()
    }
}

fn default_api_base() -> String {
    DEFAULT_GOOGLE_CHAT_API_BASE.to_owned()
}

fn extra_str(extra: &HashMap<String, Value>, key: &str) -> Option<String> {
    extra
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

impl GoogleChatConfig {
    /// Build a `GoogleChatConfig` from `config.yaml` (`platforms.google_chat`).
    #[must_use]
    pub fn from_platform_config(platform: &hermes_config::PlatformConfig) -> Self {
        Self::with_env(platform, |key| std::env::var(key).ok())
    }

    fn with_env(
        platform: &hermes_config::PlatformConfig,
        read: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let extra = &platform.extra;
        let access_token = platform
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| extra_str(extra, "access_token"))
            .or_else(|| read("GOOGLE_CHAT_ACCESS_TOKEN"))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        let api_base_url = extra_str(extra, "api_base_url").unwrap_or_else(default_api_base);
        let home_space = extra_str(extra, "home_space")
            .or_else(|| platform.home_channel.clone())
            .or_else(|| read("GOOGLE_CHAT_HOME_CHANNEL"))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let allowed_users = platform
            .allowed_users
            .iter()
            .map(|u| u.trim().to_owned())
            .filter(|u| !u.is_empty())
            .collect();
        let allow_all_users = extra
            .get("allow_all_users")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Self {
            access_token,
            api_base_url,
            home_space,
            allowed_users,
            allow_all_users,
            inbound_audience: extra_str(extra, "inbound_audience"),
            inbound_service_account: extra_str(extra, "inbound_service_account"),
            proxy: AdapterProxyConfig::default(),
        }
    }
}

/// Pure-Rust Google Chat REST API v1 platform adapter.
pub struct GoogleChatAdapter {
    base: BasePlatformAdapter,
    config: GoogleChatConfig,
    api_base: String,
    auth_header: HeaderValue,
    client: Client,
    write_interval: Duration,
    /// When each recently used space may next be written to.
    next_writes: Mutex<HashMap<String, Instant>>,
    token_verifier: Option<TokenVerifier>,
    inbound_tx: RwLock<Option<mpsc::Sender<IncomingMessage>>>,
    seen_ids: Mutex<VecDeque<String>>,
}

impl GoogleChatAdapter {
    /// Create a validated Google Chat adapter (redirect-disabled HTTP client).
    pub fn new(config: GoogleChatConfig) -> Result<Self, GatewayError> {
        let token = config.access_token.trim();
        let base = BasePlatformAdapter::new(token).with_proxy(config.proxy.clone());
        base.validate_token()?;
        let mut auth_header = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
            GatewayError::Auth("Google Chat token contains invalid header characters".into())
        })?;
        auth_header.set_sensitive(true);
        let parsed_base = validate_api_base_url(&config.api_base_url)?;
        let api_base = parsed_base.as_str().trim_end_matches('/').to_owned();
        let (ct, rt) = (DEFAULT_PROBE_CONNECT_TIMEOUT, DEFAULT_PROBE_REQUEST_TIMEOUT);
        let client = base.build_probe_client_for_url(&api_base, ct, rt)?;
        let service_account = config.inbound_service_account.as_deref();
        let token_verifier = config
            .inbound_audience
            .as_deref()
            .map(str::trim)
            .filter(|audience| !audience.is_empty())
            .map(|audience| TokenVerifier::new(&base, audience, service_account))
            .transpose()?;
        Ok(Self {
            base,
            config,
            api_base,
            auth_header,
            client,
            write_interval: WRITE_INTERVAL,
            next_writes: Mutex::default(),
            token_verifier,
            inbound_tx: RwLock::new(None),
            seen_ids: Mutex::new(VecDeque::new()),
        })
    }

    /// Return the adapter configuration.
    #[must_use]
    pub fn config(&self) -> &GoogleChatConfig {
        &self.config
    }

    /// Attach the inbound gateway channel sender.
    pub async fn set_inbound_sender(&self, tx: mpsc::Sender<IncomingMessage>) {
        *self.inbound_tx.write().await = Some(tx);
    }

    /// Process one inbound HTTP callback or Pub/Sub event JSON payload.
    ///
    /// `authorization` is the request's `Authorization` header. Unless it holds a token that
    /// Google issued for the configured audience, the event is refused with
    /// [`GatewayError::Auth`], which the HTTP route should answer with status 401.
    ///
    /// Returns `Ok(true)` when a non-duplicate, authorised message was forwarded.
    pub async fn handle_event(
        &self,
        authorization: Option<&str>,
        envelope: &Value,
    ) -> Result<bool, GatewayError> {
        self.token_verifier
            .as_ref()
            .ok_or_else(|| rejected("no inbound_audience is configured"))?
            .verify(authorization)
            .await?;
        let Some(tx) = self.inbound_tx.read().await.clone() else {
            return Err(GatewayError::Platform(
                "Google Chat inbound queue unavailable".into(),
            ));
        };
        let Some(incoming) = parse_chat_event(envelope) else {
            return Ok(false);
        };
        if !self.is_sender_allowed(&incoming.user_id) {
            return Ok(false);
        }
        let mut seen = self.seen_ids.lock().await;
        let id = incoming.message_id.clone();
        if id.as_ref().is_some_and(|id| seen.contains(id)) {
            return Ok(false);
        }
        tx.try_send(incoming)
            .map_err(|err| GatewayError::Platform(format!("Google Chat inbound queue: {err}")))?;
        if let Some(id) = id {
            Self::remember_id(&mut seen, id);
        }
        Ok(true)
    }

    fn is_sender_allowed(&self, user_id: &str) -> bool {
        self.config.allow_all_users
            || self
                .config
                .allowed_users
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(user_id))
    }

    fn remember_id(seen: &mut VecDeque<String>, id: String) {
        if seen.len() >= MAX_DEDUP_IDS {
            seen.pop_front();
        }
        seen.push_back(id);
    }
}

#[async_trait]
impl PlatformAdapter for GoogleChatAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        info!("Google Chat adapter starting (base: {})", self.api_base);
        self.base.mark_running();
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        info!("Google Chat adapter stopping");
        *self.inbound_tx.write().await = None;
        self.base.mark_stopped();
        Ok(())
    }

    async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        self.send_message_threaded(chat_id, text, parse_mode, None)
            .await
    }

    async fn send_message_threaded(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
        thread_id: Option<&str>,
    ) -> Result<(), GatewayError> {
        let target = if chat_id.is_empty() {
            self.config.home_space.as_deref().unwrap_or_default()
        } else {
            chat_id
        };
        // A thread's full name also names its space, so it works as a destination by itself.
        let (target, thread_id) = match target.split_once("/threads/") {
            Some((space, _)) => (space, thread_id.or(Some(target))),
            None => (target, thread_id),
        };
        let space = validate_space_name(target)?;
        // Gateway replies and edits omit a parse mode. Render both alike.
        let chunks: Vec<String> = if matches!(parse_mode, None | Some(ParseMode::Markdown)) {
            markdown_split::split_markdown(text, MAX_GOOGLE_CHAT_CHARS)
                .into_iter()
                .map(|chunk| format_message(&chunk))
                .collect()
        } else {
            split_long_message(text, MAX_GOOGLE_CHAT_CHARS)
        };
        self.post_chunks(space, &chunks, thread_id).await
    }

    async fn send_image_url_threaded(
        &self,
        chat_id: &str,
        image_url: &str,
        caption: Option<&str>,
        thread_id: Option<&str>,
    ) -> Result<(), GatewayError> {
        let content = image_fallback_text(image_url, caption);
        self.send_message_threaded(chat_id, &content, Some(ParseMode::Plain), thread_id)
            .await
    }

    async fn edit_message(
        &self,
        chat_id: &str,
        message_id: &str,
        text: &str,
    ) -> Result<(), GatewayError> {
        let msg_name = resolve_message_name(chat_id, message_id)?;
        let url = format!("{}/{msg_name}?updateMask=text", self.api_base);
        let rendered = format_message(text);
        // Count bytes, as the splitting of long messages does.
        if rendered.len() > MAX_GOOGLE_CHAT_CHARS {
            return Err(GatewayError::Platform(
                "Google Chat edit is too long".into(),
            ));
        }
        let body = text_body(&rendered);
        let label = "Google Chat edit";
        self.send_authed_request(chat_id, Method::PATCH, &url, Some(&body), label)
            .await?;
        Ok(())
    }

    async fn delete_message(&self, chat_id: &str, message_id: &str) -> Result<bool, GatewayError> {
        let msg_name = resolve_message_name(chat_id, message_id)?;
        let url = format!("{}/{msg_name}", self.api_base);
        self.send_authed_request(chat_id, Method::DELETE, &url, None, "Google Chat delete")
            .await?;
        Ok(true)
    }

    async fn send_file(
        &self,
        _chat_id: &str,
        _file_path: &str,
        _caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        Err(GatewayError::Platform(
            "Google Chat local file uploads are unavailable".into(),
        ))
    }

    fn splits_long_messages(&self) -> bool {
        true
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    fn platform_name(&self) -> &str {
        "google_chat"
    }
}

#[cfg(test)]
#[path = "google_chat/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "google_chat/conformance_tests.rs"]
mod conformance_tests;
