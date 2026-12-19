use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use hermes_tools::approval::{ApprovalChoice, GatewayApprovalRequest};
use serde_json::json;
use wiremock::matchers::body_partial_json;

use super::*;

mod adapter_rest_tests;
mod card_tests;
mod e2e_callback_tests;
mod store_callback_tests;
mod trust_context_tests;

pub(super) fn approval_request(
    request_id: &str,
    session_key: &str,
    command: &str,
    description: &str,
    allow_permanent: bool,
) -> GatewayApprovalRequest {
    GatewayApprovalRequest {
        request_id: request_id.to_string(),
        session_key: session_key.to_string(),
        command: command.to_string(),
        description: description.to_string(),
        pattern_key: "fixture-pattern".to_string(),
        pattern_keys: vec!["fixture-pattern".to_string()],
        allow_permanent,
    }
}

pub(super) fn loopback_adapter(server: &MockServer, app_id: Option<&str>) -> DiscordAdapter {
    let mut cfg = test_config();
    cfg.api_base_url = Some(server.uri());
    cfg.application_id = app_id.map(str::to_string);
    let mut adapter = DiscordAdapter::new(cfg).expect("adapter should build for mock server");
    adapter.client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("loopback http client should build");
    adapter
}

pub(super) fn policy_with_users(users: &[&str]) -> DiscordInteractionAuthPolicy {
    DiscordInteractionAuthPolicy {
        allowed_user_ids: users.iter().map(|id| (*id).to_string()).collect(),
        ..DiscordInteractionAuthPolicy::default()
    }
}

pub(super) fn policy_with_roles(roles: &[&str]) -> DiscordInteractionAuthPolicy {
    DiscordInteractionAuthPolicy {
        allowed_role_ids: roles.iter().map(|id| (*id).to_string()).collect(),
        ..DiscordInteractionAuthPolicy::default()
    }
}

pub(super) fn component_interaction(
    id: &str,
    app_id: &str,
    channel_id: &str,
    message_id: &str,
    user_id: &str,
    custom_id: &str,
) -> InteractionData {
    InteractionData {
        id: id.to_string(),
        application_id: app_id.to_string(),
        interaction_type: 3,
        token: format!("tok-{id}"),
        channel_id: Some(channel_id.to_string()),
        guild_id: Some("guild-1".to_string()),
        user_id: Some(user_id.to_string()),
        user_is_bot: false,
        member_role_ids: Vec::new(),
        command_name: None,
        command_options: Vec::new(),
        custom_id: Some(custom_id.to_string()),
        component_type: Some(2),
        message_id: Some(message_id.to_string()),
        message_channel_id: Some(channel_id.to_string()),
        message_author_id: Some("bot-self".to_string()),
    }
}
