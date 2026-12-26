// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

include!("command_ops_eval/session_eval.rs");

include!("command_ops_eval/performance_autopilot.rs");
include!("command_ops_eval/release_gates.rs");
include!("command_ops_eval/headless.rs");

#[cfg(test)]
#[path = "command_ops_eval/autopilot_guard_tests.rs"]
mod autopilot_guard_tests;
