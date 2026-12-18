//! Serialize [`RunRecord`](crate::result::RunRecord) to disk for CI artifacts and baselines.
//!
//! Parquet / historical diff (`hermes bench compare`) can build on the same JSON.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::ab_attribution::{
    normalize_zero, rank_treatments, AttributionReport, CoverageVerdict, SampleCoverage,
};
use crate::error::EvalResult;
use crate::result::RunRecord;

/// Persists evaluation results (implementations may add compression or uploads).
pub trait Reporter: Send + Sync {
    fn write_run(&self, record: &RunRecord, path: &Path) -> EvalResult<()>;
}

/// Pretty JSON, one file per run (e.g. `evals/run-2026-04-17.json`).
#[derive(Debug, Default, Clone, Copy)]
pub struct JsonReporter;

impl Reporter for JsonReporter {
    fn write_run(&self, record: &RunRecord, path: &Path) -> EvalResult<()> {
        let bytes = serde_json::to_vec_pretty(record)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, bytes)?;
        Ok(())
    }
}

/// Renders ranked A/B attribution reports as a Markdown summary table.
///
/// Any report whose sample coverage is not [`CoverageVerdict::FullSuite`] surfaces
/// an explicit `[PARTIAL SAMPLE: X/Y tasks, Z skipped]` honesty warning both in the
/// warning banner and in the table row.
#[must_use]
pub fn render_attribution_markdown(reports: &[AttributionReport]) -> String {
    let mut out = String::from("# A/B Treatment Attribution Report\n");
    if reports.is_empty() {
        out.push_str("\nNo attribution reports provided.\n");
        return out;
    }

    let ranked = rank_treatments(reports);
    append_coverage_warnings(&mut out, &ranked);
    out.push_str(concat!(
        "\n| Treatment | Kind | Pairs (+/-/=/0) | Pass Rate (Base -> Treat) | Net Delta | ",
        "95% Wilson CI (Treat) | Mean / Median Token Delta | Gain / 1k Extra Tok | ",
        "Mean / Median Latency Delta | Coverage |\n",
    ));
    out.push_str("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
    for report in ranked {
        append_attribution_row(&mut out, report);
    }
    out
}

/// Serializes ranked A/B attribution reports as pretty-printed JSON.
pub fn render_attribution_json(reports: &[AttributionReport]) -> Result<String, serde_json::Error> {
    let ranked = rank_treatments(reports);
    serde_json::to_string_pretty(&ranked)
}

fn append_coverage_warnings(out: &mut String, ranked: &[&AttributionReport]) {
    let incomplete: Vec<&AttributionReport> = ranked
        .iter()
        .copied()
        .filter(|report| report.coverage.verdict() != CoverageVerdict::FullSuite)
        .collect();
    if incomplete.is_empty() {
        return;
    }
    out.push_str(concat!(
        "\n> WARNING: Incomplete coverage detected; ",
        "do not treat partial or skipped runs as full-suite passes.\n",
    ));
    for report in incomplete {
        let name = sanitize_markdown_cell(&report.treatment_name);
        let badge = format_coverage_badge(report.coverage);
        let _ = writeln!(out, "> - `{name}`: {badge}");
    }
}

fn append_attribution_row(out: &mut String, report: &AttributionReport) {
    let name = sanitize_markdown_cell(&report.treatment_name);
    let base_pct = report.baseline_pass_rate * 100.0;
    let treat_pct = report.treatment_pass_rate * 100.0;
    let delta_pp = normalize_zero(report.net_pass_rate_delta * 100.0);
    let ci_lo = report.treatment_wilson_95.lower * 100.0;
    let ci_hi = report.treatment_wilson_95.upper * 100.0;
    let mean_tok = normalize_zero(report.mean_token_delta);
    let median_tok = normalize_zero(report.median_token_delta);
    let efficiency = format_token_efficiency(report);
    let mean_ms = normalize_zero(report.mean_duration_delta_ms);
    let median_ms = normalize_zero(report.median_duration_delta_ms);
    let cov_pct = report.coverage.coverage_ratio() * 100.0;
    let cov_badge = format_coverage_badge(report.coverage);

    let _ = write!(
        out,
        "| {name} | {} | {} (+{}/-{}/={}/0:{}) | {base_pct:.1}% -> {treat_pct:.1}% | ",
        report.kind,
        report.total_pairs,
        report.gained,
        report.regressed,
        report.both_passed,
        report.both_failed,
    );
    let _ = write!(
        out,
        "{delta_pp:+.1}pp | [{ci_lo:.1}%, {ci_hi:.1}%] | {mean_tok:+.1} / {median_tok:+.1} | ",
    );
    let _ = writeln!(
        out,
        "{efficiency} | {mean_ms:+.1}ms / {median_ms:+.1}ms | {cov_pct:.1}% {cov_badge} |",
    );
}

fn format_token_efficiency(report: &AttributionReport) -> String {
    if let Some(gain_per_1k) = report.pass_gain_per_1k_extra_tokens {
        format!("{:+.3}", normalize_zero(gain_per_1k))
    } else if report.is_token_saving {
        String::from("token-saving")
    } else {
        String::from("n/a (0 extra)")
    }
}

fn format_coverage_badge(coverage: SampleCoverage) -> String {
    match coverage.verdict() {
        CoverageVerdict::FullSuite => format!(
            "FULL SUITE ({}/{})",
            coverage.sampled_tasks, coverage.total_population
        ),
        CoverageVerdict::PartialSample => format!(
            "[PARTIAL SAMPLE: {}/{} tasks, {} skipped]",
            coverage.sampled_tasks, coverage.total_population, coverage.skipped_tasks
        ),
        CoverageVerdict::Empty => format!(
            "[PARTIAL SAMPLE: {}/{} tasks, {} skipped] (empty)",
            coverage.sampled_tasks, coverage.total_population, coverage.skipped_tasks
        ),
    }
}

fn sanitize_markdown_cell(value: &str) -> String {
    value.replace('|', "\\|").replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::BenchmarkMetadata;
    use crate::error::EvalError;
    use crate::result::AggregateMetrics;
    use jiff::Timestamp;

    #[test]
    fn json_reporter_writes_file_and_rejects_invalid_paths() {
        let output = tempfile::tempdir().unwrap();
        let path = output.path().join("reports").join("run.json");
        let record = RunRecord {
            run_id: "test".into(),
            benchmark: BenchmarkMetadata {
                id: "x".into(),
                name: "x".into(),
                source: "x".into(),
                version: "0".into(),
            },
            started_at: Timestamp::now(),
            finished_at: None,
            seed: 0,
            concurrency: 1,
            model: "m".into(),
            tasks: vec![],
            metrics: AggregateMetrics::default(),
        };
        JsonReporter.write_run(&record, &path).expect("write");
        let bytes = fs::read(&path).unwrap();
        let report: RunRecord = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(report.run_id, record.run_id);
        assert!(matches!(
            JsonReporter.write_run(&record, output.path()),
            Err(EvalError::Io(_))
        ));
        assert!(matches!(
            JsonReporter.write_run(&record, &path.join("next.json")),
            Err(EvalError::Io(_))
        ));
        assert!(matches!(
            JsonReporter.write_run(&record, Path::new("")),
            Err(EvalError::Io(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}
