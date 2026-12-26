// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! What a tool can learn of the agent that called it.

use hermes_core::traits::{tool_call_forbids_cloud, with_tool_call_cloud_forbidden};

#[test]
fn a_tool_call_carries_the_cloud_rule_of_its_agent() {
    for forbidden in [true, false] {
        let seen = with_tool_call_cloud_forbidden(forbidden, tool_call_forbids_cloud);
        assert_eq!(seen, forbidden);
    }
    assert!(
        !tool_call_forbids_cloud(),
        "a call outside an agent has no mark"
    );
}
