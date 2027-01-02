// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Consolidated integration test binary for `hermes-cli`.
//!
//! Keeps process-isolated integration suites in one linked binary instead of
//! 38 separate binaries whilst leaving env-mutating, self-re-execing,
//! `harness = false` and explicitly named CI `--test` targets standalone.

#![allow(clippy::duplicate_mod)]

#[path = "cli_audit_verify_ledger.rs"]
mod cli_audit_verify_ledger;
#[path = "cli_auth_login.rs"]
mod cli_auth_login;
#[path = "cli_auth_nous.rs"]
mod cli_auth_nous;
#[path = "cli_auth_oneshot.rs"]
mod cli_auth_oneshot;
#[path = "cli_auth_platforms.rs"]
mod cli_auth_platforms;
#[path = "cli_auth_verify.rs"]
mod cli_auth_verify;
#[path = "cli_bench.rs"]
mod cli_bench;
#[path = "cli_category_skills.rs"]
mod cli_category_skills;
#[path = "cli_config_show.rs"]
mod cli_config_show;
#[path = "cli_credential_store.rs"]
mod cli_credential_store;
#[path = "cli_debug_share.rs"]
mod cli_debug_share;
#[path = "cli_default_request.rs"]
mod cli_default_request;
#[path = "cli_local_diagnostics.rs"]
mod cli_local_diagnostics;
#[path = "cli_local_diff.rs"]
mod cli_local_diff;
#[path = "cli_offline_dispatch.rs"]
mod cli_offline_dispatch;
#[path = "cli_pair_alias.rs"]
mod cli_pair_alias;
#[path = "cli_policy.rs"]
mod cli_policy;
#[path = "cli_profile_and_diagnostics.rs"]
mod cli_profile_and_diagnostics;
#[path = "cli_provider_sign_in.rs"]
mod cli_provider_sign_in;
#[path = "cli_route_reporting.rs"]
mod cli_route_reporting;
#[path = "cli_setup.rs"]
mod cli_setup;
#[path = "cli_skills.rs"]
mod cli_skills;
#[path = "cli_teams_pipeline.rs"]
mod cli_teams_pipeline;
#[path = "cli_worktree.rs"]
mod cli_worktree;
#[path = "cloud_rule.rs"]
mod cloud_rule;
#[path = "desktop_gateway_private.rs"]
mod desktop_gateway_private;
#[path = "e2e_cli.rs"]
mod e2e_cli;
#[path = "e2e_gateway_cron_webhook.rs"]
mod e2e_gateway_cron_webhook;
#[path = "e2e_gateway_process.rs"]
mod e2e_gateway_process;
#[path = "e2e_gateway_turn.rs"]
mod e2e_gateway_turn;
#[path = "e2e_kanban.rs"]
mod e2e_kanban;
#[path = "e2e_mcp_serve.rs"]
mod e2e_mcp_serve;
#[path = "e2e_webhook_cron.rs"]
mod e2e_webhook_cron;
#[path = "earlier_home.rs"]
mod earlier_home;
#[path = "first_run_server.rs"]
mod first_run_server;
#[path = "gateway_ensure.rs"]
mod gateway_ensure;
#[path = "gateway_windows.rs"]
mod gateway_windows;
#[path = "live_model_catalogue.rs"]
mod live_model_catalogue;
#[path = "migrate_hermes.rs"]
mod migrate_hermes;
#[path = "profile_flag.rs"]
mod profile_flag;
#[path = "webapp_launcher.rs"]
mod webapp_launcher;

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
        "wire every crates/hermes-cli/tests/*.rs exactly once in Cargo.toml or tests/it.rs"
    );
}
