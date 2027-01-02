// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Cron job management tool

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

use std::sync::Arc;

// ---------------------------------------------------------------------------
// CronjobBackend trait
// ---------------------------------------------------------------------------

/// Backend for cron job management operations.
#[async_trait]
pub trait CronjobBackend: Send + Sync {
    /// Create a new cron job.
    // One argument per field of the `cronjob` tool schema, implemented in hermes-cron and
    // the tests; a request struct would be a cross-crate redesign, not a lint fix.
    #[allow(clippy::too_many_arguments)]
    async fn create(
        &self,
        name: &str,
        schedule: &str,
        task: &str,
        toolset: Option<&str>,
        context_from: Option<&Value>,
        script: Option<&str>,
        no_agent: Option<bool>,
        workdir: Option<&Value>,
    ) -> Result<String, ToolError>;
    /// List all cron jobs.
    async fn list(&self) -> Result<String, ToolError>;
    /// Update a cron job.
    // Same reason as `create`: one argument per updatable field of the `cronjob` schema.
    #[allow(clippy::too_many_arguments)]
    async fn update(
        &self,
        id: &str,
        schedule: Option<&str>,
        task: Option<&str>,
        enabled: Option<bool>,
        context_from: Option<&Value>,
        script: Option<&str>,
        no_agent: Option<bool>,
        workdir: Option<&Value>,
    ) -> Result<String, ToolError>;
    /// Pause a cron job.
    async fn pause(&self, id: &str) -> Result<String, ToolError>;
    /// Resume a cron job.
    async fn resume(&self, id: &str) -> Result<String, ToolError>;
    /// Remove a cron job.
    async fn remove(&self, id: &str) -> Result<String, ToolError>;
    /// Run a cron job immediately.
    async fn run(&self, id: &str) -> Result<String, ToolError>;
}

// ---------------------------------------------------------------------------
// CronjobHandler
// ---------------------------------------------------------------------------

/// Tool for managing cron jobs: create, list, update, pause, resume, remove, run.
pub struct CronjobHandler {
    backend: Arc<dyn CronjobBackend>,
}

impl CronjobHandler {
    pub fn new(backend: Arc<dyn CronjobBackend>) -> Self {
        Self { backend }
    }

    async fn execute_create(&self, params: &Value) -> Result<String, ToolError> {
        let name = required_str(params, "name")?;
        let schedule = required_str(params, "schedule")?;
        let task = required_str(params, "task")?;
        let toolset = params.get("toolset").and_then(Value::as_str);
        let context_from = params.get("context_from");
        let script = params.get("script").and_then(Value::as_str);
        let no_agent = params.get("no_agent").and_then(Value::as_bool);
        let workdir = params.get("workdir");
        self.backend
            .create(
                name,
                schedule,
                task,
                toolset,
                context_from,
                script,
                no_agent,
                workdir,
            )
            .await
    }

    async fn execute_update(&self, params: &Value) -> Result<String, ToolError> {
        let id = required_str(params, "id")?;
        let schedule = params.get("schedule").and_then(Value::as_str);
        let task = params.get("task").and_then(Value::as_str);
        let enabled = params.get("enabled").and_then(Value::as_bool);
        let context_from = params.get("context_from");
        let script = params.get("script").and_then(Value::as_str);
        let no_agent = params.get("no_agent").and_then(Value::as_bool);
        let workdir = params.get("workdir");
        self.backend
            .update(
                id,
                schedule,
                task,
                enabled,
                context_from,
                script,
                no_agent,
                workdir,
            )
            .await
    }
}

fn required_str<'a>(params: &'a Value, field: &str) -> Result<&'a str, ToolError> {
    params
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidParams(format!("Missing '{field}' parameter")))
}

fn core_schema_props() -> IndexMap<String, Value> {
    let mut props = IndexMap::new();
    props.insert(
        "action".into(),
        json!({
            "type": "string",
            "description": "Action to perform",
            "enum": ["create", "list", "update", "pause", "resume", "remove", "run"]
        }),
    );
    props.insert(
        "id".into(),
        json!({
            "type": "string",
            "description": "Cron job ID (for update, pause, resume, remove, run)"
        }),
    );
    props.insert(
        "name".into(),
        json!({
            "type": "string",
            "description": "Cron job name (for create)"
        }),
    );
    props.insert(
        "schedule".into(),
        json!({
            "type": "string",
            "description": "Cron schedule expression in UTC (e.g. '0 9 * * *' for 09:00 UTC daily). Convert a local time to UTC first."
        }),
    );
    props.insert(
        "task".into(),
        json!({
            "type": "string",
            "description": "Task description for the cron job"
        }),
    );
    props.insert(
        "script".into(),
        json!({
            "type": "string",
            "description": "Optional script path or inline script content."
        }),
    );
    props
}

fn runtime_schema_props(props: &mut IndexMap<String, Value>) {
    props.insert(
        "toolset".into(),
        json!({
            "type": "string",
            "description": "Toolset that the cron job's agent is limited to, such as `web`. Without it the agent gets every tool that cron jobs may use. Set on create only."
        }),
    );
    props.insert(
        "no_agent".into(),
        json!({
            "type": "boolean",
            "description": "Run script-only mode (skip LLM/agent loop). Requires `script`."
        }),
    );
    props.insert(
        "workdir".into(),
        json!({
            "type": ["string", "null"],
            "description": "Absolute working directory for this cron job. Empty string or null clears it on update."
        }),
    );
    props.insert(
        "enabled".into(),
        json!({
            "type": "boolean",
            "description": "Whether the cron job is enabled (for update)"
        }),
    );
    props.insert(
        "context_from".into(),
        json!({
            "oneOf": [
                {
                    "type": "string",
                    "description": "A single job ID whose most recent output should be injected into this job's prompt."
                },
                {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "A list of job IDs to use as context in order."
                },
                {
                    "type": "null",
                    "description": "On update, clears any existing context sources."
                }
            ]
        }),
    );
}

#[async_trait]
impl ToolHandler for CronjobHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let action = required_str(&params, "action")?;
        match action {
            "create" => self.execute_create(&params).await,
            "list" => self.backend.list().await,
            "update" => self.execute_update(&params).await,
            "pause" => self.backend.pause(required_str(&params, "id")?).await,
            "resume" => self.backend.resume(required_str(&params, "id")?).await,
            "remove" => self.backend.remove(required_str(&params, "id")?).await,
            "run" => self.backend.run(required_str(&params, "id")?).await,
            other => Err(ToolError::InvalidParams(format!(
                "Unknown action: '{other}'. Use create, list, update, pause, resume, remove, or run."
            ))),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = core_schema_props();
        runtime_schema_props(&mut props);

        tool_schema(
            "cronjob",
            "Manage cron jobs: create, list, update, pause, resume, remove, or run scheduled tasks. \
             A result is saved with its job and not sent. To have it sent, the user runs \
             `reformed cron edit <id> --deliver <destination>`, such as `telegram:<chat id>`, or \
             `inbox` to read it with `reformed cron inbox`.",
            JsonSchema::object(props, vec!["action".into()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SignalCronjobBackend;

    #[tokio::test]
    async fn test_cronjob_create() {
        let handler = CronjobHandler::new(Arc::new(SignalCronjobBackend::new()));
        let params = json!({
            "action": "create",
            "name": "test",
            "schedule": "0 9 * * *",
            "task": "Say hello",
        });
        let result = handler.execute(params).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&result).unwrap(),
            json!({
                "type": "cronjob_request",
                "action": "create",
                "name": "test",
                "schedule": "0 9 * * *",
                "task": "Say hello",
                "toolset": null,
                "context_from": null,
                "script": null,
                "no_agent": null,
                "workdir": null,
            })
        );
    }

    #[tokio::test]
    async fn test_cronjob_list() {
        let handler = CronjobHandler::new(Arc::<SignalCronjobBackend>::default());
        let result = handler.execute(json!({"action": "list"})).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&result).unwrap(),
            json!({"type": "cronjob_request", "action": "list"})
        );
    }

    #[tokio::test]
    async fn test_cronjob_update_forwards_optional_fields() {
        let handler = CronjobHandler::new(Arc::new(SignalCronjobBackend::new()));
        let mut update = json!({
            "action": "update",
            "id": "job-7",
            "schedule": "0 9 * * *",
            "task": "Summarise a local note",
            "enabled": false,
            "context_from": ["job-6"],
            "script": "local-summary",
            "no_agent": true,
            "workdir": "notes",
        });
        let result = handler.execute(update.clone()).await.unwrap();
        update["type"] = json!("cronjob_request");
        assert_eq!(serde_json::from_str::<Value>(&result).unwrap(), update);
    }

    #[tokio::test]
    async fn test_cronjob_lifecycle_routes_each_action_and_requires_an_id() {
        let handler = CronjobHandler::new(Arc::new(SignalCronjobBackend::new()));
        for action in ["pause", "resume", "remove", "run"] {
            let result = handler
                .execute(json!({"action": action, "id": "job-7"}))
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&result).unwrap(),
                json!({"type": "cronjob_request", "action": action, "id": "job-7"})
            );
        }

        for action in ["update", "pause", "resume", "remove", "run"] {
            let error = handler
                .execute(json!({"action": action}))
                .await
                .unwrap_err();
            assert!(matches!(
                error,
                ToolError::InvalidParams(message) if message == "Missing 'id' parameter"
            ));
        }
    }

    #[tokio::test]
    async fn test_cronjob_schema() {
        let handler = CronjobHandler::new(Arc::new(SignalCronjobBackend::new()));
        let schema = handler.schema();
        assert_eq!(schema.name, "cronjob");
        assert!(schema.description.contains("reformed cron edit"));
        assert!(schema.description.contains("reformed cron inbox"));
        let keys: Vec<&str> = schema
            .parameters
            .properties
            .as_ref()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec![
                "action",
                "id",
                "name",
                "schedule",
                "task",
                "script",
                "toolset",
                "no_agent",
                "workdir",
                "enabled",
                "context_from",
            ]
        );
        assert_eq!(
            schema.parameters.required.as_deref(),
            Some(&["action".to_string()][..])
        );
    }

    #[tokio::test]
    async fn test_cronjob_rejects_missing_required_params() {
        let handler = CronjobHandler::new(Arc::new(SignalCronjobBackend::new()));
        for (params, expected) in [
            (json!({}), "Missing 'action' parameter"),
            (json!({"action": "create"}), "Missing 'name' parameter"),
            (
                json!({"action": "create", "name": "n"}),
                "Missing 'schedule' parameter",
            ),
            (
                json!({"action": "create", "name": "n", "schedule": "* * * * *"}),
                "Missing 'task' parameter",
            ),
        ] {
            let err = handler.execute(params).await.unwrap_err();
            assert!(
                matches!(err, ToolError::InvalidParams(ref msg) if msg == expected),
                "unexpected error for {expected}: {err:?}"
            );
        }
    }
}
