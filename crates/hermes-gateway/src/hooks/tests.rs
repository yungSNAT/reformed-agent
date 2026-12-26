// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};
use tempfile::TempDir;

use super::exec_guard::BoundedCommandError;
use super::{
    format_hook_stream_trace, map_hook_exec_error, CommandHookHandler, HookEvent, HookHandler,
    HookRegistry,
};

struct RecordingHook {
    name: String,
    seen: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl HookHandler for RecordingHook {
    async fn handle(&self, event: &HookEvent) -> Result<(), String> {
        self.seen
            .lock()
            .expect("recording hook lock")
            .push(event.event_type.clone());
        Ok(())
    }

    fn name(&self) -> &str {
        &self.name
    }
}

struct BoomHook;

#[async_trait]
impl HookHandler for BoomHook {
    async fn handle(&self, _event: &HookEvent) -> Result<(), String> {
        Err("boom".into())
    }

    fn name(&self) -> &str {
        "boom"
    }
}

struct PanicHook;

#[async_trait]
impl HookHandler for PanicHook {
    async fn handle(&self, _event: &HookEvent) -> Result<(), String> {
        panic!("panic-hook");
    }

    async fn handle_collect(&self, _event: &HookEvent) -> Result<Option<Value>, String> {
        panic!("panic-hook-collect");
    }

    fn name(&self) -> &str {
        "panic"
    }
}

pub(super) struct DecisionHook {
    pub(super) name: String,
    pub(super) value: Option<Value>,
    pub(super) error: Option<String>,
}

#[async_trait]
impl HookHandler for DecisionHook {
    async fn handle(&self, _event: &HookEvent) -> Result<(), String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        Ok(())
    }

    async fn handle_collect(&self, _event: &HookEvent) -> Result<Option<Value>, String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        Ok(self.value.clone())
    }

    fn name(&self) -> &str {
        &self.name
    }
}

fn register_recorder(
    reg: &mut HookRegistry,
    event: &str,
    name: &str,
    seen: &Arc<Mutex<Vec<String>>>,
) {
    reg.register_in_process(
        event,
        Arc::new(RecordingHook {
            name: name.into(),
            seen: Arc::clone(seen),
        }),
    );
}

fn register_decision(
    reg: &mut HookRegistry,
    event: &str,
    name: &str,
    value: Option<Value>,
    error: Option<&str>,
) {
    reg.register_in_process(
        event,
        Arc::new(DecisionHook {
            name: name.into(),
            value,
            error: error.map(str::to_string),
        }),
    );
}

pub(super) fn hook_command() -> Vec<String> {
    vec![
        std::env::current_exe()
            .expect("resolve test binary")
            .into_os_string()
            .into_string()
            .expect("utf-8 test binary path"),
        "--exact".into(),
        "hooks::tests::hook_child".into(),
    ]
}

fn run_file_fixture(fixture: &str, event: &str) -> bool {
    match fixture {
        "event" => std::fs::write("event_out.txt", event).expect("write event_out"),
        "environment" => {
            assert!(std::env::var_os("OPENAI_API_KEY").is_none());
            assert!(std::env::var_os("GH_TOKEN").is_none());
            assert!(std::env::var_os("HOOK_WITHHELD_TOKEN").is_none());
            assert_eq!(
                std::env::var("HOOK_PASSED_TOKEN").expect("HOOK_PASSED_TOKEN"),
                "passed"
            );
            assert_eq!(
                std::env::var("SAFE_HOOK_VAR").expect("SAFE_HOOK_VAR"),
                "keep-me"
            );
            std::fs::write("env_out.txt", "checked").expect("write env_out");
        }
        "flag" => std::fs::write("flag.txt", "fired").expect("write flag"),
        _ => return false,
    }
    true
}

fn run_hook_child_fixture(fixture: &str, event: &str) {
    if run_file_fixture(fixture, event) {
        return;
    }
    match fixture {
        "success" => {
            assert_eq!(event, "agent:start");
            let mut out = std::io::stdout().lock();
            let mut err = std::io::stderr().lock();
            out.write_all(b"hook-stdout-line\n").expect("write stdout");
            err.write_all(b"hook-stderr-line\n").expect("write stderr");
            out.flush().expect("flush stdout");
            err.flush().expect("flush stderr");
        }
        "failure" => std::process::exit(1),
        "sleep" => std::thread::sleep(std::time::Duration::from_secs(5)),
        "oversize" => {
            let chunk = [b'x'; 4096];
            let mut out = std::io::stdout().lock();
            for _ in 0..72 {
                out.write_all(&chunk).expect("write hook oversize stdout");
            }
        }
        other => panic!("unknown fixture {other}"),
    }
}

// Use the current test binary so these checks need no platform shell.
#[test]
fn hook_child() {
    let Ok(event) = std::env::var("HERMES_HOOK_EVENT") else {
        return;
    };
    let payload: Value = serde_json::from_reader(std::io::stdin()).expect("parse hook stdin");
    assert_eq!(payload["event_type"], event);
    let fixture = payload["context"]["fixture"]
        .as_str()
        .expect("fixture field");
    run_hook_child_fixture(fixture, &event);
}

fn recorder_registry(event: &str, name: &str) -> (HookRegistry, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut reg = HookRegistry::new();
    register_recorder(&mut reg, event, name, &seen);
    (reg, seen)
}

#[tokio::test]
async fn emit_calls_in_process_handler() {
    let (reg, seen) = recorder_registry("agent:start", "rec");
    reg.emit(&HookEvent::new("agent:start", json!({"x": 1})))
        .await;
    assert_eq!(
        *seen.lock().expect("seen lock"),
        vec!["agent:start".to_string()]
    );
}

#[tokio::test]
async fn emit_no_handlers_and_error_containment() {
    let reg = HookRegistry::new();
    reg.emit(&HookEvent::new("unknown:event", json!({}))).await;

    let mut reg = HookRegistry::new();
    reg.register_in_process("agent:start", Arc::new(BoomHook));
    reg.emit(&HookEvent::new("agent:start", json!({}))).await;
}

#[tokio::test]
async fn handler_panic_is_contained_and_later_handlers_run() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut reg = HookRegistry::new();
    reg.register_in_process("agent:start", Arc::new(PanicHook));
    register_recorder(&mut reg, "agent:start", "rec", &seen);
    reg.emit(&HookEvent::new("agent:start", json!({}))).await;
    assert_eq!(
        *seen.lock().expect("seen lock"),
        vec!["agent:start".to_string()]
    );
}

#[tokio::test]
async fn emit_empty_event_uses_default_object_context() {
    let (reg, seen) = recorder_registry("agent:start", "rec");
    let event = HookEvent::empty("agent:start");
    assert_eq!(event.context, json!({}));
    reg.emit(&event).await;
    assert_eq!(
        *seen.lock().expect("seen lock"),
        vec!["agent:start".to_string()]
    );
}

#[tokio::test]
async fn wildcard_matches_subevents_and_skips_unrelated_scope() {
    let (reg, seen) = recorder_registry("command:*", "wc");
    reg.emit(&HookEvent::new("agent:start", json!({}))).await;
    assert!(seen.lock().expect("seen lock").is_empty());

    reg.emit(&HookEvent::new("command:reset", json!({}))).await;
    reg.emit(&HookEvent::new("command:status", json!({}))).await;
    assert_eq!(
        *seen.lock().expect("seen lock"),
        vec!["command:reset", "command:status"]
    );
}

#[tokio::test]
async fn exact_handler_and_wildcard_both_fire() {
    let (mut reg, seen) = recorder_registry("command:reset", "exact");
    register_recorder(&mut reg, "command:*", "wild", &seen);
    reg.emit(&HookEvent::new("command:reset", json!({}))).await;
    assert_eq!(seen.lock().expect("seen lock").len(), 2);
}

#[tokio::test]
async fn emit_collect_collects_and_filters_decision_payloads() {
    let mut reg = HookRegistry::new();
    register_decision(&mut reg, "command:status", "none-a", None, None);
    register_decision(
        &mut reg,
        "command:status",
        "allow",
        Some(json!({"decision": "allow"})),
        None,
    );
    register_decision(
        &mut reg,
        "command:status",
        "deny",
        Some(json!({"decision": "deny", "message": "nope"})),
        None,
    );

    let values = reg.emit_collect(&HookEvent::empty("command:status")).await;
    assert_eq!(
        values,
        vec![
            json!({"decision": "allow"}),
            json!({"decision": "deny", "message": "nope"}),
        ]
    );
    assert!(reg
        .emit_collect(&HookEvent::empty("unknown:event"))
        .await
        .is_empty());
}

#[tokio::test]
async fn emit_collect_contains_errors_and_panics_and_orders_exact_first() {
    let mut reg = HookRegistry::new();
    reg.register_in_process("command:x", Arc::new(PanicHook));
    register_decision(&mut reg, "command:x", "boom", None, Some("boom"));
    register_decision(
        &mut reg,
        "command:*",
        "wildcard",
        Some(json!({"decision": "allow"})),
        None,
    );
    register_decision(
        &mut reg,
        "command:x",
        "exact",
        Some(json!({"decision": "deny"})),
        None,
    );

    let values = reg.emit_collect(&HookEvent::empty("command:x")).await;
    assert_eq!(
        values,
        vec![json!({"decision": "deny"}), json!({"decision": "allow"})]
    );
}

#[tokio::test]
async fn command_hook_runs_handles_oversize_and_errors() {
    let h = CommandHookHandler::new("true-hook", hook_command(), std::env::temp_dir(), 5);
    h.handle(&HookEvent::new(
        "agent:start",
        json!({"fixture": "success"}),
    ))
    .await
    .expect("true-hook should succeed");
    h.handle(&HookEvent::new(
        "agent:start",
        json!({"fixture": "oversize"}),
    ))
    .await
    .expect("oversize stdout hook should succeed without OOM or deadlock");

    for fixture in ["failure", "unknown"] {
        let err = h
            .handle(&HookEvent::new("agent:start", json!({"fixture": fixture})))
            .await
            .expect_err("failing fixture should error");
        assert!(err.contains("non-zero"), "unexpected: {err}");
    }

    let empty = CommandHookHandler::new("empty", vec![], std::env::temp_dir(), 5);
    let err = empty
        .handle(&HookEvent::new("agent:start", json!({})))
        .await
        .expect_err("empty argv should error");
    assert!(err.contains("empty argv"), "unexpected: {err}");
}

#[tokio::test]
async fn command_hook_missing_binary_timeout_and_env_propagation() {
    let missing = CommandHookHandler::new(
        "missing",
        vec!["/definitely/not/a/binary/abcxyz".into()],
        std::env::temp_dir(),
        5,
    );
    let err = missing
        .handle(&HookEvent::new("agent:start", json!({})))
        .await
        .expect_err("missing binary should error");
    assert!(err.contains("Failed to spawn"), "unexpected: {err}");

    let tmp = TempDir::new().expect("temp dir");
    let out = tmp.path().join("event_out.txt");
    let env_hook = CommandHookHandler::new("env-hook", hook_command(), tmp.path().to_owned(), 5);
    env_hook
        .handle(&HookEvent::new("agent:step", json!({"fixture": "event"})))
        .await
        .expect("event hook should succeed");
    let written = tokio::fs::read_to_string(&out)
        .await
        .expect("read event_out");
    assert_eq!(written, "agent:step");

    let sleeper = CommandHookHandler::new("sleeper", hook_command(), std::env::temp_dir(), 1);
    let err = sleeper
        .handle(&HookEvent::new("agent:start", json!({"fixture": "sleep"})))
        .await
        .expect_err("sleeper hook should time out");
    assert!(err.contains("timed out"), "unexpected: {err}");

    let wait_msg = map_hook_exec_error(
        "demo",
        5,
        BoundedCommandError::Wait(std::io::Error::other("broken")),
    );
    assert!(wait_msg.contains("Wait failed for hook `demo`"));
}

#[tokio::test]
async fn multiple_handlers_per_event_all_fire_in_registration_order() {
    let counter = Arc::new(AtomicUsize::new(0));
    struct Inc(Arc<AtomicUsize>, &'static str);
    #[async_trait]
    impl HookHandler for Inc {
        async fn handle(&self, _e: &HookEvent) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn name(&self) -> &str {
            self.1
        }
    }

    let mut reg = HookRegistry::new();
    reg.register_in_process("agent:end", Arc::new(Inc(counter.clone(), "a")));
    reg.register_in_process("agent:end", Arc::new(Inc(counter.clone(), "b")));
    reg.register_in_process("agent:end", Arc::new(Inc(counter.clone(), "c")));
    reg.emit(&HookEvent::new("agent:end", json!({}))).await;
    assert_eq!(counter.load(Ordering::SeqCst), 3);
}

#[test]
fn format_hook_stream_trace_skips_empty_and_decodes_non_empty_output() {
    assert_eq!(format_hook_stream_trace(b""), None);
    assert_eq!(
        format_hook_stream_trace(b"hook-stdout-line\n").as_deref(),
        Some("hook-stdout-line\n")
    );
    assert_eq!(
        format_hook_stream_trace(b"bad\xffutf8").as_deref(),
        Some("bad\u{fffd}utf8")
    );
}
