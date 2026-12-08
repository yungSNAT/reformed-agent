//! Pure egui five-state first-run provider onboarding modal (Desktop D3c).
//!
//! No network I/O occurs during painting: verification requests are returned to
//! the application shell as off-paint intents, and stale verification results
//! whose `request_id` no longer matches the active candidate generation are
//! discarded.

use std::fmt;

use eframe::egui::{self, Ui};
use zeroize::Zeroizing;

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

/// Self-contained onboarding modal state machine.
pub struct OnboardingFlow {
    pub active: bool,
    pub state: OnboardingState,
    pub provider: ProviderChoice,
    pub base_url: String,
    pub model: String,
    api_key: Zeroizing<String>,
    pub cloud_escalation_blocked: bool,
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

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn api_key(&self) -> &str {
        self.api_key.as_str()
    }

    pub fn set_api_key(&mut self, value: impl Into<String>) {
        let next = value.into();
        if self.api_key.as_str() != next {
            *self.api_key = next;
            self.invalidate_in_flight();
        }
    }

    pub fn set_base_url(&mut self, value: impl Into<String>) {
        let next = value.into();
        if self.base_url != next {
            self.base_url = next;
            self.invalidate_in_flight();
        }
    }

    pub fn set_model(&mut self, value: impl Into<String>) {
        let next = value.into();
        if self.model != next {
            self.model = next;
            self.invalidate_in_flight();
        }
    }

    pub fn select_provider(&mut self, choice: ProviderChoice) {
        self.provider = choice;
        self.base_url = choice.default_base_url().to_string();
        self.model.clear();
        self.api_key.clear();
        self.generation += 1;
        self.state = OnboardingState::EnterCredentials;
    }

    pub fn is_remote_blocked(&self) -> bool {
        !self.provider.is_local() && self.cloud_escalation_blocked
    }

    pub fn can_verify(&self) -> bool {
        if matches!(
            self.state,
            OnboardingState::Verifying { .. } | OnboardingState::Complete
        ) || self.is_remote_blocked()
        {
            return false;
        }
        if self.provider.is_local() {
            !self.base_url.trim().is_empty()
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

    /// Applies an off-paint verification outcome, discarding stale results whose `request_id`
    /// no longer matches the active verification generation.
    pub fn apply_verification_result(
        &mut self,
        request_id: u64,
        outcome: Result<(), String>,
    ) -> bool {
        if self.state != (OnboardingState::Verifying { request_id })
            || request_id != self.generation
        {
            return false;
        }
        match outcome {
            Ok(()) => {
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

    /// Renders the pure egui onboarding modal when active.
    pub fn show(&mut self, ui: &mut Ui) -> Option<ProviderVerificationInput> {
        if !self.active || self.state == OnboardingState::Complete {
            return None;
        }
        let mut emitted = None;
        ui.group(|ui| {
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
                    if self.is_remote_blocked() {
                        ui.label(
                            "Remote provider verification is disabled by the active cloud escalation policy. Choose Local Ollama to continue.",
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
                        let mut url_buf = self.base_url.clone();
                        let resp = ui
                            .add(egui::TextEdit::singleline(&mut url_buf))
                            .labelled_by(url_label.id);
                        if resp.changed() {
                            self.set_base_url(url_buf);
                        }
                    } else {
                        let key_label = ui.label("API key");
                        let mut key_buf = Zeroizing::new(self.api_key.as_str().to_string());
                        let resp = ui
                            .add(egui::TextEdit::singleline(&mut *key_buf).password(true))
                            .labelled_by(key_label.id);
                        if resp.changed() {
                            self.set_api_key(key_buf.as_str());
                        }
                    }

                    let model_label = ui.label("Model (optional)");
                    let mut model_buf = self.model.clone();
                    let resp = ui
                        .add(egui::TextEdit::singleline(&mut model_buf))
                        .labelled_by(model_label.id);
                    if resp.changed() {
                        self.set_model(model_buf);
                    }

                    ui.horizontal(|ui| {
                        let back = egui::Button::new(
                            egui::RichText::new("Back").color(palette::PLATINUM),
                        )
                        .fill(palette::TYRIAN_PURPLE);
                        if ui.add(back).clicked() {
                            self.generation += 1;
                            self.state = OnboardingState::SelectProvider;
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
