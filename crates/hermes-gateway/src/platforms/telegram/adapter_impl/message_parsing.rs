// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::platforms::telegram::gateway_polling::quote_trust;

#[derive(Default)]
struct ParsedTelegramMedia {
    is_voice: bool,
    is_audio: bool,
    is_photo: bool,
    is_sticker: bool,
    is_document: bool,
    is_video: bool,
    voice_file_id: Option<String>,
    audio_file_id: Option<String>,
    audio_file_name: Option<String>,
    audio_mime_type: Option<String>,
    audio_file_size: Option<u64>,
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

impl ParsedTelegramMedia {
    fn with_audio(mut self, audio: Option<&Audio>) -> Self {
        if let Some(audio) = audio {
            self.is_audio = true;
            self.audio_file_id = Some(audio.file_id.clone());
            self.audio_file_name = audio.file_name.clone();
            self.audio_mime_type = audio.mime_type.clone();
            self.audio_file_size = audio.file_size;
        }
        self
    }

    fn into_incoming(self, mut base: IncomingMessage) -> IncomingMessage {
        base.is_voice = self.is_voice;
        base.is_audio = self.is_audio;
        base.is_photo = self.is_photo;
        base.is_sticker = self.is_sticker;
        base.is_document = self.is_document;
        base.is_video = self.is_video;
        base.voice_file_id = self.voice_file_id;
        base.audio_file_id = self.audio_file_id;
        base.audio_file_name = self.audio_file_name;
        base.audio_mime_type = self.audio_mime_type;
        base.audio_file_size = self.audio_file_size;
        base.photo_file_id = self.photo_file_id;
        base.sticker_file_id = self.sticker_file_id;
        base.document_file_id = self.document_file_id;
        base.document_file_name = self.document_file_name;
        base.document_mime_type = self.document_mime_type;
        base.document_file_size = self.document_file_size;
        base.video_file_id = self.video_file_id;
        base.video_file_name = self.video_file_name;
        base.video_mime_type = self.video_mime_type;
        base.video_file_size = self.video_file_size;
        base
    }
}

fn empty_incoming(
    chat_id: i64,
    user_id: Option<i64>,
    username: Option<String>,
    text: Option<String>,
    message_id: i64,
    chat_type: ChatKind,
    is_forwarded: bool,
) -> IncomingMessage {
    let is_group = chat_type.is_group_like();
    IncomingMessage {
        chat_id,
        user_id,
        username,
        text,
        message_id,
        chat_type,
        is_group,
        is_forwarded,
        ..IncomingMessage::default()
    }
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
            || msg.audio.is_some()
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
        let replied_audio = replied
            .and_then(|r| r.audio.as_ref())
            .filter(|audio| !Self::audio_exceeds_size_limit(audio));
        let audio = msg.audio.as_ref().or(replied_audio);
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
            ..ParsedTelegramMedia::default()
        }
        .with_audio(audio)
    }

    /// Parse a regular `TelegramMessage` into `IncomingMessage`.
    fn parse_telegram_message(msg: &TelegramMessage) -> Option<IncomingMessage> {
        let text = msg
            .text
            .clone()
            .or_else(|| msg.caption.clone())
            .or_else(|| Self::extract_rich_reply_text(msg));
        let mut base = empty_incoming(
            msg.chat.id,
            msg.from.as_ref().map(|u| u.id),
            msg.from.as_ref().and_then(|u| u.username.clone()),
            text,
            msg.message_id,
            ChatKind::from_telegram_type(&msg.chat.chat_type),
            msg.is_forwarded(),
        );
        base.sender_chat_id = msg.sender_chat.as_ref().map(|c| c.id).filter(|&id| id != 0);
        base.reply_to_message_id = msg.reply_to_message.as_ref().map(|r| r.message_id);
        base.message_thread_id = msg.message_thread_id;
        Some(Self::extract_telegram_media(msg).into_incoming(base))
    }

    /// Parse a `CallbackQuery` into an `IncomingMessage`.
    fn parse_callback_query(cq: &CallbackQuery) -> Option<IncomingMessage> {
        let msg = cq.message.as_ref();
        let chat_type = msg
            .map(|m| ChatKind::from_telegram_type(&m.chat.chat_type))
            .unwrap_or(ChatKind::Private);
        let mut base = empty_incoming(
            msg.map(|m| m.chat.id).unwrap_or(0),
            Some(cq.from.id),
            cq.from.username.clone(),
            cq.data.clone(),
            msg.map(|m| m.message_id).unwrap_or(0),
            chat_type,
            msg.is_some_and(TelegramMessage::is_forwarded),
        );
        base.message_thread_id = msg.and_then(|m| m.message_thread_id);
        base.callback_query_id = Some(cq.id.clone());
        base.callback_data = cq.data.clone();
        Some(base)
    }

    // -----------------------------------------------------------------------
    // File downloads
    // -----------------------------------------------------------------------
}
