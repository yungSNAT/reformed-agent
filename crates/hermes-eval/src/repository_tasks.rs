// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Test-running verifier for repository benchmark tasks.
//!
//! Each task points at a fixture repository and an argv test command. The
//! verifier copies the agent workspace (or the pristine fixture when the
//! rollout has no workspace) into a temporary directory, restores the
//! fixture's `tests/` directory so test edits cannot hide regressions, and
//! grades the command's exit status.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::process::Command;
use uuid::Uuid;

use crate::adapter::TaskSpec;
use crate::error::EvalError;
use crate::verifier::{VerificationOutcome, Verifier};

const MAX_DETAIL_CHARS: usize = 4000;

/// Verifier that runs a repository task's test command and grades its exit code.
#[derive(Debug, Clone, Default)]
pub struct RepositoryVerifier;

#[async_trait]
impl Verifier for RepositoryVerifier {
    async fn verify(
        &self,
        task: &TaskSpec,
        agent_final_state: &Value,
    ) -> Result<VerificationOutcome, EvalError> {
        let fixture = fixture_dir(task)?;
        let command = test_command(task)?;
        let workspace = TempWorkspace::new()?;
        prepare_workspace(&fixture, agent_final_state, workspace.path())?;
        let output = run_tests(workspace.path(), &command, task.timeout).await?;
        Ok(grade_output(&command, output))
    }
}

struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    fn new() -> Result<Self, EvalError> {
        let path = std::env::temp_dir().join(format!("hermes-eval-repo-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).map_err(|e| {
            EvalError::Verification(format!(
                "failed to create temporary workspace {}: {e}",
                path.display()
            ))
        })?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn fixture_dir(task: &TaskSpec) -> Result<PathBuf, EvalError> {
    let raw = task
        .context
        .get("repository_dir")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| EvalError::Verification("task context is missing repository_dir".into()))?;
    let path = PathBuf::from(raw);
    let metadata = fs::metadata(&path).map_err(|e| {
        EvalError::Verification(format!(
            "repository fixture {} is unavailable: {e}",
            path.display()
        ))
    })?;
    if !metadata.is_dir() {
        return Err(EvalError::Verification(format!(
            "repository fixture {} is not a directory",
            path.display()
        )));
    }
    if !path.join("tests").is_dir() {
        return Err(EvalError::Verification(format!(
            "repository fixture {} has no tests directory",
            path.display()
        )));
    }
    Ok(path)
}

fn test_command(task: &TaskSpec) -> Result<Vec<String>, EvalError> {
    let values = task
        .context
        .get("test_command")
        .and_then(Value::as_array)
        .ok_or_else(|| EvalError::Verification("task context is missing test_command".into()))?;
    let command = values
        .iter()
        .map(|value| value.as_str().map(str::to_string))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| {
            EvalError::Verification("test_command entries must all be strings".into())
        })?;
    if command
        .first()
        .is_none_or(|program| program.trim().is_empty())
    {
        return Err(EvalError::Verification(
            "test_command must contain a program".into(),
        ));
    }
    Ok(command)
}

fn prepare_workspace(fixture: &Path, state: &Value, dest: &Path) -> Result<(), EvalError> {
    if let Some(workspace) = agent_workspace(state) {
        copy_workspace(workspace, dest)?;
        let tests = dest.join("tests");
        remove_existing(&tests)?;
        copy_dir(&fixture.join("tests"), &tests, false)?;
        return Ok(());
    }
    copy_dir(fixture, dest, false)
}

fn agent_workspace(state: &Value) -> Option<&Path> {
    state
        .get("workspace")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(Path::new)
}

fn copy_workspace(workspace: &Path, dest: &Path) -> Result<(), EvalError> {
    let metadata = fs::metadata(workspace).map_err(|e| {
        EvalError::Verification(format!(
            "agent workspace {} is unavailable: {e}",
            workspace.display()
        ))
    })?;
    if !metadata.is_dir() {
        return Err(EvalError::Verification(format!(
            "agent workspace {} is not a directory",
            workspace.display()
        )));
    }
    copy_dir(workspace, dest, true)
}

fn remove_existing(path: &Path) -> Result<(), EvalError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path).map_err(|e| {
            EvalError::Verification(format!("failed to clear {}: {e}", path.display()))
        }),
        Ok(_) => fs::remove_file(path).map_err(|e| {
            EvalError::Verification(format!("failed to clear {}: {e}", path.display()))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(EvalError::Verification(format!(
            "failed to inspect {}: {e}",
            path.display()
        ))),
    }
}

fn copy_dir(src: &Path, dest: &Path, skip_git: bool) -> Result<(), EvalError> {
    fs::create_dir_all(dest).map_err(|e| {
        EvalError::Verification(format!("failed to create {}: {e}", dest.display()))
    })?;
    let entries = fs::read_dir(src).map_err(|e| {
        EvalError::Verification(format!("failed to read directory {}: {e}", src.display()))
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| {
            EvalError::Verification(format!("failed to read entry in {}: {e}", src.display()))
        })?;
        let name = entry.file_name();
        if skip_git && name == OsStr::new(".git") {
            continue;
        }
        let file_type = entry.file_type().map_err(|e| {
            EvalError::Verification(format!("failed to inspect {}: {e}", entry.path().display()))
        })?;
        let target = dest.join(&name);
        if file_type.is_dir() {
            copy_dir(&entry.path(), &target, skip_git)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &target).map_err(|e| {
                EvalError::Verification(format!(
                    "failed to copy {} to {}: {e}",
                    entry.path().display(),
                    target.display()
                ))
            })?;
        }
    }
    Ok(())
}

struct TestOutput {
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
}

async fn run_tests(
    dir: &Path,
    command: &[String],
    timeout: Duration,
) -> Result<TestOutput, EvalError> {
    let program = command
        .first()
        .ok_or_else(|| EvalError::Verification("test_command must contain a program".into()))?;
    let mut child = Command::new(program);
    child
        .args(&command[1..])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = child.spawn().map_err(|e| {
        EvalError::Verification(format!(
            "failed to start test command {}: {e}",
            command.join(" ")
        ))
    })?;
    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| EvalError::Timeout {
            seconds: timeout.as_secs().max(1),
        })?
        .map_err(|e| {
            EvalError::Verification(format!("test command {} failed: {e}", command.join(" ")))
        })?;
    Ok(TestOutput {
        exit_code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn grade_output(command: &[String], output: TestOutput) -> VerificationOutcome {
    let passed = output.exit_code == Some(0);
    let metadata = json!({
        "judge": "tests",
        "command": command,
        "exit_code": output.exit_code,
    });
    if passed {
        return VerificationOutcome {
            score: 1.0,
            passed: true,
            detail: Some(format!("tests passed: {}", command.join(" "))),
            metadata,
        };
    }
    VerificationOutcome {
        score: 0.0,
        passed: false,
        detail: Some(failure_detail(&output)),
        metadata,
    }
}

fn failure_detail(output: &TestOutput) -> String {
    let code = output
        .exit_code
        .map(|code| code.to_string())
        .unwrap_or_else(|| "signal".to_string());
    let combined = combine_output(&output.stdout, &output.stderr);
    let trimmed = combined.trim();
    let body = if trimmed.is_empty() {
        "no output".to_string()
    } else {
        truncate_tail(trimmed, MAX_DETAIL_CHARS)
    };
    format!("tests failed (exit {code}): {body}")
}

fn combine_output(stdout: &str, stderr: &str) -> String {
    let stdout = stdout.trim_end();
    let stderr = stderr.trim_end();
    match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout.to_string(),
        (true, false) => stderr.to_string(),
        (false, false) => format!("{stdout}\n{stderr}"),
    }
}

fn truncate_tail(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let tail: String = text.chars().skip(count - max_chars).collect();
    format!("...[{} chars truncated]...\n{}", count - max_chars, tail)
}
