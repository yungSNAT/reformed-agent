// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::stream::BoxStream;
use futures::StreamExt;
use hermes_core::{
    AgentError, FunctionCall, JsonSchema, LlmProvider, LlmResponse, Message, StreamChunk, ToolCall,
    ToolSchema,
};

use super::contextlattice_checkpoint::{
    clear_all_backoff_for_test, connect_timeout_for, is_endpoint_in_backoff,
    record_endpoint_unreachable, BACKOFF_TTL_FOR_TEST, MAX_BACKOFF_FOR_TEST,
};
use super::tests::env_test_lock;
use super::{
    compaction_governance_mode_runtime, route_learning_state_path, write_contextlattice_checkpoint,
    AgentConfig, AgentLoop, CheapModelRouteConfig, CompactionGovernanceMode,
    SmartModelRoutingConfig, ToolRegistry,
};

struct GuardEnv {
    key: &'static str,
    prev: Option<String>,
}

impl GuardEnv {
    fn set(key: &'static str, val: &str) -> Self {
        let prev = std::env::var(key).ok();
        std::env::set_var(key, val);
        Self { key, prev }
    }

    fn remove(key: &'static str) -> Self {
        let prev = std::env::var(key).ok();
        std::env::remove_var(key);
        Self { key, prev }
    }
}

impl Drop for GuardEnv {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}

pub(super) struct MultiTurnProvider {
    tool_turns: usize,
    seen: AtomicUsize,
}

impl MultiTurnProvider {
    pub(super) fn new(tool_turns: usize) -> Self {
        Self {
            tool_turns,
            seen: AtomicUsize::new(0),
        }
    }
}

#[async_trait::async_trait]
impl LlmProvider for MultiTurnProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        let n = self.seen.fetch_add(1, Ordering::SeqCst);
        if n < self.tool_turns {
            Ok(LlmResponse {
                message: Message::assistant_with_tool_calls(
                    None,
                    vec![ToolCall {
                        id: format!("c{n}"),
                        function: FunctionCall {
                            name: "noop".to_string(),
                            arguments: "{}".to_string(),
                        },
                        extra_content: None,
                    }],
                ),
                usage: None,
                model: "openai:gpt-5.5".into(),
                finish_reason: Some("tool_calls".into()),
            })
        } else {
            Ok(LlmResponse {
                message: Message::assistant("done"),
                usage: None,
                model: "openai:gpt-5.5".into(),
                finish_reason: Some("stop".into()),
            })
        }
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        futures::stream::empty().boxed()
    }
}

pub(super) fn noop_registry() -> Arc<ToolRegistry> {
    let mut reg = ToolRegistry::new();
    reg.register(
        "noop",
        ToolSchema::new("noop", "No-op tool", JsonSchema::new("object")),
        Arc::new(|_| Ok("ok".to_string())),
    );
    Arc::new(reg)
}

pub(super) fn base_run_config(home: &std::path::Path, smart_routing: bool) -> AgentConfig {
    let mut cfg = AgentConfig {
        max_turns: 10,
        model: "openai:gpt-5.5".into(),
        provider: Some("openai".into()),
        hermes_home: Some(home.to_string_lossy().into_owned()),
        stored_system_prompt: Some("test system".into()),
        skip_memory: true,
        skip_context_files: true,
        skip_context_references: true,
        code_index_enabled: false,
        lsp_context_enabled: false,
        background_review_enabled: false,
        background_review_metrics_enabled: false,
        checkpoint_interval_turns: 0,
        ..AgentConfig::default()
    };
    if smart_routing {
        cfg.smart_model_routing = SmartModelRoutingConfig {
            enabled: true,
            max_simple_chars: 1,
            max_simple_words: 1,
            cheap_model: Some(CheapModelRouteConfig {
                provider: Some("openai".into()),
                model: Some("gpt-4o-mini".into()),
                base_url: None,
                api_key_env: None,
            }),
        };
    }
    cfg
}

#[test]
fn route_learning_skips_disk_writes_when_smart_routing_disabled() {
    let _lock = env_test_lock();
    let _rl = GuardEnv::set("HERMES_SMART_ROUTING_LEARNING_ENABLED", "1");
    let _replay = GuardEnv::remove("HERMES_REPLAY_ENABLED");
    let home = tempfile::tempdir().expect("tempdir");
    let cfg = base_run_config(home.path(), false);
    let path = route_learning_state_path(&cfg);
    let agent = AgentLoop::new(cfg, noop_registry(), Arc::new(MultiTurnProvider::new(3)));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    rt.block_on(async {
        let res = agent
            .run(vec![Message::user("hello world")], None)
            .await
            .expect("run");
        assert_eq!(res.total_turns, 4);
        assert!(!path.exists());

        let guard = agent.begin_route_learning_run();
        agent.save_route_learning_state(&HashMap::new());
        drop(guard);
        agent.flush_route_learning_if_dirty().await;
        assert!(!path.exists());
    });
}

#[test]
fn route_learning_defers_mid_run_and_flushes_once_at_run_end_with_replay() {
    let _lock = env_test_lock();
    let _rl = GuardEnv::set("HERMES_SMART_ROUTING_LEARNING_ENABLED", "1");
    let _replay = GuardEnv::set("HERMES_REPLAY_ENABLED", "1");
    let home = tempfile::tempdir().expect("tempdir");
    let cfg = base_run_config(home.path(), true);
    let path = route_learning_state_path(&cfg);
    let agent = AgentLoop::new(
        cfg.clone(),
        noop_registry(),
        Arc::new(MultiTurnProvider::new(3)),
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    rt.block_on(async {
        let res = agent
            .run(vec![Message::user("hello world")], None)
            .await
            .expect("run");
        assert_eq!(res.total_turns, 4);
        assert!(path.exists());
    });

    let reloaded = AgentLoop::new(cfg, noop_registry(), Arc::new(MultiTurnProvider::new(0)));
    let snap = reloaded.route_learning_snapshot(None, Some("openai:gpt-5.5"));
    assert_eq!(snap["stats"]["samples"], 4);
}

#[test]
fn contextlattice_governance_defaults_off_when_unconfigured_and_advisory_when_configured() {
    let _lock = env_test_lock();
    let _gov = GuardEnv::remove("HERMES_CONTEXTLATTICE_COMPACTION_GOVERNANCE");
    let _en = GuardEnv::remove("HERMES_ENABLE_CONTEXTLATTICE");
    let _u1 = GuardEnv::remove("CONTEXTLATTICE_ORCHESTRATOR_URL");
    let _u2 = GuardEnv::remove("MEMMCP_ORCHESTRATOR_URL");
    assert_eq!(
        compaction_governance_mode_runtime(),
        CompactionGovernanceMode::Off
    );

    {
        let _e = GuardEnv::set("HERMES_ENABLE_CONTEXTLATTICE", "1");
        assert_eq!(
            compaction_governance_mode_runtime(),
            CompactionGovernanceMode::Advisory
        );
    }
    {
        let _u = GuardEnv::set("CONTEXTLATTICE_ORCHESTRATOR_URL", "http://127.0.0.1:8075");
        assert_eq!(
            compaction_governance_mode_runtime(),
            CompactionGovernanceMode::Advisory
        );
    }
    {
        let _u = GuardEnv::set("MEMMCP_ORCHESTRATOR_URL", "http://127.0.0.1:8075");
        assert_eq!(
            compaction_governance_mode_runtime(),
            CompactionGovernanceMode::Advisory
        );
    }
    {
        let _g = GuardEnv::set("HERMES_CONTEXTLATTICE_COMPACTION_GOVERNANCE", "enforce");
        assert_eq!(
            compaction_governance_mode_runtime(),
            CompactionGovernanceMode::Enforce
        );
    }
}

#[test]
fn contextlattice_connect_timeout_and_backoff_cut_closed_port_stalls() {
    let _lock = env_test_lock();
    clear_all_backoff_for_test();
    assert_eq!(
        connect_timeout_for("http://127.0.0.1:8075", Duration::from_secs(10)),
        Duration::from_millis(150)
    );
    assert_eq!(
        connect_timeout_for("https://example.invalid", Duration::from_secs(10)),
        Duration::from_secs(3)
    );

    let now = Instant::now();
    for i in 0..=MAX_BACKOFF_FOR_TEST {
        record_endpoint_unreachable(&format!("http://127.0.0.1:{}", 20_000 + i), now);
    }
    let last_url = format!("http://127.0.0.1:{}", 20_000 + MAX_BACKOFF_FOR_TEST);
    assert!(is_endpoint_in_backoff(&last_url, now));
    assert!(!is_endpoint_in_backoff(
        &last_url,
        now + BACKOFF_TTL_FOR_TEST
    ));
    assert!(!is_endpoint_in_backoff(
        &last_url,
        now + BACKOFF_TTL_FOR_TEST
    ));

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let closed_addr = listener.local_addr().expect("addr");
    drop(listener);
    let _url = GuardEnv::set(
        "CONTEXTLATTICE_ORCHESTRATOR_URL",
        &format!("http://{closed_addr}"),
    );
    let _key = GuardEnv::remove("CONTEXTLATTICE_API_KEY");
    let _timeout = GuardEnv::set("HERMES_CONTEXTLATTICE_TIMEOUT_SECS", "5");

    let t0 = Instant::now();
    assert!(write_contextlattice_checkpoint("t", "f", "c").is_err());
    assert!(t0.elapsed().as_millis() < 800);

    let t1 = Instant::now();
    let second = write_contextlattice_checkpoint("t", "f", "c");
    assert!(second.unwrap_err().contains("backoff active"));
    assert!(t1.elapsed().as_millis() < 50);
    clear_all_backoff_for_test();
}
