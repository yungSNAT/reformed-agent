// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Deterministic smoke rollout for CI wiring checks.
//!
//! Does not call an LLM or run tools; full evaluations use
//! [`AgentLoopRollout`](crate::AgentLoopRollout) with a real adapter.

use async_trait::async_trait;
use serde_json::json;

use crate::adapter::TaskSpec;
use crate::error::EvalError;
use crate::runner::TaskRollout;

/// Deterministic rollout: returns a JSON blob with the task id (no LLM, no tools).
#[derive(Debug, Default, Clone, Copy)]
pub struct SmokeRollout;

#[async_trait]
impl TaskRollout for SmokeRollout {
    async fn execute(&self, task: &TaskSpec) -> Result<serde_json::Value, EvalError> {
        Ok(json!({
            "smoke": true,
            "task_id": task.task_id,
            "instruction": task.instruction,
            "context": task.context,
            "response": format!(
                "deterministic smoke rollout for task_id={} instruction={}",
                task.task_id, task.instruction
            ),
            "note": "deterministic smoke rollout; use --rollout agent for live agent evals",
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn smoke_rollout_echoes_task_fields() {
        let task = TaskSpec {
            task_id: "smoke_01".into(),
            category: Some("smoke".into()),
            instruction: "echo fields".into(),
            context: json!({ "smoke": true }),
            timeout: Duration::from_secs(30),
        };
        let output = SmokeRollout
            .execute(&task)
            .await
            .expect("smoke rollout must succeed");
        assert_eq!(output["smoke"], json!(true), "smoke flag must be true");
        assert_eq!(output["task_id"], json!("smoke_01"), "task_id must match");
        assert_eq!(
            output["instruction"],
            json!("echo fields"),
            "instruction must match"
        );
        assert_eq!(
            output["context"],
            json!({ "smoke": true }),
            "context must match"
        );
        assert!(
            output["response"]
                .as_str()
                .is_some_and(|text| text.contains("smoke_01") && text.contains("echo fields")),
            "response must summarise task_id and instruction"
        );
    }
}
