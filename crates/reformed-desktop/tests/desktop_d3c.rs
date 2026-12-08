//! Desktop D3c onboarding modal and autosizing composer tests.

use eframe::egui::accesskit::Role as A11yRole;
use eframe::egui::{Event as EguiEvent, ImeEvent, Key, Modifiers};
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use reformed_desktop::chat::{ChatSnapshot, SessionLifecycle, SubmitState};
use reformed_desktop::composer::{
    clamped_composer_rows, visual_row_count, MAX_COMPOSER_ROWS, MIN_COMPOSER_ROWS,
};
use reformed_desktop::onboarding::{
    OnboardingFlow, OnboardingState, ProviderChoice, DEFAULT_OLLAMA_BASE_URL,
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
fn onboarding_state_machine_local_first_policy_and_stale_result_discard() {
    assert_eq!(ProviderChoice::ALL[0], ProviderChoice::Ollama);
    for choice in ProviderChoice::ALL {
        assert!(!choice.id().is_empty());
        assert!(!choice.label().is_empty());
        if choice.is_local() {
            assert_eq!(choice.default_base_url(), DEFAULT_OLLAMA_BASE_URL);
        } else {
            assert_eq!(choice.default_base_url(), "");
        }
    }

    // Configured provider keeps onboarding closed and complete.
    let mut closed = OnboardingFlow::open_if_needed(true, false);
    assert!(!closed.active);
    assert_eq!(closed.state, OnboardingState::Complete);
    assert!(!closed.can_verify());
    assert!(closed.begin_verify().is_none());

    // Unconfigured provider opens on SelectProvider with Ollama default.
    let mut flow = OnboardingFlow::open_if_needed(false, true);
    assert!(flow.active);
    assert_eq!(flow.state, OnboardingState::SelectProvider);
    assert_eq!(flow.generation(), 1);

    // Selecting cloud provider under blocked policy disables remote verification.
    flow.select_provider(ProviderChoice::OpenAi);
    assert_eq!(flow.state, OnboardingState::EnterCredentials);
    assert!(flow.is_remote_blocked());
    flow.set_api_key("sk-test-secret");
    assert_eq!(flow.api_key(), "sk-test-secret");
    assert!(!flow.can_verify());
    assert!(flow.begin_verify().is_none());
    let flow_dbg = format!("{flow:?}");
    assert!(!flow_dbg.contains("sk-test-secret"));
    assert!(flow_dbg.contains("[REDACTED]"));

    // Selecting Ollama works even when cloud escalation is blocked, with no fabricated key.
    flow.select_provider(ProviderChoice::Ollama);
    assert!(!flow.is_remote_blocked());
    assert!(flow.can_verify());
    flow.set_base_url(DEFAULT_OLLAMA_BASE_URL); // no-op same value
    flow.set_model(""); // no-op same value
    flow.set_api_key(""); // no-op same value
    let req1 = flow.begin_verify().expect("ollama verify starts");
    assert_eq!(req1.provider, "ollama");
    assert_eq!(req1.base_url.as_deref(), Some(DEFAULT_OLLAMA_BASE_URL));
    assert!(req1.api_key.is_none());
    assert!(req1.model.is_none());
    let req_dbg = format!("{req1:?}");
    assert!(req_dbg.contains("ollama"));

    // Editing candidate credentials while verifying invalidates the in-flight request.
    flow.set_model("llama3.2");
    assert_eq!(flow.state, OnboardingState::EnterCredentials);
    assert!(!flow.apply_verification_result(req1.request_id, Ok(())));
    assert!(flow.active);

    // Empty local base URL blocks verification.
    flow.set_base_url("   ");
    assert!(!flow.can_verify());
    flow.set_base_url("http://127.0.0.1:11434/v1");
    let req2 = flow.begin_verify().expect("second verify starts");
    assert_eq!(req2.model.as_deref(), Some("llama3.2"));
    assert!(flow.apply_verification_result(req2.request_id, Err("connection refused".into())));
    assert_eq!(
        flow.state,
        OnboardingState::VerificationFailed {
            message: "connection refused".into()
        }
    );

    // Re-verifying and succeeding completes onboarding.
    let req3 = flow.begin_verify().expect("third verify starts");
    assert!(flow.apply_verification_result(req3.request_id, Ok(())));
    assert_eq!(flow.state, OnboardingState::Complete);
    assert!(!flow.active);
}

#[test]
fn onboarding_modal_ui_drives_all_five_states_via_egui() {
    let mut state = AppState::default();
    state.onboarding = OnboardingFlow::open_if_needed(false, false);
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(ui::show, state);
    harness.run();

    harness.get_by_label("Configure your provider");
    harness.get_by_label("Local Ollama (recommended)").click();
    harness.run();
    harness.get_by_label("Selected provider: Local Ollama (recommended)");

    // Edit URL and model text fields via UI.
    harness
        .get_by_role_and_label(A11yRole::TextInput, "Local endpoint URL")
        .click();
    harness.run();
    harness.input_mut().events.push(EguiEvent::Text(" ".into()));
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

    // Verify & continue emits UiAction::VerifyProvider with no fabricated key.
    harness.get_by_label("Verify & continue").click();
    harness.run();
    harness.get_by_label("Verifying provider connection...");
    let actions = harness.state_mut().take_actions();
    assert_eq!(actions.len(), 1);
    let req_id = match &actions[0] {
        UiAction::VerifyProvider(req) => {
            assert_eq!(req.provider, "ollama");
            assert!(req.api_key.is_none());
            req.request_id
        }
        other => panic!("expected VerifyProvider, got {other:?}"),
    };

    // Failure renders inline error; Back returns to SelectProvider.
    assert!(harness
        .state_mut()
        .onboarding
        .apply_verification_result(req_id, Err("unreachable".into())));
    harness.run();
    harness.get_by_label("Verification failed: unreachable");
    harness.get_by_label("Back").click();
    harness.run();

    // Choose OpenAI under blocked policy to render policy notice, then unblock and verify.
    harness.state_mut().onboarding.cloud_escalation_blocked = true;
    harness.get_by_label("OpenAI").click();
    harness.run();
    harness.get_by_label(
        "Remote provider verification is disabled by the active cloud escalation policy. Choose Local Ollama to continue.",
    );

    harness.state_mut().onboarding.cloud_escalation_blocked = false;
    harness.run();
    harness
        .get_by_role_and_label(A11yRole::PasswordInput, "API key")
        .click();
    harness.run();
    harness
        .input_mut()
        .events
        .push(EguiEvent::Text("sk-live-test".into()));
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
            let dbg = format!("{req:?}");
            assert!(!dbg.contains("sk-live-test"));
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
fn autosizing_composer_measures_wrapped_rows_and_enforces_modifier_and_ime_contract() {
    assert_eq!(clamped_composer_rows(0), MIN_COMPOSER_ROWS);
    assert_eq!(clamped_composer_rows(3), 3);
    assert_eq!(clamped_composer_rows(12), MAX_COMPOSER_ROWS);

    let mut measured_empty = 0;
    let mut measured_wrapped = 0;
    let mut measured_tall = 0;
    let mut measure_harness = Harness::builder()
        .allow_missing_glyphs()
        .build_ui(|ui| {
            measured_empty = visual_row_count(ui, "", 200.0);
            measured_wrapped = visual_row_count(
                ui,
                "This single paragraph has no newline characters but wraps across multiple visual rows inside a narrow composer.",
                120.0,
            );
            measured_tall = visual_row_count(ui, "1\n2\n3\n4\n5\n6\n7\n8\n9", 200.0);
        });
    measure_harness.run();
    drop(measure_harness);
    assert_eq!(measured_empty, 1);
    assert!(measured_wrapped >= 2, "wrapped rows={measured_wrapped}");
    assert!(
        measured_tall > MAX_COMPOSER_ROWS,
        "tall rows={measured_tall}"
    );
    assert_eq!(clamped_composer_rows(measured_tall), MAX_COMPOSER_ROWS);

    let mut state = AppState::default();
    state.chat = Some(ready_chat());
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(ui::show, state);
    harness.run();

    // Focus composer.
    harness.get_by_label("Message").click();
    harness.run();

    // Empty / whitespace-only Enter does not submit.
    harness.state_mut().composer = "   ".into();
    harness.input_mut().events.push(EguiEvent::Key {
        key: Key::Enter,
        physical_key: Some(Key::Enter),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert!(harness.state_mut().take_actions().is_empty());

    // Shift+Enter, Ctrl+Enter, Alt+Enter, Command+Enter do not submit.
    harness.state_mut().composer = "Hello".into();
    for mods in [
        Modifiers::SHIFT,
        Modifiers::CTRL,
        Modifiers::ALT,
        Modifiers::COMMAND,
    ] {
        harness.input_mut().events.push(EguiEvent::Key {
            key: Key::Enter,
            physical_key: Some(Key::Enter),
            pressed: true,
            repeat: false,
            modifiers: mods,
        });
        harness.run();
        assert!(
            harness.state_mut().take_actions().is_empty(),
            "modifiers {mods:?} must not submit"
        );
    }

    // IME preedit and same-frame IME commit suppress Enter submission.
    harness
        .input_mut()
        .events
        .push(EguiEvent::Ime(ImeEvent::Preedit {
            text: "に".into(),
            active_range_chars: None,
        }));
    harness.input_mut().events.push(EguiEvent::Key {
        key: Key::Enter,
        physical_key: Some(Key::Enter),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert!(harness.state_mut().take_actions().is_empty());

    harness
        .input_mut()
        .events
        .push(EguiEvent::Ime(ImeEvent::Commit("日本".into())));
    harness.input_mut().events.push(EguiEvent::Key {
        key: Key::Enter,
        physical_key: Some(Key::Enter),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert!(harness.state_mut().take_actions().is_empty());

    // Plain Enter with Modifiers::NONE submits exactly once.
    harness.state_mut().composer = "Final message".into();
    harness.input_mut().events.push(EguiEvent::Key {
        key: Key::Enter,
        physical_key: Some(Key::Enter),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert_eq!(
        harness.state_mut().take_actions(),
        vec![UiAction::Submit("Final message".into())]
    );
}

#[test]
fn desktop_app_drains_verify_provider_action_with_bridge_attached() {
    let home = tempfile::tempdir().unwrap();
    let home_dir = home.path().to_owned();
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            let mut app =
                reformed_desktop::app::DesktopApp::build(&cc.egui_ctx, None, &home_dir, false);
            app.state_mut().onboarding = OnboardingFlow::open_if_needed(false, false);
            app.state_mut()
                .onboarding
                .select_provider(ProviderChoice::Ollama);
            let req = app.state_mut().onboarding.begin_verify().unwrap();
            app.state_mut().actions.push(UiAction::VerifyProvider(req));
            app
        });
    harness.step();
    assert!(harness.state_mut().state_mut().actions.is_empty());
}
