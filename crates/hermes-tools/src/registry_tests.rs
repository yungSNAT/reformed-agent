// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier, TryLockError};

use async_trait::async_trait;
use hermes_core::file_edit::SESSION_PARAM;
use hermes_core::sync::RwLockExt;
use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};
use serde_json::{json, Value};

use super::{ToolOverrides, ToolRegistry, WeakToolRegistry};
use crate::circuit_breaker::{BreakerState, CircuitBreaker, CircuitBreakerConfig};
use crate::rtk_filter::RawModeState;
use crate::tool_policy::{ToolPolicyCounters, ToolPolicyEngine, ToolPolicyMode};

struct StaticTextHandler {
    name: &'static str,
    text: String,
}

impl StaticTextHandler {
    fn new(name: &'static str, text: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            name,
            text: text.into(),
        })
    }
}

#[async_trait]
impl ToolHandler for StaticTextHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Ok(self.text.clone())
    }

    fn schema(&self) -> ToolSchema {
        tool_schema(self.name, "Static text tool", JsonSchema::new("object"))
    }
}

struct ReadFileStub {
    path: PathBuf,
    content: String,
}

#[async_trait]
impl ToolHandler for ReadFileStub {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        crate::file_state::note_read(&params, &self.path, None, None, &self.content).await;
        Ok(self.content.clone())
    }

    fn schema(&self) -> ToolSchema {
        tool_schema("read_file", "Stub reader", JsonSchema::new("object"))
    }
}

/// Returns the command it was given, as the terminal tool would run it.
struct CommandEcho;

#[async_trait]
impl ToolHandler for CommandEcho {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        Ok(params["command"].to_string())
    }

    fn schema(&self) -> ToolSchema {
        tool_schema("terminal", "Echo the command", JsonSchema::new("object"))
    }
}

pub(super) struct FailOnceHandler;

#[async_trait]
impl ToolHandler for FailOnceHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Err(ToolError::ExecutionFailed("forced failure".to_string()))
    }

    fn schema(&self) -> ToolSchema {
        tool_schema("fail_once", "Always fails", JsonSchema::new("object"))
    }
}

pub(super) fn register_text(
    registry: &ToolRegistry,
    name: &'static str,
    toolset: &str,
    text: &str,
    available: bool,
    max_chars: Option<usize>,
) -> Arc<dyn ToolHandler> {
    let handler: Arc<dyn ToolHandler> = StaticTextHandler::new(name, text);
    registry.register(
        name,
        toolset,
        handler.schema(),
        Arc::clone(&handler),
        Arc::new(move || available),
        vec!["ENV_A".to_string()],
        true,
        format!("desc:{name}"),
        "T",
        max_chars,
    );
    handler
}

fn register_read_file_stub(max_chars: usize, path: &Path, content: &str) -> ToolRegistry {
    let registry = ToolRegistry::with_max_result_size(max_chars);
    let stub: Arc<dyn ToolHandler> = Arc::new(ReadFileStub {
        path: path.to_path_buf(),
        content: content.to_string(),
    });
    registry.register(
        "read_file",
        "file",
        stub.schema(),
        stub,
        Arc::new(|| true),
        vec![],
        true,
        "read_file",
        "R",
        None,
    );
    registry
}

fn extract_result_str(payload: &str) -> String {
    let parsed: Value = serde_json::from_str(payload).expect("valid JSON tool payload");
    parsed["result"]
        .as_str()
        .expect("result string field")
        .to_string()
}

pub(super) async fn dispatch_result(registry: &ToolRegistry, name: &str) -> String {
    dispatch_result_with_params(registry, name, json!({})).await
}

async fn dispatch_result_with_params(registry: &ToolRegistry, name: &str, params: Value) -> String {
    let out = registry.dispatch_async_outcome(name, params).await;
    let content = out.content();
    assert!(!out.is_error(), "expected ok outcome for {name}: {content}");
    extract_result_str(content)
}

fn assert_send_sync<T: Send + Sync>() {}

fn assert_read_apis_succeed(registry: &ToolRegistry) {
    assert!(registry.get_tool("echo").is_some());
    assert_eq!(registry.list_tools().len(), 1);
    assert_eq!(registry.get_definitions().len(), 1);
    assert!(registry.list_toolsets().contains(&"core".to_string()));
    assert_eq!(
        registry.get_toolset_alias_target("core-alias").as_deref(),
        Some("core")
    );
    assert!(registry.has_toolset("core-alias"));
    assert_eq!(
        registry.tool_names_for_toolset("core-alias", true),
        vec!["echo".to_string()]
    );
    assert!(registry.is_available("echo"));
    assert!(!registry.raw_mode_state().enabled);
    assert!(!registry.rtk_log_dir().as_os_str().is_empty());
    assert!(registry.evaluate_policy_preview("echo", &json!({})).allow);
    let _ = registry.circuit_breaker();
}

#[test]
fn parallel_readers_overlap_without_blocking_each_other() {
    assert_send_sync::<ToolRegistry>();
    assert_send_sync::<WeakToolRegistry>();

    let registry = ToolRegistry::new();
    let barrier = Arc::new(Barrier::new(2));
    let handler = StaticTextHandler::new("shared", "ok");
    registry.register(
        "shared",
        "core",
        handler.schema(),
        handler,
        Arc::new(move || {
            barrier.wait();
            true
        }),
        vec![],
        false,
        "Shared tool",
        "S",
        None,
    );

    let r1 = registry.clone();
    let r2 = registry.clone();
    let t1 = std::thread::spawn(move || r1.get_definitions());
    let t2 = std::thread::spawn(move || r2.get_definitions());

    assert_eq!(t1.join().expect("reader thread 1").len(), 1);
    assert_eq!(t2.join().expect("reader thread 2").len(), 1);
}

#[test]
fn read_apis_and_hot_path_dispatch_succeed_while_read_guard_is_held() {
    let registry = ToolRegistry::new();
    register_text(&registry, "echo", "core", "pong", true, None);
    registry.register_toolset_alias("core-alias", "core");

    let reader_guard = registry.inner.read_or_recover();
    assert!(matches!(
        registry.inner.try_write(),
        Err(TryLockError::WouldBlock)
    ));

    let worker_reg = registry.clone();
    let worker = std::thread::spawn(move || {
        assert_read_apis_succeed(&worker_reg);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio multi-thread runtime");
        rt.block_on(async {
            let async_out = worker_reg.dispatch_async_outcome("echo", json!({})).await;
            assert!(!async_out.is_error());
            assert_eq!(extract_result_str(async_out.content()), "pong");

            let sync_out =
                worker_reg.dispatch_with_outcome("echo", json!({}), &ToolOverrides::new());
            assert!(!sync_out.is_error());
            assert_eq!(extract_result_str(sync_out.content()), "pong");
        });
        assert_eq!(worker_reg.policy_counters().allow, 2);
    });

    worker
        .join()
        .expect("readers and dispatch must not block on held read guard");
    drop(reader_guard);
}

/// A tool that never returns, says when it starts and counts the calls dropped before they end.
struct NeverHandler {
    started: Arc<tokio::sync::Notify>,
    dropped: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl ToolHandler for NeverHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        struct Dropped<'a>(&'a std::sync::atomic::AtomicUsize);
        impl Drop for Dropped<'_> {
            fn drop(&mut self) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _dropped = Dropped(&self.dropped);
        self.started.notify_one();
        std::future::pending().await
    }

    fn schema(&self) -> ToolSchema {
        tool_schema("never", "Never returns", JsonSchema::new("object"))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dispatch_until_drops_a_stopped_call_without_counting_a_failure() {
    let registry = ToolRegistry::new();
    let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let started = Arc::new(tokio::sync::Notify::new());
    let never = Arc::new(NeverHandler {
        started: Arc::clone(&started),
        dropped: Arc::clone(&dropped),
    });
    registry.register(
        "never",
        "core",
        never.schema(),
        never,
        Arc::new(|| true),
        vec![],
        true,
        "Never returns",
        "",
        None,
    );
    // More stops than the circuit breaker allows a tool failures.
    for stops in 1..=20 {
        let result = registry.dispatch_until("never", json!({"call": stops}), started.notified());
        assert_eq!(result, "[stopped by the user before it finished]");
        assert_eq!(dropped.load(std::sync::atomic::Ordering::SeqCst), stops);
    }
    // A stop that comes first never starts the tool.
    let result = registry.dispatch_until("never", json!({}), std::future::ready(()));
    assert_eq!(result, "[stopped by the user before it finished]");
    assert_eq!(dropped.load(std::sync::atomic::Ordering::SeqCst), 20);

    register_text(&registry, "steady", "core", "done", true, None);
    let result = registry.dispatch_until("steady", json!({}), std::future::pending());
    assert_eq!(extract_result_str(&result), "done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_dispatch_and_mutations_preserve_consistency() {
    let registry = Arc::new(ToolRegistry::new());
    register_text(&registry, "stable", "core", "steady", true, None);

    let mut handles = Vec::new();
    for task_id in 0..4 {
        let reg = Arc::clone(&registry);
        handles.push(tokio::spawn(async move {
            for iter in 0..10 {
                let params = json!({"task": task_id, "iter": iter});
                assert_eq!(
                    dispatch_result_with_params(&reg, "stable", params).await,
                    "steady"
                );
                assert!(reg.is_available("stable"));
                if let Some(info) = reg.get_tool("dynamic") {
                    assert_eq!(info.toolset, "dyn");
                }
            }
        }));
    }

    let writer_reg = Arc::clone(&registry);
    let writer = tokio::spawn(async move {
        for i in 0..15 {
            register_text(&writer_reg, "dynamic", "dyn", &format!("v{i}"), true, None);
            assert!(writer_reg.deregister("dynamic"));
        }
    });

    for handle in handles {
        handle.await.expect("reader task");
    }
    writer.await.expect("writer task");

    assert_eq!(registry.policy_counters().allow, 40);
    assert!(registry.get_tool("dynamic").is_none());
}

#[tokio::test]
async fn register_metadata_availability_and_overwrite_consistency() {
    let registry = ToolRegistry::new();
    register_text(&registry, "alpha", "core", "v1", true, Some(12));
    register_text(&registry, "off", "core", "hidden", false, None);

    let info = registry.get_tool("alpha").expect("alpha registered");
    assert_eq!(info.name, "alpha");
    assert_eq!(info.toolset, "core");
    assert_eq!(info.description, "desc:alpha");
    assert_eq!(info.emoji, "T");
    assert!(info.is_async);
    assert_eq!(info.env_deps, vec!["ENV_A".to_string()]);
    assert_eq!(info.max_result_size_chars, Some(12));
    assert!(registry.get_tool("missing").is_none());
    assert_eq!(registry.list_tools().len(), 2);
    assert!(registry.is_available("alpha"));
    assert!(!registry.is_available("off"));
    assert!(!registry.is_available("missing"));
    assert_eq!(
        registry.tool_names_for_toolset("core", true),
        vec!["alpha".to_string()]
    );
    assert_eq!(
        registry.tool_names_for_toolset("core", false),
        vec!["alpha".to_string(), "off".to_string()]
    );

    register_text(&registry, "alpha", "core", "v2", true, Some(24));
    let updated = registry.get_tool("alpha").expect("alpha overwritten");
    assert_eq!(updated.max_result_size_chars, Some(24));
    let out = registry.dispatch_async_outcome("alpha", json!({})).await;
    assert_eq!(extract_result_str(out.content()), "v2");
}

#[test]
fn write_lock_excludes_readers_and_deregister_preserves_unrelated_aliases() {
    let registry = ToolRegistry::new();
    register_text(&registry, "alpha", "core", "v1", true, None);
    register_text(&registry, "beta", "core", "v1", true, None);
    registry.register_toolset_alias("core-alias", "core");
    registry.register_toolset_alias("keep-alias", "other");

    let writer = registry.inner.write_or_recover();
    assert!(matches!(
        registry.inner.try_read(),
        Err(TryLockError::WouldBlock)
    ));
    drop(writer);
    assert!(registry.inner.try_read().is_ok());

    assert!(registry.deregister("beta"));
    assert_eq!(
        registry.get_toolset_alias_target("core-alias").as_deref(),
        Some("core")
    );
    assert!(registry.deregister("alpha"));
    assert_eq!(registry.get_toolset_alias_target("core-alias"), None);
    assert_eq!(
        registry.get_toolset_alias_target("keep-alias").as_deref(),
        Some("other")
    );
}

#[tokio::test]
async fn deregister_resets_tripped_tool_circuit_breaker() {
    let registry = ToolRegistry::new();
    registry.set_circuit_breaker(CircuitBreaker::new(CircuitBreakerConfig {
        max_consecutive_tool_failures: 1,
        max_consecutive_global_failures: 10,
        max_identical_calls: 0,
        ..CircuitBreakerConfig::default()
    }));
    let handler: Arc<dyn ToolHandler> = Arc::new(FailOnceHandler);
    registry.register(
        "fail_once",
        "test",
        handler.schema(),
        handler,
        Arc::new(|| true),
        vec![],
        false,
        "Failing tool",
        "F",
        None,
    );

    let first = registry
        .dispatch_async_outcome("fail_once", json!({}))
        .await;
    assert!(first.is_error());
    assert!(matches!(
        registry.circuit_breaker().tool_state("fail_once"),
        BreakerState::Open { .. }
    ));

    assert!(registry.deregister("fail_once"));
    assert_eq!(
        registry.circuit_breaker().tool_state("fail_once"),
        BreakerState::Closed
    );
}

#[tokio::test]
async fn poison_recovery_keeps_reads_writes_and_dispatch_working() {
    let registry = ToolRegistry::new();
    register_text(&registry, "echo", "core", "0123456789abcdef", true, None);
    registry.register_toolset_alias("core-alias", "core");

    let poison_reg = registry.clone();
    let handle = std::thread::spawn(move || {
        let mut guard = poison_reg.inner.write().expect("acquire write lock");
        guard.global_max_result_size_chars = 6;
        panic!("intentional rwlock poison");
    });
    assert!(handle.join().is_err());
    assert!(registry.inner.is_poisoned());

    assert_read_apis_succeed(&registry);
    let out = registry.dispatch_async_outcome("echo", json!({})).await;
    assert!(!out.is_error());
    assert!(extract_result_str(out.content()).starts_with("012345\n\n[... truncated 10"));
    assert_eq!(registry.policy_counters().allow, 1);

    registry.set_raw_mode(true);
    assert!(registry.raw_mode_state().enabled);
    registry.set_raw_mode_once();
    assert!(registry.raw_mode_state().once_pending);
    registry.register_toolset_alias("c", "core");
    assert_eq!(
        registry.get_toolset_alias_target("c").as_deref(),
        Some("core")
    );
    register_text(&registry, "extra", "core", "hi", true, None);
    assert!(registry.deregister("extra"));
}

#[tokio::test]
async fn a_command_with_several_lines_reaches_its_tool_unchanged() {
    let registry = ToolRegistry::new();
    let handler = Arc::new(CommandEcho);
    let schema = handler.schema();
    registry.register(
        "terminal",
        "core",
        schema,
        handler,
        Arc::new(|| true),
        vec![],
        true,
        "Echo the command",
        "",
        None,
    );
    let command = "# note\ncat <<'EOF' | tr a b\n\ta  a\n\nEOF\necho \"one\ntwo\"";
    let seen =
        dispatch_result_with_params(&registry, "terminal", json!({ "command": command })).await;
    assert_eq!(serde_json::from_str::<String>(&seen).unwrap(), command);
}

#[test]
fn multiline_foreground_guards_still_catch_wrappers_and_dev_servers() {
    assert!(
        crate::tools::terminal::long_lived_foreground_error("cd app\npnpm dev")
            .unwrap()
            .contains("long-lived server/watch")
    );
    for (cmd, expected) in [
        ("cd app\nnohup srv", "uses nohup"),
        ("cd app\nsetsid srv", "uses setsid/disown"),
        ("echo hi\ndisown", "uses setsid/disown"),
    ] {
        let err = crate::tools::terminal::foreground_background_wrapper_error(cmd).expect(cmd);
        assert!(err.contains(expected), "{cmd}: {err}");
    }
}

#[test]
fn a_server_name_counts_only_as_the_program_that_runs() {
    use crate::tools::terminal::long_lived_foreground_error;

    for command in [
        "npm install -D vite",
        "pnpm add vite @vitejs/plugin-react",
        "pip install uvicorn gunicorn",
        "python -m pip install uvicorn",
        "grep -rn uvicorn . | head -3",
        "echo next dev server",
        "which vite && npm view vite version",
        "python tools/check.py uvicorn",
    ] {
        assert_eq!(long_lived_foreground_error(command), None, "{command}");
    }
    for command in [
        "vite",
        "uvicorn app:app",
        "PORT=3000 vite --host",
        "npx vite",
        "npx --yes vite",
        "sudo -u www uvicorn app:app",
        "timeout 5m vite",
        "poetry run gunicorn app",
        "python -m uvicorn app:app",
        ".venv/bin/python3.12 -m uvicorn app:app",
        r".venv\Scripts\python.exe -m uvicorn app:app",
        "/usr/bin/env uvicorn app:app",
        r"C:\node\npx.exe vite",
        "pipx run uvicorn app:app",
        "if true; then vite; fi",
        "npm install vite && vite",
        "sudo python3 -m http.server 8000",
    ] {
        assert!(long_lived_foreground_error(command).is_some(), "{command}");
    }
}

#[test]
fn multiline_foreground_guards_scope_help_and_join_continuations() {
    use crate::tools::terminal::{
        long_lived_foreground_error, split_unquoted_commands, strip_unquoted_continuations,
    };

    assert!(long_lived_foreground_error("echo help\npnpm dev").is_some());
    assert!(long_lived_foreground_error("pnpm dev --help").is_none());
    assert!(long_lived_foreground_error("pnpm \\\ndev").is_some());
    assert!(long_lived_foreground_error("pnpm \\\r\ndev").is_some());
    assert!(long_lived_foreground_error("echo 'pnpm \\\ndev'").is_none());
    assert!(long_lived_foreground_error("echo \"a \\\"b\\\nc\\\"\" ; echo \\; ok").is_none());

    assert_eq!(strip_unquoted_continuations("a\\\nb"), "ab");
    assert_eq!(strip_unquoted_continuations("a\\\n\nb"), "a\nb");
    assert_eq!(strip_unquoted_continuations("a\\\r\nb"), "ab");
    assert_eq!(strip_unquoted_continuations("a\\\rb"), "ab");
    assert_eq!(strip_unquoted_continuations("a\\b"), "a\\b");
    assert_eq!(
        strip_unquoted_continuations("echo 'a\\\nb'"),
        "echo 'a\\\nb'"
    );
    assert_eq!(
        strip_unquoted_continuations("echo '\\' ; pnpm \\\ndev"),
        "echo '\\' ; pnpm dev"
    );
    assert_eq!(
        strip_unquoted_continuations("echo \"a\" ; pnpm \\\ndev"),
        "echo \"a\" ; pnpm dev"
    );
    assert_eq!(
        strip_unquoted_continuations("echo \"a\\\"b\" ; pnpm \\\ndev"),
        "echo \"a\\\"b\" ; pnpm dev"
    );
    assert_eq!(
        strip_unquoted_continuations("echo \"a\\\"\\\nb\""),
        "echo \"a\\\"\\\nb\""
    );
    assert_eq!(
        split_unquoted_commands("echo '\\'; pnpm dev"),
        vec!["echo '\\'", " pnpm dev"]
    );
    assert_eq!(
        split_unquoted_commands("echo \"a\"; c"),
        vec!["echo \"a\"", " c"]
    );
    assert_eq!(
        split_unquoted_commands("echo \"a\\\"b\"; c"),
        vec!["echo \"a\\\"b\"", " c"]
    );
    assert_eq!(
        split_unquoted_commands("echo \"a\\\";b\"; c"),
        vec!["echo \"a\\\";b\"", " c"]
    );
    assert_eq!(
        split_unquoted_commands("echo a\\;b\nc|d&e"),
        vec!["echo a\\;b", "c", "d", "e"]
    );
}

#[tokio::test]
async fn raw_mode_passthrough_and_single_shot_consumption() {
    let registry = ToolRegistry::new();
    assert_eq!(
        registry.raw_mode_state(),
        RawModeState {
            enabled: false,
            once_pending: false,
        }
    );

    let ansi = "\u{1b}[31mred\u{1b}[0m";
    register_text(&registry, "ansi", "core", ansi, true, None);
    let gw = register_text(&registry, "gw", "mcp", ansi, true, None);
    registry.set_passthrough_handler(&gw);

    assert_eq!(dispatch_result(&registry, "ansi").await, "red");
    assert_eq!(dispatch_result(&registry, "gw").await, ansi);

    registry.set_raw_mode_once();
    registry.set_raw_mode(true);
    assert_eq!(
        registry.raw_mode_state(),
        RawModeState {
            enabled: true,
            once_pending: false,
        }
    );
    assert_eq!(dispatch_result(&registry, "ansi").await, ansi);

    registry.set_raw_mode(false);
    registry.set_raw_mode_once();
    assert_eq!(dispatch_result(&registry, "gw").await, ansi);
    assert!(registry.raw_mode_state().once_pending);
    assert_eq!(dispatch_result(&registry, "ansi").await, ansi);
    assert!(!registry.raw_mode_state().once_pending);
    assert_eq!(dispatch_result(&registry, "ansi").await, "red");
}

#[test]
fn single_shot_raw_mode_is_consumed_by_exactly_one_concurrent_dispatch() {
    let registry = ToolRegistry::new();
    let ansi = "\u{1b}[31mred\u{1b}[0m";
    register_text(&registry, "ansi", "core", ansi, true, None);
    registry.set_raw_mode_once();

    let barrier = Arc::new(Barrier::new(2));
    let mut results = Vec::new();
    let mut handles = Vec::new();
    for _ in 0..2 {
        let reg = registry.clone();
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            b.wait();
            let out = rt.block_on(reg.dispatch_async_outcome("ansi", json!({})));
            extract_result_str(out.content())
        }));
    }
    for h in handles {
        results.push(h.join().expect("dispatch thread"));
    }
    results.sort();
    assert_eq!(results, vec![ansi.to_string(), "red".to_string()]);
}

#[tokio::test]
async fn policy_counters_and_per_tool_max_size_override() {
    let registry = ToolRegistry::with_max_result_size(100);
    register_text(&registry, "capped", "core", "abcdefghij", true, Some(4));

    let out = dispatch_result(&registry, "capped").await;
    assert!(out.starts_with("abcd\n\n[... truncated 6"));
    assert_eq!(
        registry.policy_counters(),
        ToolPolicyCounters {
            allow: 1,
            deny: 0,
            audit_only: 0,
            simulate: 0,
            would_block: 0,
        }
    );

    registry.set_policy(ToolPolicyEngine::new(ToolPolicyMode::Audit).with_denylist(&["capped"]));
    let _ = dispatch_result(&registry, "capped").await;
    assert_eq!(
        registry.policy_counters(),
        ToolPolicyCounters {
            allow: 2,
            deny: 0,
            audit_only: 1,
            simulate: 0,
            would_block: 1,
        }
    );
}

#[tokio::test]
async fn read_file_intact_vs_truncated_controls_file_state_credit() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let file_path = tmp.path().join("sample.txt");
    let content = "hello world";
    tokio::fs::write(&file_path, content)
        .await
        .expect("write sample file");

    let intact_reg = register_read_file_stub(100, &file_path, content);
    let intact_params = json!({ SESSION_PARAM: "rwlock-test-intact" });
    let _ = intact_reg
        .dispatch_async_outcome("read_file", intact_params.clone())
        .await;
    assert!(
        crate::file_state::write_refusal(&intact_params, "sample.txt", &file_path)
            .await
            .is_none(),
        "intact read_file output must settle write credit"
    );

    let trunc_reg = register_read_file_stub(5, &file_path, content);
    let trunc_params = json!({ SESSION_PARAM: "rwlock-test-truncated" });
    let _ = trunc_reg
        .dispatch_async_outcome("read_file", trunc_params.clone())
        .await;
    assert!(
        crate::file_state::write_refusal(&trunc_params, "sample.txt", &file_path)
            .await
            .is_some(),
        "truncated read_file output must not settle write credit"
    );
}

#[test]
fn get_definitions_for_names_evaluates_only_named_tools() {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let registry = ToolRegistry::new();
    let ok_checks = Arc::new(AtomicUsize::new(0));
    let off_checks = Arc::new(AtomicUsize::new(0));
    let skipped_checks = Arc::new(AtomicUsize::new(0));

    let register_counting = |name: &'static str, counter: &Arc<AtomicUsize>, available: bool| {
        let counter = Arc::clone(counter);
        let handler = StaticTextHandler::new(name, name);
        registry.register(
            name,
            "core",
            handler.schema(),
            handler,
            Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                available
            }),
            vec![],
            true,
            name,
            "T",
            None,
        );
    };

    register_counting("included_ok", &ok_checks, true);
    register_counting("included_off", &off_checks, false);
    register_counting("unrequested", &skipped_checks, true);

    let wanted = HashSet::from([
        "included_ok".to_string(),
        "included_off".to_string(),
        "missing".to_string(),
    ]);
    let defs = registry.get_definitions_for_names(&wanted);
    let names: Vec<&str> = defs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["included_ok"]);
    assert_eq!(ok_checks.load(Ordering::SeqCst), 1);
    assert_eq!(off_checks.load(Ordering::SeqCst), 1);
    assert_eq!(skipped_checks.load(Ordering::SeqCst), 0);
}
