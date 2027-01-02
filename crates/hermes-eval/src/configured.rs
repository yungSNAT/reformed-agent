// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Config-driven benchmark adapter and verifier.
//!
//! Supports loading benchmark sets from TOML or JSON, plus a production-usable
//! verifier path:
//! - heuristic expectations (`expected_contains`, `expected_regex`, `min_length`)
//! - optional LLM-as-judge pass (OpenAI-compatible endpoint)

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use hermes_tools::cloud_guard::client_for;
use regex::Regex;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::adapter::{BenchmarkAdapter, BenchmarkMetadata, TaskSpec};
use crate::error::EvalError;
use crate::repository_tasks::RepositoryVerifier;
use crate::verifier::{VerificationOutcome, Verifier};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkSetFile {
    pub benchmark: BenchmarkMetadata,
    #[serde(default)]
    pub tasks: Vec<ConfiguredTask>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfiguredTask {
    pub task_id: String,
    #[serde(default)]
    pub category: Option<String>,
    pub instruction: String,
    #[serde(default)]
    pub context: Value,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub expected_contains: Vec<String>,
    #[serde(default)]
    pub expected_regex: Vec<String>,
    #[serde(default)]
    pub expected_any: Vec<String>,
    #[serde(default)]
    pub min_length: Option<usize>,
    #[serde(default)]
    pub judge_prompt: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub test_command: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ConfiguredBenchmarkAdapter {
    spec: BenchmarkSetFile,
    base_dir: PathBuf,
}

impl ConfiguredBenchmarkAdapter {
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, EvalError> {
        let path = path.as_ref();
        let content = fs::read_to_string(path)
            .map_err(|e| EvalError::DatasetLoad(format!("{}: {}", path.display(), e)))?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let spec = match ext.as_str() {
            "json" => serde_json::from_str::<BenchmarkSetFile>(&content)
                .map_err(|e| EvalError::DatasetLoad(format!("{}: {}", path.display(), e)))?,
            "toml" | "tml" => toml::from_str::<BenchmarkSetFile>(&content)
                .map_err(|e| EvalError::DatasetLoad(format!("{}: {}", path.display(), e)))?,
            _ => {
                return Err(EvalError::DatasetLoad(format!(
                    "unsupported benchmark file extension for {} (expected .toml or .json)",
                    path.display()
                )))
            }
        };
        if spec.tasks.is_empty() {
            return Err(EvalError::DatasetLoad(format!(
                "benchmark {} has no tasks",
                spec.benchmark.id
            )));
        }
        let base_dir = manifest_base_dir(path)?;
        for task in &spec.tasks {
            validate_task(task, &base_dir)?;
        }
        Ok(Self { spec, base_dir })
    }
}

#[async_trait]
impl BenchmarkAdapter for ConfiguredBenchmarkAdapter {
    fn metadata(&self) -> BenchmarkMetadata {
        self.spec.benchmark.clone()
    }

    async fn load_tasks(&self) -> Result<Vec<TaskSpec>, EvalError> {
        let mut out = Vec::with_capacity(self.spec.tasks.len());
        for task in &self.spec.tasks {
            let timeout = Duration::from_secs(task.timeout_secs.unwrap_or(300).max(1));
            out.push(TaskSpec {
                task_id: task.task_id.clone(),
                category: task.category.clone(),
                instruction: task.instruction.clone(),
                context: task_context(task, &self.base_dir)?,
                timeout,
            });
        }
        Ok(out)
    }

    fn verifier(&self) -> Box<dyn Verifier> {
        if self.spec.tasks.iter().all(is_repository_task) {
            Box::new(RepositoryVerifier)
        } else {
            Box::new(ConfiguredVerifier)
        }
    }
}

fn manifest_base_dir(path: &Path) -> Result<PathBuf, EvalError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::path::absolute(parent)
        .map_err(|e| EvalError::DatasetLoad(format!("{}: {e}", path.display())))
}

fn is_repository_task(task: &ConfiguredTask) -> bool {
    task.repository.is_some() || !task.test_command.is_empty()
}

fn has_phrase_expectations(task: &ConfiguredTask) -> bool {
    !task.expected_contains.is_empty()
        || !task.expected_regex.is_empty()
        || !task.expected_any.is_empty()
        || task.min_length.is_some()
        || task.judge_prompt.is_some()
}

fn task_error(task: &ConfiguredTask, message: impl std::fmt::Display) -> EvalError {
    EvalError::DatasetLoad(format!("task {}: {message}", task.task_id))
}

fn validate_task(task: &ConfiguredTask, base_dir: &Path) -> Result<(), EvalError> {
    if is_repository_task(task) {
        if has_phrase_expectations(task) {
            return Err(task_error(
                task,
                "mixes repository grading with phrase expectations",
            ));
        }
        resolve_repository(task, base_dir)?;
    }
    Ok(())
}

fn validate_test_command(task: &ConfiguredTask) -> Result<(), EvalError> {
    let Some(program) = task.test_command.first() else {
        return Err(task_error(
            task,
            "repository task is missing `test_command`",
        ));
    };
    if program.trim().is_empty() {
        return Err(task_error(task, "test_command program must not be empty"));
    }
    Ok(())
}

fn resolve_repository(
    task: &ConfiguredTask,
    base_dir: &Path,
) -> Result<Option<PathBuf>, EvalError> {
    if !is_repository_task(task) {
        return Ok(None);
    }
    let repository = task
        .repository
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| task_error(task, "repository task is missing `repository`"))?;
    validate_test_command(task)?;
    let candidate = Path::new(repository);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        base_dir.join(candidate)
    };
    let resolved = fs::canonicalize(&resolved).map_err(|e| {
        task_error(
            task,
            format!(
                "repository fixture {} is unavailable: {e}",
                resolved.display()
            ),
        )
    })?;
    if !resolved.is_dir() {
        return Err(task_error(
            task,
            format!(
                "repository fixture {} is not a directory",
                resolved.display()
            ),
        ));
    }
    if !resolved.join("tests").is_dir() {
        return Err(task_error(
            task,
            format!(
                "repository fixture {} has no tests directory",
                resolved.display()
            ),
        ));
    }
    Ok(Some(resolved))
}

fn task_context(task: &ConfiguredTask, base_dir: &Path) -> Result<Value, EvalError> {
    if let Some(repository) = resolve_repository(task, base_dir)? {
        return Ok(json!({
            "repository_dir": repository.to_string_lossy().into_owned(),
            "test_command": task.test_command,
        }));
    }
    Ok(json!({
        "context": task.context,
        "expected_contains": task.expected_contains,
        "expected_regex": task.expected_regex,
        "expected_any": task.expected_any,
        "min_length": task.min_length,
        "judge_prompt": task.judge_prompt,
    }))
}

#[derive(Debug, Clone, Default)]
pub struct ConfiguredVerifier;

#[async_trait]
impl Verifier for ConfiguredVerifier {
    async fn verify(
        &self,
        task: &TaskSpec,
        agent_final_state: &serde_json::Value,
    ) -> Result<VerificationOutcome, EvalError> {
        if task.context.get("repository_dir").is_some() {
            return RepositoryVerifier.verify(task, agent_final_state).await;
        }
        let text = extract_agent_text(agent_final_state);
        let heur = heuristic_verify(task, &text)?;

        if !llm_judge_enabled() {
            return Ok(heur);
        }
        let Some(prompt) = task
            .context
            .get("judge_prompt")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(heur);
        };

        match llm_judge(task, &text, prompt).await {
            Ok(judged) => Ok(judged),
            Err(e) => Ok(VerificationOutcome {
                score: heur.score,
                passed: heur.passed,
                detail: Some(format!(
                    "{}; llm-judge-unavailable: {e}",
                    heur.detail.as_deref().unwrap_or("heuristic verdict"),
                )),
                metadata: json!({"judge": "fallback_heuristic"}),
            }),
        }
    }
}

fn extract_agent_text(agent_state: &Value) -> String {
    if let Some(s) = agent_state
        .get("last_assistant_preview")
        .and_then(|v| v.as_str())
    {
        return s.to_string();
    }
    if let Some(s) = agent_state.get("response").and_then(|v| v.as_str()) {
        return s.to_string();
    }
    if let Some(messages) = agent_state.get("messages").and_then(|v| v.as_array()) {
        if let Some(msg) = messages.iter().rev().find_map(|m| {
            let role = m.get("role").and_then(|v| v.as_str()).unwrap_or("");
            if role.eq_ignore_ascii_case("assistant") {
                m.get("content").and_then(|v| v.as_str())
            } else {
                None
            }
        }) {
            return msg.to_string();
        }
    }
    agent_state.to_string()
}

fn heuristic_verify(task: &TaskSpec, output_text: &str) -> Result<VerificationOutcome, EvalError> {
    let mut failures = Vec::new();
    let text = output_text;

    if let Some(min_len) = task.context.get("min_length").and_then(|v| v.as_u64()) {
        if text.chars().count() < min_len as usize {
            failures.push(format!("output shorter than min_length={min_len}"));
        }
    }

    if let Some(arr) = task
        .context
        .get("expected_contains")
        .and_then(|v| v.as_array())
    {
        for token in arr.iter().filter_map(|v| v.as_str()) {
            if !text
                .to_ascii_lowercase()
                .contains(&token.to_ascii_lowercase())
            {
                failures.push(format!("missing expected_contains token: {}", token));
            }
        }
    }

    if let Some(arr) = task
        .context
        .get("expected_regex")
        .and_then(|v| v.as_array())
    {
        for pattern in arr.iter().filter_map(|v| v.as_str()) {
            let re = Regex::new(pattern).map_err(|e| {
                EvalError::Verification(format!("invalid expected_regex `{pattern}`: {e}"))
            })?;
            if !re.is_match(text) {
                failures.push(format!("regex did not match: {}", pattern));
            }
        }
    }

    if let Some(arr) = task.context.get("expected_any").and_then(|v| v.as_array()) {
        let tokens = arr.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>();
        if !tokens.is_empty() {
            let matched = tokens.iter().any(|token| {
                text.to_ascii_lowercase()
                    .contains(&token.to_ascii_lowercase())
            });
            if !matched {
                failures.push(format!(
                    "none of expected_any tokens matched ({})",
                    tokens.join(", ")
                ));
            }
        }
    }

    if failures.is_empty() {
        Ok(VerificationOutcome {
            score: 1.0,
            passed: true,
            detail: Some("heuristic checks passed".to_string()),
            metadata: json!({"judge": "heuristic"}),
        })
    } else {
        Ok(VerificationOutcome {
            score: 0.0,
            passed: false,
            detail: Some(failures.join("; ")),
            metadata: json!({"judge": "heuristic", "failures": failures}),
        })
    }
}

fn llm_judge_enabled() -> bool {
    std::env::var("HERMES_EVAL_LLM_JUDGE")
        .ok()
        .map(|raw| {
            matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

async fn llm_judge(
    task: &TaskSpec,
    output_text: &str,
    judge_prompt: &str,
) -> Result<VerificationOutcome, EvalError> {
    let api_key = std::env::var("HERMES_EVAL_JUDGE_API_KEY")
        .or_else(|_| std::env::var("OPENAI_API_KEY"))
        .map_err(|_| {
            EvalError::Verification("missing HERMES_EVAL_JUDGE_API_KEY/OPENAI_API_KEY".to_string())
        })?;
    let base_url = std::env::var("HERMES_EVAL_JUDGE_BASE_URL")
        .unwrap_or_else(|_| "https://api.openai.com/v1".to_string());
    let model = std::env::var("HERMES_EVAL_JUDGE_MODEL")
        .unwrap_or_else(|_| hermes_core::model_capabilities::DEFAULT_OPENAI_MODEL.to_string());

    let mut body = json!({
        "model": model,
        "temperature": 0,
        "messages": [
            {
                "role": "system",
                "content": "You are an evaluation judge. Return strict JSON: {\"score\":0..1,\"passed\":bool,\"detail\":string}. No extra text."
            },
            {
                "role": "user",
                "content": format!(
                    "Task: {}\nJudge policy: {}\nOutput:\n{}",
                    task.instruction,
                    judge_prompt,
                    output_text
                )
            }
        ]
    });

    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    hermes_core::model_capabilities::apply_luna_chat_settings(&mut body);
    let usual = reqwest::Client::new();
    let client = client_for("The evaluation judge", &url, &[&model], &usual, None)
        .map_err(|err| EvalError::Verification(err.to_string()))?;
    let resp = client
        .post(url)
        .bearer_auth(api_key)
        .json(&body)
        .send()
        .await?;

    if resp.status() != StatusCode::OK {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(EvalError::Verification(format!(
            "judge http {}: {}",
            status, text
        )));
    }

    let payload: Value = resp.json().await?;
    let content = payload
        .get("choices")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.get("message"))
        .and_then(|v| v.get("content"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            EvalError::Verification("judge response missing choices[0].message.content".to_string())
        })?;
    let judged = parse_judge_json(content)?;
    Ok(judged)
}

fn parse_judge_json(content: &str) -> Result<VerificationOutcome, EvalError> {
    let parsed: Value = serde_json::from_str(content).map_err(|e| {
        EvalError::Verification(format!(
            "judge content is not valid JSON: {} ({})",
            content, e
        ))
    })?;
    let score = parsed
        .get("score")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let passed = parsed
        .get("passed")
        .and_then(|v| v.as_bool())
        .unwrap_or(score >= 0.5);
    let detail = parsed
        .get("detail")
        .and_then(|v| v.as_str())
        .unwrap_or("llm judge")
        .to_string();
    Ok(VerificationOutcome {
        score,
        passed,
        detail: Some(detail),
        metadata: json!({"judge": "llm"}),
    })
}

#[cfg(test)]
#[path = "configured_tests.rs"]
mod tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "configured_coverage_gen.rs"]
mod coverage_gen;
