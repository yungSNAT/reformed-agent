// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The profile's cloud rule, `safety.cloud_escalation`, as an agent reads it.

use hermes_agent::local_policy::config_for_home;
use hermes_agent::local_policy::CloudEscalationPolicy::{self, Allow, Never};
use hermes_config::GatewayConfig;

fn settings(rule: &str) -> GatewayConfig {
    GatewayConfig {
        safety: serde_json::from_value(serde_json::json!({ "cloud_escalation": rule })).unwrap(),
        ..GatewayConfig::default()
    }
}

#[test]
fn a_rule_is_read_from_a_value_and_from_the_settings() {
    for (rule, expected) in [("allow", Allow), ("never", Never)] {
        assert_eq!(CloudEscalationPolicy::parse_value(rule), expected, "{rule}");
        let read = CloudEscalationPolicy::from_config(&settings(rule));
        assert_eq!(read, Ok(expected), "{rule}");
    }
    assert_eq!(CloudEscalationPolicy::parse_value("sometimes"), Never);
    let error = CloudEscalationPolicy::from_config(&settings("sometimes")).unwrap_err();
    assert!(error.contains("sometimes"), "{error}");
}

#[test]
fn a_chat_moved_to_a_stricter_profile_takes_its_rule() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("config.yaml");
    let path = home.path().to_str().unwrap();
    for (own, theirs, expected) in [
        ("allow", "safety: {cloud_escalation: never}", Never),
        ("allow", "safety: {cloud_escalation: [}", Never),
        ("allow", "safety: {cloud_escalation: allow}", Allow),
        ("never", "safety: {cloud_escalation: allow}", Never),
    ] {
        std::fs::write(&file, theirs).unwrap();
        let own = settings(own);
        let moved = config_for_home(&own, Some(path));
        let rule = CloudEscalationPolicy::from_config(&moved);
        assert_eq!(rule, Ok(expected), "{theirs}");
    }
}
