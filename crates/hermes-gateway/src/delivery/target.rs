//! Delivery target parsing and normalization helpers.

use std::fmt;

/// Source information used when resolving an `origin` delivery target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryOrigin {
    pub platform: String,
    pub chat_id: String,
    pub thread_id: Option<String>,
}

impl DeliveryOrigin {
    pub fn new(platform: impl Into<String>, chat_id: impl Into<String>) -> Self {
        Self {
            platform: platform.into(),
            chat_id: chat_id.into(),
            thread_id: None,
        }
    }

    pub fn with_thread(
        platform: impl Into<String>,
        chat_id: impl Into<String>,
        thread_id: impl Into<String>,
    ) -> Self {
        Self {
            platform: platform.into(),
            chat_id: chat_id.into(),
            thread_id: Some(thread_id.into()),
        }
    }
}

/// Specifies where a message should be delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryTarget {
    /// Normalized platform name (`local`, `telegram`, `discord`, ...).
    pub platform: String,
    /// Platform channel/chat identifier. `None` means the platform home target.
    pub chat_id: Option<String>,
    /// Optional thread/topic identifier for platforms that support threaded sends.
    pub thread_id: Option<String>,
    /// True when this target was parsed from `origin`.
    pub is_origin: bool,
    /// True when a chat/channel id was explicitly supplied in the target string.
    pub is_explicit: bool,
}

impl DeliveryTarget {
    pub fn local() -> Self {
        Self {
            platform: "local".to_string(),
            chat_id: None,
            thread_id: None,
            is_origin: false,
            is_explicit: false,
        }
    }

    pub fn origin_fallback() -> Self {
        Self {
            is_origin: true,
            ..Self::local()
        }
    }

    pub fn platform_home(name: impl AsRef<str>) -> Self {
        Self {
            platform: normalize_platform(name.as_ref()),
            chat_id: None,
            thread_id: None,
            is_origin: false,
            is_explicit: false,
        }
    }

    pub fn platform_chat(name: impl AsRef<str>, chat_id: impl Into<String>) -> Self {
        Self {
            platform: normalize_platform(name.as_ref()),
            chat_id: Some(chat_id.into()),
            thread_id: None,
            is_origin: false,
            is_explicit: true,
        }
    }

    pub fn platform_thread(
        name: impl AsRef<str>,
        chat_id: impl Into<String>,
        thread_id: impl Into<String>,
    ) -> Self {
        Self {
            platform: normalize_platform(name.as_ref()),
            chat_id: Some(chat_id.into()),
            thread_id: Some(thread_id.into()),
            is_origin: false,
            is_explicit: true,
        }
    }

    pub fn parse(target_str: &str) -> Self {
        Self::parse_with_origin(target_str, None)
    }

    pub fn parse_with_origin(target_str: &str, origin: Option<&DeliveryOrigin>) -> Self {
        let trimmed = target_str.trim();
        if trimmed.eq_ignore_ascii_case("origin") {
            return origin.map_or_else(Self::origin_fallback, Self::from_origin);
        }
        if trimmed.eq_ignore_ascii_case("local") || trimmed.is_empty() {
            return Self::local();
        }
        if let Some((platform_raw, rest)) = trimmed.split_once(':') {
            return Self::parse_colon_target(platform_raw, rest);
        }
        let platform = normalize_platform(trimmed);
        if is_known_platform(&platform) {
            Self::platform_home(platform)
        } else {
            Self::local()
        }
    }

    fn from_origin(origin: &DeliveryOrigin) -> Self {
        Self {
            platform: normalize_platform(&origin.platform),
            chat_id: Some(origin.chat_id.clone()),
            thread_id: origin.thread_id.clone(),
            is_origin: true,
            is_explicit: false,
        }
    }

    fn parse_colon_target(platform_raw: &str, rest: &str) -> Self {
        let platform = normalize_platform(platform_raw);
        if !is_known_platform(&platform) {
            return Self::local();
        }
        let mut parts = rest.splitn(2, ':');
        let chat_id = parts.next().map(str::trim).filter(|s| !s.is_empty());
        let thread_id = parts.next().map(str::trim).filter(|s| !s.is_empty());
        match (chat_id, thread_id) {
            (Some(chat_id), Some(thread_id)) => {
                Self::platform_thread(platform, chat_id.to_string(), thread_id.to_string())
            }
            (Some(chat_id), None) => Self::platform_chat(platform, chat_id.to_string()),
            (None, _) => Self::platform_home(platform),
        }
    }

    pub fn is_local(&self) -> bool {
        self.platform == "local"
    }

    pub fn target_label(&self) -> String {
        if self.is_origin {
            return "origin".to_string();
        }
        if self.is_local() {
            return "local".to_string();
        }
        match (&self.chat_id, &self.thread_id) {
            (Some(chat_id), Some(thread_id)) => {
                format!("{}:{}:{}", self.platform, chat_id, thread_id)
            }
            (Some(chat_id), None) => format!("{}:{}", self.platform, chat_id),
            (None, _) => self.platform.clone(),
        }
    }
}

impl fmt::Display for DeliveryTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.target_label())
    }
}

pub(super) fn normalize_platform(name: &str) -> String {
    name.trim().to_ascii_lowercase().replace('-', "_")
}

fn is_known_platform(name: &str) -> bool {
    matches!(
        name,
        "local"
            | "telegram"
            | "discord"
            | "slack"
            | "whatsapp"
            | "signal"
            | "matrix"
            | "mattermost"
            | "dingtalk"
            | "feishu"
            | "wecom"
            | "wecom_callback"
            | "weixin"
            | "qqbot"
            | "qq"
            | "bluebubbles"
            | "email"
            | "sms"
            | "homeassistant"
            | "ntfy"
            | "api_server"
            | "webhook"
    )
}

/// Parse a target string into a `DeliveryTarget`.
///
/// Supported formats:
/// - `"origin"` -> local fallback unless origin metadata is supplied
/// - `"local"` -> local queue
/// - `"telegram:12345"` -> explicit Telegram chat
/// - `"discord"` -> Discord home target
/// - `"slack:C123ABC:thread123"` -> explicit Slack channel/thread
pub fn parse_target(target_str: &str) -> DeliveryTarget {
    DeliveryTarget::parse(target_str)
}

/// Parse a target string and resolve `origin` using explicit source metadata.
pub fn parse_target_with_origin(
    target_str: &str,
    origin: Option<&DeliveryOrigin>,
) -> DeliveryTarget {
    DeliveryTarget::parse_with_origin(target_str, origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_platform_targets_are_local() {
        for (target, local, label) in [
            ("local", true, "local"),
            ("local:123", true, "local"),
            ("telegram:123", false, "telegram:123"),
        ] {
            let parsed = DeliveryTarget::parse(target);
            assert_eq!(parsed.is_local(), local, "{target}");
            assert_eq!(parsed.target_label(), label, "{target}");
        }
    }
}
