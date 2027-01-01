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
