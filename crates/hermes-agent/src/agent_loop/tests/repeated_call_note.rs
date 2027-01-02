// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use hermes_core::FunctionCall;
use std::sync::atomic::{AtomicUsize, Ordering};

struct RepeatedCallProvider {
    turns: Vec<Option<ToolCall>>,
    requests: Mutex<Vec<Vec<Message>>>,
}

#[async_trait::async_trait]
impl LlmProvider for RepeatedCallProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        let turn = {
            let mut requests = self.requests.lock().expect("requests lock");
            requests.push(messages.to_vec());
            requests.len() - 1
        };
        let message = match self.turns.get(turn).and_then(Option::as_ref) {
            Some(call) => Message::assistant_with_tool_calls(None, vec![call.clone()]),
            None => Message::assistant("done"),
        };
        Ok(LlmResponse {
            message,
            usage: None,
            model: "fixture-model".into(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        futures::stream::empty().boxed()
    }
}

fn repeated_fixture_call(id: &str, tool: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        function: FunctionCall {
            name: tool.into(),
            arguments: arguments.into(),
        },
        extra_content: None,
    }
}

fn registry_with_outputs(
    tool: &str,
    outputs: Vec<String>,
    calls: Arc<AtomicUsize>,
) -> ToolRegistry {
    let queue = Arc::new(Mutex::new(outputs.into_iter()));
    let mut registry = ToolRegistry::new();
    let schema = ToolSchema::new(tool, "Repeated call fixture", JsonSchema::new("object"));
    registry.register(
        tool,
        schema,
        Arc::new(move |_args| {
            calls.fetch_add(1, Ordering::SeqCst);
            let mut queue = queue.lock().expect("outputs lock");
            Ok(queue.next().unwrap_or_else(|| "unchanged result".into()))
        }),
    );
    registry
}

fn run_repeated_calls(
    tool: &str,
    arguments: &str,
    outputs: Vec<String>,
    turns: usize,
) -> (Vec<String>, usize, usize) {
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = registry_with_outputs(tool, outputs, Arc::clone(&calls));
    let provider = Arc::new(RepeatedCallProvider {
        turns: (0..turns)
            .map(|index| Some(repeated_fixture_call(&format!("call-{index}"), tool, arguments)))
            .collect(),
        requests: Mutex::default(),
    });
    let mut config = AgentConfig {
        max_turns: turns as u32 + 3,
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        code_index_enabled: false,
        ..Default::default()
    };
    let home = isolate_route_learning_home(&mut config);
    let agent = AgentLoop::new(config, Arc::new(registry), provider.clone());
    let schemas = agent.tool_registry.schemas();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let result = runtime
        .block_on(agent.run(
            vec![Message::user("check the process")],
            Some(schemas),
        ))
        .expect("agent run");
    assert!(
        result.tool_errors.is_empty(),
        "unexpected tool errors: {:?}",
        result.tool_errors
    );
    drop(home);
    let requests = provider.requests.lock().expect("requests lock");
    let final_request = requests.last().expect("final request");
    let results: Vec<String> = final_request
        .iter()
        .filter(|message| message.role == MessageRole::Tool)
        .filter_map(|message| message.content.clone())
        .collect();
    (results, calls.load(Ordering::SeqCst), requests.len())
}

#[test]
fn third_identical_call_adds_note() {
    let _env = env_test_lock();
    for (tool, arguments, output) in [
        ("read_file", r#"{"path":"notes.md"}"#, "unchanged file body"),
        (
            "terminal",
            r#"{"command":"tail log.txt"}"#,
            "unchanged log line",
        ),
        ("custom_tool", r#"{"query":"status"}"#, "unchanged status"),
    ] {
        let (results, executed, _) =
            run_repeated_calls(tool, arguments, vec![output.to_string(); 3], 3);
        assert_eq!(executed, 3, "{tool}: every identical call executes");
        assert_eq!(results.len(), 3, "{tool}: every call has a result");
        assert_eq!(results[0], output, "{tool}: first call has no note");
        assert_eq!(results[1], output, "{tool}: second call has no note");
        assert!(
            results[2].starts_with(output),
            "{tool}: third result keeps its content: {}",
            results[2]
        );
        assert!(
            results[2].contains(&format!("identical call #3 to `{tool}`")),
            "{tool}: third result carries the note: {}",
            results[2]
        );
        assert!(
            results[2].contains("not blocked"),
            "{tool}: note says the call was not blocked: {}",
            results[2]
        );
    }
}

#[test]
fn waiting_process_tool_still_executes_when_repeated() {
    let _env = env_test_lock();
    let tool = "process";
    let arguments = r#"{"action":"poll","process_id":"build-7"}"#;
    let output = "still running";
    let (results, executed, requests) =
        run_repeated_calls(tool, arguments, vec![output.to_string(); 4], 4);
    assert_eq!(executed, 4, "every poll runs even when repeated");
    assert_eq!(results.len(), 4, "every poll result reaches the model");
    assert_eq!(results[0], output);
    assert_eq!(results[1], output);
    for (index, result) in results.iter().enumerate().skip(2) {
        assert!(result.starts_with(output), "poll result stays visible");
        assert!(
            result.contains(&format!("identical call #{} to `{tool}`", index + 1)),
            "poll {} carries the note: {result}",
            index + 1
        );
    }
    assert!(requests >= 5, "the loop continued after each repeated call");
}

#[test]
fn changed_tool_results_are_not_noted_as_repeated() {
    let _env = env_test_lock();
    let outputs = vec!["line 1".to_string(), "line 2".to_string(), "line 3".to_string()];
    let (results, executed, _) =
        run_repeated_calls("process", r#"{"action":"poll"}"#, outputs.clone(), 3);
    assert_eq!(executed, 3);
    assert_eq!(results, outputs);
    assert!(
        results.iter().all(|result| !result.contains("identical call")),
        "changing results reset repetition: {results:?}"
    );
}

#[test]
fn repeated_call_tracker_resets_on_result_or_call_change() {
    use super::repeated_calls::{RepeatedCall, RepeatedCallTracker};

    let mut tracker = RepeatedCallTracker::new();
    assert_eq!(tracker.observe("process", r#"{"a":1}"#, "same", false), None);
    assert_eq!(
        tracker.observe("process", r#"{ "a": 1 }"#, "same", false),
        None
    );
    assert_eq!(
        tracker.observe("process", r#"{"a":1}"#, "same", false),
        Some(RepeatedCall {
            tool: "process".into(),
            count: 3,
        })
    );
    assert_eq!(
        tracker.observe("process", r#"{"a":1}"#, "same", false),
        Some(RepeatedCall {
            tool: "process".into(),
            count: 4,
        })
    );

    assert_eq!(tracker.observe("process", r#"{"a":1}"#, "changed", false), None);
    assert_eq!(tracker.observe("process", r#"{"a":1}"#, "changed", false), None);
    assert_eq!(
        tracker.observe("process", r#"{"a":1}"#, "changed", false),
        Some(RepeatedCall {
            tool: "process".into(),
            count: 3,
        })
    );

    assert_eq!(tracker.observe("process", r#"{"a":2}"#, "changed", false), None);
    assert_eq!(tracker.observe("process", r#"{"a":2}"#, "changed", false), None);
    assert_eq!(
        tracker.observe("process", r#"{"a":2}"#, "changed", false),
        Some(RepeatedCall {
            tool: "process".into(),
            count: 3,
        })
    );

    assert_eq!(tracker.observe("other", r#"{"a":2}"#, "changed", false), None);
    assert_eq!(tracker.observe("other", r#"{"a":2}"#, "changed", true), None);
    assert_eq!(tracker.observe("other", r#"{"a":2}"#, "changed", true), None);
    assert_eq!(
        tracker.observe("other", r#"{"a":2}"#, "changed", true),
        Some(RepeatedCall {
            tool: "other".into(),
            count: 3,
        })
    );
}
