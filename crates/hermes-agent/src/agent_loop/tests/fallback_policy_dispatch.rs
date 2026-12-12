use std::sync::atomic::{AtomicUsize, Ordering};

use futures::stream::BoxStream;
use hermes_core::JsonSchema;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::fallback::{
    FallbackCandidate, FallbackCandidateSource, FallbackPolicy, FallbackRequestRequirements,
    FreeTierPolicy, ModelCapabilityProfile, StaticCapabilityLookup, UnknownCapabilityPolicy,
};
use crate::provider::ACP_MULTIMODAL_PREFIX;

struct ScriptedProvider {
    seen_models: Arc<Mutex<Vec<String>>>,
    seen_tools: Arc<Mutex<Vec<usize>>>,
    outcomes: Mutex<VecDeque<Result<hermes_core::LlmResponse, AgentError>>>,
    on_call: Option<Arc<dyn Fn(usize) + Send + Sync>>,
    calls: AtomicUsize,
}

impl ScriptedProvider {
    fn new(outcomes: Vec<Result<hermes_core::LlmResponse, AgentError>>) -> Self {
        Self {
            seen_models: Arc::new(Mutex::new(Vec::new())),
            seen_tools: Arc::new(Mutex::new(Vec::new())),
            outcomes: Mutex::new(outcomes.into()),
            on_call: None,
            calls: AtomicUsize::new(0),
        }
    }

    fn with_on_call(mut self, hook: impl Fn(usize) + Send + Sync + 'static) -> Self {
        self.on_call = Some(Arc::new(hook));
        self
    }

    fn models(&self) -> Vec<String> {
        self.seen_models.lock().unwrap().clone()
    }

    fn tool_counts(&self) -> Vec<usize> {
        self.seen_tools.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl LlmProvider for ScriptedProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen_models
            .lock()
            .unwrap()
            .push(model.unwrap_or_default().to_string());
        self.seen_tools.lock().unwrap().push(tools.len());
        if let Some(hook) = &self.on_call {
            hook(idx);
        }
        self.outcomes
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted outcome")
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

fn ok_reply(text: &str, model: &str) -> Result<hermes_core::LlmResponse, AgentError> {
    Ok(hermes_core::LlmResponse {
        message: Message::assistant(text),
        usage: Some(UsageStats {
            prompt_tokens: 20,
            completion_tokens: 10,
            total_tokens: 30,
            ..UsageStats::default()
        }),
        model: model.to_string(),
        finish_reason: Some("stop".to_string()),
    })
}

fn openai_ok_body(text: &str, model: &str) -> serde_json::Value {
    json!({
        "id": "cmpl-fixture",
        "model": model,
        "choices": [{
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 12, "completion_tokens": 6, "total_tokens": 18}
    })
}

fn sample_tool_schema() -> ToolSchema {
    ToolSchema::new("search_docs", "Search docs", JsonSchema::new("object"))
}

fn run_async<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(future)
}

fn text_ctx() -> ContextManager {
    let mut ctx = ContextManager::new(1000);
    ctx.add_message(Message::user("hello"));
    ctx
}

fn image_ctx() -> ContextManager {
    let mut ctx = ContextManager::new(1000);
    let mut msg = Message::user("describe this");
    msg.anthropic_content_blocks = Some(vec![json!({"type": "image", "source": {}})]);
    ctx.add_message(msg);
    ctx
}

fn make_rate_limit_agent(
    fallback: &str,
    outcomes: Vec<Result<hermes_core::LlmResponse, AgentError>>,
    lookup: Option<Arc<dyn crate::fallback::ModelCapabilityLookup>>,
) -> (AgentLoop, Arc<ScriptedProvider>) {
    let mut cfg = AgentConfig {
        model: "openai:gpt-5.4".into(),
        provider: Some("openai".into()),
        ..AgentConfig::default()
    };
    cfg.retry.max_retries = 1;
    cfg.retry.base_delay_ms = 0;
    cfg.retry.max_delay_ms = 0;
    cfg.retry.fallback_models = vec![fallback.to_string()];
    let provider = Arc::new(ScriptedProvider::new(outcomes));
    let mut agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), provider.clone())
        .with_primary_credential_pool(Arc::new(CredentialPool::single("k1")));
    if let Some(l) = lookup {
        agent = agent.with_fallback_capability_lookup(l);
    }
    (agent, provider)
}

async fn mount_cross_provider_servers() -> (MockServer, MockServer) {
    let primary_srv = MockServer::start().await;
    let backup_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer primary-key-only"))
        .respond_with(ResponseTemplate::new(503).set_body_string("primary unavailable"))
        .expect(1)
        .mount(&primary_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer deepseek-own-key"))
        .respond_with(|req: &Request| {
            let body: Value = req.body_json().unwrap();
            assert_eq!(body["model"], "deepseek-chat");
            ResponseTemplate::new(200)
                .set_body_json(openai_ok_body("from-deepseek-backup", "deepseek-chat"))
        })
        .expect(1)
        .mount(&backup_srv)
        .await;
    (primary_srv, backup_srv)
}

fn build_cross_provider_agent(
    home: &std::path::Path,
    primary_uri: &str,
    anth_uri: &str,
    backup_uri: &str,
) -> AgentLoop {
    let mut cfg = AgentConfig {
        model: "openai:gpt-5.4".into(),
        provider: Some("openai".into()),
        hermes_home: Some(home.to_string_lossy().into_owned()),
        isolated: true,
        code_index_enabled: false,
        ..AgentConfig::default()
    };
    cfg.retry.max_retries = 0;
    cfg.retry.fallback_models = vec![
        "anthropic:claude-sonnet-4-6".into(),
        "deepseek:deepseek-chat".into(),
    ];
    cfg.runtime_providers.insert(
        "anthropic".into(),
        RuntimeProviderConfig {
            base_url: Some(anth_uri.to_string()),
            request_timeout_seconds: Some(5.0),
            ..RuntimeProviderConfig::default()
        },
    );
    cfg.runtime_providers.insert(
        "deepseek".into(),
        RuntimeProviderConfig {
            api_key: Some("deepseek-own-key".into()),
            base_url: Some(format!("{backup_uri}/v1")),
            request_timeout_seconds: Some(5.0),
            ..RuntimeProviderConfig::default()
        },
    );
    let primary = Arc::new(
        OpenAiProvider::new("primary-key-only")
            .with_base_url(format!("{primary_uri}/v1"))
            .with_optional_request_timeout_seconds(Some(5.0)),
    );
    AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), primary)
}

#[test]
fn cross_provider_fallback_dispatches_via_candidate_runtime_and_credentials() {
    let _lock = super::tests::env_test_lock();
    let _no_anth = super::tests::EnvVarGuard::remove("ANTHROPIC_API_KEY");
    let _no_anth_tok = super::tests::EnvVarGuard::remove("ANTHROPIC_TOKEN");
    let _no_claude_oauth = super::tests::EnvVarGuard::remove("CLAUDE_CODE_OAUTH_TOKEN");
    let _no_anth_url = super::tests::EnvVarGuard::remove("ANTHROPIC_BASE_URL");
    let _no_ds_key = super::tests::EnvVarGuard::remove("DEEPSEEK_API_KEY");
    let _no_ds_url = super::tests::EnvVarGuard::remove("DEEPSEEK_BASE_URL");
    run_async(async {
        let home = tempfile::tempdir().unwrap();
        let (primary_srv, backup_srv) = mount_cross_provider_servers().await;
        let anth_srv = MockServer::start().await;
        let agent = build_cross_provider_agent(
            home.path(),
            &primary_srv.uri(),
            &anth_srv.uri(),
            &backup_srv.uri(),
        );
        assert_eq!(*agent.fallback_policy(), FallbackPolicy::default());

        let resp = agent
            .call_llm_with_retry_inner(&text_ctx(), &[], None, None)
            .await
            .expect("deepseek fallback should recover");
        assert_eq!(resp.message.content.as_deref(), Some("from-deepseek-backup"));
        let primary_reqs = primary_srv.received_requests().await.unwrap();
        assert_eq!(primary_reqs.len(), 1);
        assert_eq!(
            primary_reqs[0].body_json::<Value>().unwrap()["model"],
            "gpt-5.4"
        );
        backup_srv.verify().await;
    });
}

#[tokio::test]
async fn policy_order_list_singleton_dynamic_and_no_unconditional_openai_degrade() {
    let mut nous_cfg = AgentConfig {
        model: "nous:primary-model".into(),
        provider: Some("nous".into()),
        ..AgentConfig::default()
    };
    nous_cfg.retry.max_retries = 0;
    let nous_provider = Arc::new(ScriptedProvider::new(vec![Err(AgentError::LlmApi(
        "503 nous down".into(),
    ))]));
    let nous_agent = AgentLoop::new(nous_cfg, Arc::new(ToolRegistry::new()), nous_provider.clone());
    assert!(nous_agent
        .call_llm_with_retry_inner(&text_ctx(), &[], None, None)
        .await
        .is_err());
    assert_eq!(nous_provider.models(), vec!["primary-model"]);
}

#[tokio::test]
async fn openai_fallback_preserves_list_singleton_dynamic_order_and_dedup() {
    let mut oa_cfg = AgentConfig {
        model: "openai:gpt-5.4".into(),
        provider: Some("openai".into()),
        ..AgentConfig::default()
    };
    oa_cfg.retry.max_retries = 0;
    oa_cfg.retry.fallback_models = vec!["openai:gpt-5.4-mini".into(), "OPENAI:GPT-5.4-MINI".into()];
    oa_cfg.retry.fallback_model = Some("openai:gpt-5-mini".into());
    let oa_provider = Arc::new(ScriptedProvider::new(vec![
        Err(AgentError::LlmApi("503 primary".into())),
        Err(AgentError::LlmApi("503 list".into())),
        Err(AgentError::LlmApi("503 singleton".into())),
        ok_reply("dynamic-ok", "gpt-4o-mini"),
    ]));
    assert!(oa_provider
        .chat_completion_stream(&[], &[], None, None, None, None)
        .next()
        .await
        .is_none());
    let oa_agent = AgentLoop::new(oa_cfg, Arc::new(ToolRegistry::new()), oa_provider.clone());
    let resp = oa_agent
        .call_llm_with_retry_inner(&text_ctx(), &[], None, None)
        .await
        .unwrap();
    assert_eq!(resp.message.content.as_deref(), Some("dynamic-ok"));
    assert_eq!(
        oa_provider.models(),
        vec!["gpt-5.4", "gpt-5.4-mini", "gpt-5-mini", "gpt-4o-mini"]
    );
}

#[tokio::test]
async fn rate_limit_eager_failover_checks_actual_image_parts() {
    let (img_agent, img_prov) = make_rate_limit_agent(
        "openai:qwen3-235b-a22b",
        vec![
            Err(AgentError::LlmApi("429 rate limit".into())),
            ok_reply("primary-retried", "gpt-5.4"),
        ],
        None,
    );
    let r = img_agent
        .call_llm_with_retry_inner(&image_ctx(), &[], None, None)
        .await
        .unwrap();
    assert_eq!(r.message.content.as_deref(), Some("primary-retried"));
    assert_eq!(img_prov.models(), vec!["gpt-5.4", "gpt-5.4"]);

    let (txt_agent, txt_prov) = make_rate_limit_agent(
        "openai:qwen3-235b-a22b",
        vec![
            Err(AgentError::LlmApi("429 rate limit".into())),
            ok_reply("eager-ok", "qwen3-235b-a22b"),
        ],
        None,
    );
    let r = txt_agent
        .call_llm_with_retry_inner(&text_ctx(), &[], None, None)
        .await
        .unwrap();
    assert_eq!(r.message.content.as_deref(), Some("eager-ok"));
    assert_eq!(txt_prov.models(), vec!["gpt-5.4", "qwen3-235b-a22b"]);
}

#[tokio::test]
async fn rate_limit_eager_failover_checks_actual_tool_schemas() {
    let lookup: Arc<dyn crate::fallback::ModelCapabilityLookup> = Arc::new(
        StaticCapabilityLookup::default().with_model(
            "no-tools-model",
            ModelCapabilityProfile {
                supports_tools: false,
                supports_vision: false,
            },
        ),
    );
    let (tool_agent, tool_prov) = make_rate_limit_agent(
        "openai:no-tools-model",
        vec![
            Err(AgentError::LlmApi("429 rate limit".into())),
            ok_reply("primary-tools-retried", "gpt-5.4"),
        ],
        Some(lookup.clone()),
    );
    let _ = tool_agent
        .call_llm_with_retry_inner(&text_ctx(), &[sample_tool_schema()], None, None)
        .await
        .unwrap();
    assert_eq!(tool_prov.models(), vec!["gpt-5.4", "gpt-5.4"]);

    let (plain_agent, plain_prov) = make_rate_limit_agent(
        "openai:no-tools-model",
        vec![
            Err(AgentError::LlmApi("429 rate limit".into())),
            ok_reply("no-tools-eager", "no-tools-model"),
        ],
        Some(lookup),
    );
    let _ = plain_agent
        .call_llm_with_retry_inner(&text_ctx(), &[], None, None)
        .await
        .unwrap();
    assert_eq!(plain_prov.models(), vec!["gpt-5.4", "no-tools-model"]);
}
