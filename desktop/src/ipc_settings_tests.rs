//! IPC tests for the model and effort settings against the loopback mock gateway.

use serde_json::Value;
use serde_json::json;
use tauri::WebviewWindow;
use tauri::test::MockRuntime;

use crate::ipc::tests::build_mock_webview;
use crate::ipc::tests::invoke_ok;
use crate::ipc::tests::invoke_raw;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::sessions::ConnectOutcome;
use crate::sessions::SessionListPage;
use crate::state::AppState;

const SAVED_CHAT: &str = "20261218_100000_cedar01";

/// Connects a window to a mock gateway that holds [`SAVED_CHAT`].
fn connect(faults: MockFaults) -> (BlockingMockGateway, WebviewWindow<MockRuntime>) {
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
    let webview = build_mock_webview(AppState::new(false, false, Some(server.url.clone())));
    let _: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));
    (server, webview)
}

fn update(
    webview: &WebviewWindow<MockRuntime>,
    session_id: Option<&str>,
    setting: &str,
    value: Option<&str>,
) -> Value {
    invoke_ok(
        webview,
        "update_session_settings",
        json!({ "sessionId": session_id, "setting": setting, "value": value }),
    )
}

#[test]
fn settings_list_models_and_the_default_without_a_chat() {
    let (_server, webview) = connect(MockFaults::default());

    let settings: Value = invoke_ok(&webview, "session_settings", json!({ "sessionId": null }));

    assert_eq!(
        settings,
        json!({
            "providers": [
                { "slug": "ollama", "source": "configured", "models": ["llama3:8b"] },
                { "slug": "openai", "source": "env", "models": [] }
            ],
            "provider": "openai",
            "model": "gpt-5",
            "session": null
        })
    );
}

#[test]
fn an_existing_chat_keeps_one_setting_whilst_the_other_changes_and_clears() {
    let (_server, webview) = connect(MockFaults::default());

    let chosen = update(&webview, Some(SAVED_CHAT), "model", Some("openai:gpt-5"));
    assert_eq!(chosen["error"], Value::Null);
    let raised = update(&webview, Some(SAVED_CHAT), "reasoning_effort", Some("high"));
    assert_eq!(raised["error"], Value::Null);

    let expected = json!({
        "session_id": SAVED_CHAT,
        "override": { "model": "openai:gpt-5", "reasoning_effort": "high" },
        "supported_efforts": ["low", "high"]
    });
    assert_eq!(raised["session"], expected);
    let settings: Value = invoke_ok(
        &webview,
        "session_settings",
        json!({ "sessionId": SAVED_CHAT }),
    );
    assert_eq!(settings["session"], expected);

    let cleared = update(&webview, Some(SAVED_CHAT), "model", None);
    assert_eq!(
        cleared["session"]["override"],
        json!({ "model": null, "reasoning_effort": "high" })
    );
}

#[test]
fn a_choice_without_a_chat_creates_one_that_holds_it() {
    let (_server, webview) = connect(MockFaults::default());

    let created = update(&webview, None, "model", Some("ollama:llama3:8b"));

    assert_eq!(created["error"], Value::Null);
    assert_eq!(created["session"]["session_id"], "session-created-2");
    assert_eq!(created["session"]["override"]["model"], "ollama:llama3:8b");
    let page: SessionListPage = invoke_ok(&webview, "list_sessions", json!({}));
    assert_eq!(page.sessions.len(), 2);
}

#[test]
fn a_refused_change_still_returns_the_chat_and_its_settings() {
    let (_server, webview) = connect(MockFaults::default());
    let created = update(&webview, None, "reasoning_effort", Some("high"));
    let sid = created["session"]["session_id"]
        .as_str()
        .expect("a first choice should create a chat");

    let refused = update(&webview, Some(sid), "model", Some("ollama:llama3:8b"));

    let reason = refused["error"]
        .as_str()
        .expect("the change should be refused");
    assert!(
        reason.contains("not in the capability registry"),
        "{reason}"
    );
    assert_eq!(refused["session"], created["session"]);
}

#[test]
fn gateway_failures_and_unknown_settings_fail_the_command() {
    let (_server, webview) = connect(MockFaults {
        fail_create: true,
        ..MockFaults::default()
    });
    let failures = [
        (
            "session_settings",
            json!({ "sessionId": "gone" }),
            "session not found",
        ),
        (
            "update_session_settings",
            json!({ "sessionId": "gone", "setting": "model", "value": null }),
            "session not found",
        ),
        (
            "update_session_settings",
            json!({ "sessionId": null, "setting": "model", "value": null }),
            "create failed",
        ),
        (
            "update_session_settings",
            json!({ "sessionId": SAVED_CHAT, "setting": "system_prompt", "value": "x" }),
            "invalid arguments",
        ),
    ];
    for (cmd, body, expected) in failures {
        let err = invoke_raw(&webview, cmd, body).expect_err("the command should fail");
        assert!(err.to_string().contains(expected), "{cmd}: {err}");
    }
}

#[test]
fn settings_need_a_connected_gateway() {
    let webview = build_mock_webview(AppState::new(false, false, None));
    let calls = [
        ("session_settings", json!({})),
        (
            "update_session_settings",
            json!({ "setting": "model", "value": "openai:gpt-5" }),
        ),
    ];
    for (cmd, body) in calls {
        let err = invoke_raw(&webview, cmd, body).expect_err("the command should fail");
        assert!(err.to_string().contains("not connected"), "{cmd}: {err}");
    }
}
