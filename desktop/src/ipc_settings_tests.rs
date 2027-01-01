// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! IPC tests for the model, effort and provider key settings against the loopback mock gateway.

use serde_json::Value;
use serde_json::json;
use tauri::WebviewWindow;
use tauri::test::MockRuntime;
use tempfile::TempDir;

use crate::ipc::tests::build_mock_webview;
use crate::ipc::tests::invoke_ok;
use crate::ipc::tests::invoke_raw;
use crate::rpc::RpcError;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::sessions::ConnectOutcome;
use crate::sessions::SessionListPage;
use crate::state::AppState;

use super::reason;

const SAVED_CHAT: &str = "20261218_100000_cedar01";

/// Connects a window to a mock gateway that holds [`SAVED_CHAT`].
fn connect(faults: MockFaults) -> (BlockingMockGateway, WebviewWindow<MockRuntime>) {
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
    let webview = build_mock_webview(AppState::new(false, false, Some(server.url.clone())));
    let _: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));
    (server, webview)
}

/// Checks `api_key` and returns the outcome, which must never carry a key.
fn check_key(
    webview: &WebviewWindow<MockRuntime>,
    provider: &str,
    api_key: &str,
) -> Result<Value, Value> {
    let outcome = invoke_raw(
        webview,
        "save_provider_key",
        json!({ "provider": provider, "apiKey": api_key, "model": "test-model" }),
    )
    .map(|body| body.deserialize().expect("the reply should be JSON"));
    let (Ok(shown) | Err(shown)) = &outcome;
    assert!(
        !shown.to_string().contains("test-key"),
        "the outcome holds the key"
    );
    outcome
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

fn read_picker_scope(webview: &tauri::WebviewWindow<tauri::test::MockRuntime>) -> Option<String> {
    let value: Value = invoke_ok(webview, "session_settings", json!({ "sessionId": null }));
    value.get("picker_scope").map(|key| {
        let key = key.as_str().expect("profile scope");
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
        key.to_owned()
    })
}

fn managed_picker_scope(home: &TempDir, shared: bool) -> Option<String> {
    use tauri::Manager;

    use crate::ipc::connect_owned_gateway;
    use crate::owned::record_active_run;
    use crate::rpc::GatewayToken;

    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let state = AppState::with_home(false, false, None, Some(home.path().to_path_buf()));
    if shared {
        state.join_shared();
    }
    let webview = build_mock_webview(state);
    record_active_run(webview.app_handle(), 1);
    let token =
        GatewayToken::bearer("0123456789abcdef0123456789abcdef".to_owned()).expect("valid token");
    tauri::async_runtime::block_on(connect_owned_gateway(
        webview.app_handle().clone(),
        server.url.clone(),
        token,
        1,
    ))
    .expect("managed connect succeeds")
    .expect("active run installs");
    let managed = read_picker_scope(&webview);
    // Switching to an explicit gateway URL retires the profile scope.
    let other = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let _: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({ "url": other.url }));
    assert_eq!(read_picker_scope(&webview), None);
    managed
}

fn explicit_picker_scope(home: &TempDir, attached: bool) -> Option<String> {
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let state = AppState::with_home(
        attached,
        false,
        Some(server.url.clone()),
        Some(home.path().to_path_buf()),
    );
    let webview = build_mock_webview(state);
    let _: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));
    read_picker_scope(&webview)
}

#[test]
fn picker_preferences_survive_a_restart_only_for_the_same_home() {
    let first = TempDir::new().expect("profile");
    let other = TempDir::new().expect("second profile");
    let saved = managed_picker_scope(&first, false);
    assert!(saved.is_some());
    assert_eq!(managed_picker_scope(&first, false), saved);
    assert_eq!(managed_picker_scope(&first, true), saved);
    assert_ne!(managed_picker_scope(&other, false), saved);
    // Launch-time --gateway-url omits the profile scope even without --attach-gateway.
    assert_eq!(explicit_picker_scope(&first, false), None);
    assert_eq!(explicit_picker_scope(&first, true), None);
}

#[test]
fn only_authenticated_env_providers_without_a_list_get_offline_suggestions() {
    let preview = |slug: &str, source: &str, authenticated: bool, models: Value| {
        let mut provider: super::ProviderModels = serde_json::from_value(json!({
            "slug": slug,
            "source": source,
            "authenticated": authenticated,
            "models": models,
            "suggestions": ["unverified"],
        }))
        .expect("provider");
        provider.suggest_models();
        serde_json::to_value(provider).expect("preview")
    };
    for held in [
        preview("openai", "configured", true, json!([])),
        preview("openai", "env", false, json!([])),
        preview("unlisted", "env", true, json!([])),
        preview("openai", "env", true, json!(["mine"])),
    ] {
        assert!(held.get("suggestions").is_none());
    }
    for preset in [
        super::GEMINI_SETUP_DEFAULT_MODEL,
        super::VERTEX_SETUP_DEFAULT_MODEL,
    ] {
        let (slug, model) = preset.split_once(':').expect("qualified model");
        let row = preview(slug, "env", true, json!([]));
        assert_eq!(row["suggestions"][0], model);
        assert_eq!(row["models"], json!([]));
    }
    let cloud = preview("openai", "env", true, json!([]));
    assert!(cloud["suggestions"].as_array().expect("choices").len() > 1);
    assert!(cloud.get("authenticated").is_none());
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
    assert_eq!(
        reason,
        "model 'llama3:8b' is not in the capability registry"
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
        assert!(!err.to_string().contains("RPC error"), "{cmd}: {err}");
    }
}

#[test]
fn a_reason_leaves_out_only_the_error_code() {
    let refused = RpcError::Rpc {
        code: 4002,
        message: "unknown provider".to_owned(),
    };
    assert_eq!(reason(refused), "unknown provider");
    assert_eq!(
        reason(RpcError::Timeout),
        "The gateway did not answer in time."
    );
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
        (
            "save_provider_key",
            json!({ "provider": "openai", "apiKey": "good-test-key" }),
        ),
    ];
    for (cmd, body) in calls {
        let err = invoke_raw(&webview, cmd, body).expect_err("the command should fail");
        assert!(err.to_string().contains("not connected"), "{cmd}: {err}");
    }
}

#[test]
fn an_accepted_key_is_saved_once_and_clears_the_notice() {
    let server =
        BlockingMockGateway::start(None, SetupMode::Unconfigured, MockFaults::default(), false);
    let webview = build_mock_webview(AppState::new(false, false, Some(server.url.clone())));
    let opened: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));
    assert!(opened.onboarding.visible);

    let outcome = check_key(&webview, "openai", " good-test-key ").expect("the key should save");

    assert_eq!(outcome["valid"], true);
    assert_eq!(outcome["onboarding"]["visible"], false);
    assert_eq!(outcome["onboarding"]["reason"], "ready");
    assert_eq!(
        server.key_calls(),
        [
            (
                "provider.verify_key".to_owned(),
                json!({ "provider": "openai", "api_key": "good-test-key", "model": "test-model" })
            ),
            (
                "model.save_key".to_owned(),
                json!({ "slug": "openai", "api_key": "good-test-key" })
            ),
        ]
    );
}

#[tokio::test]
async fn a_late_provider_check_cannot_clear_the_new_gateways_notice() {
    use tauri::Manager;

    use crate::ipc::connect_gateway;
    use crate::rpc::mock_server::MockBehavior;
    use crate::rpc::mock_server::MockGateway;

    let start = |mode| MockGateway::start(MockBehavior::Standard, None, mode, false);
    let first = start(SetupMode::Ready).await;
    let next = start(SetupMode::Unconfigured).await;
    let webview = build_mock_webview(AppState::new(false, false, None));
    let app = webview.app_handle();
    connect_gateway(app.clone(), Some(first.url.clone()))
        .await
        .expect("first connection");
    let state = app.state::<AppState>();
    let client = state.active_client().await.expect("first client");
    let args = super::SaveProviderKeyArgs {
        provider: "ollama".to_owned(),
        api_key: String::new(),
        model: None,
        make_default: false,
    };
    let mut check = std::pin::pin!(super::save_provider_key(app.clone(), args));

    // Each extra request waits for the preceding reply on this socket. Leave the
    // check paused after verification and again after the setup reply arrives.
    for _ in 0..2 {
        let pending = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(check.as_mut(), cx).is_pending())
        })
        .await;
        assert!(pending);
        assert!(super::query_setup_status(&client).await.is_some());
    }
    let replacement = connect_gateway(app.clone(), Some(next.url.clone()))
        .await
        .expect("replacement connection");
    assert_eq!(replacement.onboarding.reason, "no_key");

    let result = check.await;
    assert_eq!(state.onboarding_status().reason, "no_key");
    assert!(result.is_err(), "the check belonged to the old connection");
}

#[test]
fn a_provider_check_still_works_without_setup_status() {
    let server =
        BlockingMockGateway::start(None, SetupMode::Unsupported, MockFaults::default(), false);
    let webview = build_mock_webview(AppState::new(false, false, Some(server.url.clone())));
    let opened: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));

    let outcome = check_key(&webview, "ollama", "").expect("the provider answered");

    assert_eq!(outcome["valid"], true);
    assert_eq!(outcome["onboarding"], json!(opened.onboarding));
}

#[test]
fn a_refused_failed_or_absent_key_is_only_checked() {
    let (server, webview) = connect(MockFaults::default());

    let refused = check_key(&webview, "openai", "refused-test-key").expect("the check should run");
    assert_eq!(refused["valid"], false);
    let ollama = check_key(&webview, "ollama", "").expect("Ollama needs no key");
    assert_eq!(ollama["valid"], true);
    let failed = check_key(&webview, "openai", " ").expect_err("OpenAI needs a key");
    assert_eq!(
        failed,
        "Could not finish the check: api_key is required for this provider"
    );

    let methods: Vec<String> = server
        .key_calls()
        .into_iter()
        .map(|(method, _)| method)
        .collect();
    assert_eq!(methods, ["provider.verify_key"; 3]);
}

#[test]
fn only_an_accepted_check_that_asks_saves_the_default_model() {
    let (server, webview) = connect(MockFaults::default());
    let check = |key: &str, model: Option<&str>, make_default: bool| -> Value {
        invoke_ok(
            &webview,
            "save_provider_key",
            json!({
                "provider": "openai", "apiKey": key, "model": model, "makeDefault": make_default
            }),
        )
    };

    check("good-test-key", Some("gpt-5"), false);
    check("good-test-key", None, true);
    check("refused-test-key", Some("gpt-5"), true);
    let saved = check("good-test-key", Some("gpt-5"), true);
    assert_eq!(saved["default_error"], Value::Null);
    let failed = check("good-test-key", Some("unsaved"), true);
    assert_eq!(failed["valid"], true);
    assert_eq!(failed["default_error"], "could not save the default model");

    let asked: Vec<Value> = server
        .key_calls()
        .into_iter()
        .filter_map(|(method, params)| (method == "model.save_default").then_some(params))
        .collect();
    assert_eq!(
        asked,
        [
            json!({ "slug": "openai", "model": "gpt-5" }),
            json!({ "slug": "openai", "model": "unsaved" }),
        ]
    );
}

#[test]
fn a_key_that_works_but_does_not_save_says_so() {
    let (_server, webview) = connect(MockFaults::default());

    let err = check_key(&webview, "mylab", "good-test-key").expect_err("the save should fail");

    assert_eq!(
        err,
        "The key works, but saving it did not finish: unknown provider: mylab"
    );
}

#[test]
fn a_chat_takes_the_name_that_the_gateway_saved() {
    let (_server, webview) = connect(MockFaults::default());
    let ask = |command: &str, body: Value| {
        invoke_raw(&webview, command, body)
            .map(|reply| reply.deserialize::<String>().expect("a name"))
    };
    let name = |id: &str| ask("chat_name", json!({ "sessionId": id }));
    let rename =
        |id: &str, title: &str| ask("chat_name", json!({ "sessionId": id, "title": title }));

    assert_eq!(name(SAVED_CHAT), Ok("Imported Cedar Chat".to_owned()));
    let saved = Ok("BAS notes".to_owned());
    assert_eq!(rename(SAVED_CHAT, " BAS  notes "), saved);
    assert_eq!(name(SAVED_CHAT), saved);
    let page: SessionListPage = invoke_ok(&webview, "list_sessions", json!({}));
    let listed = page.sessions.iter().find(|chat| chat.id == SAVED_CHAT);
    assert_eq!(listed.expect("the chat").title, "BAS notes");

    let gone = Err(json!("session not found"));
    assert_eq!(name("gone"), gone);
    assert_eq!(rename("gone", "BAS notes"), gone);
    assert_eq!(
        rename(SAVED_CHAT, "Unanswered"),
        Err(json!("The gateway did not give the chat's name."))
    );
}
