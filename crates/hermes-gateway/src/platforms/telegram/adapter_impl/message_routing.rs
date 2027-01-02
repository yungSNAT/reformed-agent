// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::{
    to_telegram_markdown_v2, CallbackQuery, Chat, ChatKind, MessageEntity, TelegramAdapter,
    TelegramMessage, Update, User,
};

impl TelegramAdapter {
    pub(crate) fn clean_bot_username(raw: &str) -> Option<&str> {
        let clean = raw.trim().trim_start_matches('@');
        (!clean.is_empty() && !clean.contains(char::is_whitespace)).then_some(clean)
    }

    pub(super) fn usable_bot_username(&self) -> Option<&str> {
        self.config
            .bot_username
            .as_deref()
            .and_then(Self::clean_bot_username)
            .or_else(|| self.learned_bot_username.get().map(String::as_str))
    }

    /// The bot's own name: a usable configured or learned name, falling back to
    /// the raw configured value so blank configs stay conservative before `getMe`.
    fn bot_username(&self) -> Option<&str> {
        self.usable_bot_username()
            .or(self.config.bot_username.as_deref())
    }

    pub fn should_process_message(&self, msg: &TelegramMessage, is_command: bool) -> bool {
        self.should_process_message_with_sender_auth(msg, is_command, true)
    }

    fn should_process_message_with_sender_auth(
        &self,
        msg: &TelegramMessage,
        is_command: bool,
        check_sender: bool,
    ) -> bool {
        if check_sender && self.is_own_bot_message(msg) {
            return false;
        }

        let chat_kind = ChatKind::from_telegram_type(&msg.chat.chat_type);
        if check_sender && !self.telegram_message_sender_authorized(msg, chat_kind.is_group_like())
        {
            return false;
        }
        if !chat_kind.is_group_like() {
            return true;
        }

        let chat_id = msg.chat.id.to_string();
        let thread_id = msg
            .message_thread_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "0".to_string());

        if Self::contains_id(&self.config.ignored_threads, &thread_id) {
            return false;
        }

        if !self.config.allowed_topics.is_empty()
            && !Self::contains_id(&self.config.allowed_topics, &thread_id)
        {
            return false;
        }

        let allowed_chat = self.config.allowed_chats.is_empty()
            && self.config.group_allowed_chats.is_empty()
            || Self::contains_id(&self.config.allowed_chats, &chat_id)
            || Self::contains_id(&self.config.group_allowed_chats, &chat_id);

        let direct_mention = self.has_direct_bot_mention(msg, is_command);
        if !allowed_chat {
            return self.config.guest_mode && direct_mention;
        }

        if Self::contains_id(&self.config.free_response_chats, &chat_id) {
            return true;
        }

        if !self.config.require_mention {
            return true;
        }

        direct_mention || self.is_reply_to_bot(msg) || self.matches_mention_pattern(msg)
    }

    pub(in super::super) fn telegram_message_sender_authorized(
        &self,
        msg: &TelegramMessage,
        is_group: bool,
    ) -> bool {
        match msg.from.as_ref() {
            Some(user) => self.telegram_user_authorized(user, is_group),
            None if msg.sender_chat.is_some() => self.telegram_chat_authorized(
                msg.sender_chat.as_ref().expect("checked sender_chat"),
                is_group,
            ),
            None => !self.telegram_user_allowlist_configured(is_group),
        }
    }

    fn telegram_user_authorized(&self, user: &User, is_group: bool) -> bool {
        if !self.telegram_user_allowlist_configured(is_group) {
            return true;
        }
        self.config
            .allowed_users
            .iter()
            .chain(
                is_group
                    .then_some(&self.config.group_allowed_users)
                    .into_iter()
                    .flatten(),
            )
            .any(|allowed| Self::telegram_user_matches_allowed(user, allowed))
    }

    fn telegram_chat_authorized(&self, chat: &Chat, is_group: bool) -> bool {
        if !self.telegram_user_allowlist_configured(is_group) {
            return true;
        }
        self.config
            .allowed_users
            .iter()
            .chain(
                is_group
                    .then_some(&self.config.group_allowed_users)
                    .into_iter()
                    .flatten(),
            )
            .any(|allowed| Self::telegram_chat_matches_allowed(chat, allowed))
    }

    fn telegram_user_allowlist_configured(&self, is_group: bool) -> bool {
        self.config
            .allowed_users
            .iter()
            .any(|user| !user.trim().is_empty())
            || (is_group
                && self
                    .config
                    .group_allowed_users
                    .iter()
                    .any(|user| !user.trim().is_empty()))
    }

    pub(in super::super) fn is_own_bot_message(&self, msg: &TelegramMessage) -> bool {
        let Some(from) = msg.from.as_ref() else {
            return false;
        };
        if !from.is_bot.unwrap_or(false) {
            return false;
        }
        let Some(bot_username) = self.bot_username() else {
            return false;
        };
        let bot_username = bot_username.trim().trim_start_matches('@');
        if bot_username.is_empty() {
            return false;
        }
        from.username
            .as_deref()
            .map(|username| {
                username
                    .trim()
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case(bot_username)
            })
            .unwrap_or(false)
    }

    pub fn should_process_update(&self, update: &Update) -> bool {
        match (&update.message, &update.callback_query) {
            (Some(msg), _) => self.should_process_message(
                msg,
                msg.text
                    .as_deref()
                    .map(str::trim_start)
                    .is_some_and(|text| text.starts_with('/')),
            ),
            (None, Some(cq)) => self.should_process_callback_query(cq),
            (None, None) => true,
        }
    }

    fn should_process_callback_query(&self, cq: &CallbackQuery) -> bool {
        let is_group = cq
            .message
            .as_ref()
            .map(|msg| ChatKind::from_telegram_type(&msg.chat.chat_type).is_group_like())
            .unwrap_or(false);
        if !self.telegram_user_authorized(&cq.from, is_group) {
            return false;
        }
        cq.message
            .as_ref()
            .map(|msg| self.should_process_message_with_sender_auth(msg, false, false))
            .unwrap_or(true)
    }

    pub(in super::super) fn telegram_user_matches_allowed(user: &User, allowed: &str) -> bool {
        let allowed = allowed.trim();
        if allowed.is_empty() {
            return false;
        }
        if allowed == "*" {
            return true;
        }
        let allowed_no_at = allowed.strip_prefix('@').unwrap_or(allowed);
        let user_id = user.id.to_string();
        if allowed == user_id || allowed_no_at == user_id {
            return true;
        }
        user.username
            .as_deref()
            .map(|username| {
                let username = username.trim();
                let username_no_at = username.strip_prefix('@').unwrap_or(username);
                allowed.eq_ignore_ascii_case(username)
                    || allowed.eq_ignore_ascii_case(username_no_at)
                    || allowed_no_at.eq_ignore_ascii_case(username)
                    || allowed_no_at.eq_ignore_ascii_case(username_no_at)
            })
            .unwrap_or(false)
    }

    pub(in super::super) fn telegram_chat_matches_allowed(chat: &Chat, allowed: &str) -> bool {
        let allowed = allowed.trim();
        if allowed.is_empty() {
            return false;
        }
        if allowed == "*" {
            return true;
        }
        let allowed_no_at = allowed.strip_prefix('@').unwrap_or(allowed);
        let chat_id = chat.id.to_string();
        if allowed == chat_id || allowed_no_at == chat_id {
            return true;
        }
        chat.username
            .as_deref()
            .map(|username| {
                let username = username.trim();
                let username_no_at = username.strip_prefix('@').unwrap_or(username);
                allowed.eq_ignore_ascii_case(username)
                    || allowed.eq_ignore_ascii_case(username_no_at)
                    || allowed_no_at.eq_ignore_ascii_case(username)
                    || allowed_no_at.eq_ignore_ascii_case(username_no_at)
            })
            .unwrap_or(false)
    }

    fn contains_id(values: &[String], candidate: &str) -> bool {
        let candidate = candidate.trim();
        values.iter().any(|value| {
            value
                .split(',')
                .map(str::trim)
                .any(|part| !part.is_empty() && part == candidate)
        })
    }

    pub(in super::super) fn has_direct_bot_mention(
        &self,
        msg: &TelegramMessage,
        is_command: bool,
    ) -> bool {
        let Some(bot_username) = self.bot_username() else {
            return !self.config.exclusive_bot_mentions && !self.config.require_mention;
        };
        let bot_username = bot_username.trim().trim_start_matches('@');
        if bot_username.is_empty() {
            return false;
        }
        let mention = format!("@{bot_username}");
        let text = msg.text.as_deref().or(msg.caption.as_deref()).unwrap_or("");
        let entities = if msg.text.is_some() {
            &msg.entities
        } else {
            &msg.caption_entities
        };

        for entity in entities {
            let Some(token) = Self::entity_text(text, entity) else {
                continue;
            };
            match entity.entity_type.as_str() {
                "mention" | "text_mention" if token.eq_ignore_ascii_case(&mention) => return true,
                "bot_command" if is_command => {
                    if let Some((_, addressed_to)) = token.split_once('@') {
                        return addressed_to.eq_ignore_ascii_case(bot_username);
                    }
                    if !self.config.exclusive_bot_mentions && !self.config.require_mention {
                        return true;
                    }
                }
                _ => {}
            }
        }

        Self::contains_bot_mention_boundary(text, bot_username)
    }

    fn entity_text<'a>(text: &'a str, entity: &MessageEntity) -> Option<&'a str> {
        let start = entity.offset;
        let end = entity.offset.saturating_add(entity.length);
        if start >= end
            || end > text.len()
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            return None;
        }
        Some(&text[start..end])
    }

    pub(in super::super::super) fn bot_mention_spans(
        text: &str,
        bot_username: &str,
    ) -> Vec<(usize, usize)> {
        let Some(clean) = Self::clean_bot_username(bot_username) else {
            return Vec::new();
        };
        let target = format!("@{}", clean.to_ascii_lowercase());
        let lower = text.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        let target_bytes = target.as_bytes();
        let mut spans = Vec::new();
        if bytes.len() < target_bytes.len() {
            return spans;
        }
        let mut idx = 0;
        while idx + target_bytes.len() <= bytes.len() {
            if &bytes[idx..idx + target_bytes.len()] != target_bytes {
                idx += 1;
                continue;
            }
            let before_ok = idx == 0
                || !bytes[idx - 1].is_ascii_alphanumeric()
                    && bytes[idx - 1] != b'_'
                    && bytes[idx - 1] != b'@';
            let after_idx = idx + target_bytes.len();
            let after_ok = after_idx == bytes.len()
                || !bytes[after_idx].is_ascii_alphanumeric() && bytes[after_idx] != b'_';
            if before_ok && after_ok {
                spans.push((idx, after_idx));
                idx = after_idx;
            } else {
                idx += 1;
            }
        }
        spans
    }

    pub(super) fn contains_bot_mention_boundary(text: &str, bot_username: &str) -> bool {
        !Self::bot_mention_spans(text, bot_username).is_empty()
    }

    pub(super) fn strip_bot_mention_boundary(text: &str, bot_username: &str) -> String {
        let spans = Self::bot_mention_spans(text, bot_username);
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0;
        for (start, end) in spans {
            out.push_str(&text[cursor..start]);
            cursor = end;
        }
        out.push_str(&text[cursor..]);
        out.trim().to_string()
    }

    pub(in super::super) fn is_reply_to_bot(&self, msg: &TelegramMessage) -> bool {
        let Some(reply) = msg.reply_to_message.as_ref() else {
            return false;
        };
        let Some(user) = reply.from.as_ref() else {
            return false;
        };
        if user.is_bot == Some(true) {
            return true;
        }
        match (self.bot_username(), &user.username) {
            (Some(bot), Some(username)) => bot
                .trim_start_matches('@')
                .eq_ignore_ascii_case(username.trim_start_matches('@')),
            _ => false,
        }
    }

    pub(super) fn matches_mention_pattern(&self, msg: &TelegramMessage) -> bool {
        if self.compiled_mention_patterns.is_empty() {
            return false;
        }
        let text = msg.text.as_deref().or(msg.caption.as_deref()).unwrap_or("");
        self.compiled_mention_patterns
            .iter()
            .any(|re| re.is_match(text))
    }

    pub(super) fn outgoing_text_for_parse_mode(
        &self,
        text: &str,
        parse_mode: Option<&str>,
    ) -> String {
        match parse_mode {
            Some(mode) if mode.eq_ignore_ascii_case("MarkdownV2") => to_telegram_markdown_v2(text),
            _ => text.to_string(),
        }
    }

    // -----------------------------------------------------------------------
    // Sending messages
    // -----------------------------------------------------------------------
}

#[cfg(test)]
#[path = "message_routing_mention_tests.rs"]
mod mention_tests;
