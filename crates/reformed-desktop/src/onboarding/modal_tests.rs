//! Headless egui modal tests for onboarding dismissal and custom endpoint entry.

use eframe::egui::accesskit::Role as A11yRole;
use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Vec2};
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;

use crate::ui::{self, AppState, Screen, UiAction};

use super::{CustomEndpointError, OnboardingFlow, ProviderVerificationInput};

fn take_verify_request(harness: &mut Harness<'static, AppState>) -> ProviderVerificationInput {
    let actions = harness.state_mut().take_actions();
    match actions.into_iter().next() {
        Some(UiAction::VerifyProvider(req)) => req,
        other => panic!("expected VerifyProvider, got {other:?}"),
    }
}

fn key_press(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn open_home_harness(flow: OnboardingFlow) -> Harness<'static, AppState> {
    let mut state = AppState::default();
    state.onboarding = flow;
    let mut harness = Harness::builder()
        .with_size(Vec2::new(720.0, 480.0))
        .allow_missing_glyphs()
        .build_ui_state(ui::show, state);
    harness.run();
    harness
}

fn type_into_field(
    harness: &mut Harness<'static, AppState>,
    role: A11yRole,
    label: &str,
    text: &str,
) {
    harness.get_by_role_and_label(role, label).click();
    harness.run();
    harness.input_mut().events.push(Event::Text(text.into()));
    harness.run();
}

#[test]
fn skip_for_now_in_provider_list_unblocks_about_navigation() {
    let mut harness = open_home_harness(OnboardingFlow::open_if_needed(false, false));
    harness.get_by_label("Configure your provider");
    harness.get_by_label("Skip for now").click();
    harness.run();

    assert!(!harness.state().onboarding.is_active());
    assert!(harness.state().onboarding.is_dismissed());
    assert!(harness.query_by_label("Configure your provider").is_none());

    harness.get_by_label("About").click();
    harness.run();
    assert_eq!(harness.state().screen, Screen::About);
    harness.get_by_label("About Reformed Agent Desktop");

    harness.get_by_label("Back").click();
    harness.run();
    assert_eq!(harness.state().screen, Screen::Home);
    assert!(harness.query_by_label("Configure your provider").is_none());
}

#[test]
fn escape_dismisses_modal_on_first_frame_and_credentials_step() {
    let mut flow = OnboardingFlow::open_if_needed(false, false);
    let ctx = egui::Context::default();
    let input = RawInput {
        events: vec![key_press(Key::Escape)],
        ..RawInput::default()
    };
    let mut output = ctx.run_ui(input, |ui| {
        assert!(flow.show(ui).is_none());
    });
    output.textures_delta.clear();
    assert!(!flow.is_active());
    assert!(flow.is_dismissed());

    let mut harness = open_home_harness(OnboardingFlow::open_if_needed(false, false));
    harness.get_by_label("OpenAI").click();
    harness.run();
    type_into_field(
        &mut harness,
        A11yRole::PasswordInput,
        "API key",
        "sk-esc-cleared",
    );
    assert_eq!(harness.state().onboarding.api_key(), "sk-esc-cleared");

    harness.input_mut().events.push(key_press(Key::Escape));
    harness.run();
    assert!(!harness.state().onboarding.is_active());
    assert!(harness.state().onboarding.is_dismissed());
    assert!(harness.state().onboarding.api_key().is_empty());
    assert!(harness.query_by_label("Configure your provider").is_none());

    harness.get_by_label("About").click();
    harness.run();
    assert_eq!(harness.state().screen, Screen::About);
}

#[test]
fn backdrop_click_and_credentials_skip_button_dismiss_modal() {
    let mut harness = open_home_harness(OnboardingFlow::open_if_needed(false, false));
    let corner = Pos2::new(4.0, 4.0);
    harness.input_mut().events.push(Event::PointerMoved(corner));
    harness.input_mut().events.push(Event::PointerButton {
        pos: corner,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness.input_mut().events.push(Event::PointerButton {
        pos: corner,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert!(!harness.state().onboarding.is_active());
    assert!(harness.state().onboarding.is_dismissed());
    assert!(harness.query_by_label("Configure your provider").is_none());

    let mut cred_harness = open_home_harness(OnboardingFlow::open_if_needed(false, false));
    cred_harness
        .get_by_label("Custom OpenAI-compatible")
        .click();
    cred_harness.run();
    cred_harness
        .state_mut()
        .onboarding
        .set_api_key("sk-skip-cred");
    cred_harness.get_by_label("Skip for now").click();
    cred_harness.run();
    assert!(!cred_harness.state().onboarding.is_active());
    assert!(cred_harness.state().onboarding.is_dismissed());
    assert!(cred_harness.state().onboarding.api_key().is_empty());
    assert!(cred_harness.state_mut().take_actions().is_empty());
}

#[test]
fn custom_endpoint_modal_shows_inline_error_for_cleartext_http() {
    let mut harness = open_home_harness(OnboardingFlow::open_if_needed(false, false));
    harness.get_by_label("Custom OpenAI-compatible").click();
    harness.run();
    harness.get_by_label("Selected provider: Custom OpenAI-compatible");
    harness.get_by_label("API key (optional for local loopback)");
    assert!(harness
        .query_by_label(CustomEndpointError::Empty.message())
        .is_none());

    type_into_field(
        &mut harness,
        A11yRole::TextInput,
        "Endpoint base URL",
        "http://api.example.com/v1",
    );
    harness.get_by_label(CustomEndpointError::CleartextRemoteHttp.message());
    assert!(!harness.state().onboarding.can_verify());
}

#[test]
fn custom_endpoint_modal_emits_canonical_request_and_invalidates_on_edit() {
    let mut harness = open_home_harness(OnboardingFlow::open_if_needed(false, false));
    harness.get_by_label("Custom OpenAI-compatible").click();
    harness.run();
    harness
        .state_mut()
        .onboarding
        .set_base_url("https://API.Example.com:443/v1");
    harness.run();
    type_into_field(
        &mut harness,
        A11yRole::PasswordInput,
        "API key",
        "sk-custom-ui",
    );
    type_into_field(
        &mut harness,
        A11yRole::TextInput,
        "Model (optional)",
        "custom-model",
    );

    harness.get_by_label("Verify & continue").click();
    harness.run();
    harness.get_by_label("Verifying provider connection...");
    let req = take_verify_request(&mut harness);
    assert_eq!(req.provider(), "custom");
    assert_eq!(req.base_url(), Some("https://api.example.com/v1"));
    assert_eq!(req.api_key(), Some("sk-custom-ui"));
    assert_eq!(req.model(), Some("custom-model"));

    assert!(harness
        .state_mut()
        .onboarding
        .apply_verification_result(req.request_id(), Err("timeout".into())));
    harness.run();
    harness.get_by_label("Verification failed: timeout");

    // Editing Endpoint base URL clears the failed state via invalidate_in_flight().
    type_into_field(
        &mut harness,
        A11yRole::TextInput,
        "Endpoint base URL",
        "/alt",
    );
    assert!(harness
        .query_by_label("Verification failed: timeout")
        .is_none());
}

#[test]
fn modal_renders_ollama_policy_block_back_and_inactive_paths() {
    let mut harness = open_home_harness(OnboardingFlow::open_if_needed(false, true));
    harness.get_by_label("Local Ollama (recommended)").click();
    harness.run();
    harness.get_by_label("Local endpoint URL (gateway-configured)");
    harness.get_by_label("Back").click();
    harness.run();

    harness.get_by_label("Custom OpenAI-compatible").click();
    harness.run();
    harness
        .state_mut()
        .onboarding
        .set_base_url("https://api.example.com/v1");
    harness.run();
    harness.get_by_label(
        "Remote endpoint verification is disabled by the active cloud escalation policy. Use a local loopback Ollama endpoint to continue.",
    );
    assert!(harness
        .query_by_label(CustomEndpointError::LoopbackRequired.message())
        .is_none());

    let mut inactive = OnboardingFlow::open_if_needed(true, false);
    let ctx = egui::Context::default();
    let mut out = ctx.run_ui(RawInput::default(), |ui| {
        assert!(inactive.show(ui).is_none());
    });
    out.textures_delta.clear();
}

#[test]
fn same_frame_verify_click_and_escape_dismisses_without_emitting_request() {
    let mut harness = open_home_harness(OnboardingFlow::open_if_needed(false, false));
    harness.get_by_label("Custom OpenAI-compatible").click();
    harness.run();
    harness
        .state_mut()
        .onboarding
        .set_base_url("http://127.0.0.1:8080/v1");
    harness.state_mut().onboarding.set_api_key("sk-same-frame");
    harness.run();

    let btn_center = harness.get_by_label("Verify & continue").rect().center();
    let gen_before = harness.state().onboarding.generation();
    harness
        .input_mut()
        .events
        .push(Event::PointerMoved(btn_center));
    harness.input_mut().events.push(Event::PointerButton {
        pos: btn_center,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness.input_mut().events.push(Event::PointerButton {
        pos: btn_center,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.input_mut().events.push(key_press(Key::Escape));
    harness.run();

    assert_eq!(harness.state().onboarding.generation(), gen_before + 2);
    assert!(!harness.state().onboarding.is_active());
    assert!(harness.state().onboarding.is_dismissed());
    assert!(harness.state().onboarding.api_key().is_empty());
    assert!(harness.state_mut().take_actions().is_empty());
}
