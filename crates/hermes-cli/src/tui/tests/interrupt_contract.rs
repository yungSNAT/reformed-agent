// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// A tool that works until its call ends, then reports whether a panic ended it.
struct EndlessTool {
    started: mpsc::UnboundedSender<()>,
    ended: std::sync::mpsc::Sender<bool>,
}

struct ReportEnd(std::sync::mpsc::Sender<bool>);

impl Drop for ReportEnd {
    fn drop(&mut self) {
        let _ = self.0.send(std::thread::panicking());
    }
}

#[async_trait::async_trait]
impl hermes_core::ToolHandler for EndlessTool {
    async fn execute(&self, _params: serde_json::Value) -> Result<String, hermes_core::ToolError> {
        let _end = ReportEnd(self.ended.clone());
        let _ = self.started.send(());
        for _ in 0..1_000 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok("ran to the end".to_string())
    }

    fn schema(&self) -> hermes_core::ToolSchema {
        hermes_core::ToolSchema::new(
            "todo",
            "Works until it is stopped",
            hermes_core::JsonSchema::new("object"),
        )
    }
}

/// Replaces the built-in `todo` tool, which the agent already offers, with an [`EndlessTool`].
fn install_endless_tool(app: &App) -> (mpsc::UnboundedReceiver<()>, std::sync::mpsc::Receiver<bool>) {
    let (started, starts) = mpsc::unbounded_channel();
    let (ended, ends) = std::sync::mpsc::channel();
    let tool: std::sync::Arc<dyn hermes_core::ToolHandler> =
        std::sync::Arc::new(EndlessTool { started, ended });
    assert!(app.tool_registry.deregister("todo"), "todo is built in");
    app.tool_registry.register(
        "todo",
        "todo",
        tool.schema(),
        tool,
        std::sync::Arc::new(|| true),
        vec![],
        true,
        "Works until it is stopped",
        "T",
        None,
    );
    (starts, ends)
}

fn interrupt_reply(message: serde_json::Value, finish_reason: &str) -> wiremock::ResponseTemplate {
    wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "id": "cmpl-interrupt",
        "object": "chat.completion",
        "choices": [{"index": 0, "message": message, "finish_reason": finish_reason}]
    }))
}

fn interrupt_tool_call() -> wiremock::ResponseTemplate {
    let call = serde_json::json!({
        "id": "call-1",
        "type": "function",
        "function": {"name": "todo", "arguments": "{}"}
    });
    interrupt_reply(
        serde_json::json!({"role": "assistant", "content": null, "tool_calls": [call]}),
        "tool_calls",
    )
}

/// An app on a local model that answers with `replies`, in order, the last one repeated.
async fn interrupt_app(replies: Vec<wiremock::ResponseTemplate>) -> (App, wiremock::MockServer) {
    std::env::set_var("HERMES_CONTEXTLATTICE_UI_STATUS", "0");
    let server = wiremock::MockServer::start().await;
    let last = replies.len() - 1;
    for (index, reply) in replies.into_iter().enumerate() {
        let mock = wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(reply);
        let mock = if index == last {
            mock
        } else {
            mock.up_to_n_times(1)
        };
        mock.mount(&server).await;
    }
    std::fs::write(
        hermes_config::hermes_home().join("config.yaml"),
        format!(
            "model: ollama-local:fixture-model\n\
             llm_providers:\n  ollama-local:\n    base_url: {}/v1\n    discover_models: false\n    \
             models: [fixture-model]\n\
             streaming:\n  enabled: false\n",
            server.uri()
        ),
    )
    .unwrap();
    let mut app = App::new(crate::cli::Cli::try_parse_from(["hermes"]).unwrap())
        .await
        .unwrap();
    let (events, _) = mpsc::unbounded_channel();
    app.set_stream_handle(Some(StreamHandle::from(events)));
    (app, server)
}

#[test]
fn quitting_whilst_a_tool_runs_ends_the_tool_before_the_runtime() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::quitting_whilst_a_tool_runs_ends_the_tool_before_the_runtime",
    ) {
        return;
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (server, ends) = runtime.block_on(async {
        let (mut app, server) = interrupt_app(vec![interrupt_tool_call()]).await;
        let (mut starts, ends) = install_endless_tool(&app);
        let mut state = TuiState::default();
        let (events, _lane) = mpsc::unbounded_channel();
        let mut task = spawn_tui_direct_agent_turn(&mut app, &mut state, "use the tool", events);
        starts.recv().await.expect("the tool started");

        assert!(maybe_finish_tui_quit(Some("tui_quit"), &mut app, &mut state, &mut task).await);
        assert!(!app.running);
        (server, ends)
    });
    drop(server);
    // As the process does on its way out.
    drop(runtime);
    assert_eq!(
        ends.recv_timeout(Duration::from_secs(5)),
        Ok(false),
        "the tool's call ended in a panic"
    );
}

fn conversation(app: &App) -> Vec<(hermes_core::MessageRole, String)> {
    app.messages
        .iter()
        .map(|message| (message.role, message.content.clone().unwrap_or_default()))
        .collect()
}

fn stop_notices(app: &App) -> usize {
    app.ui_messages
        .iter()
        .filter(|entry| entry.message.content.as_deref() == Some(INTERRUPTED_NOTICE))
        .count()
}

/// Runs `prompt` as a direct turn to its end and returns the last message's text.
async fn complete_direct_turn(app: &mut App, state: &mut TuiState, prompt: &str) -> String {
    let (events, mut lane) = mpsc::unbounded_channel();
    let task = spawn_tui_direct_agent_turn(app, state, prompt, events).expect("the turn starts");
    task.await.unwrap();
    while let Some(event) = lane.recv().await {
        process_stream_lane_event(app, state, event);
    }
    assert!(!state.processing);
    conversation(app).pop().unwrap().1
}

#[tokio::test]
async fn each_ctrl_c_interrupts_until_the_wait_for_one_fails() {
    let waits = std::cell::Cell::new(0);
    let interrupts = std::cell::Cell::new(0);
    let ctrl_c = async || {
        waits.set(waits.get() + 1);
        match waits.get() {
            1 | 2 => Ok(()),
            _ => Err(std::io::Error::other("signal unavailable")),
        }
    };
    wait_for_ctrl_c(ctrl_c, || interrupts.set(interrupts.get() + 1)).await;
    assert_eq!((waits.get(), interrupts.get()), (3, 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_stops_a_running_tool_and_keeps_the_chat_open() {
    use hermes_core::MessageRole::{Tool, User};
    if !crate::isolated_test_profile::enter(
        "tui::tests::ctrl_c_stops_a_running_tool_and_keeps_the_chat_open",
    ) {
        return;
    }
    for rebuilt in [false, true] {
        let answer = serde_json::json!({"role": "assistant", "content": "Next answer"});
        let (mut app, _server) =
            interrupt_app(vec![interrupt_tool_call(), interrupt_reply(answer, "stop")]).await;
        if rebuilt {
            // A model switch builds a new agent.
            app.try_switch_model("ollama-local:fixture-model").unwrap();
        }
        let (mut starts, ends) = install_endless_tool(&app);
        let mut state = TuiState::default();
        let (events, mut lane) = mpsc::unbounded_channel();
        let mut task = spawn_tui_direct_agent_turn(&mut app, &mut state, "use the tool", events);
        starts.recv().await.expect("the tool started");

        assert!(stop_running_turn(&mut app, &mut state, &mut task, &mut lane).await);
        assert_eq!(ends.try_recv(), Ok(false), "the tool has ended");
        assert!(app.running && task.is_none() && !state.processing);
        assert_eq!(stop_notices(&app), 1);
        let activity = state.recent_activity.join("\n");
        assert!(activity.contains("interrupted after"), "{activity}");
        assert!(!activity.contains("completed in"), "{activity}");
        let kept = conversation(&app);
        assert!(kept.contains(&(User, "use the tool".to_string())), "{kept:?}");
        assert!(
            kept.iter().any(|(role, text)| *role == Tool && text.contains("stopped by the user")),
            "{kept:?}"
        );

        assert_eq!(
            complete_direct_turn(&mut app, &mut state, "carry on").await,
            "Next answer"
        );
        // Idle again, Ctrl+C is left to quit.
        assert!(!stop_running_turn(&mut app, &mut state, &mut task, &mut lane).await);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_drops_a_turn_that_ignores_it_and_the_next_prompt_still_runs() {
    use hermes_core::MessageRole::{Assistant, User};
    if !crate::isolated_test_profile::enter(
        "tui::tests::ctrl_c_drops_a_turn_that_ignores_it_and_the_next_prompt_still_runs",
    ) {
        return;
    }
    let answer = serde_json::json!({"role": "assistant", "content": "Next answer"});
    let (mut app, _server) = interrupt_app(vec![interrupt_reply(answer, "stop")]).await;
    let mut state = TuiState::default();
    let (events, mut lane) = mpsc::unbounded_channel();
    app.messages.push(Message::user("a slow question"));
    state.begin_processing_cycle("fixture");
    let mut task = Some(tokio::spawn(std::future::pending()));
    events.send(Event::StreamDelta("Half an ans".into())).unwrap();

    let pressed = Instant::now();
    assert!(stop_running_turn(&mut app, &mut state, &mut task, &mut lane).await);
    assert!(pressed.elapsed() < Duration::from_secs(10));
    assert!(app.running && task.is_none() && !state.processing);
    assert!(state.status_message.is_empty() && state.stream_buffer.is_empty());
    assert_eq!(stop_notices(&app), 1);
    assert_eq!(
        conversation(&app),
        [
            (User, "a slow question".to_string()),
            (Assistant, "Half an ans".to_string())
        ]
    );

    assert_eq!(
        complete_direct_turn(&mut app, &mut state, "carry on").await,
        "Next answer"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_during_a_later_reply_keeps_the_tool_round_and_only_a_later_press_exits() {
    use hermes_core::MessageRole::Tool;
    if !crate::isolated_test_profile::enter(
        "tui::tests::ctrl_c_during_a_later_reply_keeps_the_tool_round_and_only_a_later_press_exits",
    ) {
        return;
    }
    let answer = |text| {
        interrupt_reply(
            serde_json::json!({"role": "assistant", "content": text}),
            "stop",
        )
    };
    let (mut app, server) = interrupt_app(vec![
        interrupt_tool_call(),
        answer("Too late").set_delay(Duration::from_secs(60)),
        answer("Next answer"),
    ])
    .await;
    let mut state = TuiState::default();
    let (events, mut lane) = mpsc::unbounded_channel();
    let mut task = spawn_tui_direct_agent_turn(&mut app, &mut state, "do the work", events);
    while server.received_requests().await.unwrap().len() < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    handle_ctrl_c(&mut app, &mut state, &mut task, &mut lane, Instant::now()).await;
    assert!(app.running && task.is_none() && !state.processing);
    assert!(state.status_message.is_empty());
    // A double press, or a held key.
    for _ in 0..2 {
        handle_ctrl_c(&mut app, &mut state, &mut task, &mut lane, Instant::now()).await;
        assert!(app.running);
        assert!(state.status_message.contains("press Ctrl+C to exit"));
    }
    assert_eq!(stop_notices(&app), 1);
    assert!(conversation(&app).iter().any(|(role, _)| *role == Tool));

    assert_eq!(
        complete_direct_turn(&mut app, &mut state, "carry on").await,
        "Next answer"
    );
    let asked = server.received_requests().await.unwrap();
    let next = asked.last().unwrap().body_json::<serde_json::Value>().unwrap();
    assert!(
        next["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "tool" && message["tool_call_id"] == "call-1"),
        "{next}"
    );

    assert!(state.stopped_at.is_none(), "a new turn ends the wait");
    // A press counts from when it was read, however late it is handled.
    let stopped = Instant::now().checked_sub(2 * STOP_COOLDOWN).unwrap();
    for (pause, runs) in [(STOP_COOLDOWN / 2, true), (STOP_COOLDOWN, false)] {
        state.stopped_at = Some(stopped);
        handle_ctrl_c(&mut app, &mut state, &mut task, &mut lane, stopped + pause).await;
        assert_eq!(app.running, runs, "{pause:?}");
    }
}

#[tokio::test]
async fn a_clarify_question_never_waits_on_the_interfaces_own_input() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_clarify_question_never_waits_on_the_interfaces_own_input",
    ) {
        return;
    }
    let (app, _server) = interrupt_app(vec![interrupt_tool_call()]).await;
    let question = serde_json::json!({"question": "Which one?", "choices": ["a", "b"]});
    std::env::remove_var("HERMES_CLARIFY_AUTO_ANSWER");
    let non_tui = app.tool_registry.dispatch_async("clarify", question.clone()).await;
    let non_tui: serde_json::Value = serde_json::from_str(&non_tui).unwrap();
    assert_eq!(non_tui["source"], "non_interactive_fallback");
    assert_eq!(non_tui["answer"], "a");

    crate::runtime_tool_wiring::wire_tui_clarify_backend(&app.tool_registry);
    let refused = app.tool_registry.dispatch_async("clarify", question.clone()).await;
    assert!(refused.contains("Ask it in your reply"), "{refused}");

    std::env::set_var("HERMES_CLARIFY_AUTO_ANSWER", "b");
    let answered = app.tool_registry.dispatch_async("clarify", question).await;
    let answered: serde_json::Value = serde_json::from_str(&answered).unwrap();
    assert_eq!(answered["answer"], "b");
}

#[tokio::test]
async fn a_dropped_managed_turn_keeps_its_prompt_and_stays_interrupted() {
    use hermes_core::MessageRole::User;
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_dropped_managed_turn_keeps_its_prompt_and_stays_interrupted",
    ) {
        return;
    }
    let (mut app, _server) = interrupt_app(vec![interrupt_tool_call()]).await;
    let mut state = TuiState::default();
    app.quorum_armed_once = true;
    app.messages.push(Message::system("[QUORUM_MODE] quorum armed"));
    std::env::set_var("HERMES_MODEL", "fixture:voter");
    app.push_ui_user("ask the quorum");
    state.begin_processing_cycle("fixture");
    state.managed_prompt = Some("ask the quorum".to_string());
    // As a quorum does when 1 voter takes the interrupt and the next one starts.
    let stop = app.interrupt_controller.clone();
    let mut task = Some(tokio::spawn(async move {
        stop.interrupted().await;
        stop.clear_interrupt();
        std::future::pending().await
    }));
    let (_events, mut lane) = mpsc::unbounded_channel();

    assert!(stop_running_turn(&mut app, &mut state, &mut task, &mut lane).await);
    assert_eq!(conversation(&app), [(User, "ask the quorum".to_string())]);
    assert_eq!(app.input_history, ["ask the quorum"]);
    assert_eq!(app.history_index, 1);
    assert!(!app.quorum_armed_once);
    assert_eq!(std::env::var("HERMES_MODEL").unwrap(), app.current_model);
    let shown: Vec<_> = app
        .ui_messages
        .iter()
        .filter_map(|entry| entry.message.content.as_deref())
        .collect();
    assert_eq!(shown, [INTERRUPTED_NOTICE]);
    assert!(app.interrupt_controller.is_interrupted());

    state.managed_prompt = Some("ask the quorum".to_string());
    state.begin_processing_cycle("fixture");
    assert_eq!(state.managed_prompt, None);
}

#[tokio::test]
async fn a_managed_turn_that_ends_on_a_stop_is_labelled_as_interrupted() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_managed_turn_that_ends_on_a_stop_is_labelled_as_interrupted",
    ) {
        return;
    }
    let (mut app, _server) = interrupt_app(vec![interrupt_tool_call()]).await;
    for (interrupted, label) in [(true, "interrupted after"), (false, "completed in")] {
        let mut finished = Box::new(app.clone());
        finished.last_run_interrupted = interrupted;
        let mut state = TuiState::default();
        state.begin_processing_cycle("fixture");
        let done = Event::ManagedAppRunComplete {
            result: Ok(finished),
            elapsed_secs: 0.5,
        };
        process_stream_lane_event(&mut app, &mut state, done);
        let activity = state.recent_activity.join("\n");
        assert!(activity.contains(label), "{activity}");
    }

    // A stale interruption notice on ui_messages must not relabel a clean managed turn.
    let mut finished = Box::new(app.clone());
    finished.push_ui_assistant(INTERRUPTED_NOTICE);
    finished.last_run_interrupted = false;
    let mut state = TuiState::default();
    state.begin_processing_cycle("fixture");
    process_stream_lane_event(
        &mut app,
        &mut state,
        Event::ManagedAppRunComplete {
            result: Ok(finished),
            elapsed_secs: 0.5,
        },
    );
    let activity = state.recent_activity.join("\n");
    assert!(activity.contains("completed in"), "{activity}");
    assert!(!activity.contains("interrupted after"), "{activity}");
}

#[tokio::test]
async fn preserve_interrupt_keeps_stop_for_queued_managed_turn_only() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::preserve_interrupt_keeps_stop_for_queued_managed_turn_only",
    ) {
        return;
    }
    let answer = serde_json::json!({"role": "assistant", "content": "Answered"});
    let (mut app, server) = interrupt_app(vec![interrupt_reply(answer, "stop")]).await;

    app.preserve_interrupt_on_next_run = true;
    app.interrupt_controller.interrupt(None);
    app.submit_user_message("queued stop").await.unwrap();
    assert!(app.last_run_interrupted);
    assert!(!app.preserve_interrupt_on_next_run);
    assert!(server.received_requests().await.unwrap().is_empty());

    app.interrupt_controller.clear_interrupt();
    app.interrupt_controller.interrupt(None);
    app.submit_user_message("fresh turn").await.unwrap();
    assert!(!app.last_run_interrupted);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn ctrl_c_during_a_slash_command_stops_it_and_keeps_other_input() {
    use crossterm::event::{KeyCode, KeyModifiers};
    let stop = InterruptController::new();
    let (sender, mut input) = mpsc::unbounded_channel();
    let key = |code, modifiers| TerminalEvent::Key(KeyEvent::new(code, modifiers));
    let read_at = Instant::now();
    for event in [
        key(KeyCode::Char('a'), KeyModifiers::NONE),
        key(KeyCode::Char('c'), KeyModifiers::CONTROL),
        TerminalEvent::Paste("b".to_string()),
        key(KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        assert!(sender.send((event, read_at)).is_ok());
    }
    let command = async {
        stop.interrupted().await;
        "stopped"
    };
    let mut held = std::collections::VecDeque::new();
    let mut stopped_at = None;
    let done = tokio::time::timeout(
        Duration::from_secs(5),
        run_command_until_stopped(command, &stop, &mut input, &mut held, &mut stopped_at),
    )
    .await
    .expect("Ctrl+C reaches the command");
    assert_eq!(done, "stopped");
    assert!(sender.send((key(KeyCode::Char('c'), KeyModifiers::NONE), read_at)).is_ok());
    assert!(matches!(
        next_terminal_event(&mut held, &mut input).await,
        Some((TerminalEvent::Key(KeyEvent { code: KeyCode::Char('a'), .. }), at)) if at == read_at
    ));
    assert!(matches!(
        next_terminal_event(&mut held, &mut input).await,
        Some((TerminalEvent::Paste(text), _)) if text == "b"
    ));
    assert!(matches!(
        next_terminal_event(&mut held, &mut input).await,
        Some((TerminalEvent::Key(KeyEvent { code: KeyCode::Char('c'), .. }), _))
    ));
    assert!(held.is_empty());
    assert!(input.try_recv().is_err(), "the second press has done its work");
    assert!(stopped_at.is_some());

    // A press the command never saw was still meant for it.
    for (presses, expected) in [(0, false), (1, true)] {
        for _ in 0..presses {
            let ctrl_c = key(KeyCode::Char('c'), KeyModifiers::CONTROL);
            assert!(sender.send((ctrl_c, read_at)).is_ok());
        }
        let mut stopped_at = None;
        let ready = std::future::ready(());
        run_command_until_stopped(ready, &stop, &mut input, &mut held, &mut stopped_at).await;
        assert_eq!(stopped_at.is_some(), expected);
        assert!(held.is_empty());
        assert!(input.try_recv().is_err());
    }

    // Any other key waits for the interface.
    assert!(sender.send((key(KeyCode::Char('a'), KeyModifiers::NONE), read_at)).is_ok());
    let mut stopped_at = None;
    let ready = std::future::ready(());
    run_command_until_stopped(ready, &stop, &mut input, &mut held, &mut stopped_at).await;
    assert!(stopped_at.is_none());
    assert_eq!(held.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupt_before_the_model_is_asked_still_stops_the_turn() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::an_interrupt_before_the_model_is_asked_still_stops_the_turn",
    ) {
        return;
    }
    let answer = serde_json::json!({"role": "assistant", "content": "Answered"});
    let (mut app, server) = interrupt_app(vec![interrupt_reply(answer, "stop")]).await;
    // The turn first waits on this status check.
    wiremock::Mock::given(wiremock::matchers::path("/status"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_delay(Duration::from_millis(500)))
        .mount(&server)
        .await;
    std::env::set_var("HERMES_CONTEXTLATTICE_UI_STATUS", "1");
    std::env::set_var("CONTEXTLATTICE_ORCHESTRATOR_URL", server.uri());

    let stop = app.interrupt_controller.clone();
    let (turn, ()) = tokio::join!(app.submit_user_message("hello"), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop.interrupt(None);
    });
    turn.unwrap();
    let asked = server.received_requests().await.unwrap();
    assert!(asked.iter().any(|request| request.url.path() == "/status"));
    assert!(!asked.iter().any(|request| request.url.path() == "/v1/chat/completions"));
}

#[tokio::test]
async fn the_stop_command_reaches_the_first_agent_and_a_rebuilt_one() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::the_stop_command_reaches_the_first_agent_and_a_rebuilt_one",
    ) {
        return;
    }
    let (mut app, _server) = interrupt_app(vec![interrupt_tool_call()]).await;
    for _ in 0..2 {
        assert!(!app.agent.interrupt.is_interrupted());
        commands::handle_slash_command(&mut app, "/stop", &[])
            .await
            .unwrap();
        assert!(app.agent.interrupt.is_interrupted());
        app.interrupt_controller.clear_interrupt();
        app.try_switch_model("ollama-local:fixture-model").unwrap();
    }
}
