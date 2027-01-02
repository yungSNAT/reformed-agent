// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A job's `terminal` commands start in its `workdir`. One test, as it sets the environment of
//! this process.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use hermes_agent::agent_loop::ToolRegistry;
use hermes_core::{
    AgentError, FunctionCall, JsonSchema, LlmProvider, LlmResponse, Message, StreamChunk, ToolCall,
    ToolSchema,
};
use hermes_cron::{CronJob, CronJobOwner, CronRunner};
use serde_json::{json, Value};

/// Calls each of these tools with these arguments, then ends the job.
struct Calls(Vec<(&'static str, Value)>, AtomicUsize);

#[async_trait::async_trait]
impl LlmProvider for Calls {
    async fn chat_completion(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        let message = match self.0.get(self.1.fetch_add(1, Ordering::SeqCst)) {
            None => Message::assistant("done"),
            Some((name, arguments)) => {
                let function = FunctionCall {
                    name: (*name).into(),
                    arguments: arguments.to_string(),
                };
                let call = ToolCall {
                    id: "call".into(),
                    function,
                    extra_content: None,
                };
                Message::assistant_with_tool_calls(None, vec![call])
            }
        };
        Ok(LlmResponse {
            message,
            usage: None,
            model: "fixture".into(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        Box::pin(futures::stream::empty())
    }
}

/// The `workdir` each tool got when a job with `workdir` made `calls`.
async fn workdirs(workdir: Option<&str>, calls: Vec<(&'static str, Value)>) -> Vec<Value> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut tools = ToolRegistry::new();
    for name in ["terminal", "read_file"] {
        let seen = seen.clone();
        tools.register(
            name,
            ToolSchema::new(name, "A test tool.", JsonSchema::new("object")),
            Arc::new(move |params| {
                assert_eq!(params["command"], "pwd");
                seen.lock().unwrap().push(params["workdir"].clone());
                Ok("ok".into())
            }),
        );
    }
    let provider = Arc::new(Calls(calls, AtomicUsize::new(0)));
    let runner = CronRunner::new(provider, Arc::new(tools));
    let owner = CronJobOwner::local_cli(vec!["terminal".into(), "read_file".into()]);
    let mut job = CronJob::new("* * * * *", "look around").with_owner(owner);
    job.workdir = workdir.map(Into::into);
    runner.run_job(&job).await.unwrap();
    let seen = seen.lock().unwrap().clone();
    seen
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_commands_start_in_the_jobs_workdir_unless_they_name_another() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HERMES_HOME", home.path());
    std::env::set_var("HERMES_MANAGED_DIR", home.path().join("managed"));
    let project = tempfile::tempdir().unwrap();
    let project = project.path().canonicalize().unwrap();
    let project = project.to_str().unwrap();
    let calls = || {
        vec![
            ("terminal", json!({"command": "pwd"})),
            ("terminal", json!({"command": "pwd", "workdir": null})),
            ("terminal", json!({"command": "pwd", "workdir": "/other"})),
            ("read_file", json!({"command": "pwd"})),
        ]
    };

    // `cmd` cannot start in the long form of a Windows path.
    let folder = json!(project.trim_start_matches(r"\\?\"));
    let with = workdirs(Some(project), calls()).await;
    assert_eq!(with, [folder.clone(), folder, json!("/other"), Value::Null]);
    let without = workdirs(None, calls()).await;
    assert_eq!(
        without,
        [Value::Null, Value::Null, json!("/other"), Value::Null]
    );
}
