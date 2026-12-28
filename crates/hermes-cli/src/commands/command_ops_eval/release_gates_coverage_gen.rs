// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[test]
fn report_section_uses_the_explicit_status_without_a_timestamp() {
    let path = std::path::Path::new("report.json");
    for (ok, exit_code) in [(true, 0), (false, 1)] {
        let report = serde_json::json!({"ok": ok, "summary": {"total": 1}});
        let section = autopilot_native_section_from_report("native eval trend gate", &report, path);
        assert_eq!(section["ok"], ok);
        assert_eq!(section["exit_code"], exit_code);
        assert_eq!(section["started_at"], "unknown");
        assert_eq!(section["finished_at"], "unknown");
    }
}

#[test]
fn recommendations_all_failing_with_empty_objective() {
    let sections = serde_json::json!({});
    let recs = build_self_evolution_recommendations_native("   ", &sections);
    assert_eq!(recs.len(), 3);
    assert_eq!(recs[0]["id"], "PARITY_DRIFT");
    assert_eq!(recs[0]["severity"], "P0");
    assert_eq!(
        recs[0]["title"],
        "Resolve command/TUI parity drift before feature work"
    );
    assert_eq!(
        recs[0]["reason"],
        "Native parity proof or shared backlog gate failed."
    );
    assert_eq!(
        recs[0]["command"],
        "/ops gate status && reformed doctor --deep --snapshot"
    );
    assert_eq!(recs[1]["id"], "EVAL_REGRESSION");
    assert_eq!(recs[1]["reason"], "Eval trend gate failed.");
    assert_eq!(recs[2]["id"], "ELITE_GATE_FAIL");
    assert_eq!(recs[2]["reason"], "Native elite gate failed.");
}

#[test]
fn recommendations_parity_drift_with_objective() {
    let sections = serde_json::json!({
        "golden_parity": {"ok": false},
        "eval_trend": {"ok": true},
        "elite_sync": {"ok": true},
    });
    let recs = build_self_evolution_recommendations_native(" faster ", &sections);
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0]["id"], "PARITY_DRIFT");
    assert_eq!(
        recs[0]["reason"],
        "Native parity proof or shared backlog gate failed. Objective: faster."
    );
}

#[test]
fn recommendations_promote_baseline_when_all_pass() {
    let sections = serde_json::json!({
        "golden_parity": {"ok": true},
        "eval_trend": {"ok": true},
        "elite_sync": {"ok": true},
    });
    let recs = build_self_evolution_recommendations_native("ship it", &sections);
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0]["id"], "PROMOTE_BASELINE");
    assert_eq!(recs[0]["severity"], "P2");
    assert_eq!(recs[0]["title"], "Promote current state as next baseline");
    assert_eq!(
        recs[0]["reason"],
        "All enabled native sections passed; safe to store this run as a quality baseline. Objective: ship it."
    );
    assert_eq!(recs[0]["command"], "reformed doctor --deep --snapshot");

    let recs_empty = build_self_evolution_recommendations_native("", &sections);
    assert_eq!(
        recs_empty[0]["reason"],
        "All enabled native sections passed; safe to store this run as a quality baseline."
    );
}

#[cfg(unix)]
#[tokio::test]
async fn slo_auto_rollback_dry_run_skips_rollback_when_violated() {
    let dir = tempfile::tempdir().expect("tempdir");
    let report_path = dir.path().join("slo.json");
    let (report, path) = run_slo_auto_rollback_native(
        dir.path(),
        "false",
        "echo rollback",
        true,
        Some(&report_path),
    )
    .await
    .expect("slo run");
    assert_eq!(path, report_path);
    assert_eq!(report["violated"], true);
    assert_eq!(report["ok"], false);
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["rollback"]["skipped"], true);
    assert_eq!(report["rollback"]["reason"], "dry_run");
    assert_eq!(report["rollback"]["command"], "echo rollback");
    assert_eq!(report["rollback"]["ok"], false);
    assert!(path.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn slo_auto_rollback_no_violation_has_null_rollback() {
    let dir = tempfile::tempdir().expect("tempdir");
    let report_path = dir.path().join("slo-ok.json");
    let (report, path) = run_slo_auto_rollback_native(
        dir.path(),
        "true",
        "echo rollback",
        false,
        Some(&report_path),
    )
    .await
    .expect("slo run");
    assert_eq!(path, report_path);
    assert_eq!(report["violated"], false);
    assert_eq!(report["ok"], true);
    assert!(report["rollback"].is_null());
    assert!(path.exists());
}
