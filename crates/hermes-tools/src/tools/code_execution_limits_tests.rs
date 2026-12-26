// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Mutex;

struct MinimalBackend;

#[async_trait]
impl CodeExecutionBackend for MinimalBackend {
    async fn execute(
        &self,
        code: &str,
        _language: Option<&str>,
        _timeout: Option<u64>,
    ) -> Result<String, ToolError> {
        Ok(format!("ran:{code}"))
    }
}

struct ConfigurableBackend {
    default_timeout_secs: u64,
    max_tool_calls: Option<usize>,
    received_timeouts: Mutex<Vec<Option<u64>>>,
    call_count: AtomicUsize,
}

impl ConfigurableBackend {
    fn new(default_timeout_secs: u64, max_tool_calls: Option<usize>) -> Self {
        Self {
            default_timeout_secs,
            max_tool_calls,
            received_timeouts: Mutex::new(Vec::new()),
            call_count: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl CodeExecutionBackend for ConfigurableBackend {
    async fn execute(
        &self,
        _code: &str,
        _language: Option<&str>,
        timeout: Option<u64>,
    ) -> Result<String, ToolError> {
        self.call_count.fetch_add(1, Ordering::SeqCst);
        self.received_timeouts.lock().await.push(timeout);
        Ok(json!({"exit_code": 0, "stdout": "ok"}).to_string())
    }

    fn default_timeout_secs(&self) -> u64 {
        self.default_timeout_secs
    }

    fn max_tool_calls(&self) -> Option<usize> {
        self.max_tool_calls
    }
}

struct SwallowingBudgetBackend {
    max_tool_calls: Option<usize>,
    attempted_calls: usize,
    result: Result<String, ToolError>,
}

#[async_trait]
impl CodeExecutionBackend for SwallowingBudgetBackend {
    async fn execute(
        &self,
        _code: &str,
        _language: Option<&str>,
        _timeout: Option<u64>,
    ) -> Result<String, ToolError> {
        self.result.clone()
    }

    fn max_tool_calls(&self) -> Option<usize> {
        self.max_tool_calls
    }

    async fn execute_with_budget(
        &self,
        code: &str,
        language: Option<&str>,
        timeout: Option<u64>,
        budget: &mut ToolCallBudget,
    ) -> Result<String, ToolError> {
        for _ in 0..self.attempted_calls {
            let _swallowed = budget.try_acquire();
        }
        self.execute(code, language, timeout).await
    }
}

fn assert_positive_timeout_schema(schema: &ToolSchema, expected_default: u64) {
    let props = schema
        .parameters
        .properties
        .as_ref()
        .expect("schema properties");
    let timeout_prop = props.get("timeout").expect("timeout schema");
    assert_eq!(timeout_prop["default"], expected_default);
    assert_eq!(timeout_prop["minimum"], 1);
    assert_eq!(
        timeout_prop["description"],
        format!("Execution timeout in seconds (default: {expected_default})")
    );
}

#[tokio::test]
async fn default_trait_getters_preserve_backward_compatibility() {
    let backend = MinimalBackend;
    assert_eq!(backend.default_timeout_secs(), 30);
    assert_eq!(backend.max_tool_calls(), None);

    let handler = ExecuteCodeHandler::new(Arc::new(backend));
    let output = handler
        .execute(json!({"code": "1 + 1", "language": "javascript"}))
        .await
        .expect("minimal backend executes");
    assert_eq!(output, "ran:1 + 1");

    let schema = handler.schema();
    assert!(schema.description.contains("default timeout 30s"));
    assert!(!schema.description.contains("max "));
    assert_positive_timeout_schema(&schema, 30);
}

#[test]
fn schema_renders_dynamic_timeout_and_call_limits() {
    let custom = Arc::new(ConfigurableBackend::new(120, Some(50)));
    let schema = ExecuteCodeHandler::new(custom).schema();
    let expected = "Limits: default timeout 120s, max 50 tool calls per execution.";
    assert!(schema.description.contains(expected));
    assert!(!schema.description.contains("30s"));
    assert_positive_timeout_schema(&schema, 120);

    let singular = Arc::new(ConfigurableBackend::new(15, Some(1)));
    let singular_schema = ExecuteCodeHandler::new(singular).schema();
    let singular_expected = "default timeout 15s, max 1 tool call per execution.";
    assert!(singular_schema.description.contains(singular_expected));
}

#[test]
fn schema_omits_fake_deadline_when_default_timeout_is_zero() {
    let unbounded = Arc::new(ConfigurableBackend::new(0, None));
    let schema = ExecuteCodeHandler::new(unbounded).schema();
    assert!(schema.description.contains("Limits: no default timeout."));
    assert!(!schema.description.contains("30s"));
    assert!(!schema.description.contains("0s"));
    let props = schema.parameters.properties.expect("schema properties");
    let timeout_prop = props.get("timeout").expect("timeout schema");
    assert!(timeout_prop.get("default").is_none());
    assert_eq!(timeout_prop["minimum"], 1);
    assert_eq!(
        timeout_prop["description"],
        "Optional positive execution timeout in seconds (no default timeout)"
    );

    let with_calls = Arc::new(ConfigurableBackend::new(0, Some(7)));
    let with_calls_schema = ExecuteCodeHandler::new(with_calls).schema();
    let calls_expected = "Limits: no default timeout, max 7 tool calls per execution.";
    assert!(with_calls_schema.description.contains(calls_expected));
}

#[tokio::test]
async fn execute_rejects_nonpositive_and_invalid_timeouts_fail_closed() {
    let backend = Arc::new(ConfigurableBackend::new(30, None));
    let handler = ExecuteCodeHandler::new(backend.clone());

    for bad_timeout in [
        json!(0),
        json!(-1),
        json!(-30),
        json!(0.0),
        json!(1.5),
        json!("10"),
        json!(true),
        json!([]),
    ] {
        let err = handler
            .execute(json!({
                "code": "console.log(1)",
                "language": "javascript",
                "timeout": bad_timeout
            }))
            .await
            .expect_err("invalid timeout must fail closed");
        assert!(matches!(err, ToolError::InvalidParams(ref msg) if msg.contains("positive")));
    }
    assert_eq!(backend.call_count.load(Ordering::SeqCst), 0);

    for (params, expected_timeout) in [
        (json!({"code": "a", "language": "javascript"}), None),
        (
            json!({"code": "b", "language": "javascript", "timeout": null}),
            None,
        ),
        (
            json!({"code": "c", "language": "javascript", "timeout": 1}),
            Some(1),
        ),
        (
            json!({"code": "d", "language": "javascript", "timeout": 45}),
            Some(45),
        ),
    ] {
        handler
            .execute(params)
            .await
            .expect("valid timeout should execute");
        let last = backend.received_timeouts.lock().await.pop();
        assert_eq!(last, Some(expected_timeout));
    }
}

#[test]
fn resolve_effective_timeout_covers_all_combinations() {
    assert!(matches!(
        resolve_effective_timeout(Some(0), 30),
        Err(ToolError::InvalidParams(_))
    ));
    assert!(matches!(
        resolve_effective_timeout(Some(0), 0),
        Err(ToolError::InvalidParams(_))
    ));
    assert_eq!(
        resolve_effective_timeout(Some(1), 30).expect("positive explicit"),
        Some(1)
    );
    assert_eq!(
        resolve_effective_timeout(Some(5), 0).expect("positive explicit overrides zero default"),
        Some(5)
    );
    assert_eq!(
        resolve_effective_timeout(None, 30).expect("positive default"),
        Some(30)
    );
    assert_eq!(
        resolve_effective_timeout(None, 0).expect("zero default disables deadline"),
        None
    );
}

#[test]
fn tool_call_budget_tracks_dispatches_and_refusals_accurately() {
    let mut unbounded = ToolCallBudget::default();
    assert_eq!(unbounded, ToolCallBudget::new(None));
    assert_eq!(unbounded.max_calls(), None);
    assert_eq!(unbounded.remaining_calls(), None);
    assert!(!unbounded.has_refusals());
    assert_eq!(unbounded.incomplete_batch_warning(), None);
    assert_eq!(unbounded.try_acquire().expect("call 1"), 1);
    assert_eq!(unbounded.try_acquire().expect("call 2"), 2);
    assert_eq!(unbounded.dispatched_calls(), 2);
    assert_eq!(unbounded.refused_calls(), 0);
    assert_eq!(unbounded.decorate_output("plain".into()), "plain");
    assert_eq!(unbounded.clone(), unbounded);
    assert!(format!("{unbounded:?}").contains("ToolCallBudget"));

    let mut capped = ToolCallBudget::new(Some(2));
    assert_eq!(capped.max_calls(), Some(2));
    assert_eq!(capped.remaining_calls(), Some(2));
    assert_eq!(capped.try_acquire().expect("call 1"), 1);
    assert_eq!(capped.remaining_calls(), Some(1));
    assert_eq!(capped.try_acquire().expect("call 2"), 2);
    assert_eq!(capped.remaining_calls(), Some(0));
    assert!(!capped.has_refusals());
    assert_eq!(capped.incomplete_batch_warning(), None);

    let err1 = capped
        .try_acquire()
        .expect_err("call 3 must be refused at limit 2");
    assert!(err1.to_string().contains("2 max tool calls per execution"));
    assert_eq!(capped.dispatched_calls(), 2);
    assert_eq!(capped.refused_calls(), 1);
    assert!(capped.has_refusals());
    let warn1 = capped
        .incomplete_batch_warning()
        .expect("single refusal warning");
    assert!(warn1.contains("1 tool call was refused"));
    assert!(warn1.contains("limit of 2 (2 dispatched)"));

    let _err2 = capped.try_acquire().expect_err("call 4 must be refused");
    assert_eq!(capped.dispatched_calls(), 2);
    assert_eq!(capped.refused_calls(), 2);
    let warn2 = capped
        .incomplete_batch_warning()
        .expect("multi refusal warning");
    assert!(warn2.contains("2 tool calls were refused"));
    assert!(warn2.contains("limit of 2 (2 dispatched)"));
}

#[test]
fn tool_call_budget_handles_zero_and_singular_limits() {
    let mut singular = ToolCallBudget::new(Some(1));
    assert_eq!(singular.try_acquire().expect("call 1"), 1);
    let err = singular
        .try_acquire()
        .expect_err("second call must fail on singular limit");
    assert!(err.to_string().contains("1 max tool call per execution"));
    assert_eq!(singular.dispatched_calls(), 1);
    assert_eq!(singular.refused_calls(), 1);

    let mut zero = ToolCallBudget::new(Some(0));
    assert_eq!(zero.remaining_calls(), Some(0));
    let _err = zero.try_acquire().expect_err("zero limit refuses all");
    assert_eq!(zero.dispatched_calls(), 0);
    assert_eq!(zero.refused_calls(), 1);
    assert!(zero.has_refusals());
}

#[tokio::test]
async fn handler_surfaces_refusal_warning_even_when_script_swallows_error() {
    let swallowed_json = json!({
        "exit_code": 0,
        "stdout": "batch finished",
        "stderr": "",
        "language": "javascript",
        "tool_call_limit_refused": false
    })
    .to_string();
    let backend = Arc::new(SwallowingBudgetBackend {
        max_tool_calls: Some(2),
        attempted_calls: 4,
        result: Ok(swallowed_json),
    });
    let handler = ExecuteCodeHandler::new(backend);
    let raw = handler
        .execute(json!({"code": "batch()", "language": "javascript"}))
        .await
        .expect("handler returns outer payload with refusal warning");
    let parsed: Value = serde_json::from_str(&raw).expect("valid outer json");
    assert_eq!(parsed["exit_code"], 0);
    assert_eq!(parsed["stdout"], "batch finished");
    assert_eq!(parsed["tool_call_limit_refused"], true);
    assert_eq!(parsed["tool_calls_dispatched"], 2);
    assert_eq!(parsed["tool_calls_refused"], 2);
    assert_eq!(parsed["tool_call_limit"], 2);
    let warning = parsed["incomplete_batch_warning"]
        .as_str()
        .expect("incomplete_batch_warning string");
    assert!(warning.contains("2 tool calls were refused"));
    assert!(warning.contains("limit of 2 (2 dispatched)"));
}

#[tokio::test]
async fn handler_reports_refusals_without_losing_the_backend_error() {
    let kinds: [fn(String) -> ToolError; 5] = [
        ToolError::ExecutionFailed,
        ToolError::InvalidParams,
        ToolError::NotFound,
        ToolError::Timeout,
        ToolError::SchemaViolation,
    ];
    let warned = "stopped\nIncomplete batch: 2 tool calls were refused after reaching the limit of 1 (1 dispatched). The script may have swallowed the refusal error; verify skipped work.";
    for kind in kinds {
        for (attempted_calls, message) in [(1, "stopped"), (3, warned)] {
            let backend = Arc::new(SwallowingBudgetBackend {
                max_tool_calls: Some(1),
                attempted_calls,
                result: Err(kind("stopped".into())),
            });
            let error = ExecuteCodeHandler::new(backend)
                .execute(json!({"code": "x", "language": "javascript"}))
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), kind(message.into()).to_string());
        }
    }
}

#[tokio::test]
async fn handler_wraps_non_object_output_on_refusal_and_keeps_clean_runs_untouched() {
    let plain_backend = Arc::new(SwallowingBudgetBackend {
        max_tool_calls: Some(1),
        attempted_calls: 2,
        result: Ok("plain text output".to_string()),
    });
    let plain_raw = ExecuteCodeHandler::new(plain_backend)
        .execute(json!({"code": "x", "language": "javascript"}))
        .await
        .expect("plain output decorated");
    let plain_json: Value = serde_json::from_str(&plain_raw).expect("wrapped json");
    assert_eq!(plain_json["output"], "plain text output");
    assert_eq!(plain_json["tool_call_limit_refused"], true);
    assert_eq!(plain_json["tool_calls_dispatched"], 1);
    assert_eq!(plain_json["tool_calls_refused"], 1);
    assert_eq!(plain_json["tool_call_limit"], 1);
    assert!(plain_json["incomplete_batch_warning"].is_string());

    let clean_json = json!({"exit_code": 0, "stdout": "clean"}).to_string();
    let clean_backend = Arc::new(SwallowingBudgetBackend {
        max_tool_calls: Some(2),
        attempted_calls: 2,
        result: Ok(clean_json.clone()),
    });
    let clean_raw = ExecuteCodeHandler::new(clean_backend)
        .execute(json!({"code": "ok()", "language": "javascript"}))
        .await
        .expect("exact-limit run without refusal");
    assert_eq!(clean_raw, clean_json);

    let mut array_budget = ToolCallBudget::new(Some(0));
    let _refused = array_budget.try_acquire().expect_err("zero cap refuses");
    let wrapped_arr = array_budget.decorate_output("[1, 2]".to_string());
    let arr_json: Value = serde_json::from_str(&wrapped_arr).expect("wrapped array json");
    assert_eq!(arr_json["output"], "[1, 2]");
    assert_eq!(arr_json["tool_call_limit_refused"], true);
    assert_eq!(arr_json["tool_call_limit"], 0);
}

#[test]
fn local_backend_limits_propagate_into_execute_code_schema() {
    let backend = crate::backends::code_execution::LocalCodeExecutionBackend::new(90)
        .with_max_tool_calls(Some(25));
    let schema = ExecuteCodeHandler::new(Arc::new(backend)).schema();
    let expected = "Limits: default timeout 90s, max 25 tool calls per execution.";
    assert!(schema.description.contains(expected));
    let props = schema.parameters.properties.expect("schema properties");
    assert_eq!(props.get("timeout").expect("timeout")["default"], 90);
}
