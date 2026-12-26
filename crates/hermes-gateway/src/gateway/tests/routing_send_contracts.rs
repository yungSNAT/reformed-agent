// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use hermes_config::session::SessionConfig;
use std::sync::Mutex;

#[test]
fn command_name_resolves_only_the_first_slash_token() {
    for (text, expected) in [
        ("ordinary text", None),
        ("   / \t", None),
        ("  /STATUS\tverbose", Some("status")),
        ("/  Summary all", Some("summary")),
    ] {
        assert_eq!(Gateway::extract_command_name(text).as_deref(), expected);
    }
}

#[test]
fn command_preview_counts_characters_after_trimming() {
    let boundary = "é".repeat(60);
    assert_eq!(
        Gateway::gateway_command_preview(&format!("  {boundary}  ")),
        boundary
    );
    assert_eq!(
        Gateway::gateway_command_preview(&format!("  {boundary}x  ")),
        format!("{boundary}...")
    );
}

#[test]
fn compaction_excerpt_requires_nonempty_text_and_limits_long_messages() {
    let output_only = Message::assistant_with_tool_calls(None, Vec::new());
    let blank = Message::user(" \n\t ");
    assert!(Gateway::summarize_removed_messages(&[output_only.clone(), blank.clone()]).is_err());

    let long_message = "é".repeat(181);
    let summary = Gateway::summarize_removed_messages(&[
        output_only,
        blank,
        Message::user("workshop\n  agenda"),
        Message::assistant(long_message),
    ])
    .unwrap();
    let bullets: Vec<_> = summary.lines().skip(1).collect();
    let excerpt = format!("• assistant: {}...", "é".repeat(177));
    assert_eq!(bullets, ["• user: workshop agenda", excerpt.as_str()]);
}

#[test]
fn configuration_signature_is_stable_and_changes_with_the_model() {
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let first = Gateway::with_defaults(sessions.clone(), GatewayConfig::default());
    let same = Gateway::with_defaults(sessions.clone(), GatewayConfig::default());
    let changed = Gateway::with_defaults(
        sessions,
        GatewayConfig {
            model: Some("workshop-model".into()),
            ..GatewayConfig::default()
        },
    );

    assert_eq!(
        first.agent_config_signature(),
        same.agent_config_signature()
    );
    assert_ne!(
        first.agent_config_signature(),
        changed.agent_config_signature()
    );
}

#[tokio::test]
async fn smart_model_routing_requires_a_configured_model() {
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let missing = Gateway::with_defaults(sessions.clone(), GatewayConfig::default());
    missing
        .maybe_apply_smart_model_routing("workshop", "write a summary")
        .await;
    assert!(!missing.runtime_state.read().await.contains_key("workshop"));

    let configured = Gateway::with_defaults(
        sessions,
        GatewayConfig {
            model: Some("workshop-model".into()),
            ..GatewayConfig::default()
        },
    );
    configured
        .maybe_apply_smart_model_routing("workshop", "write a summary")
        .await;
    assert_eq!(
        configured.runtime_state.read().await["workshop"]
            .model
            .as_deref(),
        Some("workshop-model")
    );
}

fn usage_incoming(
    platform: &str,
    chat_id: &str,
    user_id: &str,
    is_dm: bool,
    text: &str,
) -> IncomingMessage {
    IncomingMessage {
        platform: platform.into(),
        chat_id: chat_id.into(),
        user_id: user_id.into(),
        text: text.into(),
        message_id: None,
        thread_id: None,
        is_dm,
    }
}

async fn usage_gateway(
    dm: DmManager,
    config_yaml: Option<&str>,
) -> (
    Gateway,
    Arc<Mutex<Vec<(String, String)>>>,
    Option<tempfile::TempDir>,
) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let (config, dir) = match config_yaml {
        Some(yaml) => {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("config.yaml");
            std::fs::write(&path, yaml).expect("write config.yaml");
            (
                GatewayConfig {
                    model_switch_config_path: Some(path.to_string_lossy().into_owned()),
                    ..GatewayConfig::default()
                },
                Some(dir),
            )
        }
        None => (GatewayConfig::default(), None),
    };
    let gw = Gateway::new(sessions, dm, config);
    for platform in ["test", "slack", "ntfy"] {
        gw.register_adapter(
            platform,
            Arc::new(super::tests::TestAdapter {
                messages: sent.clone(),
            }),
        )
        .await;
    }
    (gw, sent, dir)
}

#[tokio::test]
async fn private_account_usage_config_reads_flag_and_fails_open() {
    let (no_path, _, _) = usage_gateway(DmManager::with_pair_behavior(), None).await;
    assert!(!no_path.private_account_usage_enabled().await);

    let (enabled, _, _dir1) = usage_gateway(
        DmManager::with_pair_behavior(),
        Some("privacy:\n  private_account_usage: true\n"),
    )
    .await;
    assert!(enabled.private_account_usage_enabled().await);

    let (disabled, _, _dir2) = usage_gateway(
        DmManager::with_pair_behavior(),
        Some("privacy:\n  private_account_usage: false\n"),
    )
    .await;
    assert!(!disabled.private_account_usage_enabled().await);

    let (malformed, _, _dir3) =
        usage_gateway(DmManager::with_pair_behavior(), Some("privacy: [bad")).await;
    assert!(!malformed.private_account_usage_enabled().await);

    let (absent_key, _, _dir4) =
        usage_gateway(DmManager::with_pair_behavior(), Some("model: fixture\n")).await;
    assert!(!absent_key.private_account_usage_enabled().await);
}

#[tokio::test]
async fn private_owner_chat_enforces_dm_nonempty_user_and_admin_policy() {
    let mut dm_no_admins = DmManager::with_pair_behavior();
    dm_no_admins.authorize_user("alice");
    let (gw_open, _, _) = usage_gateway(dm_no_admins, None).await;
    // Without configured admins, any allowed user in a 1:1 DM is the owner.
    assert!(
        gw_open
            .is_private_owner_chat(&usage_incoming("test", "dm-1", "alice", true, "/usage"))
            .await
    );
    // Group chats, Slack group DMs (mpim), broadcast transports and blank user IDs fail closed.
    for denied in [
        usage_incoming("test", "grp-1", "alice", false, "/usage"),
        usage_incoming("slack", "G0MPIM", "alice", true, "/usage"),
        usage_incoming("ntfy", "topic-1", "alice", true, "/usage"),
        usage_incoming("test", "dm-1", "   ", true, "/usage"),
    ] {
        assert!(!gw_open.is_private_owner_chat(&denied).await);
    }
    assert!(
        gw_open
            .is_private_owner_chat(&usage_incoming("slack", "D01234", "alice", true, "/usage"))
            .await
    );

    // When global or platform admins exist, only admins count as owner.
    let mut dm_with_admin = DmManager::with_pair_behavior();
    dm_with_admin.authorize_user("member");
    dm_with_admin.authorize_user("plat-admin");
    dm_with_admin.add_admin("global-admin");
    let (gw_admin, _, _) = usage_gateway(dm_with_admin, None).await;
    let mut policies = HashMap::new();
    policies.insert(
        "test".to_string(),
        PlatformAccessPolicy {
            admin_users: ["plat-admin".to_string()].into(),
            ..PlatformAccessPolicy::default()
        },
    );
    gw_admin.set_platform_access_policies(policies).await;

    assert!(
        !gw_admin
            .is_private_owner_chat(&usage_incoming("test", "dm-m", "member", true, "/usage"))
            .await
    );
    assert!(
        gw_admin
            .is_private_owner_chat(&usage_incoming(
                "test",
                "dm-g",
                "global-admin",
                true,
                "/usage"
            ))
            .await
    );
    assert!(
        gw_admin
            .is_private_owner_chat(&usage_incoming(
                "test",
                "dm-p",
                "plat-admin",
                true,
                "/usage"
            ))
            .await
    );
    assert!(
        !gw_admin
            .is_private_owner_chat(&usage_incoming(
                "test",
                "grp-g",
                "global-admin",
                false,
                "/usage"
            ))
            .await
    );

    // Cross-platform admin isolation: if platform A configures admin_users (with empty
    // global admins), a non-owner DM on platform B must NOT be treated as the owner.
    let mut dm_multi = DmManager::with_pair_behavior();
    dm_multi.authorize_user("slack-guest");
    dm_multi.authorize_user("tg-owner");
    let (gw_multi, _, _) = usage_gateway(dm_multi, None).await;
    let mut multi_policies = HashMap::new();
    multi_policies.insert(
        "telegram".to_string(),
        PlatformAccessPolicy {
            admin_users: ["tg-owner".to_string()].into(),
            ..PlatformAccessPolicy::default()
        },
    );
    multi_policies.insert(
        "slack".to_string(),
        PlatformAccessPolicy {
            allowed_users: ["slack-guest".to_string()].into(),
            ..PlatformAccessPolicy::default()
        },
    );
    gw_multi.set_platform_access_policies(multi_policies).await;
    assert!(
        !gw_multi
            .is_private_owner_chat(&usage_incoming(
                "slack",
                "D0GUEST",
                "slack-guest",
                true,
                "/usage"
            ))
            .await
    );
    assert!(
        gw_multi
            .is_private_owner_chat(&usage_incoming(
                "telegram", "tg-dm", "tg-owner", true, "/usage"
            ))
            .await
    );
}

#[tokio::test]
async fn usage_and_cost_withhold_account_credits_in_shared_chats_when_opted_in() {
    let mut dm = DmManager::with_pair_behavior();
    dm.authorize_user("member");
    dm.add_admin("owner");
    let (gw, sent, _dir) =
        usage_gateway(dm, Some("privacy:\n  private_account_usage: true\n")).await;

    // Withheld path must never even invoke the credits loader.
    let mut loader_called = false;
    let withheld = gw
        .build_usage_text_with_credits("test:grp:owner", true, false, || {
            loader_called = true;
            vec!["Nous credits: $12.00".to_string()]
        })
        .await;
    assert!(!loader_called);
    assert!(withheld.contains("📊 Usage"));
    assert!(!withheld.contains("Nous credits"));
    assert!(withheld.contains("shown only to the owner in a private chat"));
    assert!(withheld.contains("Send /usage to me in a direct message"));

    // Allowed path renders credits when available.
    let allowed = gw
        .build_usage_text_with_credits("test:dm:owner", true, true, || {
            vec!["Nous credits: $12.00".to_string()]
        })
        .await;
    assert!(allowed.contains("Nous credits: $12.00"));
    assert!(!allowed.contains("shown only to the owner"));

    // Opted-in owner DM with no reported credits shows unknown-provider notice.
    let unknown_default = gw
        .build_usage_text_with_credits("test:dm:owner", true, true, Vec::new)
        .await;
    assert!(unknown_default.contains("Account usage: unknown (? did not report"));

    gw.runtime_state.write().await.insert(
        "test:dm:owner".to_string(),
        SessionRuntimeState {
            provider: Some("custom-provider".to_string()),
            ..Default::default()
        },
    );
    let unknown_named = gw
        .build_usage_text_with_credits("test:dm:owner", true, true, Vec::new)
        .await;
    assert!(unknown_named.contains("Account usage: unknown (custom-provider did not report"));

    // End-to-end slash dispatch for both /usage and /cost.
    for cmd in ["/usage", "/cost"] {
        let shared = usage_incoming("test", "grp-shared", "owner", false, cmd);
        gw.route_message(&shared).await.expect("route shared");
        let reply = sent.lock().unwrap().last().unwrap().1.clone();
        assert!(reply.contains("📊 Usage"), "{cmd}: {reply}");
        assert!(
            reply.contains("shown only to the owner in a private chat"),
            "{cmd}: {reply}"
        );
        assert!(!reply.contains("Nous credits"), "{cmd}: {reply}");

        let member_dm = usage_incoming("test", "dm-member", "member", true, cmd);
        gw.route_message(&member_dm).await.expect("route member dm");
        let reply = sent.lock().unwrap().last().unwrap().1.clone();
        assert!(
            reply.contains("shown only to the owner in a private chat"),
            "{cmd}: {reply}"
        );

        let owner_dm = usage_incoming("test", "dm-owner", "owner", true, cmd);
        gw.route_message(&owner_dm).await.expect("route owner dm");
        let reply = sent.lock().unwrap().last().unwrap().1.clone();
        assert!(reply.contains("📊 Usage"), "{cmd}: {reply}");
        assert!(
            !reply.contains("shown only to the owner in a private chat"),
            "{cmd}: {reply}"
        );
    }

    // Opt-out (default false) never withholds with the private-chat pointer.
    let mut dm_default = DmManager::with_pair_behavior();
    dm_default.authorize_user("member");
    let (gw_default, sent_default, _) = usage_gateway(dm_default, None).await;
    gw_default
        .route_message(&usage_incoming("test", "grp-1", "member", false, "/usage"))
        .await
        .expect("route default");
    let default_reply = sent_default.lock().unwrap().last().unwrap().1.clone();
    assert!(default_reply.contains("📊 Usage"));
    assert!(!default_reply.contains("shown only to the owner"));
}

#[tokio::test]
async fn a_reply_without_attachments_keeps_its_layout() {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let gateway = Gateway::with_defaults(sessions, GatewayConfig::default());
    let adapter = Arc::new(super::tests::TestAdapter {
        messages: messages.clone(),
    });
    gateway.register_adapter("test", adapter).await;

    let code = "Try this:\n```python\ndef f():\n    a = 1\n    \n    return a\n```\n";
    for (text, expected) in [
        (code, code),
        ("A\r\n\r\nB", "A\r\n\r\nB"),
        (
            "[[audio_as_voice]]\nSteps:\n- one\n  - two",
            "Steps:\n- one\n  - two",
        ),
    ] {
        gateway
            .send_message("test", "chat1", text, None)
            .await
            .unwrap();
        assert_eq!(messages.lock().unwrap().last().unwrap().1, expected);
    }
}
