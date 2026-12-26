// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use async_trait::async_trait;
use serde_json::json;
use tempfile::TempDir;

use super::tests::{hook_command, DecisionHook};
use super::{BootMdHook, CommandHookHandler, HookEvent, HookHandler, HookRegistry};

static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

struct EnvVarGuard {
    previous: Vec<(String, Option<String>)>,
    _guard: MutexGuard<'static, ()>,
}

impl EnvVarGuard {
    fn set(vars: &[(&str, &str)]) -> Self {
        let guard = ENV_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .expect("env lock poisoned");
        let previous = vars
            .iter()
            .map(|(key, _)| ((*key).to_string(), std::env::var(key).ok()))
            .collect::<Vec<_>>();
        for (key, value) in vars {
            std::env::set_var(key, value);
        }
        Self {
            previous,
            _guard: guard,
        }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        for (key, value) in &self.previous {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn format_manifest_yaml(name: &str, events: &[&str], command: &[&str]) -> String {
    let events_yaml = events
        .iter()
        .map(|e| format!("\"{e}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let command_yaml = command
        .iter()
        .map(|c| serde_json::to_string(c).expect("serialize command arg"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("name: {name}\ndescription: \"\"\nevents: [{events_yaml}]\ncommand: [{command_yaml}]\n")
}

fn write_manifest(dir: &Path, name: &str, events: &[&str], command: &[&str]) {
    std::fs::create_dir_all(dir).expect("create hook dir");
    let yaml = format_manifest_yaml(name, events, command);
    std::fs::write(dir.join("HOOK.yaml"), yaml).expect("write HOOK.yaml");
}

#[test]
fn empty_registry_and_nonexistent_hooks_dir() {
    let reg = HookRegistry::new();
    assert_eq!(reg.handler_count(), 0);
    assert!(reg.loaded_hooks().is_empty());

    let tmp = TempDir::new().expect("temp dir");
    let mut reg = HookRegistry::new();
    reg.discover_and_load(&tmp.path().join("nope"));
    assert_eq!(reg.handler_count(), 0);
}

#[test]
fn loads_valid_hooks_in_sorted_order_and_skips_files() {
    let tmp = TempDir::new().expect("temp dir");
    std::fs::write(tmp.path().join("README.md"), "ignored").expect("write README");
    write_manifest(&tmp.path().join("z-hook"), "z", &["a:x"], &["/bin/true"]);
    write_manifest(&tmp.path().join("a-hook"), "a", &["b:y"], &["/bin/true"]);
    let mut reg = HookRegistry::new();
    reg.discover_and_load(tmp.path());
    assert_eq!(reg.loaded_hooks().len(), 2);
    assert_eq!(reg.loaded_hooks()[0].name, "a");
    assert_eq!(reg.loaded_hooks()[0].events, vec!["b:y"]);
    assert_eq!(reg.loaded_hooks()[1].name, "z");
}

#[test]
fn skips_invalid_or_incomplete_hook_manifests() {
    let tmp = TempDir::new().expect("temp dir");
    std::fs::create_dir_all(tmp.path().join("missing-yaml")).expect("create missing-yaml dir");
    let cases = [
        (
            "empty-hook",
            "name: empty\nevents: []\ncommand: [/bin/true]\n",
        ),
        ("no-cmd", "name: no-cmd\nevents: ['agent:start']\n"),
        ("bad-yaml", "this is :: not yaml: ["),
    ];
    for (dir_name, content) in cases {
        let dir = tmp.path().join(dir_name);
        std::fs::create_dir_all(&dir).expect("create case dir");
        std::fs::write(dir.join("HOOK.yaml"), content).expect("write case yaml");
    }

    let mut reg = HookRegistry::new();
    reg.discover_and_load(tmp.path());
    assert_eq!(reg.loaded_hooks().len(), 0);
}

#[test]
fn register_builtins_adds_boot_md() {
    let mut reg = HookRegistry::new();
    reg.register_builtins();
    assert_eq!(reg.handler_count(), 1);
    assert_eq!(reg.loaded_hooks().len(), 1);
    assert_eq!(reg.loaded_hooks()[0].name, "boot-md");
    assert_eq!(reg.loaded_hooks()[0].path, "(builtin)");
}

#[tokio::test]
async fn boot_md_handles_missing_empty_and_populated_files() {
    let tmp = TempDir::new().expect("temp dir");
    let missing = BootMdHook::new(tmp.path().join("missing-boot.md"));
    missing
        .handle(&HookEvent::new("gateway:startup", json!({})))
        .await
        .expect("missing BOOT.md should succeed");

    let empty_path = tmp.path().join("empty-BOOT.md");
    tokio::fs::write(&empty_path, "   \n  ")
        .await
        .expect("write empty BOOT.md");
    BootMdHook::new(empty_path)
        .handle(&HookEvent::new("gateway:startup", json!({})))
        .await
        .expect("empty BOOT.md should succeed");

    let body_path = tmp.path().join("BOOT.md");
    tokio::fs::write(&body_path, "1. Check cron jobs\n2. Send status update")
        .await
        .expect("write populated BOOT.md");
    BootMdHook::new(body_path)
        .handle(&HookEvent::new("gateway:startup", json!({})))
        .await
        .expect("populated BOOT.md should succeed");
}

#[tokio::test]
async fn command_hook_sanitizes_credential_environment() {
    let _env = EnvVarGuard::set(&[
        ("OPENAI_API_KEY", "fixture-openai-redacted"),
        ("GH_TOKEN", "fixture-gh-redacted"),
        ("HOOK_WITHHELD_TOKEN", "should-not-leak"),
        ("HOOK_PASSED_TOKEN", "passed"),
        ("HERMES_SUBPROCESS_ENV_PASSTHROUGH", "GH_TOKEN"),
        ("SAFE_HOOK_VAR", "keep-me"),
    ]);
    // Registering also writes the name to the variable. Without it there, the name can arrive
    // only through the list, as one from `terminal.env_passthrough` does.
    hermes_tools::tools::env_passthrough::register_env_passthrough(["HOOK_PASSED_TOKEN"]);
    std::env::set_var("HERMES_SUBPROCESS_ENV_PASSTHROUGH", "GH_TOKEN");
    let tmp = TempDir::new().expect("temp dir");
    let out = tmp.path().join("env_out.txt");
    let h = CommandHookHandler::new(
        "env-sanitized-hook",
        hook_command(),
        tmp.path().to_owned(),
        5,
    );
    h.handle(&HookEvent::new(
        "agent:step",
        json!({"fixture": "environment"}),
    ))
    .await
    .expect("sanitized hook should succeed");
    hermes_tools::tools::env_passthrough::clear_env_passthrough();
    let written = tokio::fs::read_to_string(&out).await.expect("read env_out");
    assert_eq!(written, "checked");
}

#[tokio::test]
async fn command_hook_via_registry_discovery_fires_on_emit() {
    let tmp = TempDir::new().expect("temp dir");
    let hook_dir = tmp.path().join("flag-hook");
    let flag_path = hook_dir.join("flag.txt");
    let command = hook_command();
    let command_refs = command.iter().map(String::as_str).collect::<Vec<_>>();
    tokio::fs::create_dir_all(&hook_dir)
        .await
        .expect("create flag-hook dir");
    let yaml = format_manifest_yaml("flag", &["agent:start"], &command_refs);
    tokio::fs::write(hook_dir.join("HOOK.yaml"), yaml)
        .await
        .expect("write flag HOOK.yaml");

    let mut reg = HookRegistry::new();
    reg.discover_and_load(tmp.path());
    assert_eq!(reg.handler_count(), 1);

    reg.emit(&HookEvent::new("agent:start", json!({"fixture": "flag"})))
        .await;

    let written = tokio::fs::read_to_string(&flag_path)
        .await
        .expect("read flag");
    assert_eq!(written, "fired");
}

#[tokio::test]
async fn hook_registry_edge_cases_and_default_collect() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let file_as_dir = tmp.path().join("not-a-dir");
    tokio::fs::write(&file_as_dir, "x")
        .await
        .expect("write file_as_dir");
    let mut reg = HookRegistry::default();
    reg.discover_and_load(&file_as_dir);

    let bad_manifest_dir = tmp.path().join("hooks").join("h1").join("HOOK.yaml");
    tokio::fs::create_dir_all(&bad_manifest_dir)
        .await
        .expect("create dir named HOOK.yaml");
    reg.discover_and_load(&tmp.path().join("hooks"));

    let counter = Arc::new(AtomicUsize::new(0));
    struct Plain(Arc<AtomicUsize>);
    #[async_trait]
    impl HookHandler for Plain {
        async fn handle(&self, _e: &HookEvent) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn name(&self) -> &str {
            "plain"
        }
    }
    reg.register_in_process("agent:*", Arc::new(Plain(counter.clone())));
    let collected = reg
        .emit_collect(&HookEvent::new("agent:*", json!({})))
        .await;
    assert!(collected.is_empty());
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn decision_hook_and_env_guard_restore_paths() {
    let decision_ok = DecisionHook {
        name: "ok".into(),
        value: None,
        error: None,
    };
    decision_ok
        .handle(&HookEvent::new("agent:end", json!({})))
        .await
        .expect("ok decision handle");
    let decision_err = DecisionHook {
        name: "err".into(),
        value: None,
        error: Some("nope".into()),
    };
    assert!(decision_err
        .handle(&HookEvent::new("agent:end", json!({})))
        .await
        .is_err());

    const KEY: &str = "HERMES_HOOKS_TEST_RESTORE";
    std::env::set_var(KEY, "before");
    {
        let _g = EnvVarGuard::set(&[(KEY, "during")]);
        assert_eq!(std::env::var(KEY).as_deref(), Ok("during"));
    }
    assert_eq!(std::env::var(KEY).as_deref(), Ok("before"));
    std::env::remove_var(KEY);
}
