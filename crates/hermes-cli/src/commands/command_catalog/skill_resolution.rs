// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

include!("skill_resolution/tap_resolution.rs");
include!("skill_resolution/marketplace_sources.rs");
include!("skill_resolution/install_bootstrap.rs");
include!("skill_resolution/tap_storage.rs");
include!("skill_resolution/completions.rs");

#[cfg(test)]
#[path = "skill_resolution/http_bounds_tests.rs"]
mod skill_resolution_sec_tests;

#[cfg(all(test, unix))]
#[path = "skill_resolution/bootstrap_exec_tests.rs"]
mod skill_bootstrap_exec_tests;
