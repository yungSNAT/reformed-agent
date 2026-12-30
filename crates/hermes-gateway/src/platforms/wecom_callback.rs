// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! WeCom callback-mode adapter.
//! Inbound: signature verify + AES-CBC decrypt callback XML.
//! Outbound: proactive `message/send`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, KeyInit};
use aes::Aes256;
use async_trait::async_trait;
use base64::Engine;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use tokio::sync::{mpsc, Notify, RwLock};
use tracing::{debug, error, info, warn};

use hermes_core::errors::GatewayError;
use hermes_core::traits::{image_fallback_text, ParseMode, PlatformAdapter};

use crate::adapter::{AdapterProxyConfig, BasePlatformAdapter};
use crate::gateway::IncomingMessage;
use crate::platforms::helpers::download_media_url;
use crate::platforms::remote_image::*;
use crate::platforms::unconfirmed::{describe_lost_reply, may_have_arrived};

const WECOM_API_BASE: &str = "https://qyapi.weixin.qq.com/cgi-bin";
const WECOM_CALLBACK_MAX_TIMESTAMP_SKEW_SECS: i64 = 300;
/// A callback stays fresh for up to twice the skew, so it is remembered for longer than that.
const DEDUP_TTL_SECS: u64 = 660;
const WECOM_CALLBACK_MAX_SEEN_ENTRIES: usize = 200_000;
const WECOM_CALLBACK_READ_TIMEOUT: Duration = Duration::from_secs(5);
const WECOM_CALLBACK_MAX_BODY_BYTES: usize = 64 * 1024;
const WECOM_CALLBACK_HEADER_BUDGET_BYTES: usize = 8 * 1024;
const WECOM_CALLBACK_READ_BUFFER_BYTES: usize =
    WECOM_CALLBACK_MAX_BODY_BYTES + WECOM_CALLBACK_HEADER_BUDGET_BYTES;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeComCallbackApp {
    pub name: String,
    pub corp_id: String,
    pub corp_secret: String,
    pub agent_id: String,
    pub token: String,
    pub encoding_aes_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeComCallbackConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_path")]
    pub path: String,
    #[serde(default)]
    pub apps: Vec<WeComCallbackApp>,
    #[serde(default)]
    pub proxy: AdapterProxyConfig,
}

fn default_host() -> String {
    "0.0.0.0".to_string()
}
fn default_port() -> u16 {
    8645
}
fn default_path() -> String {
    "/wecom/callback".to_string()
}

fn strip_group_mention_prefix(text: &str) -> String {
    let trimmed_start = text.trim_start();
    if !trimmed_start.starts_with('@') {
        return text.to_string();
    }
    let rest = trimmed_start
        .char_indices()
        .skip(1)
        .find_map(|(idx, ch)| ch.is_whitespace().then_some(&trimmed_start[idx..]))
        .unwrap_or("");
    rest.trim().to_string()
}

fn http_content_length(header_text: &str) -> Option<usize> {
    header_text.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if !name.trim().eq_ignore_ascii_case("content-length") {
            return None;
        }
        value.trim().parse::<usize>().ok()
    })
}

/// Byte offset of the body in a raw HTTP request, or `req.len()` when the
/// headers have not ended.
fn http_body_start(req: &[u8]) -> usize {
    req.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map_or(req.len(), |i| i + 4)
}

fn wecom_callback_body_exceeds_limit(req: &[u8], body_start: usize) -> bool {
    let headers = String::from_utf8_lossy(&req[..body_start.saturating_sub(4)]);
    if http_content_length(&headers)
        .map(|len| len > WECOM_CALLBACK_MAX_BODY_BYTES)
        .unwrap_or(false)
    {
        return true;
    }
    req.len().saturating_sub(body_start) > WECOM_CALLBACK_MAX_BODY_BYTES
}

fn http_body_is_chunked(header_text: &str) -> bool {
    header_text
        .lines()
        .filter_map(|line| line.split_once(':'))
        .any(|(name, value)| {
            name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.trim().eq_ignore_ascii_case("chunked")
        })
}

pub struct WeComCallbackAdapter {
    base: BasePlatformAdapter,
    config: WeComCallbackConfig,
    client: Client,
    api_base: String,
    stop_signal: Arc<Notify>,
    shutdown_tx: RwLock<Option<tokio::sync::oneshot::Sender<()>>>,
    access_tokens: RwLock<HashMap<String, (String, Instant)>>,
    seen: Arc<RwLock<HashMap<String, Instant>>>,
    inbound_tx: Arc<RwLock<Option<mpsc::Sender<IncomingMessage>>>>,
}

impl WeComCallbackAdapter {
    pub fn new(config: WeComCallbackConfig) -> Result<Self, GatewayError> {
        if config.apps.is_empty() {
            return Err(GatewayError::Platform(
                "WeCom callback requires at least one app".into(),
            ));
        }
        for app in &config.apps {
            if app.corp_id.trim().is_empty()
                || app.corp_secret.trim().is_empty()
                || app.agent_id.trim().is_empty()
                || app.token.trim().is_empty()
                || app.encoding_aes_key.trim().len() != 43
            {
                return Err(GatewayError::Platform(
                    "invalid wecom_callback app config".into(),
                ));
            }
        }
        let base =
            BasePlatformAdapter::new(&config.apps[0].corp_id).with_proxy(config.proxy.clone());
        base.validate_token()?;
        let client = base.build_client()?;
        Ok(Self {
            base,
            config,
            client,
            api_base: WECOM_API_BASE.into(),
            stop_signal: Arc::new(Notify::new()),
            shutdown_tx: RwLock::new(None),
            access_tokens: RwLock::new(HashMap::new()),
            seen: Arc::new(RwLock::new(HashMap::new())),
            inbound_tx: Arc::new(RwLock::new(None)),
        })
    }

    pub async fn set_inbound_sender(&self, tx: mpsc::Sender<IncomingMessage>) {
        *self.inbound_tx.write().await = Some(tx);
    }

    const CDATA_OPEN: &str = "<![CDATA[";
    const CDATA_CLOSE: &str = "]]>";

    /// Text of the first `<tag>` in `xml`, without the CDATA section WeCom puts
    /// around most values.
    fn xml_tag(xml: &str, tag: &str) -> Option<String> {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        let mut rest = xml;
        loop {
            rest = &rest[rest.find('<')?..];
            if let Some(section) = rest.strip_prefix(Self::CDATA_OPEN) {
                // A sender's own text is in here, and it may look like a tag.
                rest = section.split_once(Self::CDATA_CLOSE)?.1;
            } else if let Some(value) = rest.strip_prefix(&open) {
                return Self::read_xml_tag_body(value, &close);
            } else {
                rest = &rest[1..];
            }
        }
    }

    fn read_xml_tag_body(mut rest: &str, close: &str) -> Option<String> {
        let mut out = String::new();
        let mut saw_cdata = false;
        let mut saw_non_ws_text = false;
        loop {
            let lt = rest.find('<')?;
            let plain = &rest[..lt];
            let plain_is_ws = plain.trim().is_empty();
            if !plain_is_ws {
                out.push_str(plain);
                saw_non_ws_text = true;
            }
            rest = &rest[lt..];
            if let Some(section) = rest.strip_prefix(Self::CDATA_OPEN) {
                let (inner, after) = section.split_once(Self::CDATA_CLOSE)?;
                if plain_is_ws && (saw_non_ws_text || saw_cdata) {
                    out.push_str(plain);
                }
                out.push_str(inner);
                saw_cdata = true;
                rest = after;
            } else if rest.starts_with(close) {
                if plain_is_ws && (!saw_cdata || saw_non_ws_text) {
                    out.push_str(plain);
                }
                return Some(out);
            } else {
                if plain_is_ws {
                    out.push_str(plain);
                }
                out.push('<');
                saw_non_ws_text = true;
                rest = &rest[1..];
            }
        }
    }

    fn sha1_signature(token: &str, timestamp: &str, nonce: &str, encrypt: &str) -> String {
        let mut parts = [
            token.to_string(),
            timestamp.to_string(),
            nonce.to_string(),
            encrypt.to_string(),
        ];
        parts.sort();
        // WeCom's callback protocol defines msg_signature as SHA-1 over these sorted parts:
        // https://developer.work.weixin.qq.com/document/path/90968
        let mut hasher = Sha1::new(); // NOSONAR: protocol-mandated hash, not a choice
        hasher.update(parts.join("").as_bytes());
        format!("{:x}", hasher.finalize())
    }

    fn pkcs7_unpad(data: &[u8]) -> Result<Vec<u8>, GatewayError> {
        let Some(last) = data.last() else {
            return Err(GatewayError::Platform("empty decrypted payload".into()));
        };
        let pad = *last as usize;
        if pad == 0 || pad > 32 || pad > data.len() {
            return Err(GatewayError::Platform("invalid pkcs7 padding".into()));
        }
        if !data[data.len() - pad..].iter().all(|b| *b as usize == pad) {
            return Err(GatewayError::Platform("malformed pkcs7 padding".into()));
        }
        Ok(data[..data.len() - pad].to_vec())
    }

    fn decrypt_xml(
        app: &WeComCallbackApp,
        msg_signature: &str,
        timestamp: &str,
        nonce: &str,
        encrypt_b64: &str,
    ) -> Result<String, GatewayError> {
        let expected = Self::sha1_signature(&app.token, timestamp, nonce, encrypt_b64);
        if !super::helpers::constant_time_eq(expected.as_bytes(), msg_signature.as_bytes()) {
            return Err(GatewayError::Platform("wecom signature mismatch".into()));
        }
        let key = base64::engine::general_purpose::STANDARD
            .decode(format!("{}=", app.encoding_aes_key))
            .map_err(|e| GatewayError::Platform(format!("invalid aes key: {e}")))?;
        if key.len() != 32 {
            return Err(GatewayError::Platform("invalid aes key length".into()));
        }
        let iv = &key[..16];
        let cipher_bytes = base64::engine::general_purpose::STANDARD
            .decode(encrypt_b64)
            .map_err(|e| GatewayError::Platform(format!("invalid encrypted payload: {e}")))?;
        if cipher_bytes.is_empty() || cipher_bytes.len() % 16 != 0 {
            return Err(GatewayError::Platform(
                "invalid encrypted block size".into(),
            ));
        }
        let aes = Aes256::new(GenericArray::from_slice(&key));
        let mut prev = iv.to_vec();
        let mut plain = Vec::with_capacity(cipher_bytes.len());
        for block in cipher_bytes.chunks(16) {
            let mut b = GenericArray::clone_from_slice(block);
            aes.decrypt_block(&mut b);
            for i in 0..16 {
                b[i] ^= prev[i];
            }
            prev.copy_from_slice(block);
            plain.extend_from_slice(&b);
        }
        let plain = Self::pkcs7_unpad(&plain)?;
        if plain.len() < 20 {
            return Err(GatewayError::Platform("decrypted payload too short".into()));
        }
        let content = &plain[16..];
        let xml_len = u32::from_be_bytes([content[0], content[1], content[2], content[3]]) as usize;
        if content.len() < 4 + xml_len {
            return Err(GatewayError::Platform(
                "invalid xml length in payload".into(),
            ));
        }
        let xml = String::from_utf8(content[4..4 + xml_len].to_vec())
            .map_err(|e| GatewayError::Platform(format!("xml utf8 decode failed: {e}")))?;
        let receive_id = String::from_utf8(content[4 + xml_len..].to_vec())
            .map_err(|e| GatewayError::Platform(format!("receive_id decode failed: {e}")))?;
        if !super::helpers::constant_time_eq(receive_id.as_bytes(), app.corp_id.as_bytes()) {
            return Err(GatewayError::Platform("wecom receive_id mismatch".into()));
        }
        Ok(xml)
    }

    fn resolve_app_for_chat<'a>(&'a self, chat_id: &str) -> &'a WeComCallbackApp {
        self.config
            .apps
            .iter()
            .find(|a| chat_id.starts_with(&format!("{}:", a.corp_id)))
            .unwrap_or(&self.config.apps[0])
    }

    async fn get_access_token_for_app(
        &self,
        app: &WeComCallbackApp,
    ) -> Result<String, GatewayError> {
        if let Some((token, exp)) = self.access_tokens.read().await.get(&app.name).cloned() {
            if Instant::now() < exp {
                return Ok(token);
            }
        }
        let v = super::helpers::wecom_access_token_reply(
            &self.client,
            &self.api_base,
            &app.corp_id,
            &app.corp_secret,
        )
        .await
        .map_err(|e| GatewayError::Auth(format!("WeCom callback gettoken failed: {e}")))?;
        let token = v
            .get("access_token")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if token.trim().is_empty() {
            return Err(GatewayError::Auth("WeCom callback token missing".into()));
        }
        let ttl = v.get("expires_in").and_then(|x| x.as_u64()).unwrap_or(7200);
        self.access_tokens.write().await.insert(
            app.name.clone(),
            (
                token.clone(),
                Instant::now() + Duration::from_secs(ttl.saturating_sub(60)),
            ),
        );
        Ok(token)
    }
}

impl WeComCallbackAdapter {
    async fn spawn_listener(
        &self,
        bind: impl std::future::Future<Output = std::io::Result<tokio::net::TcpListener>>
            + Send
            + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let apps = self.config.apps.clone();
        let path = self.config.path.clone();
        let inbound_tx = self.inbound_tx.clone();
        let seen = self.seen.clone();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        *self.shutdown_tx.write().await = Some(shutdown_tx);

        let task = tokio::spawn(async move {
            let listener = match bind.await {
                Ok(l) => l,
                Err(e) => {
                    error!("WeCom callback bind failed: {e}");
                    return;
                }
            };
            super::listener::serve_connections(
                shutdown_rx,
                || listener.accept(),
                |stream, peer| {
                    let apps = apps.clone();
                    let path = path.clone();
                    let inbound_tx = inbound_tx.clone();
                    let seen = seen.clone();
                    tokio::spawn(async move {
                        let res =
                            handle_callback_request(stream, peer, &apps, &path, inbound_tx, seen)
                                .await;
                        log_callback_connection_result(peer, res);
                    });
                },
                log_callback_accept_error,
            )
            .await;
        });

        self.base.mark_running();
        task
    }
}

#[async_trait]
impl PlatformAdapter for WeComCallbackAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        info!(
            "WeCom callback adapter starting ({} app(s), endpoint {}:{}{})",
            self.config.apps.len(),
            self.config.host,
            self.config.port,
            self.config.path
        );
        let addr: SocketAddr = format!("{}:{}", self.config.host, self.config.port)
            .parse()
            .map_err(|e| GatewayError::ConnectionFailed(format!("invalid address: {e}")))?;
        drop(
            self.spawn_listener(tokio::net::TcpListener::bind(addr))
                .await,
        );
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        info!("WeCom callback adapter stopping");
        if let Some(tx) = self.shutdown_tx.write().await.take() {
            let _ = tx.send(());
        }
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
        let app = self.resolve_app_for_chat(chat_id);
        let token = self.get_access_token_for_app(app).await?;
        let touser = chat_id.split_once(':').map(|(_, u)| u).unwrap_or(chat_id);
        let url = format!("{}/message/send?access_token={token}", self.api_base);
        let body = serde_json::json!({
            "touser": touser,
            "msgtype": "text",
            "agentid": app.agent_id.parse::<i64>().unwrap_or(0),
            "text": { "content": text },
            "safe": 0
        });
        let resp = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                GatewayError::SendFailed(format!("WeCom callback send failed: {}", e.without_url()))
            })?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(GatewayError::SendFailed(format!(
                "WeCom callback send non-success: {text}"
            )));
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

    async fn send_file(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        use crate::platforms::helpers::{media_category, mime_from_extension};

        let app = self.resolve_app_for_chat(chat_id);
        let token = self.get_access_token_for_app(app).await?;
        let touser = chat_id.split_once(':').map(|(_, u)| u).unwrap_or(chat_id);

        let path = std::path::Path::new(file_path);
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let mime = mime_from_extension(ext);
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
        let file_bytes = tokio::fs::read(file_path)
            .await
            .map_err(|e| GatewayError::SendFailed(format!("Failed to read file: {e}")))?;

        let media_type = match media_category(ext) {
            "image" => "image",
            "video" => "video",
            "audio" => "voice",
            _ => "file",
        };

        let upload_url = format!(
            "{}/media/upload?access_token={token}&type={media_type}",
            self.api_base
        );
        let part = reqwest::multipart::Part::bytes(file_bytes)
            .file_name(file_name.to_string())
            .mime_str(mime)
            .expect("static MIME type is valid");
        let form = reqwest::multipart::Form::new().part("media", part);
        let resp = self
            .client
            .post(&upload_url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| {
                GatewayError::SendFailed(format!(
                    "WeCom callback media upload failed: {}",
                    e.without_url()
                ))
            })?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(GatewayError::SendFailed(format!(
                "WeCom callback upload error: {text}"
            )));
        }
        let result: serde_json::Value = resp.json().await.map_err(|e| {
            GatewayError::SendFailed(format!(
                "WeCom callback upload parse failed: {}",
                e.without_url()
            ))
        })?;
        let media_id = result
            .get("media_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                GatewayError::SendFailed("No media_id in WeCom callback response".into())
            })?;

        let send_url = format!("{}/message/send?access_token={token}", self.api_base);
        let agent_id = app.agent_id.parse::<i64>().unwrap_or(0);
        let body = match media_type {
            "image" => serde_json::json!({
                "touser": touser,
                "msgtype": "image",
                "agentid": agent_id,
                "image": { "media_id": media_id }
            }),
            "voice" => serde_json::json!({
                "touser": touser,
                "msgtype": "voice",
                "agentid": agent_id,
                "voice": { "media_id": media_id }
            }),
            "video" => serde_json::json!({
                "touser": touser,
                "msgtype": "video",
                "agentid": agent_id,
                "video": { "media_id": media_id, "title": caption.unwrap_or(file_name) }
            }),
            _ => serde_json::json!({
                "touser": touser,
                "msgtype": "file",
                "agentid": agent_id,
                "file": { "media_id": media_id }
            }),
        };
        let resp = self
            .client
            .post(&send_url)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                GatewayError::SendFailed(describe_lost_reply("WeCom callback media send failed", e))
            })?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(GatewayError::SendFailed(format!(
                "WeCom callback media send error: {text}"
            )));
        }
        Ok(())
    }

    async fn send_image_url(
        &self,
        chat_id: &str,
        image_url: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        if let Some(path) = image_url.strip_prefix("file://") {
            let validated_path = super::helpers::validate_file_image_url(path)?;
            return self.send_file(chat_id, &validated_path, caption).await;
        }

        let downloaded = download_media_url(&self.base, image_url).await;

        let (bytes, content_type) = match downloaded {
            Ok(result) => result,
            Err(err) => {
                warn!(
                    image_url = %image_url,
                    error = %err,
                    "WeCom callback image-url download failed; falling back to text"
                );
                let fallback = image_fallback_text(image_url, caption);
                return self
                    .send_message(chat_id, &fallback, Some(ParseMode::Plain))
                    .await;
            }
        };

        let file_name = remote_image_file_name(image_url, content_type.as_deref());
        let temp_path =
            super::helpers::write_temp_image_file("hermes_wecom_callback_img", &file_name, &bytes)
                .await?;

        let temp_path_str = temp_path.to_string_lossy().to_string();
        let send_result = self.send_file(chat_id, &temp_path_str, caption).await;
        if let Err(err) = tokio::fs::remove_file(&temp_path).await {
            warn!(
                path = %temp_path.display(),
                error = %err,
                "Failed to remove temporary WeCom callback image file"
            );
        }

        match send_result {
            Ok(()) => Ok(()),
            Err(err) if may_have_arrived(&err) => Err(err),
            Err(err) => {
                warn!(
                    image_url = %image_url,
                    error = %err,
                    "WeCom callback image upload failed; falling back to text"
                );
                let fallback = image_fallback_text(image_url, caption);
                self.send_message(chat_id, &fallback, Some(ParseMode::Plain))
                    .await
            }
        }
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    fn platform_name(&self) -> &str {
        "wecom_callback"
    }
}

fn callback_timestamp_is_fresh(timestamp: &str, now_secs: i64) -> bool {
    let Ok(ts) = timestamp.trim().parse::<i64>() else {
        return false;
    };
    let skew_secs = now_secs.abs_diff(ts);
    if skew_secs > WECOM_CALLBACK_MAX_TIMESTAMP_SKEW_SECS as u64 {
        warn!(
            "Refusing a WeCom callback whose timestamp is {skew_secs} seconds from this host's clock, more than 5 minutes; check that the clock is right"
        );
        return false;
    }
    true
}

/// The request as far as it came: whole, or cut off when the sender stops, at the size limit or
/// when the time is up.
async fn read_callback_http_request(
    reader: impl tokio::io::AsyncRead + Unpin,
) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let read = read_request_into(reader, &mut buf);
    tokio::time::timeout(WECOM_CALLBACK_READ_TIMEOUT, read)
        .await
        .unwrap_or(Ok(()))?;
    Ok(buf)
}

async fn read_request_into(
    reader: impl tokio::io::AsyncRead + Unpin,
    buf: &mut Vec<u8>,
) -> std::io::Result<()> {
    use tokio::io::AsyncReadExt;

    let mut reader =
        tokio::io::BufReader::new(reader).take(WECOM_CALLBACK_READ_BUFFER_BYTES as u64);
    read_lines_until(&mut reader, buf, b"\r\n\r\n").await?;
    let (length, chunked) = {
        let headers = String::from_utf8_lossy(buf);
        (
            http_content_length(&headers),
            http_body_is_chunked(&headers),
        )
    };
    match length {
        Some(length) if length <= WECOM_CALLBACK_MAX_BODY_BYTES => {
            reader.take(length as u64).read_to_end(buf).await?;
        }
        // The chunk sizes stay in the body. `<Encrypt>` is found between them. Trailers may
        // follow the last size, up to a blank line.
        None if chunked => {
            read_lines_until(&mut reader, buf, b"\r\n0\r\n").await?;
            read_lines_until(&mut reader, buf, b"\r\n\r\n").await?;
        }
        _ => {}
    }
    Ok(())
}

async fn read_lines_until(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    buf: &mut Vec<u8>,
    end: &[u8],
) -> std::io::Result<()> {
    use tokio::io::AsyncBufReadExt;

    while reader.read_until(b'\n', buf).await? != 0 {
        if buf.ends_with(end) {
            break;
        }
    }
    Ok(())
}

async fn handle_callback_request(
    stream: tokio::net::TcpStream,
    _peer: SocketAddr,
    apps: &[WeComCallbackApp],
    expected_path: &str,
    inbound_tx: Arc<RwLock<Option<mpsc::Sender<IncomingMessage>>>>,
    seen: Arc<RwLock<HashMap<String, Instant>>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::AsyncWriteExt;
    let (reader, mut writer) = stream.into_split();
    let buf = read_callback_http_request(reader).await?;
    if buf.is_empty() {
        return Ok(());
    }
    let n = buf.len();
    let req = String::from_utf8_lossy(&buf[..n]);
    let line = req.lines().next().unwrap_or("");
    let parts: Vec<&str> = line.split_whitespace().collect();
    let method = parts.first().copied().unwrap_or("GET");
    let full_path = parts.get(1).copied().unwrap_or("/");
    let (path, query) = if let Some((p, q)) = full_path.split_once('?') {
        (p, q)
    } else {
        (full_path, "")
    };
    if path != expected_path {
        writer
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    }
    let params: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    let msg_signature = params.get("msg_signature").cloned().unwrap_or_default();
    let timestamp = params.get("timestamp").cloned().unwrap_or_default();
    let nonce = params.get("nonce").cloned().unwrap_or_default();
    let now_secs = jiff::Timestamp::now().as_second();

    if method == "GET" {
        if !callback_timestamp_is_fresh(&timestamp, now_secs) {
            writer
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                .await?;
            return Ok(());
        }
        let echostr = params.get("echostr").cloned().unwrap_or_default();
        for app in apps {
            if let Ok(xml) =
                WeComCallbackAdapter::decrypt_xml(app, &msg_signature, &timestamp, &nonce, &echostr)
            {
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{}",
                    xml.len(),
                    xml
                );
                writer.write_all(resp.as_bytes()).await?;
                return Ok(());
            }
        }
        writer
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    }

    if method != "POST" {
        writer
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    }

    let body_start = http_body_start(&buf[..n]);
    if wecom_callback_body_exceeds_limit(&buf[..n], body_start) {
        writer
            .write_all(b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    }
    if !callback_timestamp_is_fresh(&timestamp, now_secs) {
        writer
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    }
    let body = String::from_utf8_lossy(&buf[body_start..n]).to_string();
    let encrypt = WeComCallbackAdapter::xml_tag(&body, "Encrypt").unwrap_or_default();
    for app in apps {
        let Ok(xml) =
            WeComCallbackAdapter::decrypt_xml(app, &msg_signature, &timestamp, &nonce, &encrypt)
        else {
            continue;
        };
        let from_user = WeComCallbackAdapter::xml_tag(&xml, "FromUserName").unwrap_or_default();
        if from_user.trim().is_empty() {
            break;
        }
        let msg_id = WeComCallbackAdapter::xml_tag(&xml, "MsgId")
            .or_else(|| {
                WeComCallbackAdapter::xml_tag(&xml, "CreateTime")
                    .map(|t| format!("{from_user}:{t}"))
            })
            .unwrap_or_else(|| format!("{from_user}:0"));
        {
            let mut s = seen.write().await;
            let now = Instant::now();
            s.retain(|_, at| now.duration_since(*at) < Duration::from_secs(DEDUP_TTL_SECS));
            if s.contains_key(&msg_id) {
                writer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 7\r\n\r\nsuccess").await?;
                return Ok(());
            }
            if s.len() >= WECOM_CALLBACK_MAX_SEEN_ENTRIES {
                warn!("Refusing a WeCom callback: too many arrived in the last 11 minutes");
                writer
                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
                    .await?;
                return Ok(());
            }
            s.insert(msg_id.clone(), now);
        }
        let chat_id = WeComCallbackAdapter::xml_tag(&xml, "ChatId").unwrap_or_default();
        let is_group = !chat_id.trim().is_empty();
        let msg_type = WeComCallbackAdapter::xml_tag(&xml, "MsgType")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let event = WeComCallbackAdapter::xml_tag(&xml, "Event")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let content = WeComCallbackAdapter::xml_tag(&xml, "Content").unwrap_or_default();
        let mut text = if msg_type == "text" {
            content
        } else if msg_type == "event" && (event == "subscribe" || event == "enter_agent") {
            "/start".to_string()
        } else {
            "".to_string()
        };
        if is_group && !text.is_empty() {
            text = strip_group_mention_prefix(&text);
        }
        if !text.is_empty() {
            if let Some(tx) = inbound_tx.read().await.clone() {
                let _ = tx
                    .send(IncomingMessage {
                        platform: "wecom_callback".to_string(),
                        chat_id: format!(
                            "{}:{}",
                            app.corp_id,
                            if is_group {
                                chat_id.as_str()
                            } else {
                                from_user.as_str()
                            }
                        ),
                        user_id: from_user,
                        text,
                        message_id: Some(msg_id),
                        thread_id: None,
                        is_dm: !is_group,
                    })
                    .await;
            }
        }
        writer
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 7\r\n\r\nsuccess",
            )
            .await?;
        return Ok(());
    }

    writer
        .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
        .await?;
    Ok(())
}

fn log_callback_connection_result(
    peer: SocketAddr,
    result: Result<(), Box<dyn std::error::Error + Send + Sync>>,
) {
    if let Err(e) = result {
        debug!("WeCom callback request error from {peer}: {e}");
    }
}

fn log_callback_accept_error(e: &std::io::Error) {
    warn!("WeCom callback accept error: {e}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link_fallback_tests::check_link_fallback;
    use crate::platforms::helpers::file_image_check::check_file_images;
    use std::path::Path;

    fn app() -> WeComCallbackApp {
        WeComCallbackApp {
            name: "default".to_string(),
            corp_id: "ww_test".to_string(),
            corp_secret: "secret".to_string(),
            agent_id: "100001".to_string(),
            token: "token-abc".to_string(),
            encoding_aes_key: "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG".to_string(),
        }
    }

    #[tokio::test]
    async fn a_local_image_is_sent_and_a_credential_file_is_not() {
        check_file_images("/media/upload", |url, proxy| {
            let mut adapter = WeComCallbackAdapter::new(WeComCallbackConfig {
                host: "127.0.0.1".into(),
                port: 0,
                path: "/wecom/callback".into(),
                apps: vec![app()],
                proxy,
            })
            .unwrap();
            adapter.api_base = url;
            adapter
        })
        .await;
    }

    #[tokio::test]
    async fn an_image_that_may_have_arrived_is_not_repeated_as_a_link() {
        let path = "/message/send";
        check_link_fallback(path, path, |server_url, proxy| {
            let mut adapter = WeComCallbackAdapter::new(WeComCallbackConfig {
                host: "127.0.0.1".into(),
                port: 0,
                path: "/wecom/callback".into(),
                apps: vec![app()],
                proxy,
            })
            .unwrap();
            adapter.api_base = server_url;
            adapter
        })
        .await;
    }

    #[test]
    fn signature_is_sha1_over_sorted_parts() {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let sig = WeComCallbackAdapter::sha1_signature("t", "1", &nonce, "enc");
        let mut parts = ["t", "1", nonce.as_str(), "enc"];
        parts.sort_unstable();
        let expected = format!("{:x}", Sha1::digest(parts.concat().as_bytes()));
        assert_eq!(sig, expected);
        assert_eq!(
            sig,
            WeComCallbackAdapter::sha1_signature("enc", "1", &nonce, "t"),
            "argument order must not change the signature"
        );
    }

    #[test]
    fn decrypt_rejects_bad_signature() {
        let app = app();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let err = WeComCallbackAdapter::decrypt_xml(&app, "bad", "1", &nonce, "Zm9vYmFy")
            .expect_err("signature mismatch expected");
        assert!(format!("{err}").contains("signature mismatch"));
    }

    #[test]
    fn normalized_image_content_type_filters_non_images() {
        assert_eq!(
            normalized_image_content_type(Some("image/png; charset=utf-8")),
            Some("image/png".to_string())
        );
        assert_eq!(normalized_image_content_type(Some("text/plain")), None);
        assert_eq!(normalized_image_content_type(None), None);
    }

    #[test]
    fn remote_image_file_name_adds_extension_from_content_type() {
        let file_name =
            remote_image_file_name("https://cdn.example.com/photos/latest", Some("image/jpeg"));
        assert_eq!(file_name, "latest.jpg");
    }

    #[test]
    fn remote_image_file_name_uses_default_when_url_is_empty() {
        let file_name = remote_image_file_name("", None);
        assert_eq!(file_name, "image.png");
    }

    #[test]
    fn remote_image_file_name_keeps_existing_extension() {
        let file_name = remote_image_file_name(
            "https://cdn.example.com/photos/snapshot.webp?x=1",
            Some("image/png"),
        );
        assert_eq!(file_name, "snapshot.webp");
        assert_eq!(
            Path::new(&file_name).extension().and_then(|e| e.to_str()),
            Some("webp")
        );
    }

    #[test]
    fn image_fallback_text_includes_caption_when_present() {
        assert_eq!(
            image_fallback_text("https://example.com/plot.png", Some("Daily chart")),
            "Daily chart\nhttps://example.com/plot.png"
        );
        assert_eq!(
            image_fallback_text("https://example.com/plot.png", Some("   ")),
            "https://example.com/plot.png"
        );
    }

    #[test]
    fn strip_group_mention_prefix_removes_leading_mention() {
        assert_eq!(
            strip_group_mention_prefix("@HermesBot /approve run-123"),
            "/approve run-123"
        );
        assert_eq!(
            strip_group_mention_prefix("   @HermesBot    /approve run-123"),
            "/approve run-123"
        );
    }

    #[test]
    fn strip_group_mention_prefix_handles_mention_only() {
        assert_eq!(strip_group_mention_prefix("@HermesBot"), "");
        assert_eq!(
            WeComCallbackAdapter::xml_tag("<A>a < <![CDATA[b]]></A>", "A").as_deref(),
            Some("a < b")
        );
        assert_eq!(
            WeComCallbackAdapter::xml_tag("<A>\n<![CDATA[keep ]]>\n</A>", "A").as_deref(),
            Some("keep ")
        );
        assert_eq!(
            WeComCallbackAdapter::xml_tag("<A>   </A>", "A").as_deref(),
            Some("   ")
        );
    }

    #[test]
    fn strip_group_mention_prefix_keeps_non_mentions() {
        assert_eq!(
            strip_group_mention_prefix("/approve run-123"),
            "/approve run-123"
        );
        assert_eq!(strip_group_mention_prefix("hello team"), "hello team");
    }

    #[test]
    fn callback_body_limit_rejects_oversized_content_length_before_parse() {
        let req = format!(
            "POST /wecom/callback HTTP/1.1\r\nContent-Length: {}\r\n\r\n<xml/>",
            WECOM_CALLBACK_MAX_BODY_BYTES + 1
        );
        let body_start = http_body_start(req.as_bytes());

        assert!(wecom_callback_body_exceeds_limit(
            req.as_bytes(),
            body_start
        ));
    }

    #[test]
    fn callback_body_limit_rejects_oversized_buffered_body() {
        let body = "x".repeat(WECOM_CALLBACK_MAX_BODY_BYTES + 1);
        let req = format!("POST /wecom/callback HTTP/1.1\r\n\r\n{body}");
        let body_start = http_body_start(req.as_bytes());

        assert!(wecom_callback_body_exceeds_limit(
            req.as_bytes(),
            body_start
        ));
    }

    #[test]
    fn callback_body_limit_allows_normal_callback_envelope() {
        let body = format!("<xml><Encrypt>{}</Encrypt></xml>", "x".repeat(1024));
        let req = format!(
            "POST /wecom/callback HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let body_start = http_body_start(req.as_bytes());

        assert!(!wecom_callback_body_exceeds_limit(
            req.as_bytes(),
            body_start
        ));
    }

    #[test]
    fn body_start_counts_bytes_not_lossy_characters() {
        let req = b"POST /wecom/callback HTTP/1.1\r\nX-Junk: \xff\xff\xff\r\n\r\n<xml/>";
        assert_eq!(&req[http_body_start(req)..], b"<xml/>");

        let peer: SocketAddr = "127.0.0.1:9998".parse().unwrap();
        log_callback_connection_result(peer, Err(std::io::Error::other("callback boom").into()));
        log_callback_accept_error(&std::io::Error::other("accept boom"));
    }

    #[test]
    fn callback_timestamp_freshness_rejects_stale_future_and_non_numeric() {
        let now = 1_750_000_000;
        let (logged, _guard) = crate::test_support::capture_logs();
        assert!(callback_timestamp_is_fresh("1750000000", now));
        assert!(callback_timestamp_is_fresh(
            &(now - WECOM_CALLBACK_MAX_TIMESTAMP_SKEW_SECS).to_string(),
            now
        ));
        assert!(callback_timestamp_is_fresh(
            &(now + WECOM_CALLBACK_MAX_TIMESTAMP_SKEW_SECS).to_string(),
            now
        ));
        assert!(!callback_timestamp_is_fresh(
            &(now - WECOM_CALLBACK_MAX_TIMESTAMP_SKEW_SECS - 100).to_string(),
            now
        ));
        assert!(!callback_timestamp_is_fresh(
            &(now + WECOM_CALLBACK_MAX_TIMESTAMP_SKEW_SECS + 1).to_string(),
            now
        ));
        assert!(!callback_timestamp_is_fresh("", now));
        assert!(!callback_timestamp_is_fresh("not-a-timestamp", now));
        let warning = |skew: u32| {
            format!("Refusing a WeCom callback whose timestamp is {skew} seconds from this host's clock, more than 5 minutes; check that the clock is right")
        };
        assert_eq!(*logged.lock().unwrap(), [warning(400), warning(301)]);

        // A callback from the edge of the future must be remembered until it is stale.
        let fresh_for = 2 * WECOM_CALLBACK_MAX_TIMESTAMP_SKEW_SECS.unsigned_abs();
        let remembered_for = Duration::from_secs(DEDUP_TTL_SECS);
        assert!(remembered_for > Duration::from_secs(fresh_for));
    }

    #[test]
    fn only_a_chunked_transfer_encoding_header_marks_a_chunked_body() {
        for (headers, chunked) in [
            ("POST / HTTP/1.1\r\ntransfer-encoding: Chunked\r\n", true),
            ("POST / HTTP/1.1\r\nTransfer-Encoding: gzip\r\n", false),
            ("POST / HTTP/1.1\r\nContent-Encoding: chunked\r\n", false),
            ("POST / HTTP/1.1\r\n", false),
        ] {
            assert_eq!(http_body_is_chunked(headers), chunked, "{headers:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_is_read_to_its_end_or_to_a_limit() {
        use tokio::io::AsyncWriteExt;

        let head = |header: &str| format!("POST /wecom/callback HTTP/1.1\r\n{header}\r\n\r\n");
        let length = |length: usize| head(&format!("Content-Length: {length}"));
        let body = |size: usize| "x".repeat(size);
        let chunked = head("Transfer-Encoding: chunked");
        let max = WECOM_CALLBACK_MAX_BODY_BYTES;
        // What arrives, whether the sender then closes, how much is kept and whether the read
        // waited for the time limit.
        for (parts, closes, kept, waited) in [
            (
                vec![length(6000), body(3000), body(3000)],
                false,
                None,
                false,
            ),
            (vec![length(max), body(max)], false, None, false),
            (vec![length(max + 1)], false, None, false),
            (vec![length(9), body(4)], true, None, false),
            (vec![length(9), body(4)], false, None, true),
            (
                vec![length(2), body(5)],
                false,
                Some(length(2).len() + 2),
                false,
            ),
            (vec![head("Host: localhost")], false, None, false),
            (
                vec![
                    format!("{chunked}1770\r\n"),
                    body(6000),
                    "\r\n0\r\n\r\n".into(),
                ],
                false,
                None,
                false,
            ),
            (
                vec![format!("{chunked}5\r\nhello\r\n0\r\nX-Trace: 1\r\n\r\n")],
                false,
                None,
                false,
            ),
            (
                vec![
                    format!("{chunked}5\r\nhello\r\n"),
                    "10\r\n0123456789abcdef\r\n0\r\n\r\n".into(),
                ],
                false,
                None,
                false,
            ),
            (vec![format!("{chunked}5\r\nhello\r\n")], false, None, true),
            (
                vec![format!("{chunked}5\r\nhello\r\n0\r\n")],
                false,
                None,
                true,
            ),
            (
                vec!["POST /wecom/callback".into(), " HTTP/1.1\r\n".into()],
                true,
                None,
                false,
            ),
            (vec!["POST /wecom/callback".into()], false, None, true),
            (
                vec![body(WECOM_CALLBACK_READ_BUFFER_BYTES + 1)],
                false,
                Some(WECOM_CALLBACK_READ_BUFFER_BYTES),
                false,
            ),
        ] {
            let sent = parts.concat();
            let label = format!("{:?} closes: {closes}", &sent[..sent.len().min(80)]);
            let (mut client, server) = tokio::io::duplex(2 * WECOM_CALLBACK_READ_BUFFER_BYTES);
            let started = tokio::time::Instant::now();
            let read = async {
                let request = read_callback_http_request(server).await.unwrap();
                (request, started.elapsed())
            };
            let send = async {
                for part in &parts {
                    client.write_all(part.as_bytes()).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                if closes {
                    client.shutdown().await.unwrap();
                }
            };
            let ((request, elapsed), ()) = tokio::join!(read, send);
            let kept = kept.unwrap_or(sent.len());
            assert!(
                request == sent.as_bytes()[..kept],
                "{label}: {}",
                request.len()
            );
            assert_eq!(elapsed >= WECOM_CALLBACK_READ_TIMEOUT, waited, "{label}");
        }
    }

    #[tokio::test]
    async fn a_failed_read_is_reported() {
        struct Broken;
        impl tokio::io::AsyncRead for Broken {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                _: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Err(std::io::Error::other("connection reset")))
            }
        }
        let error = read_callback_http_request(Broken).await.unwrap_err();
        assert_eq!(error.to_string(), "connection reset");
    }
}

#[cfg(test)]
#[path = "wecom_callback_request_tests.rs"]
mod request_tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "wecom_callback_coverage_gen.rs"]
mod coverage_gen_platforms_wecom_callback;
