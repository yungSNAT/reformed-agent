//! Caller-scoped ownership and fail-closed fire-time authorisation for cron jobs.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::job::{DeliverConfig, DeliverTarget};
use crate::runner::CRON_HARD_DISABLED_TOOLS;
use crate::scheduler::CronError;

/// Reserved trusted ownership platform assigned only by trusted local CLI paths.
pub const LOCAL_CLI_OWNER_PLATFORM: &str = "local_cli";

/// Recorded creator ownership and concrete tool-scope snapshot for a cron job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronJobOwner {
    /// Originating platform identifier (for example `"local_cli"`, `"telegram"`, `"discord"`).
    pub platform: String,
    /// Originating chat or channel identifier for platform-originated jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    /// Originating user identifier for platform-originated jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// Concrete snapshot of canonical tool names authorised at job creation time.
    #[serde(default)]
    pub tool_scope: Vec<String>,
}

impl CronJobOwner {
    /// Construct a trusted local CLI owner with an explicit concrete tool scope.
    pub fn local_cli(tool_scope: Vec<String>) -> Self {
        Self {
            platform: LOCAL_CLI_OWNER_PLATFORM.to_string(),
            chat_id: None,
            user_id: None,
            tool_scope,
        }
    }

    /// True when this owner represents a trusted local CLI job.
    pub fn is_local_cli(&self) -> bool {
        self.platform.trim() == LOCAL_CLI_OWNER_PLATFORM
    }
}

/// Validate a job's recorded owner and compute its effective fire-time tool scope.
///
/// Fails closed when `owner` is missing (`None`), malformed, lacks a concrete
/// `tool_scope`, uses a wildcard (`*`), or attempts to deliver outside the
/// owner's authorised platform and chat boundary.
pub fn validate_and_intersect_owner(
    owner: Option<&CronJobOwner>,
    current_allowed: &HashSet<String>,
    deliver: Option<&DeliverConfig>,
) -> Result<HashSet<String>, CronError> {
    let owner = owner.ok_or_else(|| {
        CronError::InvalidJob(
            "cron job has no recorded owner; adopt or recreate it before running".to_string(),
        )
    })?;

    let platform = owner.platform.trim().to_ascii_lowercase();
    if platform.is_empty() {
        return Err(CronError::InvalidJob(
            "cron job owner platform cannot be empty".to_string(),
        ));
    }

    if platform != LOCAL_CLI_OWNER_PLATFORM {
        let has_chat = owner
            .chat_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_user = owner
            .user_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if !has_chat || !has_user {
            return Err(CronError::InvalidJob(format!(
                "cron job owner for platform '{platform}' requires non-empty chat_id and user_id"
            )));
        }
        validate_platform_delivery(&platform, owner.chat_id.as_deref(), deliver)?;
    }

    if owner.tool_scope.is_empty() {
        return Err(CronError::InvalidJob(
            "cron job owner tool_scope cannot be empty".to_string(),
        ));
    }

    let mut effective = HashSet::new();
    for raw_tool in &owner.tool_scope {
        let tool = raw_tool.trim();
        if tool.is_empty() || tool.contains('*') {
            return Err(CronError::InvalidJob(format!(
                "cron job owner tool_scope contains invalid or wildcard entry '{raw_tool}'"
            )));
        }
        if !CRON_HARD_DISABLED_TOOLS.contains(&tool) && current_allowed.contains(tool) {
            effective.insert(tool.to_string());
        }
    }

    Ok(effective)
}

fn validate_platform_delivery(
    owner_platform: &str,
    owner_chat_id: Option<&str>,
    deliver: Option<&DeliverConfig>,
) -> Result<(), CronError> {
    let Some(deliver) = deliver else {
        return Ok(());
    };
    if deliver.target != DeliverTarget::Origin {
        let target_name = deliver_target_platform_name(&deliver.target);
        if target_name != owner_platform {
            return Err(CronError::InvalidJob(format!(
                "cron job delivery target '{target_name}' exceeds owner platform '{owner_platform}'"
            )));
        }
    }
    if let Some(dest) = deliver
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let expected = owner_chat_id.map(str::trim).unwrap_or("");
        if dest != expected {
            return Err(CronError::InvalidJob(format!(
                "cron job delivery destination '{dest}' does not match owner chat_id"
            )));
        }
    }
    Ok(())
}

fn deliver_target_platform_name(target: &DeliverTarget) -> &'static str {
    match target {
        DeliverTarget::Origin => "origin",
        DeliverTarget::Local => "local",
        DeliverTarget::Telegram => "telegram",
        DeliverTarget::Discord => "discord",
        DeliverTarget::Slack => "slack",
        DeliverTarget::Email => "email",
        DeliverTarget::WhatsApp => "whatsapp",
        DeliverTarget::Signal => "signal",
        DeliverTarget::Matrix => "matrix",
        DeliverTarget::Mattermost => "mattermost",
        DeliverTarget::DingTalk => "dingtalk",
        DeliverTarget::Feishu => "feishu",
        DeliverTarget::WeCom => "wecom",
        DeliverTarget::Weixin => "weixin",
        DeliverTarget::BlueBubbles => "bluebubbles",
        DeliverTarget::Sms => "sms",
        DeliverTarget::HomeAssistant => "home_assistant",
        DeliverTarget::Ntfy => "ntfy",
    }
}

#[cfg(test)]
#[path = "owner_tests.rs"]
mod tests;
