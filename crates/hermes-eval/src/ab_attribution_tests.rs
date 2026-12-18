use std::time::Duration;

use jiff::Timestamp;

use super::*;
use crate::adapter::BenchmarkMetadata;
use crate::reporter::{render_attribution_json, render_attribution_markdown};
use crate::result::AggregateMetrics;
use crate::verifier::VerificationOutcome;

const EPS: f64 = 1e-6;

fn assert_approx(actual: f64, expected: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= EPS,
        "{label}: expected {expected}, got {actual}"
    );
}

fn outcome(
    id: &str,
    baseline_passed: bool,
    treatment_passed: bool,
    baseline_tokens: u64,
    treatment_tokens: u64,
    baseline_duration_ms: u64,
    treatment_duration_ms: u64,
) -> PairedTaskOutcome {
    PairedTaskOutcome {
        task_id: id.to_owned(),
        baseline_passed,
        treatment_passed,
        baseline_tokens,
        treatment_tokens,
        baseline_duration_ms,
        treatment_duration_ms,
    }
}

fn uniform_report(
    name: &str,
    kind: TreatmentKind,
    outcomes: &[(bool, bool)],
    treat_tokens: u64,
    coverage: SampleCoverage,
) -> AttributionReport {
    let pairs: Vec<PairedTaskOutcome> = outcomes
        .iter()
        .enumerate()
        .map(|(idx, &(base_ok, treat_ok))| {
            outcome(
                &format!("t{idx}"),
                base_ok,
                treat_ok,
                100,
                treat_tokens,
                10,
                10,
            )
        })
        .collect();
    AttributionReport::compute(name, kind, &pairs, coverage)
}

fn mixed_fixture_reports() -> [AttributionReport; 4] {
    [
        uniform_report(
            "skill-zero",
            TreatmentKind::Skill,
            &[],
            100,
            SampleCoverage::new(5, 0, 5),
        ),
        uniform_report(
            "mcp|search\nv2",
            TreatmentKind::McpServer,
            &[(false, true), (true, true)],
            600,
            SampleCoverage::new(10, 2, 3),
        ),
        uniform_report(
            "skill-flat",
            TreatmentKind::Skill,
            &[(true, true)],
            100,
            SampleCoverage::full_suite(1),
        ),
        uniform_report(
            "rule-lean",
            TreatmentKind::PromptRule,
            &[(false, true)],
            50,
            SampleCoverage::full_suite(1),
        ),
    ]
}

fn task_record(id: &str, status: TaskStatus, tok_in: u64, tok_out: u64, ms: u64) -> TaskResult {
    let passed = status == TaskStatus::Passed;
    TaskResult {
        task_id: id.to_owned(),
        category: None,
        status,
        outcome: VerificationOutcome {
            passed,
            score: if passed { 1.0 } else { 0.0 },
            detail: None,
            metadata: serde_json::Value::Null,
        },
        agent_turns: 1,
        turns_reported: true,
        tokens_reported: true,
        cost_reported: false,
        duration: Duration::from_millis(ms),
        tokens_input: tok_in,
        tokens_output: tok_out,
        cost_usd: 0.0,
        error: None,
    }
}

fn run_record(run_id: &str, tasks: Vec<TaskResult>) -> RunRecord {
    RunRecord {
        run_id: run_id.to_owned(),
        benchmark: BenchmarkMetadata {
            id: "bench".to_owned(),
            name: "Bench".to_owned(),
            source: "local".to_owned(),
            version: "1".to_owned(),
        },
        started_at: Timestamp::UNIX_EPOCH,
        finished_at: Some(Timestamp::UNIX_EPOCH),
        seed: 7,
        concurrency: 1,
        model: "test-model".to_owned(),
        tasks,
        metrics: AggregateMetrics::default(),
    }
}

#[test]
fn enum_display_and_serde_roundtrip() {
    for (kind, text) in [
        (TreatmentKind::Skill, "skill"),
        (TreatmentKind::McpServer, "mcp_server"),
        (TreatmentKind::PromptRule, "prompt_rule"),
    ] {
        assert_eq!(kind.to_string(), text);
        let raw = serde_json::to_string(&kind).expect("serialize treatment kind");
        assert_eq!(raw, format!("\"{text}\""));
        let parsed: TreatmentKind = serde_json::from_str(&raw).expect("parse treatment kind");
        assert_eq!(parsed, kind);
    }

    for (verdict, text) in [
        (CoverageVerdict::FullSuite, "full_suite"),
        (CoverageVerdict::PartialSample, "partial_sample"),
        (CoverageVerdict::Empty, "empty"),
    ] {
        assert_eq!(verdict.to_string(), text);
        let raw = serde_json::to_string(&verdict).expect("serialize coverage verdict");
        assert_eq!(raw, format!("\"{text}\""));
        let parsed: CoverageVerdict = serde_json::from_str(&raw).expect("parse coverage verdict");
        assert_eq!(parsed, verdict);
    }
}

#[test]
fn sample_coverage_is_fail_closed_for_empty_partial_and_skipped_runs() {
    let cases = [
        (0, 0, 0, false, CoverageVerdict::Empty, 0.0),
        (0, 4, 0, false, CoverageVerdict::Empty, 0.0),
        (10, 0, 10, false, CoverageVerdict::Empty, 0.0),
        (10, 6, 0, false, CoverageVerdict::PartialSample, 0.6),
        (10, 10, 0, true, CoverageVerdict::FullSuite, 1.0),
        (10, 14, 0, true, CoverageVerdict::FullSuite, 1.0),
    ];
    for (pop, sampled, skipped, complete, verdict, ratio) in cases {
        let cov = SampleCoverage::new(pop, sampled, skipped);
        assert_eq!(cov.is_complete_suite(), complete);
        assert_eq!(cov.verdict(), verdict);
        assert_approx(cov.coverage_ratio(), ratio, "coverage ratio");
    }

    let full = SampleCoverage::full_suite(10);
    assert!(full.is_complete_suite());
    assert_eq!(full.verdict(), CoverageVerdict::FullSuite);

    let skipped_full = SampleCoverage::new(10, 10, 2);
    assert!(!skipped_full.is_complete_suite());
    assert_eq!(skipped_full.verdict(), CoverageVerdict::PartialSample);
    assert!(
        skipped_full.coverage_ratio() < 1.0,
        "skipped tasks must keep ratio below 1.0"
    );
}

#[test]
fn wilson_95_boundaries_and_symmetry() {
    let zero_ci = WilsonInterval {
        lower: 0.0,
        upper: 0.0,
    };
    assert_eq!(WilsonInterval::from_counts(0, 0), zero_ci);

    let zero_of_ten = WilsonInterval::from_counts(0, 10);
    assert_approx(zero_of_ten.lower, 0.0, "0/10 lower");
    assert_approx(zero_of_ten.upper, 0.277_532_8, "0/10 upper");

    let ten_of_ten = WilsonInterval::from_counts(10, 10);
    assert_approx(ten_of_ten.lower, 0.722_467_2, "10/10 lower");
    assert_approx(ten_of_ten.upper, 1.0, "10/10 upper");
    assert_approx(ten_of_ten.lower, 1.0 - zero_of_ten.upper, "symmetry");

    let five_of_ten = WilsonInterval::from_counts(5, 10);
    assert_approx(five_of_ten.lower, 0.236_593_1, "5/10 lower");
    assert_approx(five_of_ten.upper, 0.763_406_9, "5/10 upper");
    assert_approx(five_of_ten.lower + five_of_ten.upper, 1.0, "centered");

    assert_eq!(WilsonInterval::from_counts(25, 10), ten_of_ten);
}

#[test]
fn compute_handles_mixed_outcomes_odd_median_and_positive_token_delta() {
    let pairs = [
        outcome("t1", false, true, 1000, 1500, 200, 300),
        outcome("t2", false, true, 1000, 1200, 250, 200),
        outcome("t3", true, false, 1000, 1900, 400, 600),
        outcome("t4", true, true, 1000, 1100, 300, 300),
        outcome("t5", false, false, 1000, 1300, 500, 550),
    ];
    let report = AttributionReport::compute(
        "skill-lint",
        TreatmentKind::Skill,
        &pairs,
        SampleCoverage::full_suite(5),
    );

    assert_eq!(report.total_pairs, 5);
    assert_eq!(report.gained, 2);
    assert_eq!(report.regressed, 1);
    assert_eq!(report.both_passed, 1);
    assert_eq!(report.both_failed, 1);
    assert_eq!(report.coverage_verdict, CoverageVerdict::FullSuite);
    assert_approx(report.baseline_pass_rate, 0.4, "baseline pass rate");
    assert_approx(report.treatment_pass_rate, 0.6, "treatment pass rate");
    assert_approx(report.net_pass_rate_delta, 0.2, "net pass rate delta");
    assert_eq!(report.total_token_delta, 2000);
    assert_approx(report.mean_token_delta, 400.0, "mean token delta");
    assert_approx(report.median_token_delta, 300.0, "odd median tokens");
    assert_approx(report.mean_duration_delta_ms, 60.0, "mean duration");
    assert_approx(report.median_duration_delta_ms, 50.0, "odd median ms");
    assert!(!report.is_token_saving);
    let efficiency = report
        .pass_gain_per_1k_extra_tokens
        .expect("positive extra tokens yields efficiency");
    assert_approx(efficiency, 0.5, "gain per 1k extra tokens");
}

#[test]
fn compute_handles_even_median_and_token_saving() {
    let pairs = [
        outcome("t1", false, true, 1000, 800, 300, 250),
        outcome("t2", true, true, 1000, 950, 300, 200),
        outcome("t3", true, true, 1000, 999, 300, 310),
        outcome("t4", false, false, 1000, 1050, 300, 340),
    ];
    let saving = AttributionReport::compute(
        "rule-terse",
        TreatmentKind::PromptRule,
        &pairs,
        SampleCoverage::full_suite(4),
    );
    assert_eq!(saving.total_token_delta, -201);
    assert_approx(saving.mean_token_delta, -50.25, "saving mean tokens");
    assert_approx(saving.median_token_delta, -25.5, "even median tokens");
    assert_approx(saving.median_duration_delta_ms, -20.0, "even median ms");
    assert!(saving.is_token_saving);
    assert_eq!(saving.pass_gain_per_1k_extra_tokens, None);
}

#[test]
fn compute_handles_zero_delta_negative_roi_and_saturation() {
    let neutral = AttributionReport::compute(
        "mcp-neutral",
        TreatmentKind::McpServer,
        &[
            outcome("z1", true, true, 500, 600, 100, 120),
            outcome("z2", false, false, 600, 500, 120, 100),
        ],
        SampleCoverage::full_suite(2),
    );
    assert_eq!(neutral.total_token_delta, 0);
    assert!(!neutral.is_token_saving);
    assert_eq!(neutral.pass_gain_per_1k_extra_tokens, None);
    assert!(neutral.net_pass_rate_delta.is_sign_positive());
    assert!(normalize_zero(-0.0).is_sign_positive());

    let regressed = AttributionReport::compute(
        "mcp-regressed",
        TreatmentKind::McpServer,
        &[outcome("r1", true, false, 500, 1500, 100, 150)],
        SampleCoverage::full_suite(1),
    );
    let roi = regressed
        .pass_gain_per_1k_extra_tokens
        .expect("extra tokens yields signed roi");
    assert_approx(roi, -1.0, "negative roi");

    let saturated = AttributionReport::compute(
        "extreme",
        TreatmentKind::Skill,
        &[outcome("max", false, true, 0, u64::MAX, 0, u64::MAX)],
        SampleCoverage::full_suite(1),
    );
    assert_eq!(saturated.total_token_delta, i64::MAX);
}

#[test]
fn compute_bounds_optimistic_coverage_and_handles_empty_pairs() {
    let empty = AttributionReport::compute(
        "empty-run",
        TreatmentKind::Skill,
        &[],
        SampleCoverage::full_suite(10),
    );
    let zero_ci = WilsonInterval {
        lower: 0.0,
        upper: 0.0,
    };
    assert_eq!(empty.total_pairs, 0);
    assert_eq!(empty.coverage.sampled_tasks, 0);
    assert_eq!(empty.coverage_verdict, CoverageVerdict::Empty);
    assert!(!empty.coverage.is_complete_suite());
    assert_eq!(empty.baseline_wilson_95, zero_ci);
    assert_eq!(empty.treatment_wilson_95, zero_ci);
    assert_eq!(empty.pass_gain_per_1k_extra_tokens, None);
    assert!(!empty.is_token_saving);

    let truncated = uniform_report(
        "truncated-run",
        TreatmentKind::McpServer,
        &[(false, true)],
        120,
        SampleCoverage::full_suite(5),
    );
    assert_eq!(truncated.coverage.sampled_tasks, 1);
    assert_eq!(truncated.coverage_verdict, CoverageVerdict::PartialSample);
}

#[test]
fn rank_treatments_applies_all_deterministic_tie_breakers() {
    use TreatmentKind::{McpServer, PromptRule, Skill};

    let gain_no_reg = [(false, true), (true, true), (false, false), (false, false)];
    let gain_one_reg = [(false, true), (false, true), (true, false), (false, false)];
    let top_gain = [(false, true), (false, true)];
    let mk = |name, kind, slice: &[(bool, bool)], tok| {
        uniform_report(
            name,
            kind,
            slice,
            tok,
            SampleCoverage::full_suite(slice.len()),
        )
    };

    let input = [
        mk("a-one-reg", PromptRule, &gain_one_reg, 100),
        mk("m-zero-reg", McpServer, &gain_no_reg, 400),
        mk("beta-cheap", Skill, &gain_no_reg, 150),
        mk("z-highest-delta", Skill, &top_gain, 200),
        mk("alpha-cheap", Skill, &gain_no_reg, 150),
    ];
    let names: Vec<&str> = rank_treatments(&input)
        .iter()
        .map(|report| report.treatment_name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "z-highest-delta",
            "alpha-cheap",
            "beta-cheap",
            "m-zero-reg",
            "a-one-reg"
        ]
    );
}

#[test]
fn pair_run_records_excludes_skipped_and_unpaired_tasks() {
    let baseline = run_record(
        "base",
        vec![
            task_record("b-task", TaskStatus::Failed, 60, 40, 200),
            task_record("a-task", TaskStatus::Passed, 50, 50, 100),
            task_record("skipped-task", TaskStatus::Skipped, 0, 0, 0),
            task_record("only-base", TaskStatus::Timeout, 20, 10, 50),
        ],
    );
    let treatment = run_record(
        "treat",
        vec![
            task_record("b-task", TaskStatus::Passed, 70, 80, 250),
            task_record("a-task", TaskStatus::Error, 40, 40, 90),
            task_record("skipped-task", TaskStatus::Passed, 10, 10, 10),
            task_record("only-treat", TaskStatus::Passed, 10, 10, 10),
        ],
    );

    let (pairs, coverage) = pair_run_records(&baseline, &treatment, 4);
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0].task_id, "a-task");
    assert!(pairs[0].baseline_passed);
    assert!(!pairs[0].treatment_passed);
    assert_eq!(pairs[0].token_delta(), -20);
    assert_eq!(pairs[0].duration_delta_ms(), -10);

    assert_eq!(pairs[1].task_id, "b-task");
    assert!(!pairs[1].baseline_passed);
    assert!(pairs[1].treatment_passed);
    assert_eq!(pairs[1].token_delta(), 50);
    assert_eq!(pairs[1].duration_delta_ms(), 50);

    assert_eq!(coverage, SampleCoverage::new(4, 2, 1));
    assert_eq!(coverage.verdict(), CoverageVerdict::PartialSample);
}

#[test]
fn markdown_and_json_render_full_partial_empty_and_sanitized_reports() {
    let empty_md = render_attribution_markdown(&[]);
    assert!(empty_md.contains("No attribution reports provided."));
    assert!(!empty_md.contains("PARTIAL SAMPLE"));
    assert_eq!(
        render_attribution_json(&[]).expect("serialize empty json"),
        "[]"
    );

    let mixed = mixed_fixture_reports();
    let full_only_md = render_attribution_markdown(std::slice::from_ref(&mixed[3]));
    assert!(full_only_md.contains("FULL SUITE (1/1)"));
    assert!(full_only_md.contains("token-saving"));
    assert!(!full_only_md.contains("WARNING: Incomplete coverage"));

    let md = render_attribution_markdown(&mixed);
    assert!(md.contains("WARNING: Incomplete coverage detected"));
    assert!(md.contains("[PARTIAL SAMPLE: 2/10 tasks, 3 skipped]"));
    assert!(md.contains("[PARTIAL SAMPLE: 0/5 tasks, 5 skipped] (empty)"));
    assert!(md.contains("mcp\\|search v2"));
    assert!(md.contains("n/a (0 extra)"));
    assert!(md.contains("+1.000"));

    let json_text = render_attribution_json(&mixed).expect("serialize mixed reports");
    let decoded: Vec<AttributionReport> =
        serde_json::from_str(&json_text).expect("deserialize attribution reports");
    assert_eq!(decoded.len(), 4);
    assert_eq!(decoded[0].treatment_name, "rule-lean");
    assert_eq!(decoded[1].treatment_name, "mcp|search\nv2");
    assert_eq!(decoded[1].coverage_verdict, CoverageVerdict::PartialSample);
    assert_eq!(decoded[2].treatment_name, "skill-flat");
    assert_eq!(decoded[2].coverage_verdict, CoverageVerdict::FullSuite);
    assert_eq!(decoded[3].treatment_name, "skill-zero");
    assert_eq!(decoded[3].coverage_verdict, CoverageVerdict::Empty);
}
