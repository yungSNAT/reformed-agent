// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// Each request: 60,000 Haiku prompt tokens, $0.006.
struct SixMilliDollarHaiku {
    calls: std::sync::atomic::AtomicUsize,
    /// The model name a non-streamed reply carries.
    reply_model: &'static str,
}

fn six_milli_dollar_usage() -> UsageStats {
    UsageStats {
        prompt_tokens: 60_000,
        total_tokens: 60_000,
        ..UsageStats::default()
    }
}

#[async_trait::async_trait]
impl LlmProvider for SixMilliDollarHaiku {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(hermes_core::LlmResponse {
            message: Message::assistant("done"),
            usage: Some(six_milli_dollar_usage()),
            model: self.reply_model.to_string(),
            finish_reason: Some("end_turn".to_string()),
        })
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        futures::StreamExt::boxed(futures::stream::iter(vec![
            Ok(StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: Some("done".to_string()),
                    tool_calls: None,
                    extra: None,
                }),
                finish_reason: None,
                usage: None,
            }),
            Ok(StreamChunk {
                delta: None,
                finish_reason: Some("stop".into()),
                usage: Some(six_milli_dollar_usage()),
            }),
        ]))
    }
}

fn capped_haiku_agent(cap: f64) -> (AgentLoop, Arc<SixMilliDollarHaiku>, tempfile::TempDir) {
    capped_agent(cap, "anthropic:claude-haiku-5-5", "claude-haiku-5-5")
}

fn capped_agent(
    cap: f64,
    requested: &str,
    reply_model: &'static str,
) -> (AgentLoop, Arc<SixMilliDollarHaiku>, tempfile::TempDir) {
    let mut config = AgentConfig {
        model: requested.to_string(),
        skip_memory: true,
        skip_context_files: true,
        max_cost_usd: Some(cap),
        ..AgentConfig::default()
    };
    let home = isolate_route_learning_home(&mut config);
    let provider = Arc::new(SixMilliDollarHaiku {
        calls: std::sync::atomic::AtomicUsize::new(0),
        reply_model,
    });
    let agent = AgentLoop::new(config, Arc::new(ToolRegistry::new()), provider.clone());
    (agent, provider, home)
}

#[tokio::test]
async fn a_reply_with_no_listed_price_costs_at_least_what_the_requested_model_does() {
    const HAIKU: &str = "anthropic:claude-haiku-5-5";
    const OPUS: &str = "anthropic:claude-opus-5-6";
    for (requested, reply, expected) in [
        (HAIKU, "fixture-unlisted-version", 0.006),
        (HAIKU, "unknown", 0.006),
        // The name alone suggests $2.50 a million, less than Opus's listed $4.
        (OPUS, "fixture-sonnet-next", 0.24),
        // A listed reply keeps its own price, and a model with no price stays free.
        (OPUS, "claude-haiku-5-5", 0.006),
        ("fixture-local", "fixture-local", 0.0),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (mut agent, _, _home) = capped_agent(0.005, requested, reply);
        agent.config.session_id = Some("fixture".into());
        let agent = agent.with_session_budget_root(root.path().into());
        let result = agent.run(vec![Message::user("one")], None).await.unwrap();
        let spent = result.session_cost_usd.unwrap_or(0.0);
        assert!(
            (spent - expected).abs() < 1e-9,
            "{requested}, {reply}: {spent}"
        );
        assert_eq!(tripped(&result), expected > 0.005, "{requested}, {reply}");
        let saved = crate::SessionPersistence::new(root.path()).session_spend_usd("fixture");
        assert!(
            (saved.unwrap() - expected).abs() < 1e-9,
            "{requested}, {reply}"
        );
    }
}

fn tripped(result: &AgentResult) -> bool {
    result.messages.iter().any(|m| {
        m.content
            .as_deref()
            .is_some_and(|text| text.starts_with("Cost guard tripped"))
    })
}

#[tokio::test]
async fn a_named_budget_survives_two_runs_and_a_process_restart() {
    const CHILD: &str = "HERMES_SYNTHETIC_BUDGET_TEST_STEP";
    const ROOT: &str = "HERMES_SYNTHETIC_BUDGET_TEST_ROOT";
    if let Ok(step) = std::env::var(CHILD) {
        let home = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
        let (mut agent, provider, _isolated) = capped_haiku_agent(0.01);
        agent.config.session_id = Some("fixture".into());
        let agent = agent.with_session_budget_root(home.clone());
        let prompt = vec![Message::user("fabricated turn")];
        let result = if step == "second" {
            agent.run_stream(prompt, None, Some(Box::new(|_| {}))).await
        } else {
            agent.run(prompt, None).await
        }
        .unwrap();
        assert_eq!(tripped(&result), step != "first");
        let delta = result.session_cost_usd.unwrap();
        assert!((delta - if step == "third" { 0.0 } else { 0.006 }).abs() < 1e-9);
        assert_eq!(
            provider.calls.load(std::sync::atomic::Ordering::SeqCst),
            usize::from(step != "third")
        );
        let store = crate::SessionPersistence::new(home);
        let total = store.session_spend_usd("fixture").unwrap();
        assert!((total - if step == "first" { 0.006 } else { 0.012 }).abs() < 1e-9);
        assert_eq!(store.session_spend_usd("different-session").unwrap(), 0.0);
        if step == "third" {
            store.reset_session_spend("fixture").unwrap();
            assert_eq!(store.session_spend_usd("fixture").unwrap(), 0.0);
        }
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let thread = std::thread::current();
    for step in ["first", "second", "third"] {
        let output = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", thread.name().unwrap(), "--nocapture"])
            .env(CHILD, step)
            .env(ROOT, root.path())
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{step}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }
}

#[tokio::test]
async fn the_cost_cap_counts_what_earlier_runs_of_the_session_spent() {
    let (agent, _provider, _home) = capped_haiku_agent(0.01);
    let first = agent
        .run(vec![Message::user("one")], None)
        .await
        .expect("first run");
    assert!(first.finished_naturally, "$0.006 is under the $0.01 cap");
    let first_cost = first.session_cost_usd.expect("priced");

    agent.set_session_spent_usd(first_cost);
    let second = agent
        .run(vec![Message::user("two")], None)
        .await
        .expect("second run");
    assert!(
        !second.finished_naturally,
        "$0.006 earlier plus $0.006 now passes the $0.01 cap"
    );
    assert!(tripped(&second));
    let second_cost = second.session_cost_usd.expect("priced");
    assert!(
        (second_cost - 0.006).abs() < 1e-9,
        "a run reports its own spend, not the session's: {second_cost}"
    );
}

#[tokio::test]
async fn a_rejected_attempt_preserves_confirmed_spend_and_unblocks_the_next_request() {
    let home = tempfile::tempdir().unwrap();
    let (mut agent, _, _config_home) = capped_haiku_agent(0.03);
    agent.config.session_id = Some("fixture".into());
    let agent = agent.with_session_budget_root(home.path().into());
    let store = crate::SessionPersistence::new(home.path());
    let held = store.lock_session_budget("fixture").unwrap();
    assert!(store.reset_session_spend("fixture").is_err());
    drop(held);
    agent.run(vec![Message::user("one")], None).await.unwrap();
    assert!(agent
        .metered_completion("anthropic", "fixture-model", &[], &[], async {
            Err(AgentError::AuthFailed("fixture rejection".into()))
        })
        .await
        .is_err());
    assert!((store.session_spend_usd("fixture").unwrap() - 0.006).abs() < 1e-9);
    agent.run(vec![Message::user("two")], None).await.unwrap();
    assert!((store.session_spend_usd("fixture").unwrap() - 0.012).abs() < 1e-9);
}

#[tokio::test]
async fn an_already_interrupted_metered_completion_returns_without_polling() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let home = tempfile::tempdir().unwrap();
    let (mut agent, _, _config_home) = capped_haiku_agent(0.03);
    agent.config.session_id = Some("fixture".into());
    let agent = agent.with_session_budget_root(home.path().into());
    let store = crate::SessionPersistence::new(home.path());
    agent.interrupt.interrupt(None);
    let polled = AtomicBool::new(false);
    let err = agent
        .metered_completion("anthropic", "fixture-model", &[], &[], async {
            polled.store(true, Ordering::SeqCst);
            Err(AgentError::AuthFailed("should not run".into()))
        })
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Interrupted { .. }));
    assert!(!polled.load(Ordering::SeqCst));
    assert_eq!(store.session_spend_usd("fixture").unwrap(), 0.0);
    // Budget spend must not be left unconfirmed.
    assert!(store.reset_session_spend("fixture").is_ok());
}

#[tokio::test]
async fn a_failed_charge_blocks_another_request_until_explicit_reset() {
    use std::sync::atomic::Ordering;
    let home = tempfile::tempdir().unwrap();
    let store = crate::SessionPersistence::new(home.path());
    assert_eq!(store.session_spend_usd("fixture").unwrap(), 0.0);
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_charge BEFORE UPDATE OF spent_usd ON sessions
        BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;",
    )
    .unwrap();
    let (mut agent, provider, _isolated) = capped_haiku_agent(0.01);
    agent.config.session_id = Some("fixture".into());
    let agent = agent.with_session_budget_root(home.path().into());
    assert!(agent.run(vec![Message::user("one")], None).await.is_err());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let failed = agent.metered_completion("anthropic", "fixture", &[], &[], async { unreachable!() });
    assert!(failed.await.is_err());
    conn.execute("UPDATE sessions SET budget_pending = 0", [])
        .unwrap();
    let failed = agent.metered_completion("anthropic", "fixture", &[], &[], async {
        Err(AgentError::LlmApi("fixture refusal".into()))
    });
    let err = failed.await.unwrap_err().to_string();
    assert!(
        err.contains("synthetic write failure") && err.contains("fixture refusal"),
        "{err}"
    );
    conn.execute_batch("DROP TRIGGER reject_charge").unwrap();
    let err = agent
        .run(vec![Message::user("two")], None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("unconfirmed spend"));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let running = store.lock_session_budget("fixture").unwrap();
    assert!(store.reset_session_spend("fixture").is_err());
    drop(running);
    store.reset_session_spend("fixture").unwrap();
    assert!(
        agent
            .run(vec![Message::user("new budget")], None)
            .await
            .unwrap()
            .finished_naturally
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_streamed_run_counts_what_earlier_runs_of_the_session_spent() {
    let (agent, _provider, _home) = capped_haiku_agent(0.01);
    agent.set_session_spent_usd(0.006);
    let result = agent
        .run_stream(vec![Message::user("two")], None, Some(Box::new(|_| {})))
        .await
        .expect("streamed run");
    assert!(!result.finished_naturally);
    assert!(tripped(&result));
}

#[tokio::test]
async fn gemini_streams_charge_the_session_cap_at_the_model_rate() {
    // The stream fixture reports 60,000 prompt tokens without a quoted cost.
    for (model, usd) in [("gemini-4-neon", 0.18), ("gemini-helium", 0.09)] {
        let (mut agent, provider, home) = capped_haiku_agent(0.08);
        agent.config.model = model.into();
        agent.config.provider = Some("google".into());
        agent.config.session_id = Some("fixture".into());
        let agent = agent.with_session_budget_root(home.path().into());
        let result = agent
            .run_stream(vec![Message::user("test")], None, Some(Box::new(|_| {})))
            .await
            .unwrap();
        assert!(
            (result.session_cost_usd.unwrap() - usd).abs() < 1e-9,
            "{model}"
        );
        assert!(tripped(&result), "{model}");
        let refused = agent.run(vec![Message::user("next")], None).await.unwrap();
        assert!(tripped(&refused), "{model}");
        assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn a_session_already_at_its_cap_makes_no_request() {
    use std::sync::atomic::Ordering;

    let (agent, provider, _home) = capped_haiku_agent(0.01);
    agent.set_session_spent_usd(0.01);
    let result = agent
        .run(vec![Message::user("three")], None)
        .await
        .expect("refused run");
    let streamed = agent
        .run_stream(vec![Message::user("four")], None, Some(Box::new(|_| {})))
        .await
        .expect("refused streamed run");

    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    for refused in [&result, &streamed] {
        assert!(!refused.finished_naturally);
        assert_eq!(refused.total_turns, 0);
        assert!(tripped(refused));
        assert_eq!(refused.session_cost_usd, Some(0.0));
    }
}

struct PartialUsageStallProvider;

#[async_trait::async_trait]
impl LlmProvider for PartialUsageStallProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        unreachable!("test exercises streaming interrupt path")
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        use futures::StreamExt;
        let chunk = Ok(StreamChunk {
            delta: Some(hermes_core::StreamDelta {
                content: Some("partial".to_string()),
                tool_calls: None,
                extra: None,
            }),
            finish_reason: None,
            usage: Some(six_milli_dollar_usage()),
        });
        futures::stream::once(async move { chunk })
            .chain(futures::stream::pending())
            .boxed()
    }
}

#[tokio::test]
async fn a_stream_interrupt_propagates_budget_charge_failure() {
    let home = tempfile::tempdir().unwrap();
    let store = crate::SessionPersistence::new(home.path());
    assert_eq!(store.session_spend_usd("fixture").unwrap(), 0.0);
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_charge BEFORE UPDATE OF spent_usd ON sessions
        BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;",
    )
    .unwrap();
    let mut config = AgentConfig {
        model: "anthropic:claude-haiku-5-5".to_string(),
        session_id: Some("fixture".into()),
        skip_memory: true,
        skip_context_files: true,
        max_cost_usd: Some(0.05),
        ..AgentConfig::default()
    };
    let _isolated = isolate_route_learning_home(&mut config);
    let agent = AgentLoop::new(
        config,
        Arc::new(ToolRegistry::new()),
        Arc::new(PartialUsageStallProvider),
    )
    .with_session_budget_root(home.path().into());
    let interrupt = agent.interrupt.clone();
    let err = agent
        .run_stream(
            vec![Message::user("interrupt with usage")],
            None,
            Some(Box::new(move |_| interrupt.interrupt(None))),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("synthetic write failure"),
        "expected budget charge failure on stream interrupt, got: {err}"
    );
}

/// How a request ends without a reported cost.
#[derive(Clone, Copy, Debug)]
enum Unreported {
    /// The provider answers with an error, as most do for a rate limit.
    Refused,
    /// A stop during a reply that is not streamed.
    StoppedWaiting,
    /// A stop during a streamed tool call.
    StoppedInToolCall,
    /// A stream that breaks after its first chunk.
    BrokenStream,
    /// A run that is dropped, as when the person quits.
    Abandoned,
}

struct UnreportedThenPlain {
    ending: Unreported,
    stop: crate::interrupt::InterruptController,
    requests: Mutex<Vec<Vec<Message>>>,
}

impl UnreportedThenPlain {
    /// Whether this is the first request.
    fn first(&self, messages: &[Message]) -> bool {
        let mut requests = self.requests.lock().unwrap();
        requests.push(messages.to_vec());
        requests.len() == 1
    }
}

#[async_trait::async_trait]
impl LlmProvider for UnreportedThenPlain {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        if self.first(messages) {
            if matches!(self.ending, Unreported::Refused) {
                return Err(AgentError::LlmApi("API error 400: fixture".into()));
            }
            if !matches!(self.ending, Unreported::Abandoned) {
                self.stop.interrupt(None);
            }
            return std::future::pending().await;
        }
        Ok(hermes_core::LlmResponse {
            message: Message::assistant("The timetable is ready."),
            usage: None,
            model: "anthropic:claude-haiku-5-5".into(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        assert!(self.first(messages), "only the first request is streamed");
        let chunk = StreamChunk {
            delta: Some(hermes_core::StreamDelta {
                content: None,
                tool_calls: Some(vec![hermes_core::ToolCallDelta {
                    index: 0,
                    id: Some("call-1".into()),
                    function: Some(hermes_core::FunctionCallDelta {
                        name: Some("terminal".into()),
                        arguments: Some(r#"{"command":"#.into()),
                    }),
                    extra_content: None,
                }]),
                extra: None,
            }),
            finish_reason: None,
            usage: None,
        };
        let stop = self.stop.clone();
        let broken = matches!(self.ending, Unreported::BrokenStream);
        futures::stream::once(async move { Ok(chunk) })
            .chain(futures::stream::once(async move {
                if broken {
                    return Err(AgentError::LlmApi("fixture refusal".into()));
                }
                stop.interrupt(None);
                std::future::pending().await
            }))
            .boxed()
    }
}

#[tokio::test]
async fn a_session_goes_on_after_a_request_without_a_reported_cost() {
    for ending in [
        Unreported::Refused,
        Unreported::StoppedWaiting,
        Unreported::StoppedInToolCall,
        Unreported::BrokenStream,
        Unreported::Abandoned,
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut config = AgentConfig {
            model: "anthropic:claude-haiku-5-5".into(),
            session_id: Some("fixture".into()),
            skip_memory: true,
            skip_context_files: true,
            max_cost_usd: Some(1.0),
            ..AgentConfig::default()
        };
        let _isolated = isolate_route_learning_home(&mut config);
        let stop = crate::interrupt::InterruptController::new();
        let provider = Arc::new(UnreportedThenPlain {
            ending,
            stop: stop.clone(),
            requests: Mutex::default(),
        });
        let registry = Arc::new(ToolRegistry::new());
        let agent = AgentLoop::with_interrupt(config, registry, provider.clone(), stop)
            .with_session_budget_root(home.path().into());

        let ask = vec![Message::user("Write a timetable. ".repeat(400))];
        let streamed = matches!(
            ending,
            Unreported::StoppedInToolCall | Unreported::BrokenStream
        );
        let run = async {
            if streamed {
                agent.run_stream(ask, None, Some(Box::new(|_| {}))).await
            } else {
                agent.run(ask, None).await
            }
        };
        let first = tokio::time::timeout(std::time::Duration::from_secs(5), run)
            .await
            .unwrap_or_else(|_| Err(AgentError::Timeout("dropped".into())));
        let spent = crate::SessionPersistence::new(home.path())
            .session_spend_usd("fixture")
            .unwrap();
        let mut history = match (ending, first) {
            (Unreported::Refused | Unreported::BrokenStream | Unreported::Abandoned, Err(_)) => {
                vec![Message::user("one")]
            }
            (_, Ok(result)) if result.interrupted => {
                let reported = result.session_cost_usd.unwrap();
                assert!((reported - spent).abs() < 1e-9, "{ending:?}: {reported}");
                result.messages
            }
            (_, other) => panic!("{ending:?}: {other:?}"),
        };
        let charged = !matches!(ending, Unreported::Refused);
        assert_eq!(spent > 0.0, charged, "{ending:?}: {spent}");
        assert!(spent < 0.1, "{ending:?}: {spent}");

        history.push(Message::user("Go on"));
        let second = agent.run(history, None).await;
        assert!(second.is_ok(), "{ending:?}: {second:?}");
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "{ending:?}");
        assert!(
            requests[1]
                .iter()
                .all(|m| m.tool_calls.is_none() && m.role != MessageRole::Assistant),
            "{ending:?}: a call without a result, or an empty reply, is sent"
        );
    }
}

/// The estimate keeps what the provider reported, prices cached input as such and counts the reply
/// received so far.
#[test]
fn an_estimate_starts_from_the_reported_usage() {
    let (agent, _, _home) = capped_haiku_agent(1.0);
    let messages = [Message::user("a".repeat(40_000))];
    let estimate = |reported: Option<UsageStats>, reply_chars: usize| {
        let mut reservation = agent
            .begin_budget_request("anthropic:claude-haiku-5-5", &messages, &[])
            .unwrap();
        reservation.reported = reported;
        reservation.reply_chars = reply_chars;
        reservation.estimate_usd()
    };
    let price = |usage: &UsageStats| {
        estimate_usage_cost_usd(usage, "anthropic:claude-haiku-5-5", &agent.config).unwrap()
    };
    let usage = |completion_tokens: u64, cache_read_tokens: u64| UsageStats {
        prompt_tokens: 10_000,
        completion_tokens,
        total_tokens: 10_000 + completion_tokens,
        estimated_cost: None,
        cache_read_tokens,
        cache_write_tokens: 0,
    };
    let cached = Some(usage(1, 9_000));
    assert!((estimate(cached.clone(), 8_000) - price(&usage(2_000, 9_000))).abs() < 1e-9);
    assert!((estimate(cached, 0) - price(&usage(1, 9_000))).abs() < 1e-9);
    assert!((estimate(None, 0) - price(&usage(0, 0))).abs() < 1e-3);
}

#[test]
fn refuse_charges_only_uncertain_errors_and_estimate_counts_reasoning_and_tool_calls() {
    for (err, billed) in [
        (AgentError::AuthFailed("401".into()), false),
        (
            AgentError::RateLimited {
                retry_after_secs: Some(1),
            },
            false,
        ),
        (AgentError::ContextTooLong, false),
        (AgentError::LlmApi("API error 400: bad".into()), false),
        (
            AgentError::LlmApi("Bedrock API error 422: bad".into()),
            false,
        ),
        (AgentError::LlmApi("API error 408: timeout".into()), true),
        (AgentError::LlmApi("API error 499: closed".into()), true),
        (AgentError::LlmApi("API error 4010: custom".into()), true),
        (AgentError::LlmApi("API error 503: down".into()), true),
        (AgentError::Timeout("timed out".into()), true),
        (AgentError::Interrupted { message: None }, true),
    ] {
        let (mut agent, _, home) = capped_haiku_agent(1.0);
        agent.config.session_id = Some("fixture".into());
        let agent = agent.with_session_budget_root(home.path().into());
        let _lock = agent.restore_session_budget().unwrap();
        let msgs = [Message::user("a".repeat(4_000))];
        let mut reservation = agent
            .begin_budget_request("anthropic:claude-haiku-5-5", &msgs, &[])
            .unwrap();
        let (_, settled) = reservation.refuse(err);
        assert!(settled);
        let spent = crate::SessionPersistence::new(home.path())
            .session_spend_usd("fixture")
            .unwrap();
        assert_eq!(spent > 0.0, billed, "spent={spent}");
    }

    let (agent, _, _home) = capped_haiku_agent(1.0);
    let plain = [Message::user("hi")];
    let mut rich = Message::assistant("hi");
    rich.reasoning_content = Some("r".repeat(40_000));
    rich.tool_calls = Some(vec![hermes_core::ToolCall {
        id: "call-1".into(),
        function: hermes_core::FunctionCall {
            name: "read_file".into(),
            arguments: "x".repeat(40_000),
        },
        extra_content: None,
    }]);
    let rich_msgs = [rich];
    let base_est = agent
        .begin_budget_request("anthropic:claude-haiku-5-5", &plain, &[])
        .unwrap()
        .estimate_usd();
    let rich_est = agent
        .begin_budget_request("anthropic:claude-haiku-5-5", &rich_msgs, &[])
        .unwrap()
        .estimate_usd();
    assert!(rich_est > base_est, "rich={rich_est} base={base_est}");
}

#[test]
fn drop_logs_when_charge_cannot_be_saved_and_begin_budget_request_enforces_cap() {
    let (mut agent, _, home) = capped_haiku_agent(0.01);
    agent.config.session_id = Some("fixture".into());
    let agent = agent.with_session_budget_root(home.path().into());
    let _lock = agent.restore_session_budget().unwrap();
    let store = crate::SessionPersistence::new(home.path());

    // Below cap: allowed.
    store.begin_budget_request("fixture").unwrap();
    store.charge_session("fixture", 0.009).unwrap();
    let mut res = agent
        .begin_budget_request("anthropic:claude-haiku-5-5", &[], &[])
        .unwrap();
    res.settle(0.0).unwrap();

    // At cap and above cap: rejected before opening another reservation.
    for spent in [0.01, 0.02] {
        let store = crate::SessionPersistence::new(home.path());
        let current = store.session_spend_usd("fixture").unwrap();
        store.begin_budget_request("fixture").unwrap();
        store.charge_session("fixture", spent - current).unwrap();
        let err = agent
            .begin_budget_request("anthropic:claude-haiku-5-5", &[], &[])
            .err()
            .expect("must refuse at or above cap");
        assert!(
            err.to_string().contains("Cost guard tripped"),
            "unexpected err: {err}"
        );
    }

    // Force charge write failure on Drop to cover the unconfirmed warning path.
    let (mut agent2, _, home2) = capped_haiku_agent(1.0);
    agent2.config.session_id = Some("fixture-drop".into());
    let agent2 = agent2.with_session_budget_root(home2.path().into());
    let _lock2 = agent2.restore_session_budget().unwrap();
    let reservation = agent2
        .begin_budget_request("anthropic:claude-haiku-5-5", &[], &[])
        .unwrap();
    let conn = rusqlite::Connection::open(home2.path().join("sessions.db")).unwrap();
    conn.execute_batch("DROP TABLE sessions;").unwrap();
    drop(conn);
    drop(reservation);
}

struct RetryThenFailOrSucceed {
    calls: std::sync::atomic::AtomicUsize,
    second_reply: Option<hermes_core::LlmResponse>,
}

#[async_trait::async_trait]
impl LlmProvider for RetryThenFailOrSucceed {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n == 0 {
            return Err(AgentError::LlmApi("API error 503: down".into()));
        }
        Ok(self.second_reply.clone().unwrap())
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        futures::StreamExt::boxed(futures::stream::empty())
    }
}

#[tokio::test]
async fn retry_stops_when_estimate_reaches_cap_and_ordinary_run_includes_estimate() {
    // Attempt 1 fails with 503 and charges an estimate >= cap: attempt 2 must not run.
    let (mut agent, _, home) = capped_haiku_agent(0.0005);
    agent.config.session_id = Some("cap-retry".into());
    agent.config.retry.max_retries = 2;
    agent.config.retry.base_delay_ms = 1;
    let provider = Arc::new(RetryThenFailOrSucceed {
        calls: std::sync::atomic::AtomicUsize::new(0),
        second_reply: Some(hermes_core::LlmResponse {
            message: Message::assistant("should not run"),
            usage: Some(six_milli_dollar_usage()),
            model: "claude-haiku-5-5".into(),
            finish_reason: Some("end_turn".into()),
        }),
    });
    let agent = AgentLoop::new(
        agent.config,
        Arc::new(ToolRegistry::new()),
        provider.clone(),
    )
    .with_session_budget_root(home.path().into());
    let err = agent
        .run(vec![Message::user("a".repeat(20_000))], None)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("Cost guard tripped"),
        "expected cap refusal on retry, got {err}"
    );
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        futures::StreamExt::next(&mut provider.chat_completion_stream(
            &[],
            &[],
            None,
            None,
            None,
            None,
        ))
        .await
        .is_none()
    );

    // Attempt 1 fails with 503 (estimate < cap), attempt 2 succeeds below cap:
    // ordinary completion result.session_cost_usd includes both charges.
    let (mut agent2, _, home2) = capped_haiku_agent(1.0);
    agent2.config.session_id = Some("est-plus-ok".into());
    agent2.config.retry.max_retries = 2;
    agent2.config.retry.base_delay_ms = 1;
    let provider2 = Arc::new(RetryThenFailOrSucceed {
        calls: std::sync::atomic::AtomicUsize::new(0),
        second_reply: Some(hermes_core::LlmResponse {
            message: Message::assistant("recovered"),
            usage: Some(six_milli_dollar_usage()),
            model: "claude-haiku-5-5".into(),
            finish_reason: Some("end_turn".into()),
        }),
    });
    let agent2 = AgentLoop::new(
        agent2.config,
        Arc::new(ToolRegistry::new()),
        provider2.clone(),
    )
    .with_session_budget_root(home2.path().into());
    let result = agent2
        .run(vec![Message::user("a".repeat(20_000))], None)
        .await
        .unwrap();
    let total_saved = crate::SessionPersistence::new(home2.path())
        .session_spend_usd("est-plus-ok")
        .unwrap();
    let reported = result.session_cost_usd.unwrap();
    assert!(result.finished_naturally);
    assert!(
        (reported - total_saved).abs() < 1e-9,
        "reported={reported} saved={total_saved}"
    );
    assert!(
        reported > 0.006,
        "must include attempt 1 estimate: {reported}"
    );
}

#[test]
fn settlement_io_error_wrapping_context_overflow_is_not_classified_too_long() {
    let io_err =
        AgentError::Io("disk full (after: API error 400: maximum context length exceeded)".into());
    assert!(matches!(
        LlmAttemptOutcome::failed(io_err, false),
        LlmAttemptOutcome::EarlyReturn(Err(AgentError::Io(_)))
    ));
    let api_err = AgentError::LlmApi("API error 400: maximum context length exceeded".into());
    assert!(matches!(
        LlmAttemptOutcome::failed(api_err, false),
        LlmAttemptOutcome::TooLong(_)
    ));
}

/// Asks for a tool for $0.006, then refuses the next request.
#[derive(Default)]
struct ToolThenRefused(std::sync::atomic::AtomicUsize);

impl ToolThenRefused {
    fn next(&self) -> Result<(), AgentError> {
        match self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => Ok(()),
            _ => Err(AgentError::AuthFailed("fixture refusal".into())),
        }
    }
}

#[async_trait::async_trait]
impl LlmProvider for ToolThenRefused {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        self.next()?;
        Ok(hermes_core::LlmResponse {
            message: Message::assistant_with_tool_calls(
                None,
                vec![ToolCall {
                    id: "call_1".into(),
                    function: hermes_core::FunctionCall {
                        name: "fixture_lookup".into(),
                        arguments: "{}".into(),
                    },
                    extra_content: None,
                }],
            ),
            usage: Some(six_milli_dollar_usage()),
            model: "claude-haiku-5-5".into(),
            finish_reason: Some("tool_calls".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        let chunk = self.next().map(|()| StreamChunk {
            delta: Some(hermes_core::StreamDelta {
                content: None,
                tool_calls: Some(vec![hermes_core::ToolCallDelta {
                    index: 0,
                    id: Some("call_1".into()),
                    function: Some(hermes_core::FunctionCallDelta {
                        name: Some("fixture_lookup".into()),
                        arguments: Some("{}".into()),
                    }),
                    extra_content: None,
                }]),
                extra: None,
            }),
            finish_reason: Some("tool_calls".into()),
            usage: Some(six_milli_dollar_usage()),
        });
        futures::StreamExt::boxed(futures::stream::iter([chunk]))
    }
}

#[tokio::test]
async fn a_failed_run_still_reports_what_it_spent() {
    for streaming in [false, true] {
        let (mut agent, _, _home) = capped_haiku_agent(1.0);
        agent.llm_provider = Arc::new(ToolThenRefused::default());
        let ask = vec![Message::user("look it up")];
        let result = if streaming {
            agent.run_stream(ask, None, Some(Box::new(|_| {}))).await
        } else {
            agent.run(ask, None).await
        };
        assert!(result.is_err(), "streaming: {streaming}");
        let cost = agent.run_cost_usd(&result).unwrap();
        assert!((cost - 0.006).abs() < 1e-9, "streaming: {streaming}: {cost}");
    }
}

#[test]
fn the_cost_guard_never_moves_to_a_dearer_fallback() {
    const HAIKU: &str = "anthropic:claude-haiku-5-5";
    const OPUS: &str = "anthropic:claude-opus-5-6";
    for (primary, fallback, expected) in [
        (HAIKU, OPUS, None),
        (OPUS, HAIKU, Some(HAIKU)),
        // A model with no listed price, such as a local one.
        (HAIKU, "fixture:local", Some("fixture:local")),
        // With no fallback set, the built-in choice has to be cheaper too.
        ("openai:gpt-4.1-nano", "", None),
        ("openai:gpt-4.1", "", Some("openai:gpt-6-luna")),
    ] {
        let (mut agent, _, _home) = capped_agent(1.0, primary, "unused");
        agent.config.retry.fallback_model = Some(fallback.into());
        assert_eq!(
            agent.resolve_cost_degrade_model().as_deref(),
            expected,
            "{primary} to {fallback}"
        );
    }
}

#[tokio::test]
async fn the_cost_guard_leaves_a_free_model_alone() {
    const HAIKU: &str = "anthropic:claude-haiku-5-5";
    const OPUS: &str = "anthropic:claude-opus-5-6";
    for (primary, reply, fallback, switches) in [
        (OPUS, "claude-opus-5-6", HAIKU, true),
        ("fixture-local", "fixture-local", OPUS, false),
    ] {
        let (mut agent, _, _home) = capped_agent(2.0, primary, reply);
        agent.config.retry.fallback_model = Some(fallback.into());
        // Spent earlier in the session, perhaps on another model.
        agent.set_session_spent_usd(1.7);
        let result = agent.run(vec![Message::user("hi")], None).await.unwrap();
        let switched = result.messages.iter().any(|message| {
            (message.content.as_deref()).is_some_and(|text| text.contains("Switching to cheaper"))
        });
        assert_eq!(switched, switches, "{primary}");
    }
}
