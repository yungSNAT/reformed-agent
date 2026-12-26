// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

impl PlatformAccessPolicy {
    pub(super) fn has_allowlist(&self) -> bool {
        !self.allowed_users.is_empty() || !self.admin_users.is_empty()
    }

    fn has_any_access_configuration(&self) -> bool {
        self.has_allowlist()
            || !self.allowed_channels.is_empty()
            || !self.authorized_group_chats.is_empty()
    }

    pub(super) fn fail_closed_default_warning(&self, platform: &str) -> Option<String> {
        if self.group_mode != GroupAccessMode::Allowlist || self.has_any_access_configuration() {
            return None;
        }
        if platform.eq_ignore_ascii_case("discord") {
            return Some(
                "Discord messages are being denied because no allowlist is configured. Set \
                 DISCORD_ALLOWED_USERS, DISCORD_ALLOWED_ROLES, or DISCORD_ALLOWED_CHANNELS, \
                 or set DISCORD_ALLOW_ALL_USERS=true for open access."
                    .to_string(),
            );
        }

        let platform = platform.trim().to_ascii_lowercase();
        Some(format!(
            "{platform} group messages are being denied because no allowed users or chats are \
             configured. In config.yaml, in the block that already holds your {platform} settings \
             (or platforms.{platform} if there is none), list user IDs in allow_from, or set \
             group_policy to open to let every group member use the agent. A platforms.{platform} \
             entry replaces a root-level {platform} block instead of merging with it. Keys under \
             a nested extra or under gateway.platforms are not read. Then restart the gateway."
        ))
    }

    pub(super) fn user_matches_any(user_id: &str, set: &HashSet<String>) -> bool {
        let candidate = user_id.trim();
        if candidate.is_empty() {
            return false;
        }
        let candidate_no_at = candidate.strip_prefix('@').unwrap_or(candidate);
        set.iter().any(|entry| {
            let allowed = entry.trim();
            if allowed.is_empty() {
                return false;
            }
            if allowed == "*" {
                return true;
            }
            let allowed_no_at = allowed.strip_prefix('@').unwrap_or(allowed);
            allowed.eq_ignore_ascii_case(candidate)
                || allowed.eq_ignore_ascii_case(candidate_no_at)
                || allowed_no_at.eq_ignore_ascii_case(candidate)
                || allowed_no_at.eq_ignore_ascii_case(candidate_no_at)
        })
    }

    pub fn is_user_allowed(&self, user_id: &str) -> bool {
        Self::user_matches_any(user_id, &self.admin_users)
            || Self::user_matches_any(user_id, &self.allowed_users)
    }

    fn channel_matches_any(channel_id: &str, set: &HashSet<String>) -> bool {
        let candidate = channel_id.trim();
        if candidate.is_empty() {
            return false;
        }
        set.iter().any(|entry| {
            let allowed = entry.trim();
            allowed == "*" || allowed.eq_ignore_ascii_case(candidate)
        })
    }

    pub(super) fn is_channel_allowed(&self, channel_id: &str) -> bool {
        self.allowed_channels.is_empty()
            || Self::channel_matches_any(channel_id, &self.allowed_channels)
    }

    pub(super) fn is_channel_ignored(&self, channel_id: &str) -> bool {
        Self::channel_matches_any(channel_id, &self.ignored_channels)
    }

    pub fn is_group_chat_authorized(&self, channel_id: &str) -> bool {
        Self::channel_matches_any(channel_id, &self.authorized_group_chats)
    }

    pub(super) fn allows_sender_without_user_allowlist(
        &self,
        incoming: &IncomingMessage,
        sender: IncomingSender,
    ) -> bool {
        incoming.platform.eq_ignore_ascii_case("discord")
            && sender.is_bot
            && self.bot_sender_bypasses_allowlist
    }
}
