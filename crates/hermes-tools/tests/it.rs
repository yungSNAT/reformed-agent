// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Consolidated integration test binary for `hermes-tools`.
//!
//! Keeps thread-safe integration suites in one linked binary instead of 15
//! separate binaries whilst leaving env-mutating, global-state-mutating and
//! self-re-execing suites standalone.

#[allow(dead_code)]
#[path = "memory_common/mod.rs"]
mod memory_common;

#[path = "circuit_breaker_hardening.rs"]
mod circuit_breaker_hardening;
#[path = "contract_process_registry_and_clarify.rs"]
mod contract_process_registry_and_clarify;
#[path = "memory_hardening_regression.rs"]
mod memory_hardening_regression;
#[path = "memory_provenance_edges.rs"]
mod memory_provenance_edges;
#[path = "memory_provenance_scope.rs"]
mod memory_provenance_scope;
#[path = "project_workspace_contract.rs"]
mod project_workspace_contract;
#[path = "prop_dispatch_json.rs"]
mod prop_dispatch_json;
#[path = "prop_registry.rs"]
mod prop_registry;
#[path = "prop_ssrf.rs"]
mod prop_ssrf;
#[path = "prop_toolset_cycle.rs"]
mod prop_toolset_cycle;
#[path = "prop_toolset_resolve.rs"]
mod prop_toolset_resolve;
#[path = "terminal_and_credential_parity.rs"]
mod terminal_and_credential_parity;
#[path = "timestamp_form.rs"]
mod timestamp_form;
#[path = "todo_persistence.rs"]
mod todo_persistence;
#[path = "upstream_core_tool_contracts.rs"]
mod upstream_core_tool_contracts;

#[test]
fn all_tests_dir_files_are_wired() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest =
        std::fs::read_to_string(manifest_dir.join("Cargo.toml")).expect("read Cargo.toml");
    let mut wired = Vec::new();
    let mut in_test = false;
    for line in manifest.lines().map(str::trim) {
        if line == "[[test]]" {
            in_test = true;
        } else if line.starts_with('[') {
            in_test = false;
        } else if let Some(name) = line
            .strip_prefix("name = \"")
            .and_then(|s| s.strip_suffix('"'))
            .filter(|_| in_test)
        {
            wired.push(format!("{name}.rs"));
        }
    }
    let it_src =
        std::fs::read_to_string(manifest_dir.join("tests/it.rs")).expect("read tests/it.rs");
    for line in it_src.lines().map(str::trim) {
        if let Some(path) = line
            .strip_prefix("#[path = \"")
            .and_then(|s| s.strip_suffix("\"]"))
            .filter(|p| !p.contains('/'))
        {
            wired.push(path.to_owned());
        }
    }
    let mut actual = Vec::new();
    for entry in std::fs::read_dir(manifest_dir.join("tests")).expect("read tests dir") {
        let entry = entry.expect("read tests entry");
        let name = entry
            .file_name()
            .into_string()
            .expect("utf-8 test filename");
        if entry.file_type().expect("entry file type").is_file() && name.ends_with(".rs") {
            actual.push(name);
        }
    }
    wired.sort();
    actual.sort();
    assert_eq!(
        actual, wired,
        "wire every crates/hermes-tools/tests/*.rs exactly once in Cargo.toml or tests/it.rs"
    );
}
