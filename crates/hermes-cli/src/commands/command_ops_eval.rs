// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

include!("command_ops_eval/session_eval.rs");

include!("command_ops_eval/performance_autopilot.rs");
include!("command_ops_eval/release_gates.rs");
include!("command_ops_eval/headless.rs");

#[cfg(test)]
#[path = "command_ops_eval/autopilot_guard_tests.rs"]
mod autopilot_guard_tests;
