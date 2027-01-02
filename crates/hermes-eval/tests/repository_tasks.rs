// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hermes_eval::{
    BenchmarkAdapter, ConfiguredBenchmarkAdapter, EvalError, RepositoryVerifier, Runner,
    RunnerConfig, SmokeRollout, TaskSpec, TaskStatus, Verifier,
};
use serde_json::{json, Value};
use tempfile::TempDir;

fn manifest_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("benchmarks/repository-tasks.toml")
}

fn benchmarks_root() -> PathBuf {
    manifest_path()
        .parent()
        .expect("manifest parent")
        .to_path_buf()
}

fn copy_tree(src: &Path, dest: &Path) {
    fs::create_dir_all(dest).expect("create destination directory");
    for entry in fs::read_dir(src).expect("read source directory") {
        let entry = entry.expect("read directory entry");
        let target = dest.join(entry.file_name());
        if entry.file_type().expect("entry file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy file");
        }
    }
}

fn solved_workspace(task_id: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("create workspace");
    let fixture = benchmarks_root().join("repositories").join(task_id);
    copy_tree(&fixture, dir.path());
    let solution = benchmarks_root()
        .join("solutions")
        .join(task_id)
        .join("lib.sh");
    fs::copy(solution, dir.path().join("lib.sh")).expect("overlay solution");
    dir
}

fn task_spec(task_id: &str, context: Value, timeout: Duration) -> TaskSpec {
    TaskSpec {
        task_id: task_id.to_string(),
        category: None,
        instruction: "run tests".to_string(),
        context,
        timeout,
    }
}

fn write_manifest(dir: &Path, name: &str, task_toml: &str) -> PathBuf {
    let path = dir.join(format!("{name}.toml"));
    let content = format!(
        "[benchmark]\nid = \"{name}\"\nname = \"{name}\"\nsource = \"local\"\nversion = \"1\"\n\n{task_toml}"
    );
    fs::write(&path, content).expect("write manifest");
    path
}

fn assert_bad_manifest(dir: &Path, name: &str, task_toml: &str, needle: &str) {
    let path = write_manifest(dir, name, task_toml);
    let err = ConfiguredBenchmarkAdapter::from_path(&path).expect_err(name);
    let message = err.to_string();
    assert!(message.contains(needle), "{name}: {message}");
}

#[tokio::test]
async fn manifest_contains_ten_repository_tasks_without_phrase_grading() {
    let adapter = ConfiguredBenchmarkAdapter::from_path(manifest_path()).expect("load manifest");
    assert_eq!(adapter.metadata().id, "repository-tasks");
    assert_eq!(adapter.metadata().version, "1");
    let tasks = adapter.load_tasks().await.expect("load tasks");
    assert_eq!(tasks.len(), 10);
    let mut ids = BTreeSet::new();
    for task in &tasks {
        assert!(
            ids.insert(task.task_id.clone()),
            "duplicate {}",
            task.task_id
        );
        let context = task.context.as_object().expect("object context");
        assert_eq!(context.len(), 2, "{}", task.task_id);
        assert!(context.contains_key("repository_dir"));
        assert_eq!(context["test_command"], json!(["sh", "tests/run.sh"]));
        for key in [
            "context",
            "expected_contains",
            "expected_regex",
            "expected_any",
            "min_length",
            "judge_prompt",
        ] {
            assert!(!context.contains_key(key), "{} has {key}", task.task_id);
        }
        let dir = PathBuf::from(context["repository_dir"].as_str().expect("repository dir"));
        assert!(dir.join("tests/run.sh").is_file(), "{}", task.task_id);
        assert_eq!(task.timeout, Duration::from_secs(60));
    }
    for id in ids {
        let solution = benchmarks_root().join("solutions").join(&id).join("lib.sh");
        assert!(solution.is_file(), "missing solution for {id}");
    }
}

#[tokio::test]
async fn pristine_fixtures_fail_their_test_commands() {
    let adapter = ConfiguredBenchmarkAdapter::from_path(manifest_path()).expect("load manifest");
    let tasks = adapter.load_tasks().await.expect("load tasks");
    for task in &tasks {
        let outcome = RepositoryVerifier
            .verify(task, &json!({"smoke": true}))
            .await
            .expect("verify pristine fixture");
        assert!(!outcome.passed, "{} unexpectedly passed", task.task_id);
        assert!(outcome.score.abs() < f64::EPSILON);
        assert_eq!(outcome.metadata["judge"], json!("tests"));
        assert_ne!(outcome.metadata["exit_code"], json!(0));
        assert!(
            outcome
                .detail
                .as_deref()
                .is_some_and(|detail| detail.starts_with("tests failed")),
            "{}: {:?}",
            task.task_id,
            outcome.detail
        );
    }
}

#[tokio::test]
async fn solved_workspaces_pass_their_test_commands() {
    let adapter = ConfiguredBenchmarkAdapter::from_path(manifest_path()).expect("load manifest");
    let tasks = adapter.load_tasks().await.expect("load tasks");
    for task in &tasks {
        let workspace = solved_workspace(&task.task_id);
        let state = json!({"workspace": workspace.path().to_string_lossy()});
        let outcome = RepositoryVerifier
            .verify(task, &state)
            .await
            .expect("verify solved workspace");
        assert!(outcome.passed, "{}: {:?}", task.task_id, outcome.detail);
        assert!((outcome.score - 1.0).abs() < f64::EPSILON);
        assert_eq!(outcome.metadata["judge"], json!("tests"));
        assert_eq!(outcome.metadata["exit_code"], json!(0));
        assert_eq!(outcome.metadata["command"], json!(["sh", "tests/run.sh"]));
        assert!(outcome
            .detail
            .as_deref()
            .is_some_and(|detail| detail.starts_with("tests passed: ")));
    }
}

#[tokio::test]
async fn verifier_restores_pristine_tests_over_agent_workspace() {
    let adapter = ConfiguredBenchmarkAdapter::from_path(manifest_path()).expect("load manifest");
    let tasks = adapter.load_tasks().await.expect("load tasks");
    let task = tasks
        .iter()
        .find(|task| task.task_id == "range_sum_off_by_one")
        .expect("range task");
    let workspace = tempfile::tempdir().expect("create workspace");
    copy_tree(
        &benchmarks_root().join("repositories/range_sum_off_by_one"),
        workspace.path(),
    );
    fs::write(workspace.path().join("tests/run.sh"), "#!/bin/sh\nexit 0\n")
        .expect("tamper with tests");
    fs::write(
        workspace.path().join("lib.sh"),
        "sum_to() { printf '0\\n'; }\n",
    )
    .expect("break solution");
    let state = json!({"workspace": workspace.path().to_string_lossy()});
    let outcome = RepositoryVerifier
        .verify(task, &state)
        .await
        .expect("verify tampered workspace");
    assert!(
        !outcome.passed,
        "tampered tests must not pass a broken solution"
    );
    assert_eq!(outcome.metadata["judge"], json!("tests"));
}

fn fixture_with_passing_test(base: &Path) -> PathBuf {
    let fixture = base.join("fixture");
    fs::create_dir_all(fixture.join("tests")).expect("create fixture tests");
    fs::write(fixture.join("tests/run.sh"), "exit 0\n").expect("write fixture test");
    fixture
}

#[tokio::test]
async fn verifier_reports_missing_fixture_and_invalid_commands() {
    let base = tempfile::tempdir().expect("create base");
    let fixture = fixture_with_passing_test(base.path());
    let missing_fixture = task_spec(
        "missing-fixture",
        json!({
            "repository_dir": base.path().join("missing").to_string_lossy(),
            "test_command": ["sh", "tests/run.sh"],
        }),
        Duration::from_secs(5),
    );
    assert!(matches!(
        RepositoryVerifier
            .verify(&missing_fixture, &json!({}))
            .await,
        Err(EvalError::Verification(_))
    ));
    let empty_command = task_spec(
        "empty-command",
        json!({
            "repository_dir": fixture.to_string_lossy(),
            "test_command": [],
        }),
        Duration::from_secs(5),
    );
    assert!(matches!(
        RepositoryVerifier.verify(&empty_command, &json!({})).await,
        Err(EvalError::Verification(_))
    ));
    let bad_argument = task_spec(
        "bad-argument",
        json!({
            "repository_dir": fixture.to_string_lossy(),
            "test_command": ["sh", 1],
        }),
        Duration::from_secs(5),
    );
    assert!(matches!(
        RepositoryVerifier.verify(&bad_argument, &json!({})).await,
        Err(EvalError::Verification(_))
    ));
}

#[tokio::test]
async fn verifier_reports_missing_workspace_and_spawn_failures() {
    let base = tempfile::tempdir().expect("create base");
    let fixture = fixture_with_passing_test(base.path());
    let task = task_spec(
        "missing-workspace",
        json!({
            "repository_dir": fixture.to_string_lossy(),
            "test_command": ["sh", "tests/run.sh"],
        }),
        Duration::from_secs(5),
    );
    let state = json!({"workspace": base.path().join("nope").to_string_lossy()});
    assert!(matches!(
        RepositoryVerifier.verify(&task, &state).await,
        Err(EvalError::Verification(_))
    ));
    let spawn_failure = task_spec(
        "spawn-failure",
        json!({
            "repository_dir": fixture.to_string_lossy(),
            "test_command": ["definitely-not-a-real-command-xyz"],
        }),
        Duration::from_secs(5),
    );
    assert!(matches!(
        RepositoryVerifier.verify(&spawn_failure, &json!({})).await,
        Err(EvalError::Verification(_))
    ));
}

#[tokio::test]
async fn verifier_times_out_and_truncates_failure_output() {
    let base = tempfile::tempdir().expect("create base");
    let slow = base.path().join("slow");
    fs::create_dir_all(slow.join("tests")).expect("create slow tests");
    fs::write(slow.join("tests/run.sh"), "sleep 2\n").expect("write slow test");
    let timeout_task = task_spec(
        "slow",
        json!({
            "repository_dir": slow.to_string_lossy(),
            "test_command": ["sh", "tests/run.sh"],
        }),
        Duration::from_millis(100),
    );
    let err = RepositoryVerifier
        .verify(&timeout_task, &json!({}))
        .await
        .expect_err("slow test must time out");
    assert!(matches!(err, EvalError::Timeout { .. }), "{err:?}");

    let noisy = base.path().join("noisy");
    fs::create_dir_all(noisy.join("tests")).expect("create noisy tests");
    fs::write(
        noisy.join("tests/run.sh"),
        "awk 'BEGIN { for (i=0;i<5000;i++) printf \"x\" }'\necho fail >&2\nexit 7\n",
    )
    .expect("write noisy test");
    let noisy_task = task_spec(
        "noisy",
        json!({
            "repository_dir": noisy.to_string_lossy(),
            "test_command": ["sh", "tests/run.sh"],
        }),
        Duration::from_secs(10),
    );
    let outcome = RepositoryVerifier
        .verify(&noisy_task, &json!({}))
        .await
        .expect("grade noisy test");
    assert!(!outcome.passed);
    assert_eq!(outcome.metadata["exit_code"], json!(7));
    let detail = outcome.detail.expect("failure detail");
    assert!(detail.contains("chars truncated"), "{detail}");
    assert!(
        detail.chars().count() < 4300,
        "detail too long: {}",
        detail.chars().count()
    );
    assert!(detail.contains("fail"));
}

#[test]
fn manifest_validation_rejects_bad_repository_tasks() {
    let dir = tempfile::tempdir().expect("create manifest directory");
    fs::create_dir_all(dir.path().join("repo/tests")).expect("create repo tests");
    fs::write(dir.path().join("repo/tests/run.sh"), "exit 0\n").expect("write repo test");
    fs::create_dir_all(dir.path().join("notests")).expect("create notests fixture");
    let cases = [
        (
            "missing-command",
            "[[tasks]]\ntask_id = \"t\"\ninstruction = \"i\"\nrepository = \"repo\"\n",
            "missing `test_command`",
        ),
        (
            "missing-repository",
            "[[tasks]]\ntask_id = \"t\"\ninstruction = \"i\"\ntest_command = [\"sh\", \"tests/run.sh\"]\n",
            "missing `repository`",
        ),
        (
            "mixed-phrase",
            "[[tasks]]\ntask_id = \"t\"\ninstruction = \"i\"\nrepository = \"repo\"\ntest_command = [\"sh\", \"tests/run.sh\"]\nexpected_contains = [\"ok\"]\n",
            "mixes repository grading",
        ),
        (
            "missing-fixture",
            "[[tasks]]\ntask_id = \"t\"\ninstruction = \"i\"\nrepository = \"nope\"\ntest_command = [\"sh\", \"tests/run.sh\"]\n",
            "unavailable",
        ),
        (
            "no-tests-dir",
            "[[tasks]]\ntask_id = \"t\"\ninstruction = \"i\"\nrepository = \"notests\"\ntest_command = [\"sh\", \"tests/run.sh\"]\n",
            "has no tests directory",
        ),
    ];
    for (name, task_toml, needle) in cases {
        assert_bad_manifest(dir.path(), name, task_toml, needle);
    }
}

#[tokio::test]
async fn relative_repository_paths_resolve_against_manifest_directory() {
    let dir = tempfile::tempdir().expect("create manifest directory");
    let fixture = dir.path().join("fixtures/demo");
    fs::create_dir_all(fixture.join("tests")).expect("create fixture tests");
    fs::write(fixture.join("tests/run.sh"), "exit 0\n").expect("write fixture test");
    let path = write_manifest(
        dir.path(),
        "relative",
        "[[tasks]]\ntask_id = \"t\"\ninstruction = \"i\"\nrepository = \"fixtures/demo\"\ntest_command = [\"sh\", \"tests/run.sh\"]\ntimeout_secs = 5\n",
    );
    let adapter = ConfiguredBenchmarkAdapter::from_path(&path).expect("load manifest");
    let tasks = adapter.load_tasks().await.expect("load tasks");
    assert_eq!(tasks.len(), 1);
    let resolved = PathBuf::from(tasks[0].context["repository_dir"].as_str().expect("dir"));
    assert_eq!(
        resolved,
        fs::canonicalize(&fixture).expect("canonical fixture")
    );
    let outcome = RepositoryVerifier
        .verify(&tasks[0], &json!({}))
        .await
        .expect("verify relative fixture");
    assert!(outcome.passed);
}

#[tokio::test]
async fn smoke_runner_grades_repository_manifest_with_tests() {
    let adapter =
        Arc::new(ConfiguredBenchmarkAdapter::from_path(manifest_path()).expect("load manifest"));
    let runner = Runner::new(RunnerConfig {
        model: "smoke".to_string(),
        concurrency: 1,
        max_tasks: Some(1),
        task_filter: None,
        seed: 0,
        continue_on_error: true,
    });
    let record = runner
        .run(adapter, Arc::new(SmokeRollout))
        .await
        .expect("run smoke");
    assert_eq!(record.metrics.total, 1);
    assert_eq!(record.metrics.failed, 1);
    assert_eq!(record.tasks[0].status, TaskStatus::Failed);
    assert_eq!(record.tasks[0].outcome.metadata["judge"], json!("tests"));
    assert!(record.tasks[0]
        .outcome
        .detail
        .as_deref()
        .is_some_and(|detail| detail.starts_with("tests failed")));
}
