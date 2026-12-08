//! Production wiring tests for Desktop D3c onboarding detection and off-paint
//! `provider.verify_key` gateway RPC dispatch.

#[allow(dead_code)]
#[path = "support/chat_helpers.rs"]
mod chat_helpers;
#[allow(dead_code)]
#[path = "support/fake.rs"]
mod fake;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chat_helpers::{ready_with_epoch, rpc_error, rpc_reply, token, wait_until};
use egui_kittest::Harness;
use fake::{Behaviour, Fake, Log, Ws};
use futures::{SinkExt, StreamExt};
use reformed_desktop::app::DesktopApp;
use reformed_desktop::bridge::{Bridge, Status, MAX_NOTIFICATIONS};
use reformed_desktop::client::{Client, Options};
use reformed_desktop::onboarding::{OnboardingFlow, OnboardingState, ProviderChoice};
use reformed_desktop::ui::UiAction;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

fn verify_key_script(
    mut ws: Ws,
    log: Log,
    _conn_num: usize,
) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(async move {
        ws.send(ready_with_epoch("ep-verify")).await.unwrap();
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let req: Value = serde_json::from_str(text.as_str()).unwrap();
            let id = &req["id"];
            let method = req["method"].as_str().unwrap();
            match method {
                "session.create" => {
                    ws.send(rpc_reply(id, json!({ "session_id": "sess-v1" })))
                        .await
                        .unwrap();
                }
                "provider.verify_key" => {
                    let params = &req["params"];
                    assert!(
                        params.get("base_url").is_none(),
                        "provider.verify_key must never send client base_url: {params}"
                    );
                    let provider = params["provider"].as_str().unwrap_or("");
                    let api_key = params.get("api_key").and_then(Value::as_str);
                    log.push(format!("verify:{provider}:{}", api_key.is_some()));
                    if api_key == Some("sk-bad-key") {
                        ws.send(rpc_error(id, 4001, "invalid key")).await.unwrap();
                    } else {
                        ws.send(rpc_reply(id, json!({ "status": "valid" })))
                            .await
                            .unwrap();
                    }
                }
                _ => {}
            }
        }
    })
}

#[test]
fn build_runs_onboarding_detection_only_when_not_exiting_after_first_frame() {
    let home = tempfile::tempdir().unwrap();
    let home_smoke = home.path().to_owned();
    let mut smoke = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| DesktopApp::build(&cc.egui_ctx, None, &home_smoke, true));
    assert_eq!(
        smoke.state_mut().state_mut().onboarding.state(),
        &OnboardingState::Complete
    );

    let home_live = home.path().to_owned();
    let mut live = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| DesktopApp::build(&cc.egui_ctx, None, &home_live, false));
    assert_eq!(
        live.state_mut().state_mut().onboarding.state(),
        &OnboardingState::SelectProvider
    );
}

#[test]
fn desktop_app_dispatches_provider_verify_key_over_bridge_off_paint() {
    let fake = Fake::start(Behaviour::default(), verify_key_script);
    let (client, events) = Client::with_options(Options::default(), || {});
    let bridge = Bridge::from_client(
        client,
        events,
        MAX_NOTIFICATIONS,
        Arc::new(|_| {}),
        Arc::new(|| {}),
    );
    bridge.select_run(1);
    bridge.connect(fake.addr, token(), 1);
    wait_until("connected", || {
        matches!(bridge.status(), Status::Connected { .. })
    });

    let bridge_slot = Arc::new(Mutex::new(Some(bridge)));
    let bridge_for_app = Arc::clone(&bridge_slot);
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            let mut flow = OnboardingFlow::open_if_needed(false, false);
            flow.select_provider(ProviderChoice::OpenAi);
            flow.set_api_key("sk-bad-key");
            flow.set_model("gpt-4o-mini");
            let req = flow.begin_verify().unwrap();
            let mut app = DesktopApp::build_from(&cc.egui_ctx, None, None, false)
                .with_bridge(bridge_for_app.lock().unwrap().take().unwrap())
                .with_onboarding(flow);
            app.state_mut().actions.push(UiAction::VerifyProvider(req));
            app
        });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        harness.step();
        if matches!(
            harness.state_mut().state_mut().onboarding.state(),
            OnboardingState::VerificationFailed { .. }
        ) {
            break;
        }
        assert!(Instant::now() < deadline, "RPC error never settled");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Retry with valid local Ollama (no api_key) and confirm transition to Complete.
    {
        let onboarding = &mut harness.state_mut().state_mut().onboarding;
        onboarding.select_provider(ProviderChoice::Ollama);
        let req = onboarding.begin_verify().unwrap();
        harness
            .state_mut()
            .state_mut()
            .actions
            .push(UiAction::VerifyProvider(req));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        harness.step();
        if matches!(
            harness.state_mut().state_mut().onboarding.state(),
            OnboardingState::Complete
        ) {
            break;
        }
        assert!(Instant::now() < deadline, "RPC success never settled");
        std::thread::sleep(Duration::from_millis(10));
    }
    let verify_calls: Vec<String> = fake
        .log
        .lines()
        .into_iter()
        .filter(|line| line.starts_with("verify:"))
        .collect();
    assert_eq!(
        verify_calls,
        vec![
            "verify:openai:true".to_string(),
            "verify:ollama:false".to_string(),
        ]
    );
}
