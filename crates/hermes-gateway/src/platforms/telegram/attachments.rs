// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Files that users send to the bot, stored where the agent's tools can open them.

use std::path::Path;
use std::sync::Arc;

use hermes_core::errors::GatewayError;

use super::{telegram_gateway_message, telegram_sender};
use crate::media::{MediaCache, MediaCacheConfig};
use crate::platforms::telegram::{
    IncomingMessage, TelegramAdapter, TelegramMessage, Update, TELEGRAM_FILE_TIMEOUT,
    TELEGRAM_MAX_DOCUMENT_SIZE_BYTES,
};
use crate::relay::http_guard::read_bounded_bytes;
use crate::Gateway;

/// Behind the cache's 37-byte prefix, this many four-byte characters still fit in
/// the 255 bytes a file name may have.
const MAX_FILE_NAME_CHARS: usize = 54;
/// Upper bound for Telegram inbound attachment cache storage (512 MiB).
const TELEGRAM_MEDIA_CACHE_MAX_BYTES: u64 = 512 * 1024 * 1024;
/// Expiry window for Telegram inbound attachment cache entries (7 days).
const TELEGRAM_MEDIA_CACHE_TTL_SECS: u64 = 7 * 24 * 3600;

struct Attachment<'a> {
    kind: &'static str,
    file_id: &'a str,
    file_name: Option<&'a str>,
    mime_type: Option<&'a str>,
    file_size: Option<u64>,
}

impl<'a> Attachment<'a> {
    /// The file sent with `msg` itself. A file in the message it replies to may come
    /// from someone who may not use the bot, so it is not fetched.
    fn sent_with(msg: &'a TelegramMessage) -> Option<Self> {
        let plain = |kind, file_id| Self {
            kind,
            file_id,
            file_name: None,
            mime_type: None,
            file_size: None,
        };
        if let Some(largest) = msg.photo.as_ref().and_then(|sizes| sizes.last()) {
            return Some(plain("photo", &largest.file_id));
        }
        if let Some(voice) = &msg.voice {
            return Some(plain("voice message", &voice.file_id));
        }
        if let Some(audio) = &msg.audio {
            return Some(Self {
                kind: "audio track",
                file_id: &audio.file_id,
                file_name: audio.file_name.as_deref(),
                mime_type: audio.mime_type.as_deref(),
                file_size: audio.file_size,
            });
        }
        if let Some(video) = &msg.video {
            return Some(Self {
                kind: "video",
                file_id: &video.file_id,
                file_name: video.file_name.as_deref(),
                mime_type: video.mime_type.as_deref(),
                file_size: video.file_size,
            });
        }
        msg.document.as_ref().map(|document| Self {
            kind: "document",
            file_id: &document.file_id,
            file_name: document.file_name.as_deref(),
            mime_type: document.mime_type.as_deref(),
            file_size: document.file_size,
        })
    }
}

/// The last part of `raw` with only characters that every system allows in a file
/// name. The end is kept, because tools go by the extension.
fn safe_file_name(raw: &str) -> String {
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let excess = leaf.chars().count().saturating_sub(MAX_FILE_NAME_CHARS);
    leaf.chars()
        .skip(excess)
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '.' | '-' | '_' | ' ') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn expects_image_attachment(attachment: &Attachment<'_>, name: &str) -> bool {
    if attachment.kind == "photo" {
        return true;
    }
    if attachment
        .mime_type
        .is_some_and(|mime| mime.trim().to_ascii_lowercase().starts_with("image/"))
    {
        return true;
    }
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg"
            )
        })
}

impl TelegramAdapter {
    fn media_cache(&self) -> Result<Arc<MediaCache>, GatewayError> {
        let mut slot = self
            .media_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((dir, cache)) = slot.as_ref() {
            if *dir == self.media_cache_dir {
                return Ok(Arc::clone(cache));
            }
        }
        let cache = Arc::new(MediaCache::new(&MediaCacheConfig {
            cache_dir: self.media_cache_dir.to_string_lossy().into_owned(),
            max_size: TELEGRAM_MEDIA_CACHE_MAX_BYTES,
            ttl_seconds: TELEGRAM_MEDIA_CACHE_TTL_SECS,
            max_file_size: TELEGRAM_MAX_DOCUMENT_SIZE_BYTES,
        })?);
        *slot = Some((self.media_cache_dir.clone(), Arc::clone(&cache)));
        Ok(cache)
    }

    /// Stores the file sent with `msg` and adds a line to its text that tells the agent
    /// where the file is. Nothing is fetched for a sender who may not use the bot.
    pub(super) async fn attach_sent_file(
        &self,
        gateway: &Gateway,
        update: &Update,
        msg: &mut IncomingMessage,
    ) {
        let Some(attachment) = update.message.as_ref().and_then(Attachment::sent_with) else {
            return;
        };
        let incoming = telegram_gateway_message(msg.clone());
        if !gateway.admits_sender(&incoming, telegram_sender(msg)).await {
            return;
        }
        let note = self.attachment_note(&attachment).await;
        msg.text = Some(match msg.text.take() {
            Some(text) => format!("{text}\n\n{note}"),
            None => note,
        });
    }

    async fn attachment_note(&self, attachment: &Attachment<'_>) -> String {
        let kind = attachment.kind;
        let article = if kind == "audio track" { "an" } else { "a" };
        if attachment
            .file_size
            .is_some_and(|size| size > TELEGRAM_MAX_DOCUMENT_SIZE_BYTES)
        {
            return format!(
                "[The user sent {article} {kind}, but it is over the 20 MB that a Telegram bot can download.]"
            );
        }
        match self.store_attachment(attachment).await {
            Ok(stored) => format!("[Attached {kind}: {stored}]"),
            Err(error) => {
                tracing::warn!(kind, %error, "Could not store a file sent to the Telegram bot");
                format!("[The user sent {article} {kind}, but it could not be downloaded.]")
            }
        }
    }

    async fn store_attachment(&self, attachment: &Attachment<'_>) -> Result<String, GatewayError> {
        let file_path = self.get_file_path(attachment.file_id).await?;
        let url = self.file_url(&file_path)?;
        let response = self
            .client
            .get(url)
            .timeout(TELEGRAM_FILE_TIMEOUT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            // The address holds the bot token.
            .map_err(|error| GatewayError::ConnectionFailed(error.without_url().to_string()))?;
        let bytes = read_bounded_bytes(response, TELEGRAM_MAX_DOCUMENT_SIZE_BYTES as usize)
            .await
            .map_err(GatewayError::ConnectionFailed)?;

        let name = safe_file_name(attachment.file_name.unwrap_or(&file_path));
        let expects_image = expects_image_attachment(attachment, &name);
        let mime = if expects_image {
            attachment
                .mime_type
                .filter(|m| m.trim().to_ascii_lowercase().starts_with("image/"))
        } else {
            attachment.mime_type
        };
        let cache = self.media_cache()?;
        let typed = cache
            .cache_media_bytes(&bytes, Some(&name), mime, None)
            .await?;
        let stored = match typed {
            Some(stored) => stored,
            None if expects_image => {
                return Err(GatewayError::ConnectionFailed(
                    "Rejected invalid image attachment".into(),
                ));
            }
            None => cache.cache_document_from_bytes(&bytes, Some(&name)).await?,
        };
        Ok(stored.context_note())
    }
}

#[cfg(test)]
#[path = "attachments_tests.rs"]
mod tests;
