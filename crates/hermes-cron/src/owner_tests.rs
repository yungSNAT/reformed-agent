use std::collections::HashSet;

use super::*;
use crate::job::{CronJob, DeliverConfig, DeliverTarget};

fn allowed(names: &[&str]) -> HashSet<String> {
    names.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn missing_or_malformed_owner_fails_closed() {
    let cur = allowed(&["read_file", "web_search"]);

    let err = validate_and_intersect_owner(None, &cur, None).unwrap_err();
    assert!(err.to_string().contains("no recorded owner"));

    let empty_platform = CronJobOwner {
        platform: "   ".to_string(),
        chat_id: None,
        user_id: None,
        tool_scope: vec!["read_file".to_string()],
    };
    assert!(validate_and_intersect_owner(Some(&empty_platform), &cur, None).is_err());

    let missing_ids = CronJobOwner {
        platform: "telegram".to_string(),
        chat_id: Some("123".to_string()),
        user_id: None,
        tool_scope: vec!["read_file".to_string()],
    };
    assert!(validate_and_intersect_owner(Some(&missing_ids), &cur, None).is_err());

    let empty_scope = CronJobOwner::local_cli(vec![]);
    assert!(validate_and_intersect_owner(Some(&empty_scope), &cur, None).is_err());

    let wildcard_scope = CronJobOwner::local_cli(vec!["*".to_string()]);
    assert!(validate_and_intersect_owner(Some(&wildcard_scope), &cur, None).is_err());
}

#[test]
fn fire_time_intersection_and_hard_disabled_tools_are_enforced() {
    let owner = CronJobOwner::local_cli(vec![
        "read_file".to_string(),
        "web_search".to_string(),
        "cronjob".to_string(),
        "revoked_tool".to_string(),
    ]);
    assert!(owner.is_local_cli());
    let cur = allowed(&["read_file", "cronjob", "newly_added_tool"]);

    let effective = validate_and_intersect_owner(Some(&owner), &cur, None).unwrap();
    assert_eq!(effective, allowed(&["read_file"]));
}

#[test]
fn platform_delivery_boundary_blocks_cross_platform_and_chat_override() {
    let owner = CronJobOwner {
        platform: "telegram".to_string(),
        chat_id: Some("chat-123".to_string()),
        user_id: Some("user-456".to_string()),
        tool_scope: vec!["read_file".to_string()],
    };
    assert!(!owner.is_local_cli());
    let cur = allowed(&["read_file"]);

    // Origin and same-platform same-chat delivery succeed.
    assert!(validate_and_intersect_owner(
        Some(&owner),
        &cur,
        Some(&DeliverConfig {
            target: DeliverTarget::Origin,
            platform: None,
        }),
    )
    .is_ok());
    assert!(validate_and_intersect_owner(
        Some(&owner),
        &cur,
        Some(&DeliverConfig {
            target: DeliverTarget::Telegram,
            platform: Some("chat-123".to_string()),
        }),
    )
    .is_ok());

    // Cross-platform delivery is rejected.
    let cross = validate_and_intersect_owner(
        Some(&owner),
        &cur,
        Some(&DeliverConfig {
            target: DeliverTarget::Discord,
            platform: Some("chat-123".to_string()),
        }),
    )
    .unwrap_err();
    assert!(cross.to_string().contains("exceeds owner platform"));

    // Same platform with hijacked chat_id is rejected.
    let hijack = validate_and_intersect_owner(
        Some(&owner),
        &cur,
        Some(&DeliverConfig {
            target: DeliverTarget::Telegram,
            platform: Some("chat-999".to_string()),
        }),
    )
    .unwrap_err();
    assert!(hijack.to_string().contains("does not match owner chat_id"));
}

#[test]
fn legacy_cron_job_deserializes_with_none_owner_and_platform_names_cover_all_targets() {
    let job = CronJob::new("0 9 * * *", "check status");
    assert!(job.owner.is_none());
    let json = serde_json::to_string(&job).unwrap();
    assert!(!json.contains("\"owner\""));
    let parsed: CronJob = serde_json::from_str(&json).unwrap();
    assert!(parsed.owner.is_none());

    let owned = job.with_owner(CronJobOwner::local_cli(vec!["read_file".to_string()]));
    assert!(owned.owner.is_some());

    let targets = [
        (DeliverTarget::Origin, "origin"),
        (DeliverTarget::Local, "local"),
        (DeliverTarget::Telegram, "telegram"),
        (DeliverTarget::Discord, "discord"),
        (DeliverTarget::Slack, "slack"),
        (DeliverTarget::Email, "email"),
        (DeliverTarget::WhatsApp, "whatsapp"),
        (DeliverTarget::Signal, "signal"),
        (DeliverTarget::Matrix, "matrix"),
        (DeliverTarget::Mattermost, "mattermost"),
        (DeliverTarget::DingTalk, "dingtalk"),
        (DeliverTarget::Feishu, "feishu"),
        (DeliverTarget::WeCom, "wecom"),
        (DeliverTarget::Weixin, "weixin"),
        (DeliverTarget::BlueBubbles, "bluebubbles"),
        (DeliverTarget::Sms, "sms"),
        (DeliverTarget::HomeAssistant, "home_assistant"),
        (DeliverTarget::Ntfy, "ntfy"),
    ];
    for (target, expected) in targets {
        assert_eq!(deliver_target_platform_name(&target), expected);
    }
}
