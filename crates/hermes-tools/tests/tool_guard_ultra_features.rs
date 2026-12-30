// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The profile's tool guard decides before ultra-feature edit tools change a
//! file. One test, as it sets `HERMES_HOME` for this process.

use hermes_tools::tools::ultra_features::builtin_ultra_feature_handlers;
use serde_json::json;

const DENY: &str = r#"{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"guard says no"}}"#;

#[tokio::test]
async fn guard_decides_before_ultra_feature_edits_land() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    std::env::set_var("HERMES_HOME", home.path());
    let answer = home.path().join("answer.sh");
    let config = home.path().join("config.yaml");
    std::fs::write(
        &config,
        format!(
            "security:\n  tool_guard:\n    command: sh\n    args: ['-c', 'cat >/dev/null; . \"$0\"', '{}']\n",
            answer.display()
        ),
    )
    .unwrap();
    std::fs::write(&answer, format!("printf '%s' '{DENY}'")).unwrap();

    let file = work.path().join("sample.rs");
    std::fs::write(&file, "fn alpha() {}\n").unwrap();
    let path = file.to_string_lossy().to_string();

    let handlers = builtin_ultra_feature_handlers(home.path().join("ultra"));
    let find = |name: &str| {
        handlers
            .iter()
            .find(|(h, _, _)| h.schema().name == name)
            .map(|(h, _, _)| h.clone())
            .expect("handler exists")
    };

    // ultra-feature-2 (hash_edit)
    let err = find("ultra-feature-2")
        .execute(json!({
            "path": path,
            "old_string": "alpha",
            "new_string": "beta",
        }))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("guard says no"), "{err}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn alpha() {}\n");

    // A preview writes nothing, so the guard is not asked.
    let preview = find("ultra-feature-2")
        .execute(json!({
            "path": path,
            "old_string": "alpha",
            "new_string": "beta",
            "dry_run": true,
        }))
        .await
        .unwrap();
    let preview: serde_json::Value = serde_json::from_str(&preview).unwrap();
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["replacements"], 1);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn alpha() {}\n");

    // ultra-feature-6 (lsp_inspect rename_apply)
    let err = find("ultra-feature-6")
        .execute(json!({
            "action": "rename_apply",
            "path": path,
            "symbol": "alpha",
            "replacement": "beta",
        }))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("guard says no"), "{err}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn alpha() {}\n");

    // ultra-feature-9 (ast_search replace)
    let err = find("ultra-feature-9")
        .execute(json!({
            "action": "replace",
            "path": path,
            "pattern": "^alpha$",
            "replacement": "beta",
            "dry_run": false,
        }))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("guard says no"), "{err}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn alpha() {}\n");

    // ultra-feature-8 (transaction_preview create + accept)
    let tx_raw = find("ultra-feature-8")
        .execute(json!({
            "action": "create",
            "kind": "content_replace",
            "payload": {
                "path": path,
                "old_string": "alpha",
                "new_string": "beta"
            }
        }))
        .await
        .unwrap();
    let tx_json: serde_json::Value = serde_json::from_str(&tx_raw).unwrap();
    let tx_id = tx_json["id"].as_str().unwrap().to_string();
    let err = find("ultra-feature-8")
        .execute(json!({
            "action": "accept",
            "id": tx_id,
        }))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("guard says no"), "{err}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn alpha() {}\n");

    // ultra-feature-8 (file_write), ultra-feature-5 and ultra-feature-12
    let tx_raw = find("ultra-feature-8")
        .execute(json!({
            "action": "create",
            "kind": "file_write",
            "payload": {"path": path, "content": "planted"},
        }))
        .await
        .unwrap();
    let write_id = serde_json::from_str::<serde_json::Value>(&tx_raw).unwrap()["id"].clone();
    let merge = work.path().join("merge.txt");
    let conflict = "<<<<<<< a\nleft\n=======\nright\n>>>>>>> b\n";
    std::fs::write(&merge, conflict).unwrap();
    find("ultra-feature-12")
        .execute(json!({"action": "create", "id": "worker"}))
        .await
        .unwrap();
    for (tool, params) in [
        (
            "ultra-feature-8",
            json!({"action": "accept", "id": write_id}),
        ),
        (
            "ultra-feature-5",
            json!({"action": "resolve", "path": merge, "index": 0, "choice": "ours"}),
        ),
        (
            "ultra-feature-12",
            json!({"action": "write", "id": "worker", "path": "out/a.md", "content": "x"}),
        ),
    ] {
        let err = find(tool).execute(params).await.unwrap_err().to_string();
        assert!(err.contains("guard says no"), "{tool}: {err}");
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn alpha() {}\n");
    assert_eq!(std::fs::read_to_string(&merge).unwrap(), conflict);
    let worker = home.path().join("ultra/ultra_features/agents/worker");
    assert!(worker.is_dir() && !worker.join("out").exists());

    // Once the guard permits writes, hash_edit succeeds.
    std::fs::write(&answer, "").unwrap();
    find("ultra-feature-2")
        .execute(json!({
            "path": path,
            "old_string": "alpha",
            "new_string": "beta",
        }))
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn beta() {}\n");
}
