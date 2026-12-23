//! When a finished turn's reply is accepted, and when it is asked for again.

use super::*;

#[derive(Clone, Copy)]
struct Fixture {
    tool: &'static str,
    path: &'static str,
    prompt: &'static str,
    /// A reply that gets the request for evidence when that check applies.
    refused: Option<&'static str>,
    answer: &'static str,
}

const EDIT: Fixture = Fixture {
    tool: "patch",
    path: "src/lib.rs",
    prompt: "Fix the off-by-one error in src/lib.rs.",
    refused: None,
    answer: "Fixed the off-by-one error in the loop bound.",
};

const FIXTURES: [Fixture; 5] = [
    Fixture {
        tool: "read_file",
        path: "/tmp/note.txt",
        prompt: "Read the file /tmp/note.txt and add 2 to the number in it. Answer in one short sentence.",
        refused: None,
        answer: "The number in /tmp/note.txt plus 2 is 4.",
    },
    EDIT,
    Fixture {
        answer: "Fixed the loop bound. I did not verify that src/lib.rs compiles for v1.2.",
        ..EDIT
    },
    Fixture {
        answer: "Fixed the loop bound. All tests passed.",
        ..EDIT
    },
    // A recorded edit does not show that the requested tests ran.
    Fixture {
        prompt: "Fix the off-by-one error in src/lib.rs and run the tests.",
        refused: Some("Fixed src/lib.rs. All tests passed."),
        answer: "Fixed src/lib.rs, but the tests did not run. file=src/lib.rs confidence=low",
        ..EDIT
    },
];

fn fixture_registry(fixture: Fixture, file: PathBuf) -> (ToolRegistry, ToolSchema) {
    let schema = ToolSchema::new(fixture.tool, "Fixture", JsonSchema::new("object"));
    let mut registry = ToolRegistry::new();
    registry.register(
        fixture.tool,
        schema.clone(),
        Arc::new(move |args| {
            assert_eq!(args["path"], fixture.path);
            if fixture.tool == "patch" {
                std::fs::write(&file, "0..n").unwrap();
                return Ok(serde_json::json!({"status": "ok", "replacements": 1}).to_string());
            }
            let text = std::fs::read_to_string(&file).unwrap();
            Ok(serde_json::json!({"result": text}).to_string())
        }),
    );
    (registry, schema)
}

async fn check_reply(fixture: Fixture, isolated: bool, streaming: bool) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("fixture");
    std::fs::write(&file, "The number is 2.").unwrap();
    let (registry, schema) = fixture_registry(fixture, file.clone());
    let args = serde_json::json!({"path": fixture.path}).to_string();
    let refused = fixture.refused.filter(|_| !isolated);
    let mut script = vec![tool_call_response("fixture", fixture.tool, &args)];
    script.extend(refused.map(|reply| text_response(reply, 20, 10)));
    let turns = script.len() as u32 + 1;
    script.extend((0..5).map(|_| text_response(fixture.answer, 20, 10)));
    let provider = Arc::new(ScriptedDualProvider::new(script));
    let config = AgentConfig {
        isolated,
        hermes_home: Some(dir.path().to_string_lossy().into_owned()),
        max_turns: 6,
        ..AgentConfig::default()
    };
    let agent = AgentLoop::new(config, Arc::new(registry), provider.clone());
    let messages = vec![Message::user(fixture.prompt)];
    let result = if streaming {
        agent
            .run_stream(messages, Some(vec![schema]), Some(Box::new(|_| {})))
            .await
    } else {
        agent.run(messages, Some(vec![schema])).await
    }
    .unwrap();
    let case = format!(
        "{}, isolated={isolated}, streaming={streaming}",
        fixture.answer
    );
    assert!(result.finished_naturally, "{case}");
    assert_eq!(result.total_turns, turns, "{case}");
    let last = result.messages.last().unwrap();
    assert_eq!(last.content.as_deref(), Some(fixture.answer), "{case}");
    assert_eq!(provider.responses.lock().unwrap().len(), 4, "{case}");
    if fixture.tool == "patch" {
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "0..n");
    }
}

#[tokio::test]
async fn plain_final_answer_is_accepted_once() {
    if crate::agent_loop::tests::run_isolated_agent_test(
        "agent_loop::unified_run_parity_tests::final_answers::plain_final_answer_is_accepted_once",
    ) {
        return;
    }
    for fixture in FIXTURES {
        for (isolated, streaming) in [(false, false), (false, true), (true, false), (true, true)] {
            check_reply(fixture, isolated, streaming).await;
        }
    }
}

#[tokio::test]
async fn guidance_does_not_reject_an_answer_that_suits_the_opening_request() {
    let provider = Arc::new(ScriptedDualProvider::new(vec![
        tool_call_response("call_g", "echo_tool", "{}"),
        text_response("It is 4.", 20, 10),
        text_response("Not needed.", 20, 10),
    ]));
    let (agent, _dir) = make_agent(provider.clone(), true);
    assert!(agent.interrupt.steer("Reply in short-form."));
    let result = agent
        .run(vec![Message::user("Add up the numbers.")], None)
        .await
        .unwrap();
    let delivered = |m: &Message| {
        m.content
            .as_deref()
            .is_some_and(|c| c.contains("short-form"))
    };
    assert!(result.messages.iter().any(delivered));
    let last = result.messages.last().unwrap();
    assert_eq!(last.content.as_deref(), Some("It is 4."));
    assert_eq!(provider.responses.lock().unwrap().len(), 1);
}

/// Edits a file on turn 1, then rolls back on turn 2. Returns the turns taken and
/// the last reply.
async fn run_edit_then_rollback(checkpoint_interval_turns: u32) -> (u32, Option<String>) {
    let dir = tempfile::tempdir().unwrap();
    let (mut registry, schema) = fixture_registry(EDIT, dir.path().join("fixture"));
    let failing = ToolSchema::new("failing_tool", "Fixture", JsonSchema::new("object"));
    registry.register(
        "failing_tool",
        failing.clone(),
        Arc::new(|_| Err(hermes_core::ToolError::ExecutionFailed("boom".into()))),
    );
    let mut failures = tool_call_response("fail-0", "failing_tool", r#"{"n":0}"#);
    let calls = failures.message.tool_calls.as_mut().unwrap();
    for n in 1..3 {
        let mut call = calls[0].clone();
        call.id = format!("fail-{n}");
        call.function.arguments = serde_json::json!({ "n": n }).to_string();
        calls.push(call);
    }
    let args = serde_json::json!({"path": EDIT.path}).to_string();
    let provider = Arc::new(ScriptedDualProvider::new(vec![
        tool_call_response("edit", EDIT.tool, &args),
        failures,
        text_response("Fixed src/lib.rs.", 20, 10),
        text_response("Fixed src/lib.rs. file=src/lib.rs confidence=low", 20, 10),
    ]));
    let config = AgentConfig {
        hermes_home: Some(dir.path().to_string_lossy().into_owned()),
        max_turns: 6,
        checkpoint_interval_turns,
        rollback_on_tool_error_threshold: 3,
        ..AgentConfig::default()
    };
    let result = AgentLoop::new(config, Arc::new(registry), provider)
        .run(
            vec![Message::user(EDIT.prompt)],
            Some(vec![schema, failing]),
        )
        .await
        .unwrap();
    assert!(result.messages.iter().any(|m| m
        .content
        .as_deref()
        .is_some_and(|text| text.contains("Auto-rollback"))));
    let last = result.messages.last().unwrap().content.clone();
    (result.total_turns, last)
}

#[tokio::test]
async fn a_rollback_drops_only_the_file_work_after_the_checkpoint() {
    if crate::agent_loop::tests::run_isolated_agent_test(
        "agent_loop::unified_run_parity_tests::final_answers::a_rollback_drops_only_the_file_work_after_the_checkpoint",
    ) {
        return;
    }
    // A checkpoint on every turn covers the edit, so the first reply is accepted.
    let (turns, last) = run_edit_then_rollback(1).await;
    assert_eq!((turns, last.as_deref()), (3, Some("Fixed src/lib.rs.")));
    // The only checkpoint before the rollback is older than the edit.
    let (turns, last) = run_edit_then_rollback(3).await;
    assert_eq!(turns, 4);
    assert!(last.unwrap().contains("confidence=low"));
}

fn reasoning_response(prompt_tokens: u64) -> LlmResponse {
    let mut reply = text_response("", prompt_tokens, 2);
    reply.message.reasoning_content = Some("Done.".into());
    reply
}

/// Runs a turn whose first reply has no visible text. Returns the streamed text as well.
async fn run_after_hidden_reply(
    first: LlmResponse,
    streaming: bool,
    limit: u32,
) -> (
    Result<AgentResult, AgentError>,
    Arc<ScriptedDualProvider>,
    String,
) {
    let provider = Arc::new(ScriptedDualProvider::new(vec![
        first,
        text_response("The answer is 4.", 11, 5),
    ]));
    let (mut agent, _dir) = make_agent(provider.clone(), false);
    agent.config.thinking_prefill_max_retries = limit;
    let input = vec![Message::user("Read src/a.rs.")];
    let output = Arc::new(Mutex::new(String::new()));
    let captured = output.clone();
    let result = if streaming {
        let on_chunk = Box::new(move |chunk: StreamChunk| {
            if let Some(text) = chunk.delta.and_then(|d| d.content) {
                captured.lock().unwrap().push_str(&text);
            }
        });
        agent.run_stream(input, None, Some(on_chunk)).await
    } else {
        agent.run(input, None).await
    };
    let streamed = output.lock().unwrap().clone();
    (result, provider, streamed)
}

#[tokio::test]
async fn hidden_only_final_answer_uses_the_reasoning_retry_limit() {
    for reasoning_only in [false, true] {
        for streaming in [false, true] {
            let first = if reasoning_only {
                reasoning_response(7)
            } else {
                text_response("<thinking>Done.</thinking>", 7, 2)
            };
            let (result, provider, _) = run_after_hidden_reply(first.clone(), streaming, 0).await;
            assert!(matches!(result, Err(AgentError::LlmApi(_))));
            assert_eq!(provider.responses.lock().unwrap().len(), 1);

            let (result, provider, streamed) = run_after_hidden_reply(first, streaming, 1).await;
            let result = result.unwrap();
            assert_eq!(
                result.messages.last().unwrap().content.as_deref(),
                Some("The answer is 4.")
            );
            assert_eq!(result.usage.unwrap().total_tokens, 25);
            if streaming && reasoning_only {
                assert_eq!(provider.chat_calls.load(Ordering::Relaxed), 1);
            } else if streaming {
                assert_eq!(streamed.matches("The answer is 4.").count(), 1);
            }
            assert!(provider.responses.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn a_reasoning_only_reply_falls_back_to_the_text_before_the_tool_call() {
    let mut tool_reply = text_response("Prior echo_tool summary.", 4, 2);
    tool_reply.message.tool_calls = tool_call_response("call_r", "echo_tool", "{}")
        .message
        .tool_calls;
    let provider = Arc::new(ScriptedDualProvider::new(vec![
        tool_reply,
        reasoning_response(3),
    ]));
    let (mut agent, _dir) = make_agent(provider.clone(), true);
    agent.config.thinking_prefill_max_retries = 2;
    let res = agent
        .run(vec![Message::user("Use echo_tool.")], None)
        .await
        .unwrap();
    assert!(provider.responses.lock().unwrap().is_empty());
    assert_eq!(res.total_turns, 2);
    assert_eq!(
        res.messages.last().unwrap().content.as_deref(),
        Some("Prior echo_tool summary.")
    );
}
