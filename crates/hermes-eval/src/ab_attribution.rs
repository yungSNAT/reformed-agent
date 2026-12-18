//! Deterministic A/B attribution for skills, MCP servers, and prompt rules.
//!
//! Computes paired task outcomes, 95% Wilson score confidence intervals,
//! token and latency deltas, efficiency ratios, and fail-closed sample
//! coverage verdicts without requiring external statistics crates.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::result::{RunRecord, TaskResult, TaskStatus};

/// Standard normal critical value for a two-sided 95% confidence interval.
const WILSON_Z_95: f64 = 1.959_963_984_540_054;

/// Category of intervention evaluated against a paired baseline run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreatmentKind {
    Skill,
    McpServer,
    PromptRule,
}

impl fmt::Display for TreatmentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Skill => f.write_str("skill"),
            Self::McpServer => f.write_str("mcp_server"),
            Self::PromptRule => f.write_str("prompt_rule"),
        }
    }
}

/// Fail-closed verdict describing whether an evaluation covered the full suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageVerdict {
    FullSuite,
    PartialSample,
    Empty,
}

impl fmt::Display for CoverageVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FullSuite => f.write_str("full_suite"),
            Self::PartialSample => f.write_str("partial_sample"),
            Self::Empty => f.write_str("empty"),
        }
    }
}

/// Sample coverage accounting for an evaluation run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SampleCoverage {
    pub total_population: usize,
    pub sampled_tasks: usize,
    pub skipped_tasks: usize,
}

impl SampleCoverage {
    /// Creates a coverage record with explicit population, sampled, and skipped counts.
    #[must_use]
    pub fn new(total_population: usize, sampled_tasks: usize, skipped_tasks: usize) -> Self {
        Self {
            total_population,
            sampled_tasks,
            skipped_tasks,
        }
    }

    /// Creates a full-suite coverage record with zero skipped tasks.
    #[must_use]
    pub fn full_suite(total_tasks: usize) -> Self {
        Self {
            total_population: total_tasks,
            sampled_tasks: total_tasks,
            skipped_tasks: 0,
        }
    }

    /// Returns `true` only when the suite is non-empty, no tasks were skipped,
    /// and every task in the population was sampled.
    #[must_use]
    pub fn is_complete_suite(&self) -> bool {
        self.total_population > 0
            && self.skipped_tasks == 0
            && self.sampled_tasks >= self.total_population
    }

    /// Returns the fail-closed coverage verdict for this run.
    #[must_use]
    pub fn verdict(&self) -> CoverageVerdict {
        if self.total_population == 0 || self.sampled_tasks == 0 {
            CoverageVerdict::Empty
        } else if self.is_complete_suite() {
            CoverageVerdict::FullSuite
        } else {
            CoverageVerdict::PartialSample
        }
    }

    /// Returns the fraction of tasks covered, clamped to `[0.0, 1.0]`.
    ///
    /// Returns `0.0` when `total_population == 0`. When `sampled_tasks + skipped_tasks`
    /// exceeds `total_population`, the larger sum is used as the denominator so runs
    /// with skipped tasks never report `1.0`.
    #[must_use]
    pub fn coverage_ratio(&self) -> f64 {
        if self.total_population == 0 {
            return 0.0;
        }
        let effective_population = self
            .total_population
            .max(self.sampled_tasks.saturating_add(self.skipped_tasks));
        (self.sampled_tasks as f64 / effective_population as f64).clamp(0.0, 1.0)
    }

    #[must_use]
    fn bounded_to_pairs(self, pair_count: usize) -> Self {
        Self {
            total_population: self.total_population,
            sampled_tasks: self.sampled_tasks.min(pair_count),
            skipped_tasks: self.skipped_tasks,
        }
    }
}

/// Exact 95% Wilson score confidence interval for a binomial proportion.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WilsonInterval {
    pub lower: f64,
    pub upper: f64,
}

impl WilsonInterval {
    /// Computes the two-sided 95% Wilson score interval for `successes` out of `total`.
    ///
    /// Returns `[0.0, 0.0]` when `total == 0`.
    #[must_use]
    pub fn from_counts(successes: usize, total: usize) -> Self {
        if total == 0 {
            return Self {
                lower: 0.0,
                upper: 0.0,
            };
        }
        let n = total as f64;
        let p = successes.min(total) as f64 / n;
        let z_sq = WILSON_Z_95 * WILSON_Z_95;
        let denom = 1.0 + z_sq / n;
        let center = (p + z_sq / (2.0 * n)) / denom;
        let variance = (p * (1.0 - p)) / n + z_sq / (4.0 * n * n);
        let margin = (WILSON_Z_95 * variance.sqrt()) / denom;
        Self {
            lower: (center - margin).clamp(0.0, 1.0),
            upper: (center + margin).clamp(0.0, 1.0),
        }
    }
}

/// Paired baseline vs treatment measurement for a single benchmark task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedTaskOutcome {
    pub task_id: String,
    pub baseline_passed: bool,
    pub treatment_passed: bool,
    pub baseline_tokens: u64,
    pub treatment_tokens: u64,
    pub baseline_duration_ms: u64,
    pub treatment_duration_ms: u64,
}

impl PairedTaskOutcome {
    /// Signed token difference (`treatment_tokens - baseline_tokens`).
    #[must_use]
    pub fn token_delta(&self) -> i128 {
        i128::from(self.treatment_tokens) - i128::from(self.baseline_tokens)
    }

    /// Signed duration difference in milliseconds (`treatment - baseline`).
    #[must_use]
    pub fn duration_delta_ms(&self) -> i128 {
        i128::from(self.treatment_duration_ms) - i128::from(self.baseline_duration_ms)
    }
}

/// Deterministic paired A/B attribution summary for one treatment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttributionReport {
    pub treatment_name: String,
    pub kind: TreatmentKind,
    pub coverage: SampleCoverage,
    pub coverage_verdict: CoverageVerdict,
    pub total_pairs: usize,
    pub gained: usize,
    pub regressed: usize,
    pub both_passed: usize,
    pub both_failed: usize,
    pub baseline_pass_rate: f64,
    pub treatment_pass_rate: f64,
    pub net_pass_rate_delta: f64,
    pub baseline_wilson_95: WilsonInterval,
    pub treatment_wilson_95: WilsonInterval,
    pub mean_token_delta: f64,
    pub median_token_delta: f64,
    pub total_token_delta: i64,
    pub mean_duration_delta_ms: f64,
    pub median_duration_delta_ms: f64,
    pub pass_gain_per_1k_extra_tokens: Option<f64>,
    pub is_token_saving: bool,
}

#[derive(Default)]
struct PairCounts {
    gained: usize,
    regressed: usize,
    both_passed: usize,
    both_failed: usize,
}

impl PairCounts {
    fn record(&mut self, baseline_passed: bool, treatment_passed: bool) {
        match (baseline_passed, treatment_passed) {
            (false, true) => self.gained += 1,
            (true, false) => self.regressed += 1,
            (true, true) => self.both_passed += 1,
            (false, false) => self.both_failed += 1,
        }
    }

    fn baseline_passed(&self) -> usize {
        self.both_passed + self.regressed
    }

    fn treatment_passed(&self) -> usize {
        self.both_passed + self.gained
    }

    fn net_gained(&self) -> i128 {
        self.gained as i128 - self.regressed as i128
    }
}

impl AttributionReport {
    /// Computes deterministic paired A/B attribution metrics for one treatment.
    ///
    /// `coverage.sampled_tasks` is fail-closed bounded to `pairs.len()` so an empty
    /// or truncated slice can never be reported as a full suite.
    #[must_use]
    pub fn compute(
        treatment_name: impl Into<String>,
        kind: TreatmentKind,
        pairs: &[PairedTaskOutcome],
        coverage: SampleCoverage,
    ) -> Self {
        let effective_coverage = coverage.bounded_to_pairs(pairs.len());
        let coverage_verdict = effective_coverage.verdict();
        let (counts, token_deltas, duration_deltas) = collect_pair_series(pairs);
        let total_pairs = pairs.len();
        let (baseline_pass_rate, treatment_pass_rate, net_pass_rate_delta) =
            compute_pass_rates(&counts, total_pairs);
        let (total_token_delta_i128, mean_token_delta, median_token_delta) =
            summarize_deltas(token_deltas);
        let (_, mean_duration_delta_ms, median_duration_delta_ms) =
            summarize_deltas(duration_deltas);
        let is_token_saving = total_token_delta_i128 < 0;
        let pass_gain_per_1k_extra_tokens =
            compute_gain_per_1k_extra_tokens(counts.net_gained(), total_token_delta_i128);

        Self {
            treatment_name: treatment_name.into(),
            kind,
            coverage: effective_coverage,
            coverage_verdict,
            total_pairs,
            gained: counts.gained,
            regressed: counts.regressed,
            both_passed: counts.both_passed,
            both_failed: counts.both_failed,
            baseline_pass_rate,
            treatment_pass_rate,
            net_pass_rate_delta,
            baseline_wilson_95: WilsonInterval::from_counts(counts.baseline_passed(), total_pairs),
            treatment_wilson_95: WilsonInterval::from_counts(
                counts.treatment_passed(),
                total_pairs,
            ),
            mean_token_delta,
            median_token_delta,
            total_token_delta: clamp_i128_to_i64(total_token_delta_i128),
            mean_duration_delta_ms,
            median_duration_delta_ms,
            pass_gain_per_1k_extra_tokens,
            is_token_saving,
        }
    }
}

/// Ranks attribution reports deterministically from strongest to weakest value.
///
/// Ordering prefers:
/// 1. Higher `net_pass_rate_delta`.
/// 2. Fewer `regressed` tasks.
/// 3. Lower `mean_token_delta`.
/// 4. Lexicographically earlier `treatment_name`.
#[must_use]
pub fn rank_treatments(reports: &[AttributionReport]) -> Vec<&AttributionReport> {
    let mut ranked: Vec<&AttributionReport> = reports.iter().collect();
    ranked.sort_by(|lhs, rhs| compare_reports(lhs, rhs));
    ranked
}

/// Pairs non-skipped tasks from baseline and treatment [`RunRecord`]s by `task_id`.
///
/// Tasks marked [`TaskStatus::Skipped`] in either run are excluded from paired outcomes
/// and counted in [`SampleCoverage::skipped_tasks`] so skipped runs fail closed.
#[must_use]
pub fn pair_run_records(
    baseline: &RunRecord,
    treatment: &RunRecord,
    total_population: usize,
) -> (Vec<PairedTaskOutcome>, SampleCoverage) {
    let baseline_by_id: BTreeMap<&str, &TaskResult> = baseline
        .tasks
        .iter()
        .map(|task| (task.task_id.as_str(), task))
        .collect();
    let treatment_by_id: BTreeMap<&str, &TaskResult> = treatment
        .tasks
        .iter()
        .map(|task| (task.task_id.as_str(), task))
        .collect();
    let skipped_ids: BTreeSet<&str> = baseline
        .tasks
        .iter()
        .chain(treatment.tasks.iter())
        .filter(|task| task.status == TaskStatus::Skipped)
        .map(|task| task.task_id.as_str())
        .collect();

    let mut pairs = Vec::new();
    for (task_id, base) in baseline_by_id {
        if skipped_ids.contains(task_id) {
            continue;
        }
        if let Some(treat) = treatment_by_id.get(task_id) {
            pairs.push(paired_outcome_from_tasks(base, treat));
        }
    }

    let coverage = SampleCoverage {
        total_population,
        sampled_tasks: pairs.len(),
        skipped_tasks: skipped_ids.len(),
    };
    (pairs, coverage)
}

fn collect_pair_series(pairs: &[PairedTaskOutcome]) -> (PairCounts, Vec<i128>, Vec<i128>) {
    let mut counts = PairCounts::default();
    let mut token_deltas = Vec::with_capacity(pairs.len());
    let mut duration_deltas = Vec::with_capacity(pairs.len());
    for pair in pairs {
        counts.record(pair.baseline_passed, pair.treatment_passed);
        token_deltas.push(pair.token_delta());
        duration_deltas.push(pair.duration_delta_ms());
    }
    (counts, token_deltas, duration_deltas)
}

fn compute_pass_rates(counts: &PairCounts, total_pairs: usize) -> (f64, f64, f64) {
    if total_pairs == 0 {
        return (0.0, 0.0, 0.0);
    }
    let denom = total_pairs as f64;
    let baseline_rate = counts.baseline_passed() as f64 / denom;
    let treatment_rate = counts.treatment_passed() as f64 / denom;
    let net_delta = normalize_zero(counts.net_gained() as f64 / denom);
    (baseline_rate, treatment_rate, net_delta)
}

fn summarize_deltas(mut deltas: Vec<i128>) -> (i128, f64, f64) {
    if deltas.is_empty() {
        return (0, 0.0, 0.0);
    }
    let total = deltas.iter().copied().fold(0i128, i128::saturating_add);
    let mean = normalize_zero(total as f64 / deltas.len() as f64);
    deltas.sort_unstable();
    let mid = deltas.len() / 2;
    let median_raw = if deltas.len() % 2 == 1 {
        deltas[mid] as f64
    } else {
        (deltas[mid - 1] as f64 + deltas[mid] as f64) / 2.0
    };
    (total, mean, normalize_zero(median_raw))
}

fn compute_gain_per_1k_extra_tokens(net_gained: i128, total_token_delta: i128) -> Option<f64> {
    if total_token_delta <= 0 {
        return None;
    }
    Some(normalize_zero(
        (net_gained as f64 * 1000.0) / total_token_delta as f64,
    ))
}

fn compare_reports(lhs: &AttributionReport, rhs: &AttributionReport) -> Ordering {
    normalize_zero(rhs.net_pass_rate_delta)
        .total_cmp(&normalize_zero(lhs.net_pass_rate_delta))
        .then_with(|| lhs.regressed.cmp(&rhs.regressed))
        .then_with(|| {
            normalize_zero(lhs.mean_token_delta).total_cmp(&normalize_zero(rhs.mean_token_delta))
        })
        .then_with(|| lhs.treatment_name.cmp(&rhs.treatment_name))
}

fn paired_outcome_from_tasks(base: &TaskResult, treat: &TaskResult) -> PairedTaskOutcome {
    PairedTaskOutcome {
        task_id: base.task_id.clone(),
        baseline_passed: base.status == TaskStatus::Passed,
        treatment_passed: treat.status == TaskStatus::Passed,
        baseline_tokens: base.tokens_input.saturating_add(base.tokens_output),
        treatment_tokens: treat.tokens_input.saturating_add(treat.tokens_output),
        baseline_duration_ms: duration_to_millis_u64(base.duration),
        treatment_duration_ms: duration_to_millis_u64(treat.duration),
    }
}

fn duration_to_millis_u64(duration: Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}

fn clamp_i128_to_i64(value: i128) -> i64 {
    value.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// Collapses `-0.0` to `+0.0` for deterministic formatting and total ordering.
pub(crate) fn normalize_zero(value: f64) -> f64 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

#[cfg(test)]
#[path = "ab_attribution_tests.rs"]
mod tests;
