// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The profile's cloud rule, `safety.cloud_escalation`, is read again for each scheduled job, whilst
//! the provider was built when the program started. One test, as it sets the environment of this
//! process.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use hermes_agent::agent_loop::ToolRegistry;
use hermes_agent::local_policy::CloudEscalationPolicy::{self, Allow, Never};
use hermes_core::traits::tool_call_forbids_cloud;
use hermes_core::{
    AgentError, FunctionCall, JsonSchema, LlmProvider, LlmResponse, Message, StreamChunk, ToolCall,
    ToolSchema,
};
use hermes_cron::{CronJob, CronJobOwner, CronRunner};

const TOOL: &str = "read_file";

/// Counts its calls. The first one asks for the tool, the next one ends the job.
#[derive(Default)]
struct Counted(AtomicUsize);

#[async_trait::async_trait]
impl LlmProvider for Counted {
    async fn chat_completion(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        let message = if self.0.fetch_add(1, Ordering::SeqCst) > 0 {
            Message::assistant("done")
        } else {
            let function = FunctionCall {
                name: TOOL.into(),
                arguments: "{}".into(),
            };
            let call = ToolCall {
                id: "call".into(),
                function,
                extra_content: None,
            };
            Message::assistant_with_tool_calls(None, vec![call])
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
        _: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(futures::stream::empty())
    }
}

/// How many calls a job makes when `settings` are in force and the provider was built under
/// `built`, whether each tool call was told that the cloud is forbidden, and why the job failed.
async fn run(
    home: &std::path::Path,
    built: CloudEscalationPolicy,
    settings: &str,
) -> (usize, Vec<bool>, String) {
    std::fs::write(home.join("config.yaml"), settings).unwrap();
    let provider = Arc::new(Counted::default());
    let told = Arc::new(Mutex::new(Vec::new()));
    let mut tools = ToolRegistry::new();
    let seen = told.clone();
    tools.register(
        TOOL,
        ToolSchema::new(TOOL, "Reads a file.", JsonSchema::new("object")),
        Arc::new(move |_| {
            seen.lock().unwrap().push(tool_call_forbids_cloud());
            Ok("a note".into())
        }),
    );
    let runner = CronRunner::new(provider.clone(), Arc::new(tools)).with_provider_rule(built);
    let owner = CronJobOwner::local_cli(vec![TOOL.into()]);
    let job = CronJob::new("* * * * *", "summarise my notes").with_owner(owner);
    let failure = runner.run_job(&job).await.err();
    let told = told.lock().unwrap().clone();
    (
        provider.0.load(Ordering::SeqCst),
        told,
        failure.map(|err| err.to_string()).unwrap_or_default(),
    )
}

#[tokio::test]
async fn a_job_sends_nothing_once_the_profile_forbids_the_cloud_or_cannot_be_read() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HERMES_HOME", home.path());
    std::env::set_var("HERMES_MANAGED_DIR", home.path().join("managed"));
    std::env::remove_var("HERMES_CLOUD_ESCALATION");

    let never = "safety: {cloud_escalation: never}\n";
    let broken = "safety: {cloud_escalation: allow\n";
    let unloadable = "terminal: {backend: absent}\n";
    let mut failures = Vec::new();
    for (built, settings, calls, told) in [
        (Allow, "", 2, ""),
        (Allow, "safety: {cloud_escalation: allow}\n", 2, ""),
        (Allow, never, 0, "Restart"),
        (
            Allow,
            "safety: {cloud_escalation: sometimes}\n",
            0,
            "sometimes",
        ),
        (Allow, broken, 0, "config.yaml"),
        (Allow, unloadable, 0, "absent"),
        (Never, never, 2, ""),
        (Never, broken, 0, "config.yaml"),
    ] {
        let (sent, marks, failure) = run(home.path(), built, settings).await;
        let expected = if calls == 0 {
            vec![]
        } else {
            vec![built == Never]
        };
        let as_expected = sent == calls && marks == expected;
        if !as_expected || failure.is_empty() != told.is_empty() || !failure.contains(told) {
            failures.push(format!(
                "{built:?}, {settings:?}: {sent} calls, {marks:?}, {failure:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
