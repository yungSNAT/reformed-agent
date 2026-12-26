// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::ffi::OsString;
use std::time::Duration;

use tokio::sync::Mutex;

use super::{
    apply_gcloud_env_from, gcloud_config_project_cmd, gcloud_config_project_with,
    is_allowed_gcloud_env_key, scrubbed_gcloud_env,
};

static GCLOUD_TEST_ENV_LOCK: Mutex<()> = Mutex::const_new(());

struct VertexGcloudEnvGuard<const N: usize>([(&'static str, Option<OsString>); N]);

impl<const N: usize> Drop for VertexGcloudEnvGuard<N> {
    fn drop(&mut self) {
        for (var, saved) in self.0.iter().rev() {
            match saved {
                Some(original) => std::env::set_var(var, original),
                None => std::env::remove_var(var),
            }
        }
    }
}

fn install_vertex_env_overrides<const N: usize>(
    overrides: [(&'static str, &str); N],
) -> VertexGcloudEnvGuard<N> {
    VertexGcloudEnvGuard(overrides.map(|(var, next)| {
        let saved = std::env::var_os(var);
        std::env::set_var(var, next);
        (var, saved)
    }))
}

#[cfg(windows)]
fn probe_clause_absent(key: &str) -> String {
    format!("(if defined {key} exit /b 1)")
}

#[cfg(not(windows))]
fn probe_clause_absent(key: &str) -> String {
    format!("[ -z \"${{{key}+x}}\" ] || exit 1")
}

#[cfg(windows)]
fn probe_clause_eq(key: &str, value: &str) -> String {
    format!("(if not [%{key}%]==[{value}] exit /b 2)")
}

#[cfg(not(windows))]
fn probe_clause_eq(key: &str, value: &str) -> String {
    format!("[ \"${{{key}:-}}\" = '{value}' ] || exit 2")
}

#[cfg(windows)]
fn finish_probe_args(mut clauses: Vec<String>, project: &str) -> (&'static str, Vec<String>) {
    clauses.push(format!("echo {project}"));
    ("cmd", vec!["/D".into(), "/C".into(), clauses.join(" & ")])
}

#[cfg(not(windows))]
fn finish_probe_args(mut clauses: Vec<String>, project: &str) -> (&'static str, Vec<String>) {
    clauses.push(format!("printf '%s\\n' '{project}'"));
    ("sh", vec!["-c".into(), clauses.join("; ")])
}

fn build_env_probe(
    forbidden: &[&str],
    expected: &[(&str, &str)],
    project: &str,
) -> (&'static str, Vec<String>) {
    let mut clauses: Vec<String> = forbidden.iter().map(|k| probe_clause_absent(k)).collect();
    clauses.extend(expected.iter().map(|(k, v)| probe_clause_eq(k, v)));
    finish_probe_args(clauses, project)
}

#[test]
fn gcloud_env_allowlist_accepts_google_keys_and_rejects_secrets() {
    for allowed in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "SYSTEMROOT",
        "WINDIR",
        "TMP",
        "TEMP",
        "PATHEXT",
        "LANG",
        "LC_ALL",
        "CLOUDSDK_CORE_PROJECT",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GOOGLE_CLOUD_PROJECT",
    ] {
        assert!(is_allowed_gcloud_env_key(allowed, false), "unix {allowed}");
        assert!(is_allowed_gcloud_env_key(allowed, true), "win {allowed}");
    }
    for blocked in [
        "",
        "CLOUDSDK_",
        "GOOGLE_",
        "LC_",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "MODAL_API_TOKEN",
        "GOOGLE_API_KEY",
        "GOOGLE_CHAT_ACCESS_TOKEN",
        "é_NOT_ASCII",
    ] {
        assert!(!is_allowed_gcloud_env_key(blocked, false), "unix {blocked}");
        assert!(!is_allowed_gcloud_env_key(blocked, true), "win {blocked}");
    }
}

#[test]
fn gcloud_env_allowlist_respects_case_and_filters_pairs() {
    for mixed in [
        "Path",
        "SystemRoot",
        "UserProfile",
        "cloudsdk_config",
        "google_cloud_project",
        "lc_ctype",
    ] {
        assert!(!is_allowed_gcloud_env_key(mixed, false), "unix {mixed}");
        assert!(is_allowed_gcloud_env_key(mixed, true), "win {mixed}");
    }
    assert!(!is_allowed_gcloud_env_key("google_api_key", true));

    let input = [
        ("PATH", "/usr/bin"),
        ("CLOUDSDK_CORE_PROJECT", "demo-proj"),
        ("GOOGLE_CLOUD_QUOTA_PROJECT", "quota-proj"),
        ("OPENAI_API_KEY", "dummy-openai"),
        ("ANTHROPIC_API_KEY", "dummy-anthropic"),
        ("GH_TOKEN", "dummy-gh"),
    ]
    .into_iter()
    .map(|(k, v)| (OsString::from(k), OsString::from(v)));
    let kept = scrubbed_gcloud_env(input, false);
    assert_eq!(kept.len(), 3);
    assert_eq!(kept[0].0, OsString::from("PATH"));
    assert_eq!(kept[1].0, OsString::from("CLOUDSDK_CORE_PROJECT"));
    assert_eq!(kept[2].0, OsString::from("GOOGLE_CLOUD_QUOTA_PROJECT"));
}

#[tokio::test]
async fn gcloud_cmd_scrubs_synthetic_provider_secrets_and_keeps_google_vars() {
    let (prog, args) = build_env_probe(
        &[
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GH_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
        ],
        &[
            ("CLOUDSDK_CORE_PROJECT", "probe-gcp-proj"),
            ("GOOGLE_CLOUD_QUOTA_PROJECT", "probe-quota-proj"),
        ],
        "probe-gcp-proj",
    );
    let mut cmd = tokio::process::Command::new(prog);
    let synthetic = std::env::vars_os().chain([
        (
            OsString::from("OPENAI_API_KEY"),
            OsString::from("dummy-openai"),
        ),
        (
            OsString::from("ANTHROPIC_API_KEY"),
            OsString::from("dummy-anthropic"),
        ),
        (OsString::from("GH_TOKEN"), OsString::from("dummy-gh")),
        (
            OsString::from("AWS_SECRET_ACCESS_KEY"),
            OsString::from("dummy-aws"),
        ),
        (
            OsString::from("CLOUDSDK_CORE_PROJECT"),
            OsString::from("probe-gcp-proj"),
        ),
        (
            OsString::from("GOOGLE_CLOUD_QUOTA_PROJECT"),
            OsString::from("probe-quota-proj"),
        ),
    ]);
    apply_gcloud_env_from(&mut cmd, synthetic, cfg!(windows));
    cmd.args(&args);

    let got = gcloud_config_project_cmd(cmd, Duration::from_secs(5)).await;
    assert_eq!(got.as_deref(), Some("probe-gcp-proj"));
}

#[tokio::test]
async fn gcloud_config_project_with_scrubs_parent_env_end_to_end() {
    let _lock = GCLOUD_TEST_ENV_LOCK.lock().await;
    let _env_guard = install_vertex_env_overrides([
        ("HERMES_VERTEX_TEST_SECRET_9817", "outer-9817"),
        ("HERMES_VERTEX_TEST_SECRET_9817", "must-not-leak-9817"),
        ("CLOUDSDK_HERMES_TEST_9817", "keep-cloudsdk-9817"),
    ]);

    let (prog, owned_args) = build_env_probe(
        &["HERMES_VERTEX_TEST_SECRET_9817"],
        &[("CLOUDSDK_HERMES_TEST_9817", "keep-cloudsdk-9817")],
        "scrubbed-proj",
    );
    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let got = gcloud_config_project_with(prog, &arg_refs, Duration::from_secs(5)).await;
    assert_eq!(got.as_deref(), Some("scrubbed-proj"));
}
