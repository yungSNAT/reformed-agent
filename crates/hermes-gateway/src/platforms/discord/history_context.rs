use super::*;

/// Discord bot-message acceptance policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscordBotMessagePolicy {
    /// Reject other bot/webhook senders.
    None,
    /// Accept bot/webhook senders only when they mention this bot.
    Mentions,
    /// Accept all bot/webhook senders.
    All,
}

impl DiscordBotMessagePolicy {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(value) if value.eq_ignore_ascii_case("all") => Self::All,
            Some(value) if value.eq_ignore_ascii_case("mentions") => Self::Mentions,
            _ => Self::None,
        }
    }

    pub fn from_lookup<F>(mut lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        Self::parse(lookup(DISCORD_ALLOW_BOTS_ENV).as_deref())
    }

    pub fn bypasses_gateway_allowlist(self) -> bool {
        matches!(self, Self::Mentions | Self::All)
    }
}

pub(super) fn discord_message_type_is_user_visible(message_type: u8) -> bool {
    matches!(message_type, 0 | 19)
}

pub fn discord_flatten_clarify_choice(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Null => None,
        serde_json::Value::String(raw) => {
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        serde_json::Value::Object(map) => ["label", "description", "text", "title"]
            .into_iter()
            .filter_map(|key| map.get(key).and_then(serde_json::Value::as_str))
            .map(str::trim)
            .find(|value| !value.is_empty())
            .map(ToOwned::to_owned),
        serde_json::Value::Array(values) => {
            let joined = values
                .iter()
                .filter_map(discord_flatten_clarify_choice)
                .collect::<Vec<_>>()
                .join(" ");
            (!joined.is_empty()).then_some(joined)
        }
        other => {
            let rendered = other.to_string();
            let trimmed = rendered.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
    }
}

pub fn discord_normalize_clarify_choices(
    values: impl IntoIterator<Item = serde_json::Value>,
) -> Vec<String> {
    values
        .into_iter()
        .filter_map(|value| discord_flatten_clarify_choice(&value))
        .collect()
}

pub fn discord_clarify_button_label(index: usize, choice: &str) -> String {
    let prefix = format!("{}. ", index + 1);
    let budget = 80usize.saturating_sub(discord_utf16_len(&prefix)).max(1);
    let choice_len = discord_utf16_len(choice);
    let ellipsis = "…";
    let label_body = if choice_len <= budget {
        choice.to_string()
    } else {
        let mut chars = truncate_discord_utf16_units(
            choice,
            budget.saturating_sub(discord_utf16_len(ellipsis)),
        );
        while chars.chars().last().is_some_and(char::is_whitespace) {
            chars.pop();
        }

        let cut_at = {
            let char_vec = chars.chars().collect::<Vec<_>>();
            let trailing_half = budget / 2;
            let space_cut = char_vec
                .iter()
                .rposition(|ch| *ch == ' ')
                .filter(|pos| *pos >= trailing_half);
            space_cut.or_else(|| {
                char_vec
                    .iter()
                    .rposition(|ch| matches!(*ch, '-' | ',' | '.' | ')'))
                    .filter(|pos| *pos >= trailing_half)
                    .map(|pos| pos + 1)
            })
        };

        if let Some(cut_at) = cut_at.filter(|pos| *pos > 0) {
            chars = chars.chars().take(cut_at).collect();
        }
        while chars.chars().last().is_some_and(char::is_whitespace) {
            chars.pop();
        }
        format!("{chars}{ellipsis}")
    };
    format!("{prefix}{label_body}")
}

fn discord_non_conversational_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            r"(?i)^\s*💾\s*Self-improvement review:\s+\S[\s\S]*$",
            r#"(?i)^\s*💾\s+Skill\s+['"].+?['"]\s+(?:created|updated|improved|patched)\.?\s*$"#,
            r"(?i)^\s*⏳\s+Working\s+—\s+\d+\s+min(?:\s|$)",
            r"(?i)^\s*\[Background process\s+\S+\s+(?:finished with exit code|is still running~)[\s\S]*\]\s*$",
            r"(?i)^\s*(?:✅|❌)\s+Hermes update\s+(?:finished|failed|timed out)[\s\S]*$",
            r"(?i)^\s*♻️?\s+Gateway\s+(?:restarted successfully|online\b)[\s\S]*$",
        ]
        .into_iter()
        .map(|pattern| Regex::new(pattern).expect("valid Discord non-conversational pattern"))
        .collect()
    })
}

pub fn discord_looks_like_non_conversational_history_message(content: &str) -> bool {
    discord_non_conversational_patterns()
        .iter()
        .any(|pattern| pattern.is_match(content))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordHistoryMessage {
    pub id: String,
    pub author_id: Option<String>,
    pub author_name: Option<String>,
    pub author_role_ids: BTreeSet<String>,
    pub author_role_guild_id: Option<String>,
    pub author_is_bot: bool,
    pub author_is_self: bool,
    pub message_type: u8,
    pub content: String,
    pub has_attachments: bool,
}

impl DiscordHistoryMessage {
    pub fn new(
        id: impl Into<String>,
        author_name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            author_id: None,
            author_name: Some(author_name.into()),
            author_role_ids: BTreeSet::new(),
            author_role_guild_id: None,
            author_is_bot: false,
            author_is_self: false,
            message_type: 0,
            content: content.into(),
            has_attachments: false,
        }
    }

    pub fn self_message(id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            author_id: None,
            author_name: Some("Hermes".into()),
            author_role_ids: BTreeSet::new(),
            author_role_guild_id: None,
            author_is_bot: true,
            author_is_self: true,
            message_type: 0,
            content: content.into(),
            has_attachments: false,
        }
    }

    pub fn bot_message(
        id: impl Into<String>,
        author_name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            author_id: None,
            author_name: Some(author_name.into()),
            author_role_ids: BTreeSet::new(),
            author_role_guild_id: None,
            author_is_bot: true,
            author_is_self: false,
            message_type: 0,
            content: content.into(),
            has_attachments: false,
        }
    }

    #[must_use]
    pub fn with_author_id(mut self, author_id: impl Into<String>) -> Self {
        self.author_id = Some(author_id.into());
        self
    }

    #[must_use]
    pub fn with_author_roles(
        mut self,
        guild_id: impl Into<String>,
        roles: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.author_role_guild_id = Some(guild_id.into());
        self.author_role_ids = roles.into_iter().map(Into::into).collect();
        self
    }

    /// Parse a raw Discord REST/gateway message object into a [`DiscordHistoryMessage`],
    /// retaining author identity and optional member roles for allowlist trust checks.
    #[must_use]
    pub fn from_discord_json(
        data: &serde_json::Value,
        self_bot_id: Option<&str>,
        guild_id: Option<&str>,
    ) -> Option<Self> {
        let id = trust_context::non_empty_str(data.get("id"))?;
        let (author_id, author_name, author_is_bot) = parse_history_author(data.get("author"));
        let author_is_self = trust_context::author_matches_self(author_id.as_deref(), self_bot_id);
        let author_role_ids = trust_context::extract_role_ids(data.get("member"));
        let author_role_guild_id = (!author_role_ids.is_empty())
            .then(|| {
                trust_context::non_empty_str(data.get("guild_id")).or_else(|| {
                    guild_id
                        .map(str::trim)
                        .filter(|g| !g.is_empty())
                        .map(str::to_string)
                })
            })
            .flatten();
        let message_type = data
            .get("type")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as u8;
        let content = data
            .get("content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let has_attachments = data
            .get("attachments")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|items| !items.is_empty());

        Some(Self {
            id,
            author_id,
            author_name,
            author_role_ids,
            author_role_guild_id,
            author_is_bot,
            author_is_self,
            message_type,
            content,
            has_attachments,
        })
    }
}

fn parse_history_author(
    author: Option<&serde_json::Value>,
) -> (Option<String>, Option<String>, bool) {
    let author_id = trust_context::non_empty_str(author.and_then(|a| a.get("id")));
    let author_name = trust_context::non_empty_str(author.and_then(|a| a.get("global_name")))
        .or_else(|| trust_context::non_empty_str(author.and_then(|a| a.get("username"))));
    let author_is_bot = author
        .and_then(|a| a.get("bot"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    (author_id, author_name, author_is_bot)
}

pub(super) fn discord_history_message_is_non_conversational(
    message: &DiscordHistoryMessage,
    non_conversational_ids: &BTreeSet<String>,
) -> bool {
    let id = message.id.trim();
    (!id.is_empty() && non_conversational_ids.contains(id))
        || discord_looks_like_non_conversational_history_message(&message.content)
}

#[cfg(test)]
pub(super) fn discord_history_line(
    message: &DiscordHistoryMessage,
    include_other_bots: bool,
    non_conversational_ids: &BTreeSet<String>,
) -> Option<String> {
    trust_context::discord_history_line_with_trust(
        message,
        include_other_bots,
        non_conversational_ids,
        &DiscordContextTrustPolicy::default(),
        None,
    )
    .map(|(line, _)| line)
}

pub fn discord_format_channel_context(
    primary_newest_first: &[DiscordHistoryMessage],
    reply_newest_first: &[DiscordHistoryMessage],
    include_other_bots: bool,
    reply_target_id: Option<&str>,
    non_conversational_ids: &BTreeSet<String>,
) -> String {
    discord_format_channel_context_with_trust(
        primary_newest_first,
        reply_newest_first,
        include_other_bots,
        reply_target_id,
        non_conversational_ids,
        &DiscordContextTrustPolicy::default(),
        None,
    )
}

pub fn discord_should_fetch_channel_context(
    require_mention: bool,
    is_free_channel: bool,
    in_bot_thread: bool,
    context: &DiscordChannelContext,
    auto_threaded_channel: bool,
) -> bool {
    if context.is_dm || auto_threaded_channel {
        return false;
    }
    let has_mention_gap = require_mention && !is_free_channel && !in_bot_thread;
    has_mention_gap || context.is_thread || context.is_reply
}

/// Parse Discord reaction lifecycle opt-in values. Default is enabled.
pub fn discord_reactions_enabled_from_raw(raw: Option<&str>) -> bool {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(value) => parse_allowed_mention_bool(value, true),
        None => true,
    }
}
