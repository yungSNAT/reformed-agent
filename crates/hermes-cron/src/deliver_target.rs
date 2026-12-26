// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The places a cron job can deliver its results to, and their names.

use serde::{Deserialize, Serialize};

/// Target platform for delivering cron job results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliverTarget {
    /// Return results to the origin (caller).
    Origin,
    /// Deliver locally (e.g. write to file, log).
    Local,
    /// Deliver into the durable owner-scoped profile Inbox.
    Inbox,
    /// Deliver via Telegram.
    Telegram,
    /// Deliver via Discord.
    Discord,
    /// Deliver via Slack.
    Slack,
    /// Deliver via Email.
    Email,
    /// Deliver via WhatsApp.
    WhatsApp,
    /// Deliver via Meta's WhatsApp Cloud API, which is separate from [`Self::WhatsApp`].
    #[serde(rename = "whatsapp_cloud")]
    WhatsAppCloud,
    /// Deliver via Signal.
    Signal,
    /// Deliver via Matrix.
    Matrix,
    /// Deliver via Mattermost.
    Mattermost,
    /// Deliver via Google Chat.
    GoogleChat,
    /// Deliver via LINE.
    Line,
    /// Deliver via IRC.
    Irc,
    /// Deliver via DingTalk.
    DingTalk,
    /// Deliver via Feishu.
    Feishu,
    /// Deliver via WeCom.
    WeCom,
    /// Deliver via WeChat.
    Weixin,
    /// Deliver via BlueBubbles (iMessage).
    BlueBubbles,
    /// Deliver via SMS.
    Sms,
    /// Deliver via Home Assistant.
    HomeAssistant,
    /// Deliver via ntfy push notifications.
    Ntfy,
}

impl DeliverTarget {
    const ALL: [Self; 23] = [
        Self::Origin,
        Self::Local,
        Self::Inbox,
        Self::Telegram,
        Self::Discord,
        Self::Slack,
        Self::Email,
        Self::WhatsApp,
        Self::WhatsAppCloud,
        Self::Signal,
        Self::Matrix,
        Self::Mattermost,
        Self::GoogleChat,
        Self::Line,
        Self::Irc,
        Self::DingTalk,
        Self::Feishu,
        Self::WeCom,
        Self::Weixin,
        Self::BlueBubbles,
        Self::Sms,
        Self::HomeAssistant,
        Self::Ntfy,
    ];

    /// The name that users type. For a platform, it is also the name of the gateway adapter.
    ///
    /// Saved jobs use the serde name, which differs for some targets.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Origin => "origin",
            Self::Local => "local",
            Self::Inbox => "inbox",
            Self::Telegram => "telegram",
            Self::Discord => "discord",
            Self::Slack => "slack",
            Self::Email => "email",
            Self::WhatsApp => "whatsapp",
            Self::WhatsAppCloud => "whatsapp_cloud",
            Self::Signal => "signal",
            Self::Matrix => "matrix",
            Self::Mattermost => "mattermost",
            Self::GoogleChat => "google_chat",
            Self::Line => "line",
            Self::Irc => "irc",
            Self::DingTalk => "dingtalk",
            Self::Feishu => "feishu",
            Self::WeCom => "wecom",
            Self::Weixin => "weixin",
            Self::BlueBubbles => "bluebubbles",
            Self::Sms => "sms",
            Self::HomeAssistant => "homeassistant",
            Self::Ntfy => "ntfy",
        }
    }

    /// Find the target with exactly this [`name`](Self::name).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|target| target.name() == name)
    }
}

#[cfg(test)]
mod tests {
    use super::DeliverTarget;
    use serde_json::json;

    /// Each target's name and its name in saved jobs, in the order of `DeliverTarget::ALL`.
    const NAMES: [(&str, &str); 23] = [
        ("origin", "origin"),
        ("local", "local"),
        ("inbox", "inbox"),
        ("telegram", "telegram"),
        ("discord", "discord"),
        ("slack", "slack"),
        ("email", "email"),
        ("whatsapp", "whats_app"),
        ("whatsapp_cloud", "whatsapp_cloud"),
        ("signal", "signal"),
        ("matrix", "matrix"),
        ("mattermost", "mattermost"),
        ("google_chat", "google_chat"),
        ("line", "line"),
        ("irc", "irc"),
        ("dingtalk", "ding_talk"),
        ("feishu", "feishu"),
        ("wecom", "we_com"),
        ("weixin", "weixin"),
        ("bluebubbles", "blue_bubbles"),
        ("sms", "sms"),
        ("homeassistant", "home_assistant"),
        ("ntfy", "ntfy"),
    ];

    #[test]
    fn every_target_is_found_by_name_and_keeps_its_saved_name() {
        for (target, (name, saved)) in DeliverTarget::ALL.into_iter().zip(NAMES) {
            assert_eq!(target.name(), name);
            assert_eq!(DeliverTarget::from_name(name), Some(target.clone()));
            assert_eq!(serde_json::to_value(&target).unwrap(), json!(saved));
            let loaded: DeliverTarget = serde_json::from_value(json!(saved)).unwrap();
            assert_eq!(loaded, target);
        }
    }

    #[test]
    fn unknown_names_are_refused() {
        for name in ["", "Google_Chat", "whats_app_cloud", "carrier_pigeon"] {
            assert_eq!(DeliverTarget::from_name(name), None, "{name}");
            assert!(serde_json::from_value::<DeliverTarget>(json!(name)).is_err());
        }
    }
}
