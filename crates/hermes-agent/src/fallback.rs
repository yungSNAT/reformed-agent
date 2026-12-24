//! Fallback model switching and capability/`:free`-tier policy.
//!
//! When the primary model fails (rate limit, retryable error, etc.), switch to
//! a policy-eligible fallback candidate, then restore the primary after a
//! cooldown period. Requested primaries and quorum voters are never filtered.

use hermes_core::sync::MutexExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hermes_core::LlmProvider;

pub mod policy;

pub use policy::{
    evaluate_fallback_candidate, filter_fallback_candidates, has_terminal_free_suffix,
    messages_contain_image_parts, model_dedup_key, parse_model_spec, runtime_provider_identity,
    strip_terminal_free_suffix, DefaultCapabilityLookup, FallbackCandidate,
    FallbackCandidateSource, FallbackPolicy, FallbackRejection, FallbackRequestRequirements,
    FreeTierPolicy, ModelCapabilityLookup, ModelCapabilityProfile, ParsedModelSpec,
    StaticCapabilityLookup, UnknownCapabilityPolicy,
};

#[cfg(test)]
mod policy_tests;

struct FallbackEntry {
    provider: Arc<dyn LlmProvider>,
    candidate: Option<FallbackCandidate>,
}

/// A chain of LLM providers with automatic fallback.
pub struct FallbackChain {
    /// Primary provider.
    primary: Arc<dyn LlmProvider>,
    /// Ordered list of fallback providers with optional policy metadata.
    fallbacks: Vec<FallbackEntry>,
    /// State tracking which provider is active.
    state: Mutex<FallbackState>,
}

struct FallbackState {
    /// Index into the chain: 0 = primary, 1+ = fallbacks[i-1]
    active_index: usize,
    /// When the fallback was activated (for cooldown).
    fallback_activated_at: Option<Instant>,
    /// How long to wait before trying the primary again.
    cooldown: Duration,
}

impl FallbackChain {
    pub fn new(primary: Arc<dyn LlmProvider>) -> Self {
        Self {
            primary,
            fallbacks: Vec::new(),
            state: Mutex::new(FallbackState {
                active_index: 0,
                fallback_activated_at: None,
                cooldown: Duration::from_secs(60),
            }),
        }
    }

    pub fn with_fallback(mut self, provider: Arc<dyn LlmProvider>) -> Self {
        self.fallbacks.push(FallbackEntry {
            provider,
            candidate: None,
        });
        self
    }

    /// Register a fallback provider together with its parsed candidate metadata
    /// so [`Self::activate_fallback_for`] enforces capability and `:free` policy.
    pub fn with_fallback_candidate(
        mut self,
        candidate: FallbackCandidate,
        provider: Arc<dyn LlmProvider>,
    ) -> Self {
        self.fallbacks.push(FallbackEntry {
            provider,
            candidate: Some(candidate),
        });
        self
    }

    pub fn with_cooldown(self, cooldown: Duration) -> Self {
        self.state.lock_or_recover().cooldown = cooldown;
        self
    }

    /// Get the currently active provider.
    pub fn active_provider(&self) -> Arc<dyn LlmProvider> {
        let state = self.state.lock_or_recover();
        match state
            .active_index
            .checked_sub(1)
            .and_then(|idx| self.fallbacks.get(idx))
        {
            Some(entry) => entry.provider.clone(),
            None => self.primary.clone(),
        }
    }

    /// Activate the next fallback in the chain without capability filtering.
    pub fn activate_fallback(&self) -> bool {
        let mut state = self.state.lock_or_recover();
        if state.active_index < self.fallbacks.len() {
            state.active_index += 1;
            state.fallback_activated_at = Some(Instant::now());
            tracing::warn!("Activated fallback provider (index {})", state.active_index);
            true
        } else {
            tracing::error!("No more fallback providers available");
            false
        }
    }

    /// Activate the next fallback candidate that satisfies `policy` for `reqs`.
    ///
    /// Untagged entries registered via [`Self::with_fallback`] remain eligible;
    /// tagged entries are evaluated via [`evaluate_fallback_candidate`].
    pub fn activate_fallback_for(
        &self,
        reqs: &FallbackRequestRequirements,
        policy: &FallbackPolicy,
        lookup: &dyn ModelCapabilityLookup,
    ) -> bool {
        let mut state = self.state.lock_or_recover();
        for next_idx in (state.active_index + 1)..=self.fallbacks.len() {
            let entry = &self.fallbacks[next_idx - 1];
            let eligible = entry
                .candidate
                .as_ref()
                .is_none_or(|cand| evaluate_fallback_candidate(cand, reqs, policy, lookup).is_ok());
            if eligible {
                state.active_index = next_idx;
                state.fallback_activated_at = Some(Instant::now());
                tracing::warn!("Activated policy-approved fallback (index {})", next_idx);
                return true;
            }
        }
        tracing::error!("No policy-eligible fallback providers available");
        false
    }

    /// Try to restore the primary provider if the cooldown has elapsed.
    pub fn try_restore_primary(&self) -> bool {
        let mut state = self.state.lock_or_recover();
        if state.active_index == 0 {
            return true;
        }
        if state
            .fallback_activated_at
            .is_some_and(|activated_at| activated_at.elapsed() >= state.cooldown)
        {
            tracing::info!("Cooldown elapsed, restoring primary provider");
            state.active_index = 0;
            state.fallback_activated_at = None;
            return true;
        }
        false
    }

    /// Check if we're currently using a fallback.
    pub fn is_on_fallback(&self) -> bool {
        self.state.lock_or_recover().active_index > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn try_restore_primary_waits_for_cooldown() {
        let primary = Arc::new(crate::OpenAiProvider::new("primary"));
        let backup = Arc::new(crate::OpenAiProvider::new("backup"));
        let chain = FallbackChain::new(primary)
            .with_fallback(backup)
            .with_cooldown(Duration::from_secs(3600));
        assert!(chain.activate_fallback());
        assert!(!chain.try_restore_primary());
        assert!(chain.is_on_fallback());
    }
}
