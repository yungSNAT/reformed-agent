//! Deterministic USD budget ceiling and launch-gate guard.

use serde::{Deserialize, Serialize};

use super::{calculate_cost, CanonicalUsage};

/// Validation errors returned when configuring or updating a USD budget ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CeilingError {
    /// `max_usd` must be finite and strictly greater than `0.0`.
    #[error("max_usd must be finite and greater than 0.0")]
    InvalidMaxUsd,
    /// `warn_ratio` must be finite and within `(0.0, 1.0]`.
    #[error("warn_ratio must be finite and in (0.0, 1.0]")]
    InvalidWarnRatio,
    /// Recorded cost amount must be finite and non-negative.
    #[error("recorded USD cost must be finite and non-negative")]
    InvalidCostAmount,
    /// Cumulative spend overflowed finite floating-point range.
    #[error("cumulative USD spend overflowed finite floating-point range")]
    SpendOverflow,
}

/// Validated USD cost-ceiling policy.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct CeilingPolicy {
    max_usd: f64,
    warn_ratio: f64,
    fail_closed_on_unknown: bool,
}

impl CeilingPolicy {
    /// Construct a validated USD ceiling policy.
    ///
    /// Rejects non-finite or non-positive `max_usd` and any `warn_ratio`
    /// outside `(0.0, 1.0]`.
    pub fn new(
        max_usd: f64,
        warn_ratio: f64,
        fail_closed_on_unknown: bool,
    ) -> Result<Self, CeilingError> {
        if !max_usd.is_finite() || max_usd <= 0.0 {
            return Err(CeilingError::InvalidMaxUsd);
        }
        if !warn_ratio.is_finite() || warn_ratio <= 0.0 || warn_ratio > 1.0 {
            return Err(CeilingError::InvalidWarnRatio);
        }
        Ok(Self {
            max_usd,
            warn_ratio,
            fail_closed_on_unknown,
        })
    }

    /// Maximum cumulative spend in USD allowed before launches are blocked.
    #[must_use]
    pub fn max_usd(&self) -> f64 {
        self.max_usd
    }

    /// Fraction of `max_usd` in `(0.0, 1.0]` at which warnings start.
    #[must_use]
    pub fn warn_ratio(&self) -> f64 {
        self.warn_ratio
    }

    /// Whether unknown model pricing blocks execution instead of passing through.
    #[must_use]
    pub fn fail_closed_on_unknown(&self) -> bool {
        self.fail_closed_on_unknown
    }
}

/// Gate decision produced by [`UsdBudgetCeiling`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BudgetDecision {
    /// Spend is below the warning threshold.
    Allowed { spent_usd: f64, remaining_usd: f64 },
    /// Spend reached or exceeded `warn_ratio * max_usd` while remaining below `max_usd`.
    Warning {
        spent_usd: f64,
        remaining_usd: f64,
        ratio: f64,
    },
    /// Spend reached or exceeded `max_usd`.
    Exceeded { spent_usd: f64, max_usd: f64 },
    /// Pricing could not be determined for `model` under fail-closed policy.
    UnknownCostBlocked { model: String },
}

impl BudgetDecision {
    /// Return true when further model calls must be blocked.
    #[must_use]
    pub fn is_blocked(&self) -> bool {
        matches!(
            self,
            Self::Exceeded { .. } | Self::UnknownCostBlocked { .. }
        )
    }
}

/// Pure, deterministic cumulative USD budget guard.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsdBudgetCeiling {
    policy: CeilingPolicy,
    spent_usd: f64,
}

/// Alias for callers referencing the cost ceiling guard by role name.
pub type CostCeilingGuard = UsdBudgetCeiling;

impl UsdBudgetCeiling {
    /// Create a new budget ceiling starting at `$0.00` spent.
    #[must_use]
    pub fn new(policy: CeilingPolicy) -> Self {
        Self {
            policy,
            spent_usd: 0.0,
        }
    }

    /// Return the active policy.
    #[must_use]
    pub fn policy(&self) -> CeilingPolicy {
        self.policy
    }

    /// Return cumulative recorded spend in USD.
    #[must_use]
    pub fn spent_usd(&self) -> f64 {
        self.spent_usd
    }

    /// Return remaining USD headroom, clamped at `0.0`.
    #[must_use]
    pub fn remaining_usd(&self) -> f64 {
        (self.policy.max_usd - self.spent_usd).max(0.0)
    }

    /// Evaluate the current spend against `policy` before launching a new request.
    #[must_use]
    pub fn check_launch_gate(&self) -> BudgetDecision {
        let max_usd = self.policy.max_usd;
        let spent_usd = self.spent_usd;
        if spent_usd >= max_usd {
            return BudgetDecision::Exceeded { spent_usd, max_usd };
        }
        let remaining_usd = (max_usd - spent_usd).max(0.0);
        let ratio = spent_usd / max_usd;
        if ratio >= self.policy.warn_ratio {
            return BudgetDecision::Warning {
                spent_usd,
                remaining_usd,
                ratio,
            };
        }
        BudgetDecision::Allowed {
            spent_usd,
            remaining_usd,
        }
    }

    /// Calculate and record cost for a model call from canonical token usage.
    pub fn record_usage(
        &mut self,
        model: &str,
        usage: &CanonicalUsage,
        provider: Option<&str>,
        base_url: Option<&str>,
    ) -> Result<BudgetDecision, CeilingError> {
        let cost = calculate_cost(model, usage, provider, base_url);
        if let Some(amount_usd) = cost.amount_usd {
            return self.record_estimated_cost(amount_usd);
        }
        if self.policy.fail_closed_on_unknown {
            return Ok(BudgetDecision::UnknownCostBlocked {
                model: model.trim().to_string(),
            });
        }
        Ok(self.check_launch_gate())
    }

    /// Record a direct estimated USD cost, rejecting negative or non-finite values.
    pub fn record_estimated_cost(&mut self, usd: f64) -> Result<BudgetDecision, CeilingError> {
        if !usd.is_finite() || usd < 0.0 {
            return Err(CeilingError::InvalidCostAmount);
        }
        let normalized = if usd == 0.0 { 0.0 } else { usd };
        let next_spent = self.spent_usd + normalized;
        if !next_spent.is_finite() {
            return Err(CeilingError::SpendOverflow);
        }
        self.spent_usd = next_spent;
        Ok(self.check_launch_gate())
    }

    /// Reset cumulative spend back to `$0.00`.
    pub fn reset(&mut self) {
        self.spent_usd = 0.0;
    }
}
