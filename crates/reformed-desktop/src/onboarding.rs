//! Pure egui five-state first-run provider onboarding modal (Desktop D3c).
//!
//! No network I/O occurs during painting: verification requests are returned to
//! the application shell as off-paint intents, candidate fields are encapsulated
//! behind generation-bumping setters, API keys are explicitly zeroized before
//! replacement/clear/completion, and local-only policy validates the actual URL.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use eframe::egui::{self, Ui};
use zeroize::{Zeroize as _, Zeroizing};

use crate::palette;

/// Default local Ollama OpenAI-compatible endpoint shown first in onboarding.
pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434/v1";

/// Explicit provider choices presented in onboarding, local-first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProviderChoice {
    #[default]
    Ollama,
    OpenAi,
    Anthropic,
    OpenRouter,
}

impl ProviderChoice {
    /// Ordered list with local Ollama first.
    pub const ALL: [Self; 4] = [
        Self::Ollama,
        Self::OpenAi,
        Self::Anthropic,
        Self::OpenRouter,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::OpenRouter => "openrouter",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Local Ollama (recommended)",
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::OpenRouter => "OpenRouter",
        }
    }

    pub const fn is_local(self) -> bool {
        matches!(self, Self::Ollama)
    }

    pub const fn default_base_url(self) -> &'static str {
        match self {
            Self::Ollama => DEFAULT_OLLAMA_BASE_URL,
            Self::OpenAi | Self::Anthropic | Self::OpenRouter => "",
        }
    }
}

/// Five-state onboarding workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnboardingState {
    SelectProvider,
    EnterCredentials,
    Verifying { request_id: u64 },
    VerificationFailed { message: String },
    Complete,
}

/// Off-paint verification request emitted when the user submits onboarding credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderVerificationInput {
    pub request_id: u64,
    pub provider: String,
    pub base_url: Option<String>,
    pub model: Option<String>,
    /// `None` for unauthenticated local Ollama (never fabricated).
    pub api_key: Option<Zeroizing<String>>,
}

impl fmt::Debug for ProviderVerificationInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderVerificationInput")
            .field("request_id", &self.request_id)
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// Strict loopback HTTP(S) URL check (`localhost`, canonical `127.0.0.0/8`, or `[::1]`).
pub fn is_strict_loopback_http_url(raw: &str) -> bool {
    let Some(rest) = strip_http_scheme(raw.trim()) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if !is_clean_authority(authority) {
        return false;
    }
    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((host, tail)) = after_open.split_once(']') else {
            return false;
        };
        return valid_optional_port(tail)
            && host.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback());
    }
    let (host, port_tail) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if !valid_port_option(port_tail) {
        return false;
    }
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<Ipv4Addr>()
        .is_ok_and(|ip| ip.is_loopback() && host == ip.to_string())
}

fn is_valid_http_endpoint_url(raw: &str) -> bool {
    let Some(rest) = strip_http_scheme(raw.trim()) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if !is_clean_authority(authority) {
        return false;
    }
    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((host, tail)) = after_open.split_once(']') else {
            return false;
        };
        return valid_optional_port(tail) && host.parse::<Ipv6Addr>().is_ok();
    }
    let (host, port_tail) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    !host.is_empty() && valid_port_option(port_tail)
}

fn strip_http_scheme(raw: &str) -> Option<&str> {
    if raw.len() >= 7 && raw[..7].eq_ignore_ascii_case("http://") {
        Some(&raw[7..])
    } else if raw.len() >= 8 && raw[..8].eq_ignore_ascii_case("https://") {
        Some(&raw[8..])
    } else {
        None
    }
}

fn is_clean_authority(authority: &str) -> bool {
    !authority.is_empty()
        && !authority.contains('@')
        && !authority.contains('\\')
        && !authority.contains('%')
        && !authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
}

fn valid_optional_port(tail: &str) -> bool {
    if tail.is_empty() {
        return true;
    }
    tail.strip_prefix(':')
        .is_some_and(|p| valid_port_option(Some(p)))
}

fn valid_port_option(port_tail: Option<&str>) -> bool {
    match port_tail {
        None => true,
        Some(port) => {
            !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok()
        }
    }
}

fn zeroize_and_clear(secret: &mut Zeroizing<String>) {
    secret.as_mut().zeroize();
    secret.clear();
}

/// Self-contained onboarding modal state machine with encapsulated candidate fields.
pub struct OnboardingFlow {
    active: bool,
    state: OnboardingState,
    provider: ProviderChoice,
    base_url: String,
    model: String,
    api_key: Zeroizing<String>,
    cloud_escalation_blocked: bool,
    generation: u64,
}

impl fmt::Debug for OnboardingFlow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OnboardingFlow")
            .field("active", &self.active)
            .field("state", &self.state)
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &"[REDACTED]")
            .field("cloud_escalation_blocked", &self.cloud_escalation_blocked)
            .field("generation", &self.generation)
            .finish()
    }
}

impl Default for OnboardingFlow {
    fn default() -> Self {
        Self::open_if_needed(true, false)
    }
}

impl OnboardingFlow {
    /// Opens onboarding only when no usable, explicitly configured provider exists.
    pub fn open_if_needed(has_configured_provider: bool, cloud_escalation_blocked: bool) -> Self {
        let active = !has_configured_provider;
        let state = if active {
            OnboardingState::SelectProvider
        } else {
            OnboardingState::Complete
        };
        Self {
            active,
            state,
            provider: ProviderChoice::Ollama,
            base_url: DEFAULT_OLLAMA_BASE_URL.to_string(),
            model: String::new(),
            api_key: Zeroizing::new(String::new()),
            cloud_escalation_blocked,
            generation: 1,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active && self.state != OnboardingState::Complete
    }

    pub fn state(&self) -> &OnboardingState {
        &self.state
    }

    pub fn provider(&self) -> ProviderChoice {
        self.provider
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn cloud_escalation_blocked(&self) -> bool {
        self.cloud_escalation_blocked
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn api_key(&self) -> &str {
        self.api_key.as_str()
    }

    pub fn set_api_key(&mut self, value: &str) {
        if self.api_key.as_str() != value {
            zeroize_and_clear(&mut self.api_key);
            self.api_key.push_str(value);
            self.invalidate_in_flight();
        }
    }

    pub fn set_base_url(&mut self, value: &str) {
        if self.base_url != value {
            self.base_url.clear();
            self.base_url.push_str(value);
            self.invalidate_in_flight();
        }
    }

    pub fn set_model(&mut self, value: &str) {
        if self.model != value {
            self.model.clear();
            self.model.push_str(value);
            self.invalidate_in_flight();
        }
    }

    pub fn set_cloud_escalation_blocked(&mut self, blocked: bool) {
        if self.cloud_escalation_blocked != blocked {
            self.cloud_escalation_blocked = blocked;
            if self.is_destination_blocked() {
                self.invalidate_in_flight();
            }
        }
    }

    pub fn select_provider(&mut self, choice: ProviderChoice) {
        self.provider = choice;
        self.base_url = choice.default_base_url().to_string();
        self.model.clear();
        zeroize_and_clear(&mut self.api_key);
        self.generation += 1;
        self.state = OnboardingState::EnterCredentials;
    }

    pub fn go_back(&mut self) {
        zeroize_and_clear(&mut self.api_key);
        self.generation += 1;
        self.state = OnboardingState::SelectProvider;
    }

    /// True when the active policy blocks the currently targeted provider or endpoint.
    pub fn is_destination_blocked(&self) -> bool {
        if !self.cloud_escalation_blocked {
            return false;
        }
        !self.provider.is_local() || !is_strict_loopback_http_url(&self.base_url)
    }

    pub fn can_verify(&self) -> bool {
        if !self.active
            || !matches!(
                self.state,
                OnboardingState::EnterCredentials | OnboardingState::VerificationFailed { .. }
            )
            || self.is_destination_blocked()
        {
            return false;
        }
        if self.provider.is_local() {
            is_valid_http_endpoint_url(&self.base_url)
        } else {
            !self.api_key.trim().is_empty()
        }
    }

    /// Transitions to [`OnboardingState::Verifying`] and builds the off-paint verification payload.
    pub fn begin_verify(&mut self) -> Option<ProviderVerificationInput> {
        if !self.can_verify() {
            return None;
        }
        self.generation += 1;
        let request_id = self.generation;
        self.state = OnboardingState::Verifying { request_id };
        let trimmed_key = self.api_key.trim();
        let api_key = (!trimmed_key.is_empty()).then(|| Zeroizing::new(trimmed_key.to_string()));
        let trimmed_url = self.base_url.trim();
        let base_url = (!trimmed_url.is_empty()).then(|| trimmed_url.to_string());
        let trimmed_model = self.model.trim();
        let model = (!trimmed_model.is_empty()).then(|| trimmed_model.to_string());
        Some(ProviderVerificationInput {
            request_id,
            provider: self.provider.id().to_string(),
            base_url,
            model,
            api_key,
        })
    }

    /// Applies an off-paint verification outcome, discarding stale or policy-blocked results.
    pub fn apply_verification_result(
        &mut self,
        request_id: u64,
        outcome: Result<(), String>,
    ) -> bool {
        if self.state != (OnboardingState::Verifying { request_id })
            || request_id != self.generation
            || self.is_destination_blocked()
        {
            return false;
        }
        match outcome {
            Ok(()) => {
                zeroize_and_clear(&mut self.api_key);
                self.state = OnboardingState::Complete;
                self.active = false;
            }
            Err(message) => {
                self.state = OnboardingState::VerificationFailed { message };
            }
        }
        true
    }

    fn invalidate_in_flight(&mut self) {
        self.generation += 1;
        if matches!(
            self.state,
            OnboardingState::Verifying { .. } | OnboardingState::VerificationFailed { .. }
        ) {
            self.state = OnboardingState::EnterCredentials;
        }
    }

    /// Renders the interaction-blocking egui onboarding modal when active.
    pub fn show(&mut self, ui: &mut Ui) -> Option<ProviderVerificationInput> {
        if !self.is_active() {
            return None;
        }
        let mut emitted = None;
        egui::Modal::new(ui.scope_id().with("onboarding_modal")).show(ui.ctx(), |ui| {
            ui.heading("Configure your provider");
            ui.label("Choose how your local agent connects to a model.");
            ui.separator();

            match &self.state {
                OnboardingState::SelectProvider => {
                    for choice in ProviderChoice::ALL {
                        let btn = egui::Button::new(
                            egui::RichText::new(choice.label()).color(palette::PLATINUM),
                        )
                        .fill(palette::TYRIAN_PURPLE);
                        if ui.add(btn).clicked() {
                            self.select_provider(choice);
                        }
                    }
                }
                OnboardingState::EnterCredentials
                | OnboardingState::Verifying { .. }
                | OnboardingState::VerificationFailed { .. } => {
                    ui.label(format!("Selected provider: {}", self.provider.label()));
                    if self.is_destination_blocked() {
                        ui.label(
                            "Remote endpoint verification is disabled by the active cloud escalation policy. Use a local loopback Ollama endpoint to continue.",
                        );
                    }
                    if let OnboardingState::VerificationFailed { message } = &self.state {
                        ui.label(format!("Verification failed: {message}"));
                    }
                    if matches!(self.state, OnboardingState::Verifying { .. }) {
                        ui.label("Verifying provider connection...");
                    }

                    if self.provider.is_local() {
                        let url_label = ui.label("Local endpoint URL");
                        let resp = ui
                            .add(egui::TextEdit::singleline(&mut self.base_url))
                            .labelled_by(url_label.id);
                        if resp.changed() {
                            self.invalidate_in_flight();
                        }
                    } else {
                        let key_label = ui.label("API key");
                        let resp = ui
                            .add(egui::TextEdit::singleline(&mut *self.api_key).password(true))
                            .labelled_by(key_label.id);
                        if resp.changed() {
                            self.invalidate_in_flight();
                        }
                    }

                    let model_label = ui.label("Model (optional)");
                    let resp = ui
                        .add(egui::TextEdit::singleline(&mut self.model))
                        .labelled_by(model_label.id);
                    if resp.changed() {
                        self.invalidate_in_flight();
                    }

                    ui.horizontal(|ui| {
                        let back = egui::Button::new(
                            egui::RichText::new("Back").color(palette::PLATINUM),
                        )
                        .fill(palette::TYRIAN_PURPLE);
                        if ui.add(back).clicked() {
                            self.go_back();
                        }
                        let verify = egui::Button::new(
                            egui::RichText::new("Verify & continue").color(palette::PLATINUM),
                        )
                        .fill(palette::TYRIAN_PURPLE);
                        if ui.add_enabled(self.can_verify(), verify).clicked() {
                            emitted = self.begin_verify();
                        }
                    });
                }
                OnboardingState::Complete => {}
            }
        });
        emitted
    }
}
