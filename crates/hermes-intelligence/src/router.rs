//! Smart model router — selects the best model for a given prompt and requirements.
//!
//! Requirement 16.1

use std::cmp::Ordering;
use std::collections::HashMap;
use std::time::Instant;

use serde::{Deserialize, Serialize};

pub mod circuit_breaker;

#[cfg(test)]
mod circuit_breaker_tests;
#[cfg(test)]
mod stagnation_tests;

pub use circuit_breaker::{
    provider_model_key, AdmissionDecision, CircuitBreakerConfig, CircuitState,
    ProviderCircuitBreaker, StagnationConfig, StagnationKind, StagnationTracker, StagnationVerdict,
};

// ---------------------------------------------------------------------------
// ModelCapability
// ---------------------------------------------------------------------------

/// Capabilities that a model may support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCapability {
    Chat,
    Vision,
    Code,
    FunctionCalling,
    Streaming,
    Reasoning,
    Embedding,
}

// ---------------------------------------------------------------------------
// ModelInfo
// ---------------------------------------------------------------------------

/// Metadata about a registered model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub name: String,
    pub provider: String,
    pub context_window: usize,
    pub cost_per_input_token: f64,
    pub cost_per_output_token: f64,
    pub capabilities: Vec<ModelCapability>,
}

// ---------------------------------------------------------------------------
// ModelRequirements
// ---------------------------------------------------------------------------

/// Requirements that the router uses to select a model.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelRequirements {
    /// Required capabilities (all must be present).
    pub capabilities: Vec<ModelCapability>,
    /// Maximum context window size the model must support.
    pub max_context: Option<usize>,
    /// Maximum estimated cost per request (in USD).
    pub max_cost: Option<f64>,
    /// Prefer faster / lower-latency models.
    pub prefer_fast: bool,
}

// ---------------------------------------------------------------------------
// RouterError
// ---------------------------------------------------------------------------

/// Errors that can occur during model routing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RouterError {
    #[error("no models registered")]
    NoModelsRegistered,

    #[error("no model matches requirements")]
    NoModelMatched,

    #[error("model not found: {0}")]
    ModelNotFound(String),

    #[error("all {candidates_checked} matching model candidates are unavailable due to open circuit breakers")]
    AllCandidatesUnavailable { candidates_checked: usize },
}

// ---------------------------------------------------------------------------
// SmartModelRouter
// ---------------------------------------------------------------------------

/// Router that selects the best model for a prompt based on requirements.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartModelRouter {
    pub models: HashMap<String, ModelInfo>,
}

impl SmartModelRouter {
    /// Create an empty router.
    pub fn new() -> Self {
        Self {
            models: HashMap::new(),
        }
    }

    /// Register a model.
    pub fn register(&mut self, info: ModelInfo) {
        self.models.insert(info.name.clone(), info);
    }

    /// Select the best model for the given prompt and requirements.
    ///
    /// Scoring strategy:
    /// 1. Filter out models that don't match **all** required capabilities.
    /// 2. Filter out models whose context window is smaller than `max_context`.
    /// 3. Estimate cost for the prompt and filter out models that exceed `max_cost`.
    /// 4. Among remaining candidates, pick the one with the lowest cost
    ///    (or the fastest, when `prefer_fast` is set).
    pub fn route(
        &self,
        prompt: &str,
        requirements: &ModelRequirements,
    ) -> Result<String, RouterError> {
        let ranked = self.ranked_candidates(prompt, requirements)?;
        ranked
            .into_iter()
            .next()
            .map(|model| model.name.clone())
            .ok_or(RouterError::NoModelMatched)
    }

    /// Select the highest-ranked model matching `requirements` whose circuit
    /// breaker admits traffic at `now`.
    ///
    /// Checks both provider-level keys (`model.provider`) and model-level keys
    /// (`provider_model_key(&model.provider, &model.name)`) when tracked in
    /// `breaker`, failing over automatically to the next healthy candidate.
    /// Callers should report the outcome back to `breaker` on the admitted keys
    /// (or clear them via [`ProviderCircuitBreaker::reset`]).
    pub fn select_healthy_model(
        &self,
        prompt: &str,
        requirements: &ModelRequirements,
        breaker: &mut ProviderCircuitBreaker,
        now: Instant,
    ) -> Result<&ModelInfo, RouterError> {
        let ranked = self.ranked_candidates(prompt, requirements)?;
        let candidates_checked = ranked.len();
        for model in ranked {
            if breaker.try_admit_model(&model.provider, &model.name, now) {
                return Ok(model);
            }
        }
        Err(RouterError::AllCandidatesUnavailable { candidates_checked })
    }

    fn ranked_candidates(
        &self,
        prompt: &str,
        requirements: &ModelRequirements,
    ) -> Result<Vec<&ModelInfo>, RouterError> {
        if self.models.is_empty() {
            return Err(RouterError::NoModelsRegistered);
        }

        let prompt_tokens = estimate_tokens(prompt);
        let mut candidates: Vec<&ModelInfo> = self
            .models
            .values()
            .filter(|model| model_matches_requirements(model, requirements, prompt_tokens))
            .collect();

        if candidates.is_empty() {
            return Err(RouterError::NoModelMatched);
        }

        candidates.sort_by(|a, b| compare_candidates(a, b, requirements.prefer_fast));
        Ok(candidates)
    }

    /// Get a model's info by name.
    pub fn get_model(&self, name: &str) -> Option<&ModelInfo> {
        self.models.get(name)
    }

    /// List all registered model names.
    pub fn list_models(&self) -> Vec<String> {
        self.models.keys().cloned().collect()
    }
}

impl Default for SmartModelRouter {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Rough token estimate: ~4 chars per token for English text.
fn estimate_tokens(text: &str) -> usize {
    (text.len() / 4).max(1)
}

fn model_matches_requirements(
    model: &ModelInfo,
    requirements: &ModelRequirements,
    prompt_tokens: usize,
) -> bool {
    let valid_cost = model.cost_per_input_token.is_finite() && model.cost_per_input_token >= 0.0;
    let has_caps = requirements
        .capabilities
        .iter()
        .all(|cap| model.capabilities.contains(cap));
    let fits_context = requirements
        .max_context
        .is_none_or(|min_ctx| model.context_window >= min_ctx);
    let estimated_cost = model.cost_per_input_token * prompt_tokens as f64;
    let fits_cost = requirements
        .max_cost
        .is_none_or(|max_cost| estimated_cost <= max_cost);
    valid_cost && has_caps && fits_context && fits_cost
}

fn compare_candidates(a: &ModelInfo, b: &ModelInfo, prefer_fast: bool) -> Ordering {
    let cost_ord = if a.cost_per_input_token == b.cost_per_input_token {
        Ordering::Equal
    } else {
        a.cost_per_input_token.total_cmp(&b.cost_per_input_token)
    };
    let speed_ord = if prefer_fast {
        fastness_score(a).cmp(&fastness_score(b))
    } else {
        Ordering::Equal
    };
    cost_ord.then(speed_ord).then(a.name.cmp(&b.name))
}

/// Fastness heuristic: smaller number = faster.
/// Models with "mini" or "flash" in their name are considered fast.
fn fastness_score(model: &ModelInfo) -> u32 {
    let name_lower = model.name.to_lowercase();
    if name_lower.contains("mini") || name_lower.contains("flash") {
        0
    } else if name_lower.contains("gpt-3") || name_lower.contains("haiku") {
        1
    } else if name_lower.contains("sonnet") || name_lower.contains("gpt-4o-mini") {
        2
    } else {
        3
    }
}

// ---------------------------------------------------------------------------
// Default models
// ---------------------------------------------------------------------------

struct DefaultModelSpec {
    name: &'static str,
    provider: &'static str,
    context_window: usize,
    cost_per_input_token: f64,
    cost_per_output_token: f64,
    capabilities: &'static [ModelCapability],
}

const STANDARD_CAPS: &[ModelCapability] = &[
    ModelCapability::Chat,
    ModelCapability::Vision,
    ModelCapability::Code,
    ModelCapability::FunctionCalling,
    ModelCapability::Streaming,
];

const REASONING_VISION_CAPS: &[ModelCapability] = &[
    ModelCapability::Chat,
    ModelCapability::Vision,
    ModelCapability::Code,
    ModelCapability::FunctionCalling,
    ModelCapability::Streaming,
    ModelCapability::Reasoning,
];

const REASONING_TEXT_CAPS: &[ModelCapability] = &[
    ModelCapability::Chat,
    ModelCapability::Code,
    ModelCapability::FunctionCalling,
    ModelCapability::Streaming,
    ModelCapability::Reasoning,
];

const DEFAULT_MODEL_SPECS: &[DefaultModelSpec] = &[
    DefaultModelSpec {
        name: "gpt-4o",
        provider: "openai",
        context_window: 128_000,
        cost_per_input_token: 2.5e-6,
        cost_per_output_token: 1.0e-5,
        capabilities: REASONING_VISION_CAPS,
    },
    DefaultModelSpec {
        name: "gpt-4o-mini",
        provider: "openai",
        context_window: 128_000,
        cost_per_input_token: 1.5e-7,
        cost_per_output_token: 6.0e-7,
        capabilities: STANDARD_CAPS,
    },
    DefaultModelSpec {
        name: "claude-sonnet-4-20250514",
        provider: "anthropic",
        context_window: 200_000,
        cost_per_input_token: 3.0e-6,
        cost_per_output_token: 1.5e-5,
        capabilities: REASONING_VISION_CAPS,
    },
    DefaultModelSpec {
        name: "claude-haiku-3-5-20241022",
        provider: "anthropic",
        context_window: 200_000,
        cost_per_input_token: 8.0e-7,
        cost_per_output_token: 4.0e-6,
        capabilities: STANDARD_CAPS,
    },
    DefaultModelSpec {
        name: "gemini-2.0-flash",
        provider: "google",
        context_window: 1_048_576,
        cost_per_input_token: 1.0e-7,
        cost_per_output_token: 4.0e-7,
        capabilities: STANDARD_CAPS,
    },
    DefaultModelSpec {
        name: "o3",
        provider: "openai",
        context_window: 200_000,
        cost_per_input_token: 1.0e-5,
        cost_per_output_token: 4.0e-5,
        capabilities: REASONING_TEXT_CAPS,
    },
];

/// Create a router pre-loaded with common models.
impl SmartModelRouter {
    pub fn with_default_models() -> Self {
        let mut router = Self::new();
        for spec in DEFAULT_MODEL_SPECS {
            router.register(ModelInfo {
                name: spec.name.into(),
                provider: spec.provider.into(),
                context_window: spec.context_window,
                cost_per_input_token: spec.cost_per_input_token,
                cost_per_output_token: spec.cost_per_output_token,
                capabilities: spec.capabilities.to_vec(),
            });
        }
        router
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn register_fixture(router: &mut SmartModelRouter, name: &str, context: usize, cost: f64) {
        router.register(ModelInfo {
            name: name.into(),
            provider: "fixture".into(),
            context_window: context,
            cost_per_input_token: cost,
            cost_per_output_token: 0.0,
            capabilities: vec![ModelCapability::Chat],
        });
    }

    #[test]
    fn router_requires_context_and_estimated_cost_to_fit() {
        let mut router = SmartModelRouter::default();
        register_fixture(&mut router, "small", 32, 0.125);
        register_fixture(&mut router, "large", 64, 0.25);
        let mut requirements = ModelRequirements {
            max_context: Some(64),
            max_cost: Some(0.5),
            ..Default::default()
        };
        assert_eq!(router.route("fixture!", &requirements).unwrap(), "large");

        requirements.max_cost = Some(0.25);
        assert!(matches!(
            router.route("fixture!", &requirements),
            Err(RouterError::NoModelMatched)
        ));
        requirements.max_cost = None;
        requirements.max_context = Some(65);
        assert!(matches!(
            router.route("fixture!", &requirements),
            Err(RouterError::NoModelMatched)
        ));
    }

    #[test]
    fn router_prefers_speed_among_equally_priced_models() {
        let mut router = SmartModelRouter::default();
        for name in ["fixture-mini", "fixture-haiku", "fixture-sonnet", "fixture"] {
            register_fixture(&mut router, name, 32, 0.25);
        }
        let requirements = ModelRequirements {
            prefer_fast: true,
            ..Default::default()
        };
        assert_eq!(router.route("read", &requirements).unwrap(), "fixture-mini");
        register_fixture(&mut router, "fixture-budget", 32, 0.125);
        assert_eq!(
            router.route("read", &requirements).unwrap(),
            "fixture-budget"
        );
        assert_eq!(
            router.get_model("fixture-budget").unwrap().provider,
            "fixture"
        );
        assert_eq!(router.list_models().len(), 5);
    }

    #[test]
    fn test_route_by_capability() {
        let router = SmartModelRouter::with_default_models();
        let req = ModelRequirements {
            capabilities: vec![ModelCapability::Reasoning],
            max_context: None,
            max_cost: None,
            prefer_fast: false,
        };
        let model = router.route("Explain quantum computing", &req).unwrap();
        assert!(model == "gpt-4o" || model == "claude-sonnet-4-20250514" || model == "o3");
    }

    #[test]
    fn test_route_by_cost() {
        let router = SmartModelRouter::with_default_models();
        let req = ModelRequirements {
            capabilities: vec![ModelCapability::Chat],
            max_context: None,
            max_cost: Some(1e-4),
            prefer_fast: false,
        };
        let model = router.route("Hello", &req).unwrap();
        // Should pick cheapest chat model
        assert!(model.contains("flash") || model.contains("mini") || model.contains("haiku"));
    }

    #[test]
    fn test_route_no_match() {
        let router = SmartModelRouter::with_default_models();
        let req = ModelRequirements {
            // Use a capability that no default model has
            capabilities: vec![ModelCapability::Embedding],
            max_context: None,
            max_cost: None,
            prefer_fast: false,
        };
        assert!(router.route("test", &req).is_err());
    }

    #[test]
    fn router_rejects_non_finite_or_negative_costs_and_ties_signed_zero() {
        let mut invalid = SmartModelRouter::new();
        register_fixture(&mut invalid, "nan", 32, f64::NAN);
        register_fixture(&mut invalid, "neg-nan", 32, -f64::NAN);
        register_fixture(&mut invalid, "inf", 32, f64::INFINITY);
        register_fixture(&mut invalid, "neg", 32, -0.01);
        let req = ModelRequirements::default();
        assert_eq!(invalid.route("hi", &req), Err(RouterError::NoModelMatched));

        register_fixture(&mut invalid, "z-neg-zero", 32, -0.0);
        register_fixture(&mut invalid, "a-pos-zero", 32, 0.0);
        assert_eq!(
            invalid.route("hi", &req).expect("zero-cost model matches"),
            "a-pos-zero"
        );
    }

    #[test]
    fn test_empty_router() {
        let router = SmartModelRouter::new();
        let req = ModelRequirements::default();
        assert!(matches!(
            router.route("test", &req),
            Err(RouterError::NoModelsRegistered)
        ));
    }
}
