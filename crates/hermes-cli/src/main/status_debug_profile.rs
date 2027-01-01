// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[path = "status_debug_profile/debug_cmd.rs"]
mod debug_cmd;
#[path = "debug_redaction.rs"]
mod debug_redaction;
#[path = "profile_export.rs"]
mod profile_export;
#[path = "status_debug_profile/profile_ops.rs"]
mod profile_ops;
#[path = "status_debug_profile/platform/mod.rs"]
mod profile_platform;
#[path = "status_debug_profile/profile_store.rs"]
mod profile_store;
#[path = "status_debug_profile/status_logs.rs"]
mod status_logs;

use debug_cmd::*;
use profile_ops::*;
use profile_platform::*;
#[cfg(test)]
use profile_store::*;
use status_logs::*;

#[cfg(test)]
#[cfg(any(coverage, feature = "coverage-gen"))]
#[path = "status_debug_profile_coverage_gen.rs"]
mod coverage_gen_main_status_debug_profile;
