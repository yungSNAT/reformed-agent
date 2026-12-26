// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use crate::platforms::telegram::gateway_polling::quote_trust;

struct ParsedTelegramMedia {
    is_voice: bool,
    is_photo: bool,
    is_sticker: bool,
    is_document: bool,
    is_video: bool,
    voice_file_id: Option<String>,
    photo_file_id: Option<String>,
    sticker_file_id: Option<String>,
    document_file_id: Option<String>,
    document_file_name: Option<String>,
    document_mime_type: Option<String>,
    document_file_size: Option<u64>,
    video_file_id: Option<String>,
    video_file_name: Option<String>,
    video_mime_type: Option<String>,
    video_file_size: Option<u64>,
}

impl TelegramAdapter {
    /// Parse a Telegram Update into an IncomingMessage.
    ///
    /// Handles both regular messages and callback queries.
    pub fn parse_update(update: &Update) -> Option<IncomingMessage> {
        if let Some(ref cq) = update.callback_query {
            return Self::parse_callback_query(cq);
        }

        let msg = update.message.as_ref()?;
        Self::parse_telegram_message(msg)
    }

    /// Parses a Telegram `Update` and attaches trust-classified quoted/replied
    /// context against this adapter's configured allowlist.
    pub fn parse_update_with_quote_trust(&self, update: &Update) -> Option<IncomingMessage> {
        if let Some(ref cq) = update.callback_query {
            return Self::parse_callback_query(cq);
        }

        let msg = update.message.as_ref()?;
        let mut incoming = Self::parse_telegram_message(msg)?;
        if let Some(quoted) = quote_trust::extract_quoted_context(self, msg, incoming.is_group) {
            incoming.text =
                quote_trust::attach_quoted_context(incoming.text.take(), &incoming, &quoted);
        }
        Some(incoming)
    }

    fn replied_media_source(msg: &TelegramMessage) -> Option<&TelegramMessage> {
        let own_media = msg.voice.is_some()
            || msg.photo.is_some()
            || msg.sticker.is_some()
            || msg.document.is_some()
            || msg
                .video
                .as_ref()
                .is_some_and(|video| !Self::video_exceeds_size_limit(video));
        if own_media {
            None
        } else {
            msg.reply_to_message.as_deref()
        }
    }

    fn extract_telegram_media(msg: &TelegramMessage) -> ParsedTelegramMedia {
        let replied = Self::replied_media_source(msg);
        let voice = msg.voice.as_ref().or_else(|| replied?.voice.as_ref());
        let photo = msg.photo.as_ref().or_else(|| replied?.photo.as_ref());
        let replied_doc = replied
            .and_then(|r| r.document.as_ref())
            .filter(|doc| !Self::document_exceeds_size_limit(doc));
        let document = msg.document.as_ref().or(replied_doc);
        let replied_video = replied
            .and_then(|r| r.video.as_ref())
            .filter(|video| !Self::video_exceeds_size_limit(video));
        let video = msg
            .video
            .as_ref()
            .filter(|video| !Self::video_exceeds_size_limit(video))
            .or(replied_video);

        ParsedTelegramMedia {
            is_voice: voice.is_some(),
            is_photo: photo.is_some(),
            is_sticker: msg.sticker.is_some(),
            is_document: document.is_some(),
            is_video: video.is_some(),
            voice_file_id: voice.map(|v| v.file_id.clone()),
            photo_file_id: photo.and_then(|photos| photos.last().map(|p| p.file_id.clone())),
            sticker_file_id: msg.sticker.as_ref().map(|s| s.file_id.clone()),
            document_file_id: document.map(|d| d.file_id.clone()),
            document_file_name: document.and_then(|d| d.file_name.clone()),
            document_mime_type: document.and_then(|d| d.mime_type.clone()),
            document_file_size: document.and_then(|d| d.file_size),
            video_file_id: video.map(|v| v.file_id.clone()),
            video_file_name: video.and_then(|v| v.file_name.clone()),
            video_mime_type: video.and_then(|v| v.mime_type.clone()),
            video_file_size: video.and_then(|v| v.file_size),
        }
    }

    /// Parse a regular `TelegramMessage` into `IncomingMessage`.
    fn parse_telegram_message(msg: &TelegramMessage) -> Option<IncomingMessage> {
        let text = msg
            .text
            .clone()
            .or_else(|| msg.caption.clone())
            .or_else(|| Self::extract_rich_reply_text(msg));
        let user_id = msg.from.as_ref().map(|u| u.id);
        let username = msg.from.as_ref().and_then(|u| u.username.clone());
        let media = Self::extract_telegram_media(msg);
        let reply_to_message_id = msg.reply_to_message.as_ref().map(|r| r.message_id);
        let chat_type = ChatKind::from_telegram_type(&msg.chat.chat_type);
        let is_group = chat_type.is_group_like();

        Some(IncomingMessage {
            chat_id: msg.chat.id,
            user_id,
            sender_chat_id: msg.sender_chat.as_ref().map(|c| c.id).filter(|&id| id != 0),
            username,
            text,
            message_id: msg.message_id,
            is_voice: media.is_voice,
            is_photo: media.is_photo,
            is_sticker: media.is_sticker,
            is_document: media.is_document,
            is_video: media.is_video,
            voice_file_id: media.voice_file_id,
            photo_file_id: media.photo_file_id,
            sticker_file_id: media.sticker_file_id,
            document_file_id: media.document_file_id,
            document_file_name: media.document_file_name,
            document_mime_type: media.document_mime_type,
            document_file_size: media.document_file_size,
            video_file_id: media.video_file_id,
            video_file_name: media.video_file_name,
            video_mime_type: media.video_mime_type,
            video_file_size: media.video_file_size,
            reply_to_message_id,
            message_thread_id: msg.message_thread_id,
            chat_type,
            is_group,
            is_forwarded: msg.is_forwarded(),
            callback_query_id: None,
            callback_data: None,
        })
    }

    /// Parse a `CallbackQuery` into an `IncomingMessage`.
    fn parse_callback_query(cq: &CallbackQuery) -> Option<IncomingMessage> {
        let msg = cq.message.as_ref();
        let chat_id = msg.map(|m| m.chat.id).unwrap_or(0);
        let message_id = msg.map(|m| m.message_id).unwrap_or(0);

        let chat_type = msg
            .map(|m| ChatKind::from_telegram_type(&m.chat.chat_type))
            .unwrap_or(ChatKind::Private);
        let is_group = chat_type.is_group_like();

        Some(IncomingMessage {
            chat_id,
            user_id: Some(cq.from.id),
            sender_chat_id: None,
            username: cq.from.username.clone(),
            text: cq.data.clone(),
            message_id,
            is_voice: false,
            is_photo: false,
            is_sticker: false,
            is_document: false,
            is_video: false,
            voice_file_id: None,
            photo_file_id: None,
            sticker_file_id: None,
            document_file_id: None,
            document_file_name: None,
            document_mime_type: None,
            document_file_size: None,
            video_file_id: None,
            video_file_name: None,
            video_mime_type: None,
            video_file_size: None,
            reply_to_message_id: None,
            message_thread_id: msg.and_then(|m| m.message_thread_id),
            chat_type,
            is_group,
            is_forwarded: msg.is_some_and(TelegramMessage::is_forwarded),
            callback_query_id: Some(cq.id.clone()),
            callback_data: cq.data.clone(),
        })
    }

    // -----------------------------------------------------------------------
    // File downloads
    // -----------------------------------------------------------------------
}
