//! Feishu (Lark) Bot API adapter.
//!
//! Supports:
//! - Tenant access token with automatic expiry-based refresh
//! - Text, rich text (post), image, audio, and file messages
//! - Message editing
//! - Event subscription verification

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, RwLock};
use tracing::{debug, info, warn};

use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};

use crate::adapter::{AdapterProxyConfig, BasePlatformAdapter};
use crate::platforms::helpers::{download_media_url, image_fallback_text, remote_image_file_name};

const FEISHU_API_BASE: &str = "https://open.feishu.cn/open-apis";

/// Feishu tokens expire in 2 hours; refresh 5 minutes early.
const TOKEN_EXPIRY_SECS: u64 = 2 * 60 * 60;
const TOKEN_REFRESH_MARGIN_SECS: u64 = 5 * 60;

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuConfig {
    pub app_id: String,
    pub app_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypt_key: Option<String>,
    #[serde(default)]
    pub proxy: AdapterProxyConfig,
}

// ---------------------------------------------------------------------------
// Event subscription types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuEvent {
    pub schema: Option<String>,
    pub header: Option<FeishuEventHeader>,
    pub event: Option<serde_json::Value>,
    /// Present in URL verification callbacks.
    pub challenge: Option<String>,
    /// Some older event formats include a top-level token.
    pub token: Option<String>,
    #[serde(rename = "type")]
    pub event_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuEventHeader {
    pub event_id: String,
    pub event_type: String,
    #[serde(default)]
    pub create_time: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub tenant_key: Option<String>,
}

// ---------------------------------------------------------------------------
// Rich text (post) types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "tag")]
pub enum PostElement {
    #[serde(rename = "text")]
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        un_escape: Option<bool>,
    },
    #[serde(rename = "a")]
    Link { text: String, href: String },
    #[serde(rename = "at")]
    At {
        user_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_name: Option<String>,
    },
    #[serde(rename = "img")]
    Image {
        image_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
    },
}

// ---------------------------------------------------------------------------
// Token cache with expiry tracking
// ---------------------------------------------------------------------------

struct CachedToken {
    value: String,
    obtained_at: Instant,
}

impl CachedToken {
    fn is_expired(&self) -> bool {
        self.obtained_at.elapsed()
            > Duration::from_secs(TOKEN_EXPIRY_SECS - TOKEN_REFRESH_MARGIN_SECS)
    }
}

// ---------------------------------------------------------------------------
// Helper: build Authorization header value
// ---------------------------------------------------------------------------

fn bearer(token: &str) -> String {
    format!("Bearer {}", token)
}

// ---------------------------------------------------------------------------
// Adapter
// ---------------------------------------------------------------------------

pub struct FeishuAdapter {
    base: BasePlatformAdapter,
    config: FeishuConfig,
    client: Client,
    api_base: String,
    tenant_token: RwLock<Option<CachedToken>>,
    stop_signal: Arc<Notify>,
    closing: AtomicBool,
}

impl FeishuAdapter {
    pub fn new(config: FeishuConfig) -> Result<Self, GatewayError> {
        let base = BasePlatformAdapter::new(&config.app_id).with_proxy(config.proxy.clone());
        base.validate_token()?;
        let client = base.build_client()?;
        Ok(Self {
            base,
            config,
            client,
            api_base: FEISHU_API_BASE.to_string(),
            tenant_token: RwLock::new(None),
            stop_signal: Arc::new(Notify::new()),
            closing: AtomicBool::new(false),
        })
    }

    pub fn config(&self) -> &FeishuConfig {
        &self.config
    }

    fn rearm_runtime(&self) {
        self.closing.store(false, Ordering::SeqCst);
    }

    fn begin_shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst);
    }

    fn ensure_runtime_available(&self, operation: &str) -> Result<(), GatewayError> {
        if self.closing.load(Ordering::SeqCst) {
            return Err(GatewayError::Platform(format!(
                "Feishu adapter is shutting down; {operation} unavailable"
            )));
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Token management (with expiry tracking)
    // -----------------------------------------------------------------------

    /// Get a valid tenant access token, refreshing automatically when expired.
    pub async fn get_tenant_token(&self) -> Result<String, GatewayError> {
        self.ensure_runtime_available("tenant token refresh")?;
        {
            let guard = self.tenant_token.read().await;
            if let Some(ref cached) = *guard {
                if !cached.is_expired() {
                    return Ok(cached.value.clone());
                }
                debug!("Feishu tenant token expired, refreshing");
            }
        }

        let url = format!("{}/auth/v3/tenant_access_token/internal", self.api_base);
        let body = serde_json::json!({
            "app_id": self.config.app_id,
            "app_secret": self.config.app_secret
        });

        let resp = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| GatewayError::Auth(format!("Feishu auth failed: {e}")))?;

        let result: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| GatewayError::Auth(format!("Feishu auth parse failed: {e}")))?;

        let code = result.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
        if code != 0 {
            let msg = result
                .get("msg")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error");
            return Err(GatewayError::Auth(format!(
                "Feishu token request failed (code={code}): {msg}"
            )));
        }

        let token = result
            .get("tenant_access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| GatewayError::Auth("No tenant_access_token in response".into()))?
            .to_string();

        info!("Feishu tenant token refreshed successfully");
        *self.tenant_token.write().await = Some(CachedToken {
            value: token.clone(),
            obtained_at: Instant::now(),
        });
        Ok(token)
    }

    // -----------------------------------------------------------------------
    // Event verification
    // -----------------------------------------------------------------------

    /// Verify an incoming event's token matches the configured verification token.
    ///
    /// For v2 schema events the token lives in `header.token`; for v1 / URL
    /// verification callbacks it may be a top-level `token` field.
    pub fn verify_event(event: &FeishuEvent, verification_token: &str) -> bool {
        let token_from_header = event.header.as_ref().and_then(|h| h.token.as_deref());
        let token_from_top = event.token.as_deref();

        let actual = token_from_header.or(token_from_top);
        match actual {
            Some(t) => t == verification_token,
            None => false,
        }
    }

    // -----------------------------------------------------------------------
    // Send text
    // -----------------------------------------------------------------------

    /// Send a text message via Feishu Bot API.
    pub async fn send_text(&self, chat_id: &str, text: &str) -> Result<String, GatewayError> {
        let token = self.get_tenant_token().await?;
        let url = format!("{}/im/v1/messages?receive_id_type=chat_id", self.api_base);
        let text = format_message(text);

        let body = serde_json::json!({
            "receive_id": chat_id,
            "msg_type": "text",
            "content": serde_json::json!({ "text": text }).to_string()
        });

        let resp = self
            .client
            .post(&url)
            .header("Authorization", bearer(&token))
            .json(&body)
            .send()
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Feishu send failed: {e}")))?;

        Self::check_api_response("send_text", resp).await
    }

    // -----------------------------------------------------------------------
    // Edit text
    // -----------------------------------------------------------------------

    /// Edit a message via Feishu Bot API.
    pub async fn edit_text(&self, message_id: &str, text: &str) -> Result<(), GatewayError> {
        let token = self.get_tenant_token().await?;
        let url = format!("{}/im/v1/messages/{}", self.api_base, message_id);
        let text = format_message(text);

        let body = serde_json::json!({
            "msg_type": "text",
            "content": serde_json::json!({ "text": text }).to_string()
        });

        let resp = self
            .client
            .patch(&url)
            .header("Authorization", bearer(&token))
            .json(&body)
            .send()
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Feishu edit failed: {e}")))?;

        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(GatewayError::SendFailed(format!(
                "Feishu edit error: {text}"
            )));
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Rich text (post) message
    // -----------------------------------------------------------------------

    /// Send a rich text (post) message with a title and structured content blocks.
    ///
    /// Each inner `Vec<PostElement>` represents one line/paragraph.
    pub async fn send_post(
        &self,
        chat_id: &str,
        title: &str,
        content: Vec<Vec<PostElement>>,
    ) -> Result<String, GatewayError> {
        let token = self.get_tenant_token().await?;
        let url = format!("{}/im/v1/messages?receive_id_type=chat_id", self.api_base);

        let content_json = serde_json::json!({
            "zh_cn": {
                "title": title,
                "content": content
            }
        });

        let body = serde_json::json!({
            "receive_id": chat_id,
            "msg_type": "post",
            "content": content_json.to_string()
        });

        let resp = self
            .client
            .post(&url)
            .header("Authorization", bearer(&token))
            .json(&body)
            .send()
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Feishu send_post failed: {e}")))?;

        Self::check_api_response("send_post", resp).await
    }

    // -----------------------------------------------------------------------
    // Image upload (separate from file upload)
    // -----------------------------------------------------------------------

    /// Upload an image to Feishu and return the `image_key`.
    ///
    /// Uses the `/im/v1/images` endpoint (distinct from file upload).
    pub async fn upload_image(
        &self,
        image_bytes: Vec<u8>,
        file_name: &str,
    ) -> Result<String, GatewayError> {
        let token = self.get_tenant_token().await?;
        let url = format!("{}/im/v1/images", self.api_base);

        let ext = std::path::Path::new(file_name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png");
        let mime = crate::platforms::helpers::mime_from_extension(ext);

        let part = reqwest::multipart::Part::bytes(image_bytes)
            .file_name(file_name.to_string())
            .mime_str(mime)
            .expect("static MIME type");

        let form = reqwest::multipart::Form::new()
            .text("image_type", "message")
            .part("image", part);

        let resp = self
            .client
            .post(&url)
            .header("Authorization", bearer(&token))
            .multipart(form)
            .send()
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Feishu image upload failed: {e}")))?;

        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(GatewayError::SendFailed(format!(
                "Feishu image upload error: {text}"
            )));
        }

        let result: serde_json::Value = resp.json().await.map_err(|e| {
            GatewayError::SendFailed(format!("Feishu image upload parse failed: {e}"))
        })?;

        result
            .pointer("/data/image_key")
            .and_then(|v| v.as_str())
            .map(String::from)
            .ok_or_else(|| GatewayError::SendFailed("No image_key in upload response".into()))
    }

    /// Upload an image from a file path and send it in a chat.
    pub async fn send_image(
        &self,
        chat_id: &str,
        image_path: &str,
    ) -> Result<String, GatewayError> {
        let file_name = std::path::Path::new(image_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("image.png");

        let image_bytes = tokio::fs::read(image_path)
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Failed to read image: {e}")))?;

        let image_key = self.upload_image(image_bytes, file_name).await?;
        self.send_image_by_key(chat_id, &image_key).await
    }

    /// Send an already-uploaded image by its `image_key`.
    pub async fn send_image_by_key(
        &self,
        chat_id: &str,
        image_key: &str,
    ) -> Result<String, GatewayError> {
        let token = self.get_tenant_token().await?;
        let url = format!("{}/im/v1/messages?receive_id_type=chat_id", self.api_base);

        let body = serde_json::json!({
            "receive_id": chat_id,
            "msg_type": "image",
            "content": serde_json::json!({ "image_key": image_key }).to_string()
        });

        let resp = self
            .client
            .post(&url)
            .header("Authorization", bearer(&token))
            .json(&body)
            .send()
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Feishu send_image failed: {e}")))?;

        Self::check_api_response("send_image", resp).await
    }

    // -----------------------------------------------------------------------
    // Audio message
    // -----------------------------------------------------------------------

    /// Upload audio and send it as an audio message.
    ///
    /// Feishu requires opus-encoded audio for the `audio` message type. The file
    /// is uploaded via `/im/v1/files` with `file_type=opus` then sent as `msg_type=audio`.
    pub async fn send_audio(
        &self,
        chat_id: &str,
        audio_path: &str,
        duration_ms: Option<u32>,
    ) -> Result<String, GatewayError> {
        let token = self.get_tenant_token().await?;

        let file_name = std::path::Path::new(audio_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("audio.opus");

        let audio_bytes = tokio::fs::read(audio_path)
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Failed to read audio file: {e}")))?;

        let upload_url = format!("{}/im/v1/files", self.api_base);
        let part = reqwest::multipart::Part::bytes(audio_bytes)
            .file_name(file_name.to_string())
            .mime_str("audio/ogg")
            .expect("static MIME type");

        let mut form = reqwest::multipart::Form::new()
            .text("file_type", "opus")
            .text("file_name", file_name.to_string())
            .part("file", part);

        if let Some(dur) = duration_ms {
            form = form.text("duration", dur.to_string());
        }

        let resp = self
            .client
            .post(&upload_url)
            .header("Authorization", bearer(&token))
            .multipart(form)
            .send()
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Feishu audio upload failed: {e}")))?;

        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(GatewayError::SendFailed(format!(
                "Feishu audio upload error: {text}"
            )));
        }

        let result: serde_json::Value = resp.json().await.map_err(|e| {
            GatewayError::SendFailed(format!("Feishu audio upload parse failed: {e}"))
        })?;

        let file_key = result
            .pointer("/data/file_key")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                GatewayError::SendFailed("No file_key in audio upload response".into())
            })?;

        let msg_url = format!("{}/im/v1/messages?receive_id_type=chat_id", self.api_base);
        let body = serde_json::json!({
            "receive_id": chat_id,
            "msg_type": "audio",
            "content": serde_json::json!({ "file_key": file_key }).to_string()
        });

        let resp = self
            .client
            .post(&msg_url)
            .header("Authorization", bearer(&token))
            .json(&body)
            .send()
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Feishu send_audio failed: {e}")))?;

        Self::check_api_response("send_audio", resp).await
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    /// Validate an API response and extract the `message_id` from `/data/message_id`.
    async fn check_api_response(
        method: &str,
        resp: reqwest::Response,
    ) -> Result<String, GatewayError> {
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(GatewayError::SendFailed(format!(
                "Feishu {method} API error: {text}"
            )));
        }

        let result: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Feishu {method} parse failed: {e}")))?;

        let code = result.get("code").and_then(|v| v.as_i64()).unwrap_or(0);
        if code != 0 {
            let msg = result
                .get("msg")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            return Err(GatewayError::SendFailed(format!(
                "Feishu {method} error (code={code}): {msg}"
            )));
        }

        Ok(result
            .pointer("/data/message_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string())
    }
}

// ---------------------------------------------------------------------------
// Post element builder helpers
// ---------------------------------------------------------------------------

impl PostElement {
    pub fn text(s: &str) -> Self {
        PostElement::Text {
            text: s.to_string(),
            un_escape: None,
        }
    }

    pub fn link(text: &str, href: &str) -> Self {
        PostElement::Link {
            text: text.to_string(),
            href: href.to_string(),
        }
    }

    pub fn at(user_id: &str) -> Self {
        PostElement::At {
            user_id: user_id.to_string(),
            user_name: None,
        }
    }

    pub fn image(image_key: &str) -> Self {
        PostElement::Image {
            image_key: image_key.to_string(),
            width: None,
            height: None,
        }
    }
}

fn format_message(content: &str) -> String {
    content.trim().to_string()
}

// ---------------------------------------------------------------------------
// PlatformAdapter trait implementation
// ---------------------------------------------------------------------------

#[async_trait]
impl PlatformAdapter for FeishuAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        info!("Feishu adapter starting (app_id: {})", self.config.app_id);
        self.rearm_runtime();
        self.get_tenant_token().await?;
        self.base.mark_running();
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        info!("Feishu adapter stopping");
        self.begin_shutdown();
        self.base.mark_stopped();
        self.stop_signal.notify_one();
        Ok(())
    }

    async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        _parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        self.send_text(chat_id, text).await?;
        Ok(())
    }

    async fn edit_message(
        &self,
        _chat_id: &str,
        message_id: &str,
        text: &str,
    ) -> Result<(), GatewayError> {
        self.edit_text(message_id, text).await
    }

    async fn send_file(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        self.ensure_runtime_available("file send")?;
        use crate::platforms::helpers::{media_category, mime_from_extension};

        let path = std::path::Path::new(file_path);
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let mime = mime_from_extension(ext);
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
        let file_bytes = tokio::fs::read(file_path)
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Failed to read file: {e}")))?;

        let token = self.get_tenant_token().await?;
        let category = media_category(ext);

        match category {
            "image" => {
                let image_key = self.upload_image(file_bytes, file_name).await?;
                self.send_image_by_key(chat_id, &image_key).await?;
            }
            "audio" => {
                self.send_audio(chat_id, file_path, None).await?;
            }
            _ => {
                let file_type = "stream";
                let upload_url = format!("{}/im/v1/files", self.api_base);
                let part = reqwest::multipart::Part::bytes(file_bytes)
                    .file_name(file_name.to_string())
                    .mime_str(mime)
                    .expect("static MIME type");
                let form = reqwest::multipart::Form::new()
                    .text("file_type", file_type.to_string())
                    .text("file_name", file_name.to_string())
                    .part("file", part);

                let resp = self
                    .client
                    .post(&upload_url)
                    .header("Authorization", bearer(&token))
                    .multipart(form)
                    .send()
                    .await
                    .map_err(|e| {
                        GatewayError::SendFailed(format!("Feishu file upload failed: {e}"))
                    })?;

                if !resp.status().is_success() {
                    let text = resp.text().await.unwrap_or_default();
                    return Err(GatewayError::SendFailed(format!(
                        "Feishu upload error: {text}"
                    )));
                }

                let result: serde_json::Value = resp.json().await.map_err(|e| {
                    GatewayError::SendFailed(format!("Feishu upload parse failed: {e}"))
                })?;
                let file_key = result
                    .pointer("/data/file_key")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                let msg_url = format!("{}/im/v1/messages?receive_id_type=chat_id", self.api_base);
                let body = serde_json::json!({
                    "receive_id": chat_id,
                    "msg_type": "file",
                    "content": serde_json::json!({ "file_key": file_key }).to_string()
                });

                let resp = self
                    .client
                    .post(&msg_url)
                    .header("Authorization", bearer(&token))
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| {
                        GatewayError::SendFailed(format!("Feishu file send failed: {e}"))
                    })?;

                if !resp.status().is_success() {
                    let text = resp.text().await.unwrap_or_default();
                    return Err(GatewayError::SendFailed(format!(
                        "Feishu file send error: {text}"
                    )));
                }
            }
        }

        if let Some(cap) = caption {
            let _ = self.send_text(chat_id, cap).await;
        }

        Ok(())
    }

    async fn send_image_url(
        &self,
        chat_id: &str,
        image_url: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        self.ensure_runtime_available("image-url send")?;
        let downloaded = download_media_url(&self.base, image_url).await;

        let (image_bytes, content_type) = match downloaded {
            Ok(result) => result,
            Err(err) => {
                warn!(
                    image_url = %image_url,
                    error = %err,
                    "Feishu image-url download failed; falling back to text"
                );
                let fallback = image_fallback_text(image_url, caption);
                return self
                    .send_message(chat_id, &fallback, Some(ParseMode::Plain))
                    .await;
            }
        };

        let file_name = remote_image_file_name(image_url, content_type.as_deref());
        let image_key = self.upload_image(image_bytes, &file_name).await?;

        if let Some(cap) = caption.map(str::trim).filter(|s| !s.is_empty()) {
            self.send_post(
                chat_id,
                "Image",
                vec![
                    vec![PostElement::image(&image_key)],
                    vec![PostElement::text(cap)],
                ],
            )
            .await?;
        } else {
            self.send_image_by_key(chat_id, &image_key).await?;
        }

        Ok(())
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    fn platform_name(&self) -> &str {
        "feishu"
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

include!("feishu/tests.rs");

#[cfg(test)]
#[path = "feishu_coverage_gen.rs"]
mod coverage_gen_platforms_feishu;

#[cfg(test)]
#[path = "feishu/rest_contract.rs"]
mod rest_contract;
