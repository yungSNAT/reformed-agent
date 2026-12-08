//! Pure egui five-state first-run provider onboarding modal (Desktop D3c).
//!
//! No network I/O occurs during painting: verification requests are immutable
//! off-paint intents carrying canonicalized URLs, candidate fields are
//! encapsulated behind generation-bumping setters, API keys are edited directly
//! in a zeroization-aware masked widget (never entering `egui::TextEdit` or its
//! `Undoer`), and initial onboarding state parses `hermes_config`.

use std::fmt;
use std::path::Path;

use eframe::egui::{self, Ui};
use zeroize::Zeroizing;

use crate::palette;

mod security;
pub use security::is_strict_loopback_http_url;
use security::{canonicalize_endpoint_url, masked_secret_input, ZeroizingTextBuffer};

/// Default local Ollama OpenAI-compatible endpoint shown first in onboarding.
pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434/v1";

const LOCAL_PROVIDER_IDS: &[&str] = &[
    "ollama",
    "lmstudio",
    "vllm",
    "llama_cpp",
    "llamacpp",
    "sglang",
    "mlx",
    "mlx_lm",
];

const REMOTE_PROVIDER_IDS: &[&str] = &[
    "openai",
    "anthropic",
    "openrouter",
    "google",
    "gemini",
    "deepseek",
    "xai",
    "mistral",
    "groq",
    "together",
    "fireworks",
    "bedrock",
    "vertex",
    "nous",
    "qwen",
    "kimi",
    "minimax",
    "copilot",
];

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

/// Detects initial onboarding state by parsing `home` configuration via `hermes_config`
/// and checking `HERMES_CLOUD_ESCALATION` (fail-closed on non-UTF-8).
pub fn detect_initial_onboarding(home: &Path) -> OnboardingFlow {
    let cloud_blocked = match std::env::var_os("HERMES_CLOUD_ESCALATION") {
        None => false,
        Some(raw) => match raw.to_str() {
            Some(s) => !s.trim().eq_ignore_ascii_case("allow"),
            None => true,
        },
    };
    let config_path = home.join("config.yaml");
    let has_configured_provider = config_path
        .is_file()
        .then(|| hermes_config::loader::load_from_yaml(&config_path).ok())
        .flatten()
        .is_some_and(|cfg| {
            cfg.llm_providers.iter().any(|(name, entry)| {
                let id = name.trim().to_ascii_lowercase();
                if LOCAL_PROVIDER_IDS.contains(&id.as_str()) {
                    entry
                        .base_url
                        .as_deref()
                        .is_some_and(|u| canonicalize_endpoint_url(u, cloud_blocked).is_some())
                } else if REMOTE_PROVIDER_IDS.contains(&id.as_str()) {
                    !cloud_blocked
                        && (entry
                            .api_key
                            .as_deref()
                            .is_some_and(|k| !k.trim().is_empty())
                            || entry
                                .api_key_env
                                .as_deref()
                                .is_some_and(|e| !e.trim().is_empty()))
                } else {
                    false
                }
            })
        });
    OnboardingFlow::open_if_needed(has_configured_provider, cloud_blocked)
}

/// Self-contained onboarding modal state machine with encapsulated candidate fields.
pub struct OnboardingFlow {
    active: bool,
    state: OnboardingState,
    provider: ProviderChoice,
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
            base_url: DEFAULT_OLLAMA_BASE_URL.to_string(),
            model: String::new(),
            api_key: ZeroizingTextBuffer::new(),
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
        self.base_url = choice.default_base_url().to_string();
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

    /// True when the active policy blocks the currently targeted provider or endpoint.
    pub fn is_destination_blocked(&self) -> bool {
        if !self.cloud_escalation_blocked {
            return false;
        }
        !self.provider.is_local() || !is_strict_loopback_http_url(&self.base_url)
    }

    fn canonical_base_url(&self) -> Option<String> {
        if self.provider.is_local() {
            canonicalize_endpoint_url(&self.base_url, self.cloud_escalation_blocked)
        } else {
            None
        }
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
            self.canonical_base_url().is_some()
        } else {
            !self.api_key.as_str().trim().is_empty()
        }
    }

    /// Revalidates a queued verification request and its actual destination before dispatch.
    pub fn can_dispatch_request(&self, req: &ProviderVerificationInput) -> bool {
        if !self.active
            || self.state
                != (OnboardingState::Verifying {
                    request_id: req.request_id,
                })
            || req.request_id != self.generation
            || req.provider != self.provider.id()
            || self.is_destination_blocked()
        {
            return false;
        }
        if self.provider.is_local() {
            let expected = self.canonical_base_url();
            req.base_url.is_some()
                && req.base_url == expected
                && req.base_url.as_deref().is_some_and(|u| {
                    canonicalize_endpoint_url(u, self.cloud_escalation_blocked).is_some()
                })
        } else {
            req.base_url.is_none()
        }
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
                        ui.label("API key");
                        if masked_secret_input(ui, "API key", &mut self.api_key) {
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
