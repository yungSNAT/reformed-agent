//! Capability-checked provider routing policy composed strictly downstream of
//! [`ZdrPolicy`] and [`CloudEscalationPolicy`].
//!
//! Capability matches and user routing rules can NEVER authorise an endpoint
//! that [`validate_zdr_provider`] or [`validate_cloud_escalation`] rejects.
//! Every dispatch, fallback and reasoning-effort retry re-checks both gates and
//! preserves locked ZDR parameters.

use std::collections::BTreeMap;
use std::future::Future;

use hermes_core::reasoning_recovery::{ReasoningRecoveryAction, ReasoningRejectionBudget};
use hermes_core::AgentError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::local_policy::{validate_cloud_escalation, CloudEscalationPolicy};
use crate::zdr_policy::{enforce_zdr_extra_body, validate_zdr_provider, ZdrAdapter, ZdrPolicy};

/// Wire protocol family spoken by a provider route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolFamily {
    ChatCompletions,
    Responses,
    AnthropicMessages,
}

/// Credential / trust family of a provider route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthFamily {
    ApiKey,
    ManagedOauth,
    Local,
    PluginProxy,
}

/// Static classification of a provider route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RouteClassification {
    pub protocol: ProtocolFamily,
    pub auth: AuthFamily,
}

/// Capabilities required by a turn or auxiliary call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequiredCapabilities {
    #[serde(default)]
    pub tools: bool,
    #[serde(default)]
    pub images: bool,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub structured_output: bool,
    /// When true, unverified (`None`) capability metadata is rejected fail-closed.
    #[serde(default)]
    pub require_verified: bool,
}

/// Advertised capabilities of a candidate model/route (`None` = unknown/unverified).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteCapabilities {
    pub tools: Option<bool>,
    pub images: Option<bool>,
    pub reasoning: Option<bool>,
    pub structured_output: Option<bool>,
    pub is_free: Option<bool>,
    pub verified: bool,
}

impl RequiredCapabilities {
    /// Returns `true` when `caps` satisfies every required capability.
    #[must_use]
    pub fn matches(&self, caps: &RouteCapabilities) -> bool {
        let needs_any = self.tools || self.images || self.reasoning || self.structured_output;
        if self.require_verified && needs_any && !caps.verified {
            return false;
        }
        let check = |needed: bool, advertised: Option<bool>| -> bool {
            if !needed {
                return true;
            }
            match advertised {
                Some(true) => true,
                Some(false) => false,
                None => !self.require_verified,
            }
        };
        check(self.tools, caps.tools)
            && check(self.images, caps.images)
            && check(self.reasoning, caps.reasoning)
            && check(self.structured_output, caps.structured_output)
    }
}

/// Per-profile or per-model routing rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingRule {
    #[serde(default)]
    pub only: Vec<String>,
    #[serde(default)]
    pub ignore: Vec<String>,
    #[serde(default)]
    pub order: Vec<String>,
    #[serde(default)]
    pub require_parameters: bool,
    #[serde(default)]
    pub free_only: bool,
}

/// Profile-owned provider routing policy with spelling-tolerant per-model overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRoutingPolicy {
    #[serde(default)]
    pub default_rule: RoutingRule,
    #[serde(default)]
    pub model_overrides: BTreeMap<String, RoutingRule>,
}

/// Normalize a model key for spelling-tolerant override lookup by stripping a
/// leading `openrouter/` prefix, lowercasing and unifying `.` to `-`.
#[must_use]
pub fn normalize_model_override_key(model: &str) -> String {
    let trimmed = model.trim().to_ascii_lowercase();
    let stripped = trimmed.strip_prefix("openrouter/").unwrap_or(&trimmed);
    stripped.replace('.', "-")
}

impl ProviderRoutingPolicy {
    /// Resolve the effective [`RoutingRule`] for `model`, checking spelling-tolerant
    /// overrides before falling back to `default_rule`.
    #[must_use]
    pub fn effective_rule(&self, model: &str) -> &RoutingRule {
        let needle = normalize_model_override_key(model);
        self.model_overrides
            .iter()
            .find(|(k, _)| normalize_model_override_key(k) == needle)
            .map_or(&self.default_rule, |(_, rule)| rule)
    }
}

/// Candidate route before policy authorisation and capability filtering.
#[derive(Debug, Clone)]
pub struct RouteCandidate {
    pub requested_provider: String,
    pub runtime_provider: String,
    pub base_url: Option<String>,
    pub model: String,
    pub classification: RouteClassification,
    pub capabilities: RouteCapabilities,
    pub extra_body: Option<Value>,
}

/// Candidate route verified against ZDR, cloud escalation, capabilities and routing rules.
#[derive(Debug, Clone)]
pub struct AuthorizedRoute {
    pub candidate: RouteCandidate,
    pub zdr_adapter: Option<ZdrAdapter>,
    pub locked_extra_body: Option<Value>,
}

/// Fail-closed errors returned by [`authorize_and_filter_candidates`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingPolicyError {
    NoEligibleRoute { reasons: Vec<String> },
}

impl std::fmt::Display for RoutingPolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoEligibleRoute { reasons } => write!(
                f,
                "no authorised route matched policy and capability requirements: {reasons:?}"
            ),
        }
    }
}

impl std::error::Error for RoutingPolicyError {}

fn provider_matches_list(list: &[String], requested: &str, runtime: &str) -> bool {
    list.iter()
        .any(|p| p.eq_ignore_ascii_case(requested) || p.eq_ignore_ascii_case(runtime))
}

/// Authorise `candidates` against `zdr_policy` and `cloud_policy` FIRST, then
/// narrow the authorised subset using `required` capabilities and `routing_policy`.
pub fn authorize_and_filter_candidates(
    candidates: &[RouteCandidate],
    zdr_policy: ZdrPolicy,
    cloud_policy: CloudEscalationPolicy,
    required: RequiredCapabilities,
    routing_policy: &ProviderRoutingPolicy,
) -> Result<Vec<AuthorizedRoute>, RoutingPolicyError> {
    let mut authorized = Vec::new();
    let mut reasons = Vec::new();

    for cand in candidates {
        // Gate 1: ZDR fail-closed check (never bypassed by capability match).
        let zdr_adapter = match validate_zdr_provider(
            zdr_policy,
            &cand.requested_provider,
            &cand.runtime_provider,
            cand.base_url.as_deref(),
        ) {
            Ok(adapter) => adapter,
            Err(err) => {
                reasons.push(err);
                continue;
            }
        };

        // Gate 2: Cloud escalation fail-closed check.
        if let Err(err) = validate_cloud_escalation(
            cloud_policy,
            &cand.requested_provider,
            &cand.runtime_provider,
            cand.base_url.as_deref(),
        ) {
            reasons.push(err);
            continue;
        }

        // Gate 3: Lock ZDR extra_body parameters if ZDR is active.
        let locked_extra_body = match zdr_adapter {
            Some(adapter) => match enforce_zdr_extra_body(adapter, cand.extra_body.as_ref()) {
                Ok(locked) => Some(locked),
                Err(err) => {
                    reasons.push(err.to_string());
                    continue;
                }
            },
            None => cand.extra_body.clone(),
        };

        // Narrowing 1: Capability match.
        if !required.matches(&cand.capabilities) {
            reasons.push(format!(
                "route '{}:{}' lacks required capabilities",
                cand.requested_provider, cand.model
            ));
            continue;
        }

        // Narrowing 2: Profile / per-model routing rule.
        let rule = routing_policy.effective_rule(&cand.model);
        if !rule.only.is_empty()
            && !provider_matches_list(&rule.only, &cand.requested_provider, &cand.runtime_provider)
        {
            reasons.push(format!(
                "route '{}' excluded by routing_policy.only",
                cand.requested_provider
            ));
            continue;
        }
        if provider_matches_list(
            &rule.ignore,
            &cand.requested_provider,
            &cand.runtime_provider,
        ) {
            reasons.push(format!(
                "route '{}' excluded by routing_policy.ignore",
                cand.requested_provider
            ));
            continue;
        }
        if rule.free_only && cand.capabilities.is_free != Some(true) {
            reasons.push(format!(
                "route '{}:{}' excluded by free_only",
                cand.requested_provider, cand.model
            ));
            continue;
        }

        authorized.push(AuthorizedRoute {
            candidate: cand.clone(),
            zdr_adapter,
            locked_extra_body,
        });
    }

    if authorized.is_empty() {
        return Err(RoutingPolicyError::NoEligibleRoute { reasons });
    }

    // Apply preferred provider ordering stably within the authorised subset.
    if let Some(first_model) = authorized.first().map(|r| r.candidate.model.clone()) {
        let order = &routing_policy.effective_rule(&first_model).order;
        if !order.is_empty() {
            authorized.sort_by_key(|r| {
                order
                    .iter()
                    .position(|p| {
                        p.eq_ignore_ascii_case(&r.candidate.requested_provider)
                            || p.eq_ignore_ascii_case(&r.candidate.runtime_provider)
                    })
                    .unwrap_or(usize::MAX)
            });
        }
    }

    Ok(authorized)
}

/// Dispatch a request against `route`, re-validating ZDR and cloud-escalation
/// gates before EVERY send (initial and any bounded reasoning-effort retry).
#[allow(clippy::too_many_arguments)]
pub async fn dispatch_with_authorized_retry<T, F, Fut>(
    route: &AuthorizedRoute,
    zdr_policy: ZdrPolicy,
    cloud_policy: CloudEscalationPolicy,
    initial_effort: Option<&str>,
    wire_permitted_efforts: &[&str],
    reasoning_optional: bool,
    mut send_fn: F,
) -> Result<T, AgentError>
where
    F: FnMut(Option<&str>, Option<Value>) -> Fut,
    Fut: Future<Output = Result<T, AgentError>>,
{
    let mut budget = ReasoningRejectionBudget::new();
    let mut current_effort: Option<String> = initial_effort.map(str::to_owned);

    loop {
        // Recheck both security gates before every single dispatch/retry.
        let adapter = validate_zdr_provider(
            zdr_policy,
            &route.candidate.requested_provider,
            &route.candidate.runtime_provider,
            route.candidate.base_url.as_deref(),
        )
        .map_err(AgentError::Config)?;
        validate_cloud_escalation(
            cloud_policy,
            &route.candidate.requested_provider,
            &route.candidate.runtime_provider,
            route.candidate.base_url.as_deref(),
        )
        .map_err(AgentError::Config)?;
        let locked_body = match adapter {
            Some(ad) => Some(enforce_zdr_extra_body(
                ad,
                route.locked_extra_body.as_ref(),
            )?),
            None => route.locked_extra_body.clone(),
        };

        match send_fn(current_effort.as_deref(), locked_body).await {
            Ok(resp) => return Ok(resp),
            Err(err) => {
                let Some(req_effort) = current_effort.as_deref() else {
                    return Err(err);
                };
                match budget.on_effort_rejected(
                    req_effort,
                    &err.to_string(),
                    wire_permitted_efforts,
                    reasoning_optional,
                ) {
                    ReasoningRecoveryAction::RetryEffort(next) => {
                        current_effort = Some(next.to_string());
                    }
                    ReasoningRecoveryAction::OmitReasoning => {
                        current_effort = None;
                    }
                    ReasoningRecoveryAction::OmitDisable | ReasoningRecoveryAction::GiveUp => {
                        return Err(err);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "routing_policy_tests.rs"]
mod tests;
