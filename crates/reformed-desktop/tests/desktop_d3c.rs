//! Desktop D3c onboarding state machine, endpoint policy, modal containment,
//! and off-paint verification lifecycle tests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::accesskit::Role as A11yRole;
use eframe::egui::{Event as EguiEvent, Key, Modifiers};
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use reformed_desktop::app::DesktopApp;
use reformed_desktop::chat::{ChatSnapshot, SessionLifecycle, SubmitState};
use reformed_desktop::onboarding::{
    is_strict_loopback_http_url, OnboardingFlow, OnboardingState, ProviderChoice,
    DEFAULT_OLLAMA_BASE_URL,
};
use reformed_desktop::ui::{self, AppState, UiAction};

fn ready_chat() -> ChatSnapshot {
    ChatSnapshot {
        lifecycle: SessionLifecycle::Ready {
            run: 1,
            session_id: "s-d3c".into(),
            epoch: "ep-1".into(),
        },
        submit: SubmitState::Idle,
        transcript: Vec::new(),
        last_seq: 0,
        last_error: None,
        confirmed_seq: 0,
        confirmed_prompt: None,
    }
}

#[test]
fn loopback_validation_and_endpoint_policy_block_remote_ollama_urls() {
    assert!(is_strict_loopback_http_url("http://127.0.0.1:11434/v1"));
    assert!(is_strict_loopback_http_url("https://localhost:8443/v1"));
    assert!(is_strict_loopback_http_url("http://[::1]:11434/v1"));
    assert!(is_strict_loopback_http_url("http://[::1]/v1"));
    assert!(!is_strict_loopback_http_url("ftp://127.0.0.1/v1"));
    assert!(!is_strict_loopback_http_url("http://127.1:11434/v1"));
    assert!(!is_strict_loopback_http_url("http://192.168.1.10:11434/v1"));
    assert!(!is_strict_loopback_http_url("https://evil.example/v1"));
    assert!(!is_strict_loopback_http_url(
        "http://u:p@127.0.0.1:11434/v1"
    ));
    assert!(!is_strict_loopback_http_url("http://127.0.0.1\\@evil/v1"));
    assert!(!is_strict_loopback_http_url("http://%31%32%37.0.0.1/v1"));
    assert!(!is_strict_loopback_http_url("http://[::1/v1"));
    assert!(!is_strict_loopback_http_url("http://[::1]extra/v1"));
    assert!(!is_strict_loopback_http_url("http://127.0.0.1:99999/v1"));
    assert!(!is_strict_loopback_http_url("http://127.0.0.1:/v1"));

    let mut flow = OnboardingFlow::open_if_needed(false, true);
    flow.select_provider(ProviderChoice::Ollama);
    assert!(!flow.is_destination_blocked());
    assert!(flow.can_verify());

    // Non-local Ollama endpoints must be blocked under cloud_escalation_blocked=true.
    for remote in [
        "https://evil.example/v1",
        "http://192.168.1.10:11434/v1",
        "http://127.1:11434/v1",
    ] {
        flow.set_base_url(remote);
        assert!(flow.is_destination_blocked(), "must block {remote}");
        assert!(!flow.can_verify(), "can_verify must be false for {remote}");
        assert!(flow.begin_verify().is_none());
    }

    // Even when cloud escalation is allowed, malformed URLs and non-ASCII Unicode are rejected without panicking.
    assert!(!is_strict_loopback_http_url("éééé"));
    flow.set_base_url("éééé");
    assert!(!flow.can_verify());
    flow.set_cloud_escalation_blocked(false);
    assert!(!flow.cloud_escalation_blocked());
    for bad in [
        "éééé",
        "not-a-url",
        "http://bad[host/v1",
        "http://u:p@host/v1",
        "http://[::1/v1",
        "http://:11434/v1",
    ] {
        flow.set_base_url(bad);
        assert!(!flow.can_verify(), "malformed URL must fail: {bad}");
    }
    flow.set_base_url("https://[2001:db8::1]:443/v1");
    assert!(flow.can_verify());
}

#[test]
fn onboarding_state_machine_invariants_zeroization_and_policy_invalidation() {
    assert_eq!(ProviderChoice::ALL[0], ProviderChoice::Ollama);
    for choice in ProviderChoice::ALL {
        assert!(!choice.id().is_empty());
        assert!(!choice.label().is_empty());
        assert_eq!(
            choice.default_base_url(),
            if choice.is_local() {
                DEFAULT_OLLAMA_BASE_URL
            } else {
                ""
            }
        );
    }

    // Configured provider keeps onboarding closed and complete.
    let mut closed = OnboardingFlow::open_if_needed(true, false);
    assert!(!closed.is_active());
    assert_eq!(closed.state(), &OnboardingState::Complete);
    assert!(!closed.can_verify());
    assert!(closed.begin_verify().is_none());

    // SelectProvider must NOT permit begin_verify() directly (Finding #4).
    let mut flow = OnboardingFlow::open_if_needed(false, false);
    assert!(flow.is_active());
    assert_eq!(flow.state(), &OnboardingState::SelectProvider);
    assert_eq!(flow.provider(), ProviderChoice::Ollama);
    assert_eq!(flow.base_url(), DEFAULT_OLLAMA_BASE_URL);
    assert_eq!(flow.model(), "");
    assert_eq!(flow.generation(), 1);
    assert!(!flow.can_verify());
    assert!(flow.begin_verify().is_none());

    // Start remote verification, then enable cloud_escalation_blocked mid-flight -> invalidated!
    flow.select_provider(ProviderChoice::OpenAi);
    flow.set_api_key("sk-test-secret");
    flow.set_api_key("sk-test-secret"); // no-op
    assert_eq!(flow.api_key(), "sk-test-secret");
    let flow_dbg = format!("{flow:?}");
    assert!(!flow_dbg.contains("sk-test-secret"));
    assert!(flow_dbg.contains("[REDACTED]"));

    let req_remote = flow.begin_verify().expect("remote verify starts");
    flow.set_cloud_escalation_blocked(true);
    assert_eq!(flow.state(), &OnboardingState::EnterCredentials);
    assert!(!flow.apply_verification_result(req_remote.request_id, Ok(())));
    assert!(flow.is_active());

    // Back clears API key and returns to SelectProvider where begin_verify() is rejected.
    flow.go_back();
    assert_eq!(flow.state(), &OnboardingState::SelectProvider);
    assert!(flow.api_key().is_empty());
    assert!(flow.begin_verify().is_none());

    // Ollama works when blocked; editing model mid-flight invalidates stale result.
    flow.select_provider(ProviderChoice::Ollama);
    flow.set_base_url(DEFAULT_OLLAMA_BASE_URL); // no-op
    flow.set_model(""); // no-op
    let req1 = flow.begin_verify().expect("ollama verify starts");
    assert_eq!(req1.provider, "ollama");
    assert!(req1.api_key.is_none());
    flow.set_model("llama3.2");
    assert_eq!(flow.state(), &OnboardingState::EnterCredentials);
    assert!(!flow.apply_verification_result(req1.request_id, Ok(())));

    let req2 = flow.begin_verify().expect("second verify starts");
    assert_eq!(req2.model.as_deref(), Some("llama3.2"));
    assert!(flow.apply_verification_result(req2.request_id, Err("connection refused".into())));
    assert_eq!(
        flow.state(),
        &OnboardingState::VerificationFailed {
            message: "connection refused".into()
        }
    );

    // Succeeding on cloud provider zeroizes stored api_key on Complete.
    flow.set_cloud_escalation_blocked(false);
    flow.select_provider(ProviderChoice::OpenAi);
    flow.set_api_key("sk-cleared-on-complete");
    let req3 = flow.begin_verify().expect("third verify starts");
    assert!(flow.apply_verification_result(req3.request_id, Ok(())));
    assert_eq!(flow.state(), &OnboardingState::Complete);
    assert!(!flow.is_active());
    assert!(flow.api_key().is_empty());
}

#[test]
fn onboarding_modal_blocks_background_submission_and_drives_all_states() {
    let mut state = AppState::default();
    state.chat = Some(ready_chat());
    state.composer = "Background draft".into();
    state.onboarding = OnboardingFlow::open_if_needed(false, false);
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(ui::show, state);
    harness.run();

    // Background composer Enter must never submit while modal is active.
    harness.input_mut().events.push(EguiEvent::Key {
        key: Key::Enter,
        physical_key: Some(Key::Enter),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert!(harness.state_mut().take_actions().is_empty());

    harness.get_by_label("Configure your provider");
    harness.get_by_label("Local Ollama (recommended)").click();
    harness.run();
    harness.get_by_label("Selected provider: Local Ollama (recommended)");

    harness
        .get_by_role_and_label(A11yRole::TextInput, "Local endpoint URL")
        .click();
    harness.run();
    harness.input_mut().events.push(EguiEvent::Text("/".into()));
    harness.run();
    harness
        .get_by_role_and_label(A11yRole::TextInput, "Model (optional)")
        .click();
    harness.run();
    harness
        .input_mut()
        .events
        .push(EguiEvent::Text("qwen3".into()));
    harness.run();

    harness.get_by_label("Verify & continue").click();
    harness.run();
    harness.get_by_label("Verifying provider connection...");
    let actions = harness.state_mut().take_actions();
    let req_id = match &actions[0] {
        UiAction::VerifyProvider(req) => {
            assert_eq!(req.provider, "ollama");
            assert!(req.api_key.is_none());
            req.request_id
        }
        other => panic!("expected VerifyProvider, got {other:?}"),
    };

    assert!(harness
        .state_mut()
        .onboarding
        .apply_verification_result(req_id, Err("unreachable".into())));
    harness.run();
    harness.get_by_label("Verification failed: unreachable");
    harness.get_by_label("Back").click();
    harness.run();

    harness
        .state_mut()
        .onboarding
        .set_cloud_escalation_blocked(true);
    harness.get_by_label("OpenAI").click();
    harness.run();
    harness.get_by_label(
        "Remote endpoint verification is disabled by the active cloud escalation policy. Use a local loopback Ollama endpoint to continue.",
    );

    harness
        .state_mut()
        .onboarding
        .set_cloud_escalation_blocked(false);
    harness.run();
    harness
        .get_by_role_and_label(A11yRole::PasswordInput, "API key")
        .click();
    harness.run();
    harness
        .input_mut()
        .events
        .push(EguiEvent::Text("sk-live-testX".into()));
    harness.run();
    // Exercise delete_char_range on ZeroizingTextBuffer via Backspace.
    harness.input_mut().events.push(EguiEvent::Key {
        key: Key::Backspace,
        physical_key: Some(Key::Backspace),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    harness.get_by_label("Verify & continue").click();
    harness.run();
    let actions = harness.state_mut().take_actions();
    let cloud_id = match &actions[0] {
        UiAction::VerifyProvider(req) => {
            assert_eq!(req.provider, "openai");
            assert_eq!(
                req.api_key.as_ref().map(|k| k.as_str()),
                Some("sk-live-test")
            );
            assert!(!format!("{req:?}").contains("sk-live-test"));
            req.request_id
        }
        other => panic!("expected VerifyProvider, got {other:?}"),
    };
    assert!(harness
        .state_mut()
        .onboarding
        .apply_verification_result(cloud_id, Ok(())));
    harness.run();
    assert!(harness.query_by_label("Configure your provider").is_none());
}

#[test]
fn desktop_app_connects_off_paint_verifier_and_fails_cleanly_when_disconnected() {
    // 1. Disconnected verifier fails cleanly to VerificationFailed instead of hanging in Verifying.
    let mut disconnected = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            let mut flow = OnboardingFlow::open_if_needed(false, false);
            flow.select_provider(ProviderChoice::Ollama);
            let req = flow.begin_verify().unwrap();
            let mut app =
                DesktopApp::new(ui::setup(&cc.egui_ctx, None), false).with_onboarding(flow);
            app.state_mut().actions.push(UiAction::VerifyProvider(req));
            app
        });
    disconnected.step();
    assert_eq!(
        disconnected.state_mut().state_mut().onboarding.state(),
        &OnboardingState::VerificationFailed {
            message: "Provider verification service is not connected.".into()
        }
    );

    // 2. Policy-invalidated queued VerifyProvider must NEVER invoke the verifier (Finding #1).
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let mut blocked_dispatch = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            let mut flow = OnboardingFlow::open_if_needed(false, false);
            flow.select_provider(ProviderChoice::OpenAi);
            flow.set_api_key("sk-blocked-before-dispatch");
            let req = flow.begin_verify().unwrap();
            flow.set_cloud_escalation_blocked(true);
            let mut app = DesktopApp::build_from(&cc.egui_ctx, None, None, false)
                .with_onboarding(flow)
                .with_provider_verifier(Arc::new(move |_| {
                    calls_ref.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }));
            app.state_mut().actions.push(UiAction::VerifyProvider(req));
            app
        });
    blocked_dispatch.step();
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // 3. Production startup path: empty home opens onboarding automatically; configured home keeps it closed.
    let unconfigured_home = tempfile::tempdir().unwrap();
    let uncfg_dir = unconfigured_home.path().to_owned();
    let mut startup = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            DesktopApp::build(&cc.egui_ctx, None, &uncfg_dir, false).with_provider_verifier(
                Arc::new(|input| {
                    assert_eq!(input.provider, "ollama");
                    Ok(())
                }),
            )
        });
    startup.step();
    assert!(startup.state_mut().state_mut().onboarding.is_active());
    startup.get_by_label("Local Ollama (recommended)").click();
    startup.run();
    startup.get_by_label("Verify & continue").click();
    startup.step();
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(10));
        startup.step();
        if !startup.state_mut().state_mut().onboarding.is_active() {
            break;
        }
    }
    assert_eq!(
        startup.state_mut().state_mut().onboarding.state(),
        &OnboardingState::Complete
    );

    let configured_home = tempfile::tempdir().unwrap();
    std::fs::write(
        configured_home.path().join("config.yaml"),
        "model:\n  provider: ollama\n",
    )
    .unwrap();
    let cfg_dir = configured_home.path().to_owned();
    let mut already_cfg = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| DesktopApp::build(&cc.egui_ctx, None, &cfg_dir, false));
    already_cfg.step();
    assert!(!already_cfg.state_mut().state_mut().onboarding.is_active());
}
