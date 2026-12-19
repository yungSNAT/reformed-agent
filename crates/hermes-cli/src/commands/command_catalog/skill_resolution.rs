include!("skill_resolution/tap_resolution.rs");
include!("skill_resolution/marketplace_sources.rs");
include!("skill_resolution/install_bootstrap.rs");
include!("skill_resolution/tap_storage.rs");
include!("skill_resolution/completions.rs");
include!("skill_resolution/http_bounds.rs");
include!("skill_resolution/bootstrap_exec.rs");

#[cfg(test)]
#[path = "skill_resolution/http_bounds_tests.rs"]
mod skill_resolution_sec_tests;
