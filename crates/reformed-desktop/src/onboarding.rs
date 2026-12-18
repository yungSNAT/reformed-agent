//! Pure egui five-state first-run provider onboarding modal (Desktop D3c).
//!
//! No network I/O occurs during painting: verification requests are immutable
//! off-paint intents carrying canonicalized URLs, candidate fields are
//! encapsulated behind generation-bumping setters, API keys are edited directly
//! in a zeroization-aware masked widget (never entering `egui::TextEdit` or its
//! `Undoer`; production loopback JSON-RPC dispatch holds a short-lived plaintext
//! payload string for transport), and initial onboarding state parses `hermes_config`.

use std::fmt;

use eframe::egui::Ui;
use zeroize::Zeroizing;

mod detect;
mod endpoint;
mod modal;
#[cfg(test)]
mod modal_tests;
mod security;
#[cfg(test)]
mod tests;

pub use detect::detect_initial_onboarding;
pub use endpoint::{validate_custom_base_url, CustomEndpointError};
pub use security::is_strict_loopback_http_url;
use security::{canonicalize_endpoint_url, ZeroizingTextBuffer};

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
    Custom,
}

impl ProviderChoice {
    /// Ordered list with local Ollama first and custom OpenAI-compatible last.
    pub const ALL: [Self; 5] = [
        Self::Ollama,
        Self::OpenAi,
        Self::Anthropic,
        Self::OpenRouter,
        Self::Custom,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::OpenRouter => "openrouter",
            Self::Custom => "custom",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Local Ollama (recommended)",
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::OpenRouter => "OpenRouter",
            Self::Custom => "Custom OpenAI-compatible",
        }
    }

    pub const fn is_local(self) -> bool {
        matches!(self, Self::Ollama)
    }

    /// Returns `true` when this provider accepts a user-supplied OpenAI-compatible base URL.
    #[must_use]
    pub const fn uses_custom_base_url(self) -> bool {
        matches!(self, Self::Custom)
    }

    const fn accepts_base_url(self) -> bool {
        matches!(self, Self::Ollama | Self::Custom)
    }

    pub const fn default_base_url(self) -> &'static str {
        match self {
            Self::Ollama => DEFAULT_OLLAMA_BASE_URL,
            Self::OpenAi | Self::Anthropic | Self::OpenRouter | Self::Custom => "",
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

/// Immutable off-paint verification request emitted when submitting onboarding credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderVerificationInput {
    request_id: u64,
    provider: String,
    base_url: Option<String>,
    model: Option<String>,
    /// `None` for unauthenticated local Ollama (never fabricated).
    api_key: Option<Zeroizing<String>>,
}

impl ProviderVerificationInput {
    pub fn request_id(&self) -> u64 {
        self.request_id
    }

    pub fn provider(&self) -> &str {
        &self.provider
    }

    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    pub fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref().map(String::as_str)
    }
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

/// Self-contained onboarding modal state machine with encapsulated candidate fields.
pub struct OnboardingFlow {
    active: bool,
    state: OnboardingState,
    provider: ProviderChoice,
    configured_ollama_url: String,
    base_url: String,
    model: String,
    api_key: ZeroizingTextBuffer,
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
            configured_ollama_url: DEFAULT_OLLAMA_BASE_URL.to_string(),
            base_url: DEFAULT_OLLAMA_BASE_URL.to_string(),
            model: String::new(),
            api_key: ZeroizingTextBuffer::new(),
            cloud_escalation_blocked,
            generation: 1,
        }
    }

    pub(crate) fn with_configured_ollama_url(mut self, url: String) -> Self {
        self.configured_ollama_url = url.clone();
        self.base_url = url;
        self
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
            self.api_key.replace_zeroized(value);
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
        self.base_url = if choice.is_local() {
            self.configured_ollama_url.clone()
        } else {
            choice.default_base_url().to_string()
        };
        self.model.clear();
        self.api_key.clear_zeroized();
        self.generation += 1;
        self.state = OnboardingState::EnterCredentials;
    }

    pub fn go_back(&mut self) {
        self.api_key.clear_zeroized();
        self.generation += 1;
        self.state = OnboardingState::SelectProvider;
    }

    /// Dismisses onboarding for the current session without completing provider verification.
    ///
    /// Zeroizes any buffered API key and invalidates any in-flight verification request.
    pub fn dismiss(&mut self) {
        if !self.is_active() {
            return;
        }
        self.api_key.clear_zeroized();
        self.generation += 1;
        self.active = false;
        self.state = OnboardingState::SelectProvider;
    }

    /// Returns `true` when onboarding was dismissed without completing verification.
    #[must_use]
    pub fn is_dismissed(&self) -> bool {
        !self.active && self.state != OnboardingState::Complete
    }

    /// Returns the validation error for the current custom OpenAI-compatible base URL, if any.
    #[must_use]
    pub fn custom_base_url_error(&self) -> Option<CustomEndpointError> {
        if !self.provider.uses_custom_base_url() {
            return None;
        }
        validate_custom_base_url(&self.base_url, self.cloud_escalation_blocked).err()
    }

    /// True when the active policy blocks the currently targeted provider or endpoint.
    pub fn is_destination_blocked(&self) -> bool {
        if !self.cloud_escalation_blocked {
            return false;
        }
        if self.provider.is_local() {
            return !is_strict_loopback_http_url(&self.base_url);
        }
        if self.provider.uses_custom_base_url() {
            return matches!(
                validate_custom_base_url(&self.base_url, true),
                Err(CustomEndpointError::LoopbackRequired)
            );
        }
        true
    }

    fn canonical_base_url(&self) -> Option<String> {
        if self.provider.is_local() {
            canonicalize_endpoint_url(&self.base_url, self.cloud_escalation_blocked)
        } else if self.provider.uses_custom_base_url() {
            validate_custom_base_url(&self.base_url, self.cloud_escalation_blocked).ok()
        } else {
            None
        }
    }

    fn has_required_credentials(&self) -> bool {
        if self.provider.is_local() {
            return self.canonical_base_url().is_some();
        }
        if self.provider.uses_custom_base_url() {
            let Some(url) = self.canonical_base_url() else {
                return false;
            };
            return is_strict_loopback_http_url(&url) || !self.api_key.as_str().trim().is_empty();
        }
        !self.api_key.as_str().trim().is_empty()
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
        self.has_required_credentials()
    }

    fn matches_in_flight_request(&self, req: &ProviderVerificationInput) -> bool {
        self.active
            && self.state
                == (OnboardingState::Verifying {
                    request_id: req.request_id,
                })
            && req.request_id == self.generation
            && req.provider == self.provider.id()
    }

    fn request_endpoint_matches(&self, req: &ProviderVerificationInput) -> bool {
        if !self.provider.accepts_base_url() {
            return req.base_url.is_none();
        }
        self.canonical_base_url()
            .is_some_and(|expected| req.base_url.as_deref() == Some(expected.as_str()))
    }

    /// Revalidates a queued verification request and its actual destination before dispatch.
    pub fn can_dispatch_request(&self, req: &ProviderVerificationInput) -> bool {
        self.matches_in_flight_request(req)
            && !self.is_destination_blocked()
            && self.request_endpoint_matches(req)
    }

    /// Transitions to [`OnboardingState::Verifying`] and builds the immutable verification payload.
    pub fn begin_verify(&mut self) -> Option<ProviderVerificationInput> {
        if !self.can_verify() {
            return None;
        }
        let base_url = self.canonical_base_url();
        self.generation += 1;
        let request_id = self.generation;
        self.state = OnboardingState::Verifying { request_id };
        let trimmed_key = self.api_key.as_str().trim();
        let api_key = (!trimmed_key.is_empty()).then(|| Zeroizing::new(trimmed_key.to_string()));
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
                self.api_key.clear_zeroized();
                self.state = OnboardingState::Complete;
                self.active = false;
            }
            Err(message) => {
                self.state = OnboardingState::VerificationFailed { message };
            }
        }
        true
    }

    pub(super) fn base_url_mut(&mut self) -> &mut String {
        &mut self.base_url
    }

    pub(super) fn model_mut(&mut self) -> &mut String {
        &mut self.model
    }

    pub(super) fn api_key_buffer_mut(&mut self) -> &mut ZeroizingTextBuffer {
        &mut self.api_key
    }

    pub(super) fn invalidate_in_flight(&mut self) {
        self.generation += 1;
        if matches!(
            self.state,
            OnboardingState::Verifying { .. } | OnboardingState::VerificationFailed { .. }
        ) {
            self.state = OnboardingState::EnterCredentials;
        }
    }

    /// Renders the dismissible egui onboarding modal when active.
    pub fn show(&mut self, ui: &mut Ui) -> Option<ProviderVerificationInput> {
        modal::show_modal(self, ui)
    }
}
