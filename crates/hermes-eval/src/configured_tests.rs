// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[test]
fn parse_toml_benchmark_set() {
    let toml = r#"
[benchmark]
id = "demo-bench"
name = "Demo"
source = "local"
version = "1"

[[tasks]]
task_id = "t1"
instruction = "say hello"
expected_contains = ["hello"]
timeout_secs = 30
"#;
    let parsed: BenchmarkSetFile = toml::from_str(toml).expect("parse");
    assert_eq!(parsed.benchmark.id, "demo-bench");
    assert_eq!(parsed.tasks.len(), 1);
    assert_eq!(parsed.tasks[0].task_id, "t1");
}

#[tokio::test]
async fn heuristic_verifier_passes_and_fails() {
    let task = TaskSpec {
        task_id: "x".into(),
        category: None,
        instruction: "demo".into(),
        timeout: Duration::from_secs(10),
        context: json!({
            "expected_contains": ["hello", "world"],
            "expected_regex": ["h.llo"],
            "min_length": 5
        }),
    };
    let state_ok = json!({"last_assistant_preview": "hello world"});
    let state_bad = json!({"last_assistant_preview": "hola"});
    let v = ConfiguredVerifier;
    let ok = v.verify(&task, &state_ok).await.expect("verify ok");
    let bad = v.verify(&task, &state_bad).await.expect("verify bad");
    assert!(ok.passed);
    assert!(!bad.passed);
}
