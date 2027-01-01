// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

const RETRY_MESSAGE: &str = "The model provider could not finish the response. Try again.";

const PROVIDER_ERROR_CASES: &[(&str, &str)] = &[
    (
        "LLM API error: LLM API error: API error 520 <unknown status code>: <html>private</html>",
        "Model provider returned HTTP 520. Try again shortly.",
    ),
    (
        "LLM API error: API error 503 Service Unavailable: private response\nsecond line",
        "Model provider returned HTTP 503. Try again shortly.",
    ),
    (
        "LLM API error: API error 400: private data",
        "Model provider returned HTTP 400. Check the model name and provider settings.",
    ),
    (
        "LLM API error: API error 401 Unauthorized: private",
        "Model provider returned HTTP 401. Check your sign-in and access to this model.",
    ),
    (
        "LLM API error: Bedrock API error 403: private",
        "Model provider returned HTTP 403. Check your sign-in and access to this model.",
    ),
    (
        "LLM API error: API error 429 Too Many Requests: private",
        "Model provider returned HTTP 429. Wait a moment before trying again.",
    ),
    (
        "LLM API error: API error 500: private | failover attempts failed: private",
        "Model provider returned HTTP 500. Try again shortly.",
    ),
    (
        "API error 599",
        "Model provider returned HTTP 599. Try again shortly.",
    ),
    (
        "LLM API error: API error invalid: private data",
        "The model provider rejected the request. Check your provider settings.",
    ),
    (
        "LLM API error: Authentication failed: Bedrock authorization failed: private",
        "Bedrock denied access. Check your credentials and model permissions.",
    ),
    (
        "LLM API error: HTTP request failed: Refused cross-origin redirect from private",
        "The model provider redirected to another site. Check its address.",
    ),
    (
        "LLM API error: HTTP request failed after reconnect retry: private",
        "Could not reach the model provider. Check its address and your connection.",
    ),
    ("LLM API error: response failed: private", RETRY_MESSAGE),
    (
        "LLM API error: Invalid Bedrock response shape: private",
        RETRY_MESSAGE,
    ),
    (
        "LLM API error: Bedrock model overloaded: private",
        RETRY_MESSAGE,
    ),
    (
        "LLM API error: timeout | failover attempts failed: private",
        RETRY_MESSAGE,
    ),
    (
        "LLM API error: No choices in response (error=private details)",
        RETRY_MESSAGE,
    ),
    (
        "LLM API error: Empty choices array (message=private details)",
        RETRY_MESSAGE,
    ),
    (
        "LLM API error: Invalid Bedrock ConverseStream shape: private details",
        RETRY_MESSAGE,
    ),
    ("Local session error", "Local session error"),
];

#[test]
fn provider_errors_keep_the_status_and_omit_response_bodies() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::modals_events::modal_runtime::tests::provider_errors_keep_the_status_and_omit_response_bodies",
    ) {
        return;
    }
    let mut app = crate::tui::tests::build_test_app(&hermes_config::hermes_home());
    let history = app.messages.clone();
    for &(error, expected) in PROVIDER_ERROR_CASES {
        for event in [
            Event::AgentRunComplete {
                result: Err(error.into()),
                elapsed_secs: 0.25,
            },
            Event::ManagedAppRunComplete {
                result: Err(error.into()),
                elapsed_secs: 0.25,
            },
        ] {
            let mut state = TuiState {
                processing: true,
                awaiting_run_complete: true,
                ..TuiState::default()
            };
            let before = app.ui_messages.len();
            assert!(process_stream_lane_event(&mut app, &mut state, event));
            assert!(!state.processing);
            assert!(!state.awaiting_run_complete);
            assert_eq!(state.status_message, format!("Error: {expected}"));
            assert!(state.recent_activity.iter().any(|s| s.ends_with(expected)));
            assert_eq!(app.ui_messages.len(), before + 1);
            assert_eq!(
                app.ui_messages.last().unwrap().message.content.as_deref(),
                Some(state.status_message.as_str())
            );
            assert_eq!(app.messages, history);
        }
    }
}

fn stream_extra_event(extra: serde_json::Value) -> Event {
    Event::StreamChunk(hermes_core::StreamChunk {
        delta: Some(hermes_core::StreamDelta {
            content: None,
            tool_calls: None,
            extra: Some(extra),
        }),
        finish_reason: None,
        usage: None,
    })
}

#[test]
fn provider_status_events_omit_response_snippets_before_completion() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::modals_events::modal_runtime::tests::provider_status_events_omit_response_snippets_before_completion",
    ) {
        return;
    }
    let mut app = crate::tui::tests::build_test_app(&hermes_config::hermes_home());
    let mut state = TuiState {
        processing: true,
        awaiting_run_complete: true,
        ..TuiState::default()
    };
    let nous_diag = "Nous 401 — Portal authentication failed.\nResponse: private nous body\nMost likely: Portal OAuth expired.";
    let events = [
        stream_extra_event(serde_json::json!({
            "ui_event": "status",
            "event_type": "auth",
            "message": "  Portal check\n  Response: private status body\n"
        })),
        stream_extra_event(serde_json::json!({
            "ui_event": "status",
            "event_type": "auth",
            "message": "Response: private only body"
        })),
        stream_extra_event(serde_json::json!({
            "ui_event": "lifecycle",
            "message": nous_diag
        })),
        Event::AgentRunComplete {
            result: Err(format!(
                "LLM API error: API error 401 Unauthorized: private\n\n{nous_diag}"
            )),
            elapsed_secs: 0.25,
        },
    ];
    for event in events {
        assert!(process_stream_lane_event(&mut app, &mut state, event));
    }
    assert_eq!(state.recent_activity.len(), 4);
    assert_eq!(state.recent_activity[0], "01. [auth] Portal check");
    assert_eq!(
        state.recent_activity[1],
        "02. ⟡ Nous 401 — Portal authentication failed.\nMost likely: Portal OAuth expired."
    );
    assert_eq!(
        state.recent_activity[3],
        "04. ✖ Model provider returned HTTP 401. Check your sign-in and access to this model."
    );
    assert!(state
        .recent_activity
        .iter()
        .all(|s| !s.contains("Response:") && !s.contains("private")));
    assert!(!state.status_message.contains("private"));
}

fn stream_text_event(content: &str) -> Event {
    Event::StreamChunk(hermes_core::StreamChunk {
        delta: Some(hermes_core::StreamDelta {
            content: Some(content.to_string()),
            tool_calls: None,
            extra: None,
        }),
        finish_reason: None,
        usage: None,
    })
}

fn fail_direct_run(app: &mut App, state: &mut TuiState, err: &str) {
    assert!(process_stream_lane_event(
        app,
        state,
        Event::AgentRunComplete {
            result: Err(err.into()),
            elapsed_secs: 0.25,
        }
    ));
}

fn last_transcript_contents(app: &App, count: usize) -> Vec<Option<String>> {
    app.transcript_messages()
        .into_iter()
        .rev()
        .take(count)
        .map(|msg| msg.content)
        .collect()
}

fn send_text(app: &mut App, state: &mut TuiState, text: &str) {
    assert!(process_stream_lane_event(
        app,
        state,
        stream_text_event(text)
    ));
}

fn last_ui_entry(app: &App, offset_from_end: usize) -> (usize, hermes_core::MessageRole, String) {
    let entry = &app.ui_messages[app.ui_messages.len() - 1 - offset_from_end];
    let text = entry.message.content.clone().unwrap_or_default();
    (entry.insert_at, entry.message.role, text)
}

#[test]
fn failed_direct_run_rolls_back_trailing_unsaved_user_message() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::modals_events::modal_runtime::tests::failed_direct_run_rolls_back_trailing_unsaved_user_message",
    ) {
        return;
    }
    use hermes_core::{Message, MessageRole};
    let mut app = crate::tui::tests::build_test_app(&hermes_config::hermes_home());
    app.messages.extend([
        Message::user("saved prompt"),
        Message::assistant("saved reply"),
    ]);
    let saved_len = app.messages.len();
    app.messages.push(Message::user("failed prompt"));
    let mut state = TuiState {
        processing: true,
        awaiting_run_complete: true,
        ..TuiState::default()
    };

    fail_direct_run(&mut app, &mut state, "Local session error");

    assert_eq!(app.messages.len(), saved_len);
    assert_eq!(
        app.messages.last().and_then(|m| m.content.as_deref()),
        Some("saved reply")
    );
    assert_eq!(
        last_ui_entry(&app, 0),
        (
            saved_len,
            MessageRole::Assistant,
            "Error: Local session error".into()
        )
    );
    assert_eq!(
        last_ui_entry(&app, 1),
        (saved_len, MessageRole::User, "failed prompt".into())
    );
    let want =
        ["Error: Local session error", "failed prompt", "saved reply"].map(|s| Some(s.into()));
    assert_eq!(last_transcript_contents(&app, 3), want);
}

#[test]
fn failed_direct_run_preserves_assistant_tail_and_empty_history() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::modals_events::modal_runtime::tests::failed_direct_run_preserves_assistant_tail_and_empty_history",
    ) {
        return;
    }
    let mut app = crate::tui::tests::build_test_app(&hermes_config::hermes_home());
    app.messages
        .push(hermes_core::Message::assistant("saved reply"));
    let saved_len = app.messages.len();
    let mut state = TuiState::default();

    fail_direct_run(&mut app, &mut state, "Second error");
    assert_eq!(app.messages.len(), saved_len);
    assert_eq!(
        app.messages.last().and_then(|m| m.content.as_deref()),
        Some("saved reply")
    );

    app.messages.clear();
    fail_direct_run(&mut app, &mut state, "Empty history error");
    assert!(app.messages.is_empty());
}

fn send_stream_break(app: &mut App, state: &mut TuiState) {
    let ev = stream_extra_event(serde_json::json!({ "control": "stream_break" }));
    assert!(process_stream_lane_event(app, state, ev));
}

#[test]
fn stream_break_deduplicates_paragraph_prefix_and_updates_follow_state() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::modals_events::modal_runtime::tests::stream_break_deduplicates_paragraph_prefix_and_updates_follow_state",
    ) {
        return;
    }
    let mut app = crate::tui::tests::build_test_app(&hermes_config::hermes_home());
    let mut state = TuiState {
        processing: true,
        processing_started_at: Some(std::time::Instant::now()),
        auto_follow_transcript: true,
        scroll_offset: 5,
        stream_needs_break: true,
        ..TuiState::default()
    };

    send_text(&mut app, &mut state, "");
    assert!(state.stream_buffer.is_empty());
    assert!(state.stream_needs_break);
    assert!(!state.saw_first_token);

    send_text(&mut app, &mut state, "Intro");
    assert_eq!(state.stream_buffer, "Intro");
    assert!(!state.stream_needs_break);
    assert_eq!(state.stream_char_count, 5);
    assert!(state.saw_first_token);
    assert_eq!(state.scroll_offset, 0);

    send_stream_break(&mut app, &mut state);
    state.auto_follow_transcript = false;
    state.scroll_offset = 4;
    send_text(&mut app, &mut state, "\n\nSecond");
    assert_eq!(state.stream_buffer, "Intro\n\nSecond");
    assert!(!state.stream_needs_break);
    assert_eq!(state.scroll_offset, 4);
    let first_tokens = state
        .recent_activity
        .iter()
        .filter(|l| l.contains("first token"))
        .count();
    assert_eq!(first_tokens, 1);

    send_stream_break(&mut app, &mut state);
    send_text(&mut app, &mut state, "Third");
    assert_eq!(state.stream_buffer, "Intro\n\nSecond\n\nThird");
    assert!(!state.stream_needs_break);
}

#[test]
fn stream_reconnect_marker_resets_unmuted_buffer_and_respects_mute() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::modals_events::modal_runtime::tests::stream_reconnect_marker_resets_unmuted_buffer_and_respects_mute",
    ) {
        return;
    }
    let mut app = crate::tui::tests::build_test_app(&hermes_config::hermes_home());
    let mut state = TuiState {
        processing: true,
        stream_buffer: "Turn 1 answer".into(),
        stream_muted: true,
        stream_needs_break: true,
        ..TuiState::default()
    };

    send_text(&mut app, &mut state, "Hidden");
    assert_eq!(state.stream_buffer, "Turn 1 answer");
    assert_eq!(state.stream_char_count, 6);
    assert!(!state.saw_first_token);

    send_text(&mut app, &mut state, STREAM_RECONNECT_MARKER);
    assert_eq!(state.stream_buffer, "Turn 1 answer");
    assert!(state.stream_needs_break);
    assert_eq!(state.stream_char_count, 6);
    assert!(state.recent_activity.is_empty());

    state.stream_muted = false;
    send_text(&mut app, &mut state, STREAM_RECONNECT_MARKER);
    assert!(state.stream_buffer.is_empty());
    assert!(!state.stream_needs_break);
    assert!(!state.saw_first_token);
    assert_eq!(state.stream_char_count, 6);
    assert!(state
        .recent_activity
        .last()
        .is_some_and(|line| line.contains("connection dropped mid tool-call; reconnecting...")));

    send_text(&mut app, &mut state, "Fresh reply");
    assert_eq!(state.stream_buffer, "Fresh reply");
    assert_eq!(state.stream_char_count, 17);
}

#[test]
fn stream_reconnect_preserves_completed_turns_after_stream_break() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::modals_events::modal_runtime::tests::stream_reconnect_preserves_completed_turns_after_stream_break",
    ) {
        return;
    }
    let mut app = crate::tui::tests::build_test_app(&hermes_config::hermes_home());
    let mut state = TuiState {
        processing: true,
        ..TuiState::default()
    };

    send_text(&mut app, &mut state, "Turn 1");
    send_stream_break(&mut app, &mut state);
    assert_eq!(state.stream_turn_start, 6);

    send_text(&mut app, &mut state, "partial");
    assert_eq!(state.stream_buffer, "Turn 1\n\npartial");
    assert!(!state.stream_needs_break);

    send_text(&mut app, &mut state, STREAM_RECONNECT_MARKER);
    assert_eq!(state.stream_buffer, "Turn 1");
    assert!(state.stream_needs_break);

    send_text(&mut app, &mut state, "Final");
    assert_eq!(state.stream_buffer, "Turn 1\n\nFinal");
    assert!(!state.stream_needs_break);

    process_stream_lane_event(&mut app, &mut state, Event::AgentDone);
    assert!(state.stream_buffer.is_empty());
    assert_eq!(state.stream_turn_start, 0);

    state.stream_turn_start = 99;
    state.begin_processing_cycle("test-model");
    assert_eq!(state.stream_turn_start, 0);
}
