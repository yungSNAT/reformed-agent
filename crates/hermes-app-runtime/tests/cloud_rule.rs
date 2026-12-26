// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The profile's cloud rule, `safety.cloud_escalation`, reaches each agent that is built from its
//! settings. A rule that cannot be read forbids the cloud.

use hermes_agent::local_policy::CloudEscalationPolicy::{Allow, Never};
use hermes_app_runtime::build_agent_config;
use hermes_config::GatewayConfig;

#[test]
fn an_agent_takes_the_cloud_rule_of_its_settings() {
    for (rule, expected) in [("allow", Allow), ("never", Never), ("sometimes", Never)] {
        let config = GatewayConfig {
            safety: serde_json::from_value(serde_json::json!({ "cloud_escalation": rule }))
                .unwrap(),
            ..GatewayConfig::default()
        };
        let agent = build_agent_config(&config, "ollama:model");
        assert_eq!(agent.cloud_escalation, expected, "{rule}");
    }
}
