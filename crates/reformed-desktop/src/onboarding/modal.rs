//! egui rendering helpers for the first-run provider onboarding modal.

use eframe::egui::{self, Key, Modifiers, Ui};

use crate::palette;

use super::endpoint::CustomEndpointError;
use super::security::masked_secret_input;
use super::{OnboardingFlow, OnboardingState, ProviderChoice, ProviderVerificationInput};

const POLICY_BLOCKED_NOTICE: &str = "Remote endpoint verification is disabled by the active cloud escalation policy. Use a local loopback Ollama endpoint to continue.";
const CUSTOM_URL_HINT: &str = "https://api.example.com/v1 or http://127.0.0.1:8080/v1";

pub(super) fn show_modal(
    flow: &mut OnboardingFlow,
    ui: &mut Ui,
) -> Option<ProviderVerificationInput> {
    if !flow.is_active() {
        return None;
    }
    let mut emitted = None;
    let mut dismiss_requested = false;
    let modal_response =
        egui::Modal::new(ui.scope_id().with("onboarding_modal")).show(ui.ctx(), |ui| {
            ui.heading("Configure your provider");
            ui.label("Choose how your local agent connects to a model.");
            ui.separator();

            if matches!(flow.state(), OnboardingState::SelectProvider) {
                dismiss_requested = show_provider_selection(flow, ui);
            } else {
                let (verify_input, skipped) = show_credentials_step(flow, ui);
                emitted = verify_input;
                dismiss_requested = skipped;
            }
        });

    let closed = dismiss_requested
        || modal_response.should_close()
        || ui
            .ctx()
            .input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
    if closed {
        flow.dismiss();
        ui.ctx().request_repaint();
        return None;
    }
    emitted
}

fn styled_btn(label: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).color(palette::PLATINUM))
        .fill(palette::TYRIAN_PURPLE)
}

fn show_provider_selection(flow: &mut OnboardingFlow, ui: &mut Ui) -> bool {
    for choice in ProviderChoice::ALL {
        if ui.add(styled_btn(choice.label())).clicked() {
            flow.select_provider(choice);
        }
    }
    ui.separator();
    ui.add(styled_btn("Skip for now")).clicked()
}

fn show_credentials_step(
    flow: &mut OnboardingFlow,
    ui: &mut Ui,
) -> (Option<ProviderVerificationInput>, bool) {
    ui.label(format!("Selected provider: {}", flow.provider().label()));
    show_status_notices(flow, ui);
    show_credential_inputs(flow, ui);
    show_model_input(flow, ui);
    show_action_row(flow, ui)
}

fn show_status_notices(flow: &OnboardingFlow, ui: &mut Ui) {
    if flow.is_destination_blocked() {
        ui.label(POLICY_BLOCKED_NOTICE);
    }
    if let OnboardingState::VerificationFailed { message } = flow.state() {
        ui.label(format!("Verification failed: {message}"));
    }
    if matches!(flow.state(), OnboardingState::Verifying { .. }) {
        ui.label("Verifying provider connection...");
    }
}

fn show_credential_inputs(flow: &mut OnboardingFlow, ui: &mut Ui) {
    if flow.provider().is_local() {
        ui.label("Local endpoint URL (gateway-configured)");
        ui.monospace(flow.base_url());
        return;
    }
    if flow.provider().uses_custom_base_url() {
        show_custom_base_url_input(flow, ui);
        ui.label("API key (optional for local loopback)");
    } else {
        ui.label("API key");
    }
    if masked_secret_input(ui, "API key", flow.api_key_buffer_mut()) {
        flow.invalidate_in_flight();
    }
}

fn show_custom_base_url_input(flow: &mut OnboardingFlow, ui: &mut Ui) {
    let url_label = ui.label("Endpoint base URL");
    let response = ui
        .add(egui::TextEdit::singleline(flow.base_url_mut()).hint_text(CUSTOM_URL_HINT))
        .labelled_by(url_label.id);
    if response.changed() {
        flow.invalidate_in_flight();
    }
    if !flow.is_destination_blocked() {
        if let Some(err) = flow.custom_base_url_error() {
            if err != CustomEndpointError::Empty {
                ui.label(err.message());
            }
        }
    }
}

fn show_model_input(flow: &mut OnboardingFlow, ui: &mut Ui) {
    let model_label = ui.label("Model (optional)");
    let response = ui
        .add(egui::TextEdit::singleline(flow.model_mut()))
        .labelled_by(model_label.id);
    if response.changed() {
        flow.invalidate_in_flight();
    }
}

fn show_action_row(
    flow: &mut OnboardingFlow,
    ui: &mut Ui,
) -> (Option<ProviderVerificationInput>, bool) {
    let mut emitted = None;
    let mut dismiss_requested = false;
    ui.horizontal(|ui| {
        if ui.add(styled_btn("Back")).clicked() {
            flow.go_back();
        }
        if ui
            .add_enabled(flow.can_verify(), styled_btn("Verify & continue"))
            .clicked()
        {
            emitted = flow.begin_verify();
        }
        if ui.add(styled_btn("Skip for now")).clicked() {
            dismiss_requested = true;
        }
    });
    (emitted, dismiss_requested)
}
