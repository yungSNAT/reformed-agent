// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The `pair` alias routes directly to `pairing` without changing its contract or permissions.

#[path = "support/isolated_hermes.rs"]
mod support;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use support::isolated_hermes;

fn seed_devices(sandbox: &Path, ids: &[(&str, &str)]) {
    let home = sandbox.join("hermes");
    std::fs::create_dir_all(&home).unwrap();
    let devices: Vec<Value> = ids
        .iter()
        .enumerate()
        .map(|(idx, (device_id, name))| {
            json!({
                "device_id": device_id,
                "name": name,
                "status": "Pending",
                "created_at": format!("2026-01-0{}T00:00:00Z", idx + 1),
                "last_seen": null,
                "shared_secret": null,
            })
        })
        .collect();
    std::fs::write(
        home.join("pairing.json"),
        serde_json::to_string_pretty(&devices).unwrap(),
    )
    .unwrap();
}

fn read_statuses(sandbox: &Path) -> Vec<(String, String)> {
    let raw = std::fs::read_to_string(sandbox.join("hermes/pairing.json")).unwrap();
    let devices: Vec<Value> = serde_json::from_str(&raw).unwrap();
    devices
        .into_iter()
        .map(|d| {
            (
                d["device_id"].as_str().unwrap().to_owned(),
                d["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

async fn run_cli(sandbox: &Path, args: &[&str]) -> (i32, String, String) {
    let run = isolated_hermes(sandbox)
        .args(args)
        .stdin(Stdio::null())
        .output();
    let output = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("reformed finishes")
        .unwrap();
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[tokio::test]
async fn pair_alias_lists_pending_devices_without_auto_approval() {
    let sandbox = tempfile::tempdir().unwrap();
    seed_devices(sandbox.path(), &[("fixture-dev-1", "Fixture laptop")]);
    let (code_pair, out_pair, err_pair) = run_cli(sandbox.path(), &["pair"]).await;
    let (code_list, out_list, err_list) = run_cli(sandbox.path(), &["pair", "list"]).await;
    let (code_canon, out_canon, err_canon) = run_cli(sandbox.path(), &["pairing", "list"]).await;
    for (code, out, err) in [
        (code_pair, &out_pair, &err_pair),
        (code_list, &out_list, &err_list),
        (code_canon, &out_canon, &err_canon),
    ] {
        assert_eq!(code, 0, "stdout={out} stderr={err}");
        assert!(!err.contains("Python plugin command dispatch is disabled"));
        assert!(out.contains("fixture-dev-1") && out.contains("pending"));
    }
    assert_eq!(out_pair, out_canon);
    assert_eq!(out_list, out_canon);
    assert_eq!(
        read_statuses(sandbox.path()),
        vec![("fixture-dev-1".into(), "Pending".into())]
    );
}

#[tokio::test]
async fn pair_alias_approves_revokes_and_clears_pending() {
    let sandbox = tempfile::tempdir().unwrap();
    seed_devices(
        sandbox.path(),
        &[
            ("fixture-active", "Fixture desktop"),
            ("fixture-pending", "Fixture phone"),
        ],
    );
    let (code, out, err) = run_cli(
        sandbox.path(),
        &["pair", "approve", "--device-id", "fixture-active"],
    )
    .await;
    assert_eq!(code, 0, "stdout={out} stderr={err}");
    assert!(out.contains("Device 'fixture-active' approved."));
    assert_eq!(
        read_statuses(sandbox.path()),
        vec![
            ("fixture-active".into(), "Approved".into()),
            ("fixture-pending".into(), "Pending".into()),
        ]
    );
    let (code, out, err) = run_cli(
        sandbox.path(),
        &["pair", "revoke", "--device-id", "fixture-active"],
    )
    .await;
    assert_eq!(code, 0, "stdout={out} stderr={err}");
    assert!(out.contains("Device 'fixture-active' revoked."));
    let (code, out, err) = run_cli(sandbox.path(), &["pair", "clear-pending"]).await;
    assert_eq!(code, 0, "stdout={out} stderr={err}");
    assert!(out.contains("Cleared 1 pending pairing request(s)."));
    assert_eq!(
        read_statuses(sandbox.path()),
        vec![("fixture-active".into(), "Revoked".into())]
    );
}

#[tokio::test]
async fn pair_alias_help_and_errors_match_pairing() {
    let sandbox = tempfile::tempdir().unwrap();
    let (c_help, o_help, e_help) = run_cli(sandbox.path(), &["pair", "--help"]).await;
    let (c_canon, o_canon, e_canon) = run_cli(sandbox.path(), &["pairing", "--help"]).await;
    assert_eq!((c_help, e_help.as_str()), (0, ""));
    assert_eq!((c_canon, e_canon.as_str()), (0, ""));
    assert_eq!(o_help, o_canon);
    assert!(o_help.contains("--device-id"));
    assert!(o_help.contains("list/approve/revoke/clear-pending"));

    for (args, expected) in [
        (
            &["pair", "bogus"][..],
            "Pairing action 'bogus' is not recognized.",
        ),
        (
            &["pair", "ABCDEF12"][..],
            "Pairing action 'ABCDEF12' is not recognized.",
        ),
        (
            &["pair", "approve"][..],
            "Missing --device-id. Usage: reformed pairing approve --device-id <id>",
        ),
        (
            &["pair", "revoke"][..],
            "Missing --device-id. Usage: reformed pairing revoke --device-id <id>",
        ),
        (
            &["pair", "approve", "ABCDEF12"][..],
            "unexpected argument 'ABCDEF12'",
        ),
    ] {
        let (code, _out, err) = run_cli(sandbox.path(), args).await;
        assert_ne!(code, 0, "expected failure for {args:?}");
        assert!(err.contains(expected), "{args:?}: stderr={err}");
    }
}
