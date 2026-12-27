// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! HTTP and WebSocket API server for Hermes.
//!
//! Environment (see also `security` module):
//! - `HERMES_HTTP_MAX_BODY_BYTES` — max JSON body size for POST routes (default 2 MiB).
//!
//! Policy HTTP routes are intentionally omitted (Hermes Python does not expose them).

use hermes_core::sync::MutexExt;
pub mod dashboard_basic;
pub mod dashboard_oidc;
mod security;
pub use security::HttpSecurity;

pub use security::parse_allowed_ips;
pub use security::PolicyGuardConfig;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path as FsPath;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use axum::extract::ws::{Message as WsMessage, WebSocket};
use axum::extract::{Path, State, WebSocketUpgrade};
use axum::http::header;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use hermes_agent::agent_loop::ToolRegistry as AgentToolRegistry;
use hermes_agent::local_policy::{config_for_home, CloudEscalationPolicy};
use hermes_agent::provider_profiles::{is_minimax, resolve_api_key_literal_or_env_ref};
use hermes_agent::session_persistence::{persist_gateway_result, SessionPersistence};
use hermes_agent::smart_model_routing::ApiMode;
use hermes_agent::{
    build_auxiliary_client_with_main_runtime, build_auxiliary_client_with_provider,
    run_oneshot_with_client, AgentConfig, AgentLoop, AuxiliaryClient, AuxiliaryConfig,
    AuxiliaryMainRuntime, OneShotError, OneShotRequest,
};
use hermes_config::managed_policy::{load_managed_policy, ManagedPolicy, ManagedPolicyError};
use hermes_config::GatewayConfig;
use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};
use hermes_core::{AgentError, LlmProvider, Message, MessageRole, StreamChunk};
use hermes_gateway::gateway::{GatewayConfig as RuntimeGatewayConfig, IncomingMessage};
use hermes_gateway::{DmManager, Gateway, GatewayRuntimeContext, SessionManager};
use hermes_provider_runtime::{
    active_llm_provider_config, build_provider as build_runtime_provider,
    provider_runtime_diagnostic, resolve_provider_and_model, select_startup_model_with_fallback,
    validate_cloud_escalation, validate_zdr_provider, ProviderRuntimeDiagnostic, ZdrPolicy,
};
use hermes_tools::ToolRegistry;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const HTTP_PLATFORM: &str = "http";
const SESSION_KEY_HEADER: &str = "x-hermes-session-key";
#[derive(Clone, Default)]
pub struct ChatOutboundBuffer {
    inner: Arc<Mutex<HashMap<String, Vec<String>>>>,
}

impl ChatOutboundBuffer {
    pub fn clear_chat(&self, chat_id: &str) {
        let mut g = self.inner.lock_or_recover();
        g.remove(chat_id);
    }

    pub fn drain_chat(&self, chat_id: &str) -> Vec<String> {
        let mut g = self.inner.lock_or_recover();
        g.remove(chat_id).unwrap_or_default()
    }
}

struct HttpPlatformAdapter {
    buf: ChatOutboundBuffer,
}

#[async_trait]
impl PlatformAdapter for HttpPlatformAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        Ok(())
    }

    async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        _parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        self.buf
            .inner
            .lock_or_recover()
            .entry(chat_id.to_string())
            .or_default()
            .push(text.to_string());
        Ok(())
    }

    async fn edit_message(
        &self,
        _chat_id: &str,
        _message_id: &str,
        _text: &str,
    ) -> Result<(), GatewayError> {
        Ok(())
    }

    async fn send_file(
        &self,
        _chat_id: &str,
        _file_path: &str,
        _caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        Ok(())
    }

    fn is_running(&self) -> bool {
        true
    }

    fn platform_name(&self) -> &str {
        HTTP_PLATFORM
    }
}

#[derive(Clone)]
pub struct HttpServerState {
    pub config: Arc<GatewayConfig>,
    pub tool_registry: Arc<ToolRegistry>,
    gateway: Arc<Gateway>,
    outbound: ChatOutboundBuffer,
    workspace_root: PathBuf,
}

impl HttpServerState {
    /// Restrict workspace-inspecting RPC `cwd` parameters to `root`.
    pub fn with_workspace_root(mut self, root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        self.workspace_root = std::fs::canonicalize(&root).unwrap_or(root);
        self
    }

    pub async fn build(config: GatewayConfig) -> Result<Self, AgentError> {
        run_sessions_db_auto_maintenance(&config);
        let runtime_gateway_config = RuntimeGatewayConfig {
            streaming_enabled: config.streaming.enabled,
            display: config.display.clone(),
            service_tier: config.agent.normalized_service_tier(),
            ..RuntimeGatewayConfig::default()
        };
        let session_manager = Arc::new(SessionManager::new(config.session.clone()));
        let gateway = Arc::new(Gateway::new(
            session_manager,
            DmManager::with_ignore_behavior(),
            runtime_gateway_config,
        ));

        let outbound = ChatOutboundBuffer::default();
        let adapter = Arc::new(HttpPlatformAdapter {
            buf: outbound.clone(),
        });
        gateway.register_adapter(HTTP_PLATFORM, adapter).await;

        let tool_registry = Arc::new(ToolRegistry::new());
        let agent_tools = Arc::new(bridge_tool_registry(&tool_registry));
        let config_arc = Arc::new(config.clone());
        let config_arc_stream = config_arc.clone();
        let agent_tools_stream = agent_tools.clone();

        gateway
            .set_message_handler_with_context(Arc::new(move |messages, ctx| {
                let config = config_arc.clone();
                let agent_tools = agent_tools.clone();
                Box::pin(async move {
                    let agent = build_agent_for_gateway_context(config.as_ref(), &ctx, agent_tools);
                    let result = agent.run(messages, None).await;
                    finish_gateway_run(&config, &ctx, &agent, result)
                })
            }))
            .await;

        gateway
            .set_streaming_handler_with_context(Arc::new(move |messages, ctx, on_chunk| {
                let config = config_arc_stream.clone();
                let agent_tools = agent_tools_stream.clone();
                Box::pin(async move {
                    let agent = build_agent_for_gateway_context(config.as_ref(), &ctx, agent_tools);
                    let emit = on_chunk.clone();
                    let ui_state = Arc::new(Mutex::new((false, false))); // (muted, needs_break)
                    let ui_state_cb = ui_state.clone();
                    let stream_cb: Box<dyn Fn(StreamChunk) + Send + Sync> =
                        Box::new(move |chunk: StreamChunk| {
                            handle_stream_chunk(chunk, &ui_state_cb, emit.as_ref());
                        });

                    let result = agent.run_stream(messages, None, Some(stream_cb)).await;
                    finish_gateway_run(&config, &ctx, &agent, result)
                })
            }))
            .await;

        gateway
            .start_all()
            .await
            .map_err(|e| AgentError::Io(e.to_string()))?;

        let root = std::env::var_os("HERMES_HTTP_WORKSPACE_ROOT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let workspace_root = std::fs::canonicalize(&root).unwrap_or(root);

        Ok(Self {
            config: Arc::new(config),
            tool_registry,
            gateway,
            outbound,
            workspace_root,
        })
    }
}

fn handle_stream_chunk(
    chunk: StreamChunk,
    ui_state: &Mutex<(bool, bool)>,
    emit: &(impl Fn(String) + ?Sized),
) {
    let Some(delta) = chunk.delta else {
        return;
    };
    if let Some(extra) = delta.extra.as_ref() {
        if let Some(control) = extra.get("control").and_then(|v| v.as_str()) {
            let mut st = ui_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match control {
                "mute_post_response" => {
                    st.0 = extra
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                }
                "stream_break" => {
                    st.1 = true;
                }
                _ => {}
            }
        }
    }
    if let Some(text) = delta.content {
        {
            let mut st = ui_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.0 {
                return;
            }
            if st.1 {
                emit("\n\n".to_string());
                st.1 = false;
            }
        }
        emit(text);
    }
}

fn run_sessions_db_auto_maintenance(config: &GatewayConfig) {
    if !config.sessions.auto_prune {
        return;
    }
    let home = config
        .home_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(hermes_config::hermes_home);
    let sp = SessionPersistence::new(home);
    let result = sp.maybe_auto_prune_and_vacuum(
        config.sessions.retention_days,
        config.sessions.min_interval_hours,
        config.sessions.vacuum_after_prune,
    );
    if let Some(err) = result.error {
        tracing::debug!("sessions db auto-maintenance skipped: {}", err);
    } else if !result.skipped && result.pruned > 0 {
        let suffix = if result.vacuumed { " + vacuum" } else { "" };
        tracing::info!(
            "sessions db auto-maintenance pruned {} session(s){suffix}",
            result.pruned,
        );
    }
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub timestamp: String,
}

#[derive(Debug, Deserialize)]
pub struct SendMessageRequest {
    pub text: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub personality: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SendMessageResponse {
    pub session_id: String,
    pub reply: String,
    pub message_count: usize,
}

#[derive(Debug, Deserialize)]
pub struct CommandRequest {
    pub command: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CommandResponse {
    pub accepted: bool,
    pub output: String,
}

fn default_rpc_params() -> Value {
    Value::Object(Map::new())
}

#[derive(Debug, Deserialize)]
pub struct RpcRequest {
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default = "default_rpc_params")]
    pub params: Value,
}

#[derive(Debug, Serialize)]
pub struct RpcErrorBody {
    pub code: i64,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct RpcResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcErrorBody>,
}

fn max_request_body_bytes() -> usize {
    const DEFAULT: usize = 2 * 1024 * 1024;
    std::env::var("HERMES_HTTP_MAX_BODY_BYTES")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT)
}

#[derive(Clone)]
struct WsContext {
    security: Arc<security::HttpSecurity>,
    rate: Arc<security::RateLimiter>,
    max_body_bytes: usize,
}

fn build_cors_layer(allowed_origins: &[String]) -> tower_http::cors::CorsLayer {
    let layer = tower_http::cors::CorsLayer::new()
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::HeaderName::from_static(SESSION_KEY_HEADER),
        ]);
    if allowed_origins.is_empty() {
        return layer;
    }
    let values: Vec<header::HeaderValue> = allowed_origins
        .iter()
        .filter_map(|origin| security::parse_allowed_origin(origin))
        .filter_map(|origin| header::HeaderValue::from_str(&origin).ok())
        .collect();
    if values.is_empty() {
        return layer;
    }
    layer.allow_origin(values)
}

pub fn router(state: HttpServerState) -> Router {
    router_with_security(state, security::HttpSecurity::from_env())
}

pub fn router_with_security(state: HttpServerState, security: security::HttpSecurity) -> Router {
    let security = Arc::new(security);
    let rate = Arc::new(security::RateLimiter::new(security.rate_limit_per_minute));
    let sec_guard = security.clone();
    let rate_guard = rate.clone();
    let body_limit = max_request_body_bytes();
    let cors = build_cors_layer(&security.allowed_origins);

    let ws_context = WsContext {
        security: security.clone(),
        rate: rate.clone(),
        max_body_bytes: body_limit,
    };

    Router::new()
        .route("/health", get(health))
        .route("/metrics", get(metrics_prometheus))
        .route("/auth/status", get(dashboard_basic::router_auth_status))
        .route(
            "/auth/logout",
            get(dashboard_basic::router_auth_logout).post(dashboard_basic::router_auth_logout),
        )
        .route(
            "/auth/password-login",
            post(dashboard_basic::password_login),
        )
        .route(
            "/auth/refresh",
            post(dashboard_basic::refresh_session_handler),
        )
        .route("/auth/oidc/login", get(dashboard_oidc::oidc_login))
        .route("/auth/oidc/callback", get(dashboard_oidc::oidc_callback))
        .route("/v1/sessions/{session_id}/messages", post(send_message))
        .route("/v1/commands", post(exec_command))
        .route("/v1/rpc", post(exec_rpc))
        .route("/v1/ws/{session_id}", get(ws_upgrade))
        .with_state(state)
        .layer(axum::Extension(security))
        .layer(axum::Extension(ws_context))
        .layer(middleware::from_fn(move |req, next| {
            let sec = sec_guard.clone();
            let rl = rate_guard.clone();
            async move { security::request_guard(sec, rl, req, next).await }
        }))
        .layer(tower_http::limit::RequestBodyLimitLayer::new(body_limit))
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .layer(cors)
}

pub async fn run_server(addr: SocketAddr, config: GatewayConfig) -> Result<(), AgentError> {
    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("hermes-http graceful shutdown");
    };
    run_server_with_shutdown(addr, config, shutdown).await
}

fn io_agent_error(err: std::io::Error) -> AgentError {
    AgentError::Io(err.to_string())
}

async fn run_server_with_shutdown<F>(
    addr: SocketAddr,
    config: GatewayConfig,
    shutdown: F,
) -> Result<(), AgentError>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let state = HttpServerState::build(config).await?;
    let app = router(state);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(io_agent_error)?;
    tracing::info!("hermes-http listening on {}", addr);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
    .map_err(io_agent_error)
}

async fn health() -> impl IntoResponse {
    Json(HealthResponse {
        status: "ok",
        timestamp: hermes_core::time::now_rfc3339(),
    })
}

async fn metrics_prometheus() -> impl IntoResponse {
    let content_type = "text/plain; version=0.0.4; charset=utf-8";
    (
        [(header::CONTENT_TYPE, content_type)],
        hermes_telemetry::http_prometheus_text(),
    )
}

fn http_user_id(explicit: Option<String>) -> String {
    explicit
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("HERMES_HTTP_USER_ID").ok())
        .unwrap_or_else(|| "http".to_string())
}

fn session_key_from_headers(headers: &HeaderMap) -> Option<String> {
    headers
        .get(SESSION_KEY_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
}

async fn send_message(
    Path(session_id): Path<String>,
    State(state): State<HttpServerState>,
    headers: HeaderMap,
    Json(req): Json<SendMessageRequest>,
) -> Result<Json<SendMessageResponse>, HttpError> {
    hermes_telemetry::record_http_request();
    let user_id = http_user_id(req.user_id.clone());
    let effective_session_id = session_key_from_headers(&headers).unwrap_or(session_id);

    if req.model.is_some() || req.provider.is_some() {
        let full = resolve_model(
            state.config.model.as_deref().unwrap_or("dynamic"),
            req.provider.as_deref(),
            req.model.as_deref(),
        );
        state
            .gateway
            .merge_request_runtime_overrides(
                HTTP_PLATFORM,
                &effective_session_id,
                &user_id,
                Some(full),
                None,
                req.personality.clone(),
            )
            .await;
    } else if req.personality.is_some() {
        state
            .gateway
            .merge_request_runtime_overrides(
                HTTP_PLATFORM,
                &effective_session_id,
                &user_id,
                None,
                None,
                req.personality.clone(),
            )
            .await;
    }

    state.outbound.clear_chat(&effective_session_id);
    let incoming = IncomingMessage {
        platform: HTTP_PLATFORM.to_string(),
        chat_id: effective_session_id.clone(),
        user_id,
        text: req.text,
        message_id: None,
        thread_id: None,
        is_dm: false,
    };

    state
        .gateway
        .route_message(&incoming)
        .await
        .map_err(|e| HttpError {
            status: StatusCode::BAD_GATEWAY,
            message: e.to_string(),
        })?;

    let parts = state.outbound.drain_chat(&effective_session_id);
    let reply = if parts.is_empty() {
        "(no gateway output)".to_string()
    } else {
        parts.join("\n")
    };

    let message_count = state
        .gateway
        .session_transcript_len(HTTP_PLATFORM, &effective_session_id, &incoming.user_id)
        .await;

    Ok(Json(SendMessageResponse {
        session_id: effective_session_id,
        reply,
        message_count,
    }))
}

async fn exec_command(
    State(state): State<HttpServerState>,
    headers: HeaderMap,
    Json(req): Json<CommandRequest>,
) -> Result<Json<CommandResponse>, HttpError> {
    hermes_telemetry::record_http_request();
    let trimmed = req.command.trim();
    if trimmed.is_empty() {
        return Ok(Json(CommandResponse {
            accepted: false,
            output: "empty command".to_string(),
        }));
    }

    let cmd = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{}", trimmed)
    };

    let session_id = session_key_from_headers(&headers).unwrap_or_else(|| {
        req.session_id
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "default".to_string())
    });
    let user_id = http_user_id(req.user_id.clone());

    state.outbound.clear_chat(&session_id);
    let incoming = IncomingMessage {
        platform: HTTP_PLATFORM.to_string(),
        chat_id: session_id,
        user_id,
        text: cmd,
        message_id: None,
        thread_id: None,
        is_dm: false,
    };

    state
        .gateway
        .route_message(&incoming)
        .await
        .map_err(|e| HttpError {
            status: StatusCode::BAD_GATEWAY,
            message: e.to_string(),
        })?;

    let chat_id = incoming.chat_id.clone();
    let parts = state.outbound.drain_chat(&chat_id);
    let output = if parts.is_empty() {
        "(no gateway output)".to_string()
    } else {
        parts.join("\n")
    };

    Ok(Json(CommandResponse {
        accepted: true,
        output,
    }))
}

fn rpc_ok(id: Option<Value>, result: Value) -> Json<RpcResponse> {
    Json(RpcResponse {
        id,
        result: Some(result),
        error: None,
    })
}

fn rpc_err(id: Option<Value>, code: i64, message: impl Into<String>) -> Json<RpcResponse> {
    Json(RpcResponse {
        id,
        result: None,
        error: Some(RpcErrorBody {
            code,
            message: message.into(),
        }),
    })
}

fn rpc_param_str(params: &Value, key: &str) -> Option<String> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn rpc_param_u32(params: &Value, key: &str, default: u32) -> u32 {
    params
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn rpc_param_f64(params: &Value, key: &str, default: Option<f64>) -> Option<f64> {
    match params.get(key) {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(raw)) => raw.trim().parse::<f64>().ok(),
        Some(Value::Null) | None => default,
        _ => default,
    }
}

fn rpc_param_variables(params: &Value) -> Map<String, Value> {
    params
        .get("variables")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn resolve_rpc_cwd(
    params: &Value,
    workspace_root: &std::path::Path,
) -> Result<PathBuf, &'static str> {
    let root =
        std::fs::canonicalize(workspace_root).map_err(|_| "workspace root is unavailable")?;
    let Some(raw) = rpc_param_str(params, "cwd") else {
        return Ok(root);
    };
    let text = raw.replace('/', "\\");
    if text.starts_with(r"\\.\")
        || text.starts_with(r"\??\")
        || text.starts_with(r"\\??\")
        || text.strip_prefix(r"\\?\").is_some_and(|rest| {
            !matches!(rest.as_bytes(), [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic())
        })
        || text.starts_with(r"\\") && !text.starts_with(r"\\?\")
    {
        return Err("cwd must stay within the configured workspace root");
    }
    let path = std::path::Path::new(&raw);
    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|_| "cwd must stay within the configured workspace root")?;
    if !canonical.starts_with(&root) {
        return Err("cwd must stay within the configured workspace root");
    }
    Ok(canonical)
}

fn rpc_harness_autonomy_payload(cwd: &std::path::Path) -> Value {
    hermes_tools::tools::harness_cockpit::harness_cockpit_action_snapshot("autonomy", Some(cwd))
        .expect("autonomy is a built-in cockpit action")
}

/// Whether the cloud and data retention limits, with those of the `managed` policy, let a turn use
/// `target`. A policy that cannot be read allows nothing.
fn turn_limits_allow(
    managed: Result<Option<ManagedPolicy>, ManagedPolicyError>,
    target: &ProviderRuntimeDiagnostic,
) -> bool {
    let Ok(managed) = managed else {
        return false;
    };
    let provider = target.requested_provider.as_str();
    let runtime = target.runtime_provider.as_str();
    let base_url = target.base_url.as_deref();
    let cloud = CloudEscalationPolicy::effective(CloudEscalationPolicy::Allow);
    let retention = ZdrPolicy::effective(managed.as_ref(), ZdrPolicy::Allow);
    validate_cloud_escalation(cloud, provider, runtime, base_url).is_ok()
        && validate_zdr_provider(retention, provider, runtime, base_url).is_ok()
}

/// The session's provider and model for helper calls. A MiniMax session also
/// brings the key and address saved in its entry, which a turn uses before any
/// environment variable, unless a limit would stop that turn.
fn main_runtime_from_model(
    config: &GatewayConfig,
    model: Option<String>,
) -> Option<AuxiliaryMainRuntime> {
    let model = model?;
    let (provider, model_part) = model.split_once(':')?;
    let provider = provider.trim();
    let model_part = model_part.trim();
    if provider.is_empty() || model_part.is_empty() {
        return None;
    }
    let target = provider_runtime_diagnostic(config, &model);
    let entry = if is_minimax(provider) && turn_limits_allow(load_managed_policy(), &target) {
        active_llm_provider_config(config, provider, &target.runtime_provider)
    } else {
        None
    };
    Some(AuxiliaryMainRuntime {
        base_url: entry.and_then(|entry| entry.base_url.clone()),
        api_key: entry
            .and_then(|entry| entry.api_key.as_deref())
            .and_then(resolve_api_key_literal_or_env_ref),
        api_key_env: entry.and_then(|entry| entry.api_key_env.clone()),
        ..AuxiliaryMainRuntime::new(provider, model_part)
    })
}

/// The client of a one-shot request. Where the cloud is forbidden it calls the main model alone,
/// as the other candidates are cloud providers named by keys in the environment.
fn oneshot_client(config: &GatewayConfig, model: Option<String>) -> AuxiliaryClient {
    let rule = CloudEscalationPolicy::from_config(config).unwrap_or(CloudEscalationPolicy::Never);
    let auxiliary = AuxiliaryConfig::default();
    if CloudEscalationPolicy::effective(rule).is_never() {
        let model = model.or_else(|| config.model.clone()).unwrap_or_default();
        let provider = build_provider(config, &model);
        let (_, model) = resolve_provider_and_model(config, &model);
        return build_auxiliary_client_with_provider(auxiliary, &model, provider);
    }
    build_auxiliary_client_with_main_runtime(auxiliary, main_runtime_from_model(config, model)).0
}

async fn exec_rpc(
    State(state): State<HttpServerState>,
    Json(req): Json<RpcRequest>,
) -> Json<RpcResponse> {
    hermes_telemetry::record_http_request();
    let RpcRequest { id, method, params } = req;
    let method = method.trim();
    match method {
        "project.facts" => {
            let cwd = match resolve_rpc_cwd(&params, &state.workspace_root) {
                Ok(cwd) => cwd,
                Err(msg) => return rpc_err(id, 4032, msg),
            };
            let facts = hermes_tools::tools::project_workspace::project_facts_snapshot_within(
                Some(&cwd),
                &state.workspace_root,
            );
            rpc_ok(id, serde_json::json!({ "facts": facts }))
        }
        "project.tree" => {
            let cwd = match resolve_rpc_cwd(&params, &state.workspace_root) {
                Ok(cwd) => cwd,
                Err(msg) => return rpc_err(id, 4032, msg),
            };
            let max_depth = rpc_param_u32(&params, "max_depth", 3) as usize;
            let max_entries = rpc_param_u32(&params, "max_entries", 200) as usize;
            let include_hidden = params
                .get("include_hidden")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let tree = hermes_tools::tools::project_workspace::project_tree_snapshot_within(
                Some(&cwd),
                &state.workspace_root,
                max_depth,
                max_entries,
                include_hidden,
            );
            rpc_ok(id, serde_json::json!({ "tree": tree }))
        }
        "verification.status" => {
            let cwd = match resolve_rpc_cwd(&params, &state.workspace_root) {
                Ok(cwd) => cwd,
                Err(msg) => return rpc_err(id, 4032, msg),
            };
            let session_id = rpc_param_str(&params, "session_id")
                .or_else(|| rpc_param_str(&params, "session_key"));
            let verification = hermes_tools::verification_evidence::verification_status_within(
                session_id.as_deref(),
                Some(&cwd),
                &state.workspace_root,
            );
            rpc_ok(id, serde_json::json!({ "verification": verification }))
        }
        "harness.autonomy" => {
            let cwd = match resolve_rpc_cwd(&params, &state.workspace_root) {
                Ok(cwd) => cwd,
                Err(msg) => return rpc_err(id, 4032, msg),
            };
            let payload = rpc_harness_autonomy_payload(&cwd);
            rpc_ok(id, serde_json::json!({ "autonomy": payload }))
        }
        "llm.oneshot" => {
            let template = rpc_param_str(&params, "template");
            let instructions = rpc_param_str(&params, "instructions").unwrap_or_default();
            let user_input = rpc_param_str(&params, "input")
                .or_else(|| rpc_param_str(&params, "user_input"))
                .unwrap_or_default();
            if template.is_none() && instructions.trim().is_empty() && user_input.trim().is_empty()
            {
                return rpc_err(
                    id,
                    4030,
                    "llm.oneshot requires a template or instructions/input",
                );
            }

            let session_id = rpc_param_str(&params, "session_id")
                .or_else(|| rpc_param_str(&params, "session_key"));
            let user_id = http_user_id(rpc_param_str(&params, "user_id"));
            let gateway = &state.gateway;
            let (model, home) = match session_id.as_deref() {
                Some(id) => (
                    gateway
                        .effective_model_for_session(HTTP_PLATFORM, id, &user_id)
                        .await,
                    gateway.home_for_session(HTTP_PLATFORM, id, &user_id).await,
                ),
                None => (state.config.model.clone(), None),
            };
            let config = config_for_home(&state.config, home.as_deref());
            let client = oneshot_client(&config, model);
            let request = OneShotRequest {
                instructions,
                user_input,
                template,
                variables: rpc_param_variables(&params),
                task: rpc_param_str(&params, "task").unwrap_or_else(|| "title".to_string()),
                max_tokens: rpc_param_u32(&params, "max_tokens", 1024),
                temperature: rpc_param_f64(&params, "temperature", Some(0.3)),
                timeout_secs: params
                    .get("timeout")
                    .and_then(Value::as_u64)
                    .filter(|value| *value > 0)
                    .or(Some(60)),
            };
            match run_oneshot_with_client(&client, request).await {
                Ok(text) => rpc_ok(id, serde_json::json!({ "text": text })),
                Err(OneShotError::UnknownTemplate(template)) => {
                    rpc_err(id, 4031, format!("unknown one-shot template: {template}"))
                }
                Err(err) => rpc_err(id, 5030, format!("one-shot generation failed: {err}")),
            }
        }
        _ => rpc_err(id, -32601, format!("unknown method: {method}")),
    }
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    Path(session_id): Path<String>,
    State(state): State<HttpServerState>,
    axum::Extension(ctx): axum::Extension<WsContext>,
    connect: Option<axum::Extension<axum::extract::ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Response {
    if !security::origin_allowed(&headers, &ctx.security.allowed_origins) {
        hermes_telemetry::record_http_reject();
        return (StatusCode::FORBIDDEN, "cross-origin WebSocket rejected").into_response();
    }
    let client_key = security::client_key_from_ip(connect.map(|axum::Extension(info)| info.0.ip()));
    let session_key_override = session_key_from_headers(&headers);
    let max_body_bytes = ctx.max_body_bytes;
    let rate = ctx.rate;
    ws.max_message_size(max_body_bytes)
        .max_frame_size(max_body_bytes)
        .on_upgrade(move |socket| {
            handle_ws(
                socket,
                state,
                rate,
                client_key,
                session_id,
                session_key_override,
            )
        })
}

async fn handle_ws(
    mut socket: WebSocket,
    state: HttpServerState,
    rate: Arc<security::RateLimiter>,
    client_key: String,
    session_id: String,
    session_key_override: Option<String>,
) {
    let effective_session_id = session_key_override.unwrap_or(session_id);
    let _ = socket
        .send(WsMessage::Text(
            format!("connected session={}", effective_session_id).into(),
        ))
        .await;
    while let Some(item) = socket.next().await {
        let Ok(msg) = item else {
            hermes_telemetry::record_http_reject();
            break;
        };
        match msg {
            WsMessage::Text(text) => {
                if !rate.allow(client_key.clone()).await {
                    hermes_telemetry::record_http_reject();
                    let _ = socket
                        .send(WsMessage::Text("rate limit exceeded".into()))
                        .await;
                    continue;
                }
                let parsed: Option<SendMessageRequest> = serde_json::from_str(&text).ok();
                let request = parsed.unwrap_or_else(|| SendMessageRequest {
                    text: text.to_string(),
                    model: None,
                    provider: None,
                    personality: None,
                    user_id: None,
                });
                let result = send_message(
                    Path(effective_session_id.clone()),
                    State(state.clone()),
                    HeaderMap::new(),
                    Json(request),
                )
                .await;
                match result {
                    Ok(Json(ok)) => {
                        let _ = socket.send(WsMessage::Text(ok.reply.into())).await;
                    }
                    Err(err) => {
                        let _ = socket.send(WsMessage::Text(err.to_string().into())).await;
                    }
                }
            }
            WsMessage::Binary(_) => {
                if !rate.allow(client_key.clone()).await {
                    hermes_telemetry::record_http_reject();
                    let _ = socket
                        .send(WsMessage::Text("rate limit exceeded".into()))
                        .await;
                }
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
}

#[derive(Debug)]
pub struct HttpError {
    pub status: StatusCode,
    pub message: String,
}

impl From<AgentError> for HttpError {
    fn from(value: AgentError) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: value.to_string(),
        }
    }
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.status, self.message)
    }
}

impl IntoResponse for HttpError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

fn parse_provider_api_mode(value: &str) -> Option<ApiMode> {
    match value.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "chat_completions" => Some(ApiMode::ChatCompletions),
        "anthropic_messages" => Some(ApiMode::AnthropicMessages),
        "codex_responses" => Some(ApiMode::CodexResponses),
        "bedrock_converse" => Some(ApiMode::BedrockConverse),
        _ => None,
    }
}

pub fn build_agent_config(config: &GatewayConfig, model: &str) -> AgentConfig {
    let provider_from_model = model.split_once(':').map(|(p, _)| p.to_string());
    let skip_context_files_env = std::env::var("HERMES_SKIP_CONTEXT_FILES")
        .ok()
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    AgentConfig {
        max_turns: config.max_turns,
        budget: config.budget.clone(),
        model: model.to_string(),
        system_prompt: config.system_prompt.clone(),
        personality: config.personality.clone(),
        hermes_home: config.home_dir.clone(),
        provider: provider_from_model,
        stream: config.streaming.enabled,
        stream_max_lifetime: config.agent.stream_max_lifetime,
        max_cost_usd: config
            .agent
            .max_session_cost_usd
            .filter(|cap| cap.is_finite() && *cap > 0.0),
        delegation_max_iterations: config.delegation.max_iterations,
        delegation_model: config
            .delegation
            .model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        delegation_provider: config
            .delegation
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        delegation_base_url: config
            .delegation
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        delegation_api_key: config
            .delegation
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        skip_context_files: config.agent.skip_context_files || skip_context_files_env,
        platform: Some("http".to_string()),
        skills_index_desc_limit: config.skills.index_desc_limit,
        pass_session_id: true,
        runtime_providers: config
            .llm_providers
            .iter()
            .map(|(name, cfg)| {
                (
                    name.clone(),
                    hermes_agent::agent_loop::RuntimeProviderConfig {
                        api_key: cfg.api_key.clone(),
                        api_key_env: cfg.api_key_env.clone(),
                        api_key_env_source: cfg.api_key_env_source.clone(),
                        base_url: cfg.base_url.clone(),
                        request_timeout_seconds: cfg.request_timeout_seconds,
                        api_mode: cfg.api_mode.as_deref().and_then(parse_provider_api_mode),
                        command: cfg.command.clone(),
                        args: cfg.args.clone(),
                        oauth_token_url: cfg.oauth_token_url.clone(),
                        oauth_client_id: cfg.oauth_client_id.clone(),
                    },
                )
            })
            .collect(),
        prefill_messages: hermes_config::load_prefill_messages(config),
        smart_model_routing: hermes_agent::agent_loop::SmartModelRoutingConfig {
            enabled: config.smart_model_routing.enabled,
            max_simple_chars: config.smart_model_routing.max_simple_chars,
            max_simple_words: config.smart_model_routing.max_simple_words,
            cheap_model: config.smart_model_routing.cheap_model.as_ref().map(|m| {
                hermes_agent::agent_loop::CheapModelRouteConfig {
                    provider: m.provider.clone(),
                    model: m.model.clone(),
                    base_url: m.base_url.clone(),
                    api_key_env: m.api_key_env.clone(),
                }
            }),
        },
        memory_nudge_interval: config.agent.memory_nudge_interval,
        skill_creation_nudge_interval: config.agent.skill_creation_nudge_interval,
        background_review_enabled: config.agent.background_review_enabled,
        code_index_enabled: config.agent.code_index_enabled,
        code_index_max_files: config.agent.code_index_max_files,
        code_index_max_symbols: config.agent.code_index_max_symbols,
        lsp_context_enabled: config.agent.lsp_context_enabled,
        lsp_context_max_chars: config.agent.lsp_context_max_chars,
        preflight_context_compress: config.agent.preflight_context_compress,
        prompt_profile: config.prompt.profile,
        harness_profile: config.harness.profile,
        turn_resource_meter: config.display.turn_resource_meter,
        prompt_caching: config.prompt_caching,
        cloud_escalation: CloudEscalationPolicy::from_config(config)
            .unwrap_or(CloudEscalationPolicy::Never),
        ..AgentConfig::default()
    }
}

pub fn bridge_tool_registry(tools: &ToolRegistry) -> AgentToolRegistry {
    let mut agent_registry = AgentToolRegistry::new();
    for schema in tools.get_definitions() {
        let name = schema.name.clone();
        let tools_clone = tools.clone();
        agent_registry.register(
            name.clone(),
            schema,
            Arc::new(
                move |params: Value| -> Result<String, hermes_core::ToolError> {
                    Ok(tools_clone.dispatch(&name, params))
                },
            ),
        );
    }
    agent_registry
}

pub fn build_provider(config: &GatewayConfig, model: &str) -> Arc<dyn LlmProvider> {
    build_runtime_provider(config, model)
}

fn resolve_model_for_gateway(default_model: &str, ctx: &GatewayRuntimeContext) -> String {
    if let Some(model) = &ctx.model {
        if model.contains(':') {
            return model.clone();
        }
        if let Some(provider) = &ctx.provider {
            return format!("{}:{}", provider, model);
        }
        return model.clone();
    }

    if let Some(provider) = &ctx.provider {
        if let Some((_, model_part)) = default_model.split_once(':') {
            return format!("{}:{}", provider, model_part);
        }
        return format!("{}:{}", provider, default_model);
    }

    default_model.to_string()
}

fn build_agent_for_gateway_context(
    config: &GatewayConfig,
    ctx: &GatewayRuntimeContext,
    agent_tools: Arc<hermes_agent::agent_loop::ToolRegistry>,
) -> AgentLoop {
    let config = &*config_for_home(config, ctx.home.as_deref());
    let effective_model =
        resolve_model_for_gateway(config.model.as_deref().unwrap_or("dynamic"), ctx);
    let effective_model =
        select_startup_model_with_fallback(config, &effective_model).selected_model;
    let provider = build_provider(config, &effective_model);
    let mut agent_config = build_agent_config(config, &effective_model);
    if let Some(personality) = ctx.personality.clone() {
        agent_config.personality = Some(personality);
    }
    if !ctx.session_key.trim().is_empty() {
        agent_config.session_id = Some(ctx.session_key.clone());
    }
    let home = ctx
        .home
        .as_deref()
        .or(config.home_dir.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(h) = home {
        let _ = AgentLoop::hydrate_stored_system_prompt_from_hermes_home(
            &mut agent_config,
            FsPath::new(h),
        );
    }
    let agent = AgentLoop::new(agent_config, agent_tools, provider).with_callbacks(
        hermes_agent::AgentCallbacks {
            on_step_complete: Some(Box::new(|_| hermes_telemetry::record_llm_request())),
            ..Default::default()
        },
    );
    let agent = hermes_agent::attach_discovered_memory(agent);
    agent.set_session_spent_usd(ctx.session_spent_usd());
    agent
}

fn finish_gateway_run(
    config: &GatewayConfig,
    ctx: &GatewayRuntimeContext,
    agent: &AgentLoop,
    result: Result<hermes_core::AgentResult, AgentError>,
) -> Result<String, GatewayError> {
    let result = result.map_err(|e| {
        hermes_telemetry::record_error();
        GatewayError::Platform(e.to_string())
    })?;
    ctx.add_session_spent_usd(result.session_cost_usd);
    let (session_key, conversation) = ctx.stored_session();
    persist_gateway_result(
        ctx.home.as_deref().or(config.home_dir.as_deref()),
        session_key,
        conversation,
        &result,
        &agent.config.model,
        &ctx.platform,
    );
    Ok(extract_last_assistant_reply(&result.messages))
}

#[cfg(test)]
mod gateway_history_tests;

fn extract_last_assistant_reply(messages: &[Message]) -> String {
    // A run the spend cap refused or stopped ends with the guard's note, which
    // is the answer.
    if let Some(note) = messages
        .last()
        .filter(|m| m.role == MessageRole::System)
        .and_then(|m| m.content.as_deref())
        .filter(|text| text.starts_with("Cost guard tripped"))
    {
        return note.to_string();
    }
    messages
        .iter()
        .rev()
        .find_map(|m| {
            if m.role == MessageRole::Assistant {
                m.content.clone()
            } else {
                None
            }
        })
        .unwrap_or_else(|| "(no assistant reply)".to_string())
}

fn resolve_model(default_model: &str, provider: Option<&str>, model: Option<&str>) -> String {
    match (provider, model) {
        (Some(p), Some(m)) if !m.contains(':') => format!("{}:{}", p, m),
        (Some(_), Some(m)) => m.to_string(),
        (Some(p), None) => {
            let m = default_model
                .split_once(':')
                .map(|(_, mm)| mm)
                .unwrap_or(default_model);
            format!("{}:{}", p, m)
        }
        (None, Some(m)) => m.to_string(),
        (None, None) => default_model.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_config::LlmProviderConfig;
    use hermes_provider_runtime::{
        normalize_runtime_provider_name, provider_default_base_url, ARCEE_BASE_URL,
        GEMINI_BASE_URL, GMI_BASE_URL, TENCENT_TOKENHUB_BASE_URL, XIAOMI_BASE_URL,
    };

    #[test]
    fn gateway_provider_aliases_resolve_to_direct_provider_defaults() {
        let cases = [
            ("google-ai-studio", "gemini", GEMINI_BASE_URL),
            ("gmicloud", "gmi", GMI_BASE_URL),
            ("arcee-ai", "arcee", ARCEE_BASE_URL),
            ("mimo", "xiaomi", XIAOMI_BASE_URL),
            ("tencentmaas", "tencent-tokenhub", TENCENT_TOKENHUB_BASE_URL),
        ];

        for (alias, canonical, base_url) in cases {
            assert_eq!(normalize_runtime_provider_name(alias), canonical);
            assert_eq!(provider_default_base_url(canonical), Some(base_url));
        }
    }

    /// A key, its variable and an address saved for each of `names`.
    fn config_with_saved_keys(names: &[&str]) -> GatewayConfig {
        let mut config = GatewayConfig::default();
        for name in names {
            config.llm_providers.insert(
                name.to_string(),
                LlmProviderConfig {
                    api_key: Some(format!("{name}-key")),
                    api_key_env: Some(format!("{name}-key-env")),
                    base_url: Some(format!("https://{name}.example/anthropic")),
                    ..Default::default()
                },
            );
        }
        config
    }

    #[test]
    fn helper_calls_leave_other_providers_saved_entries_alone() {
        let names = ["kimi-coding-cn", "qwen", "gemini", "anthropic"];
        let config = config_with_saved_keys(&names);
        for provider in names {
            assert_eq!(
                main_runtime_from_model(&config, Some(format!("{provider}:some-model"))),
                Some(AuxiliaryMainRuntime::new(provider, "some-model"))
            );
        }
    }

    #[test]
    fn helper_calls_never_use_a_saved_key_that_a_limit_keeps_from_a_turn() {
        const CHILD: &str = "HERMES_HTTP_TEST_HELPER_KEY_LIMIT";
        if std::env::var_os(CHILD).is_some() {
            let config = config_with_saved_keys(&["minimax", "minimax-cn"]);
            for provider in ["minimax", "minimax-cn"] {
                assert_eq!(
                    main_runtime_from_model(&config, Some(format!("{provider}:MiniMax-M3"))),
                    Some(AuxiliaryMainRuntime::new(provider, "MiniMax-M3"))
                );
            }
            return;
        }

        // The limits are process-wide variables, so each runs in its own process.
        let qualified = concat!(
            module_path!(),
            "::helper_calls_never_use_a_saved_key_that_a_limit_keeps_from_a_turn"
        );
        let (_, name) = qualified.split_once("::").unwrap();
        for (limit, value) in [
            ("HERMES_CLOUD_ESCALATION", "never"),
            ("HERMES_REQUIRE_ZDR", "1"),
        ] {
            let run = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env_remove("HERMES_CLOUD_ESCALATION")
                .env_remove("HERMES_REQUIRE_ZDR")
                .env(CHILD, "1")
                .env(limit, value)
                .output()
                .unwrap();
            let passed = String::from_utf8_lossy(&run.stdout).contains("1 passed");
            assert!(run.status.success() && passed, "{limit}: {run:?}");
        }
    }

    #[test]
    fn a_policy_that_cannot_be_read_keeps_a_saved_key_from_helper_calls() {
        let config = config_with_saved_keys(&["minimax"]);
        let target = provider_runtime_diagnostic(&config, "minimax:MiniMax-M3");
        let broken = ManagedPolicyError::InvalidJson("broken".into());

        assert!(turn_limits_allow(Ok(None), &target));
        assert!(!turn_limits_allow(Err(broken), &target));
    }

    #[test]
    fn helper_calls_use_the_key_and_address_saved_for_the_model() {
        let config = config_with_saved_keys(&["minimax", "minimax-cn"]);

        for (provider, saved) in [("minimax", "minimax"), ("minimax_cn", "minimax-cn")] {
            assert_eq!(
                main_runtime_from_model(&config, Some(format!("{provider}:MiniMax-M3"))),
                Some(
                    AuxiliaryMainRuntime::new(provider, "MiniMax-M3")
                        .with_api_key(format!("{saved}-key"))
                        .with_api_key_env(format!("{saved}-key-env"))
                        .with_base_url(format!("https://{saved}.example/anthropic"))
                )
            );
        }
    }

    #[test]
    fn build_agent_config_maps_provider_request_timeout_seconds() {
        let mut config = GatewayConfig::default();
        config.llm_providers.insert(
            "openai".to_string(),
            LlmProviderConfig {
                request_timeout_seconds: Some(45.5),
                ..Default::default()
            },
        );

        let agent_config = build_agent_config(&config, "openai:dynamic");

        assert_eq!(
            agent_config
                .runtime_providers
                .get("openai")
                .and_then(|cfg| cfg.request_timeout_seconds),
            Some(45.5)
        );
    }

    #[test]
    fn build_agent_config_maps_stream_max_lifetime() {
        let mut config = GatewayConfig::default();
        assert_eq!(
            build_agent_config(&config, "openai:dynamic").stream_max_lifetime,
            None
        );
        config.agent.stream_max_lifetime = Some(1.5);
        assert_eq!(
            build_agent_config(&config, "openai:dynamic").stream_max_lifetime,
            Some(1.5)
        );
    }

    #[test]
    fn a_run_refused_at_the_spend_cap_replies_with_the_guards_note() {
        let note = "Cost guard tripped: session spend $0.5000 reached max_cost_usd $0.5000 before this run. Not starting.";
        let messages = [Message::user("hi"), Message::system(note)];
        assert_eq!(extract_last_assistant_reply(&messages), note);
        let later = [
            Message::user("one"),
            Message::assistant("first reply"),
            Message::user("two"),
            Message::system(note),
        ];
        assert_eq!(extract_last_assistant_reply(&later), note);
        assert_eq!(
            extract_last_assistant_reply(&[Message::system("other")]),
            "(no assistant reply)"
        );
    }

    #[tokio::test]
    async fn a_gateway_conversation_past_its_cap_gets_the_note_without_a_request() {
        let home = tempfile::tempdir().unwrap();
        let mut config = GatewayConfig {
            model: Some("openai:gpt-4o".to_string()),
            home_dir: Some(home.path().to_string_lossy().to_string()),
            ..GatewayConfig::default()
        };
        config.agent.max_session_cost_usd = Some(0.3);
        let generation = hermes_tools::gateway_approval::SessionGeneration::default();
        generation.add_spent_usd(0.4);
        let ctx = GatewayRuntimeContext {
            session_key: "http:spend".to_string(),
            session_generation: Some(generation),
            ..GatewayRuntimeContext::default()
        };
        let agent =
            build_agent_for_gateway_context(&config, &ctx, Arc::new(AgentToolRegistry::new()));

        let history = vec![
            Message::user("one"),
            Message::assistant("first reply"),
            Message::user("two"),
        ];
        let result = agent.run(history, None).await.unwrap();

        assert!(extract_last_assistant_reply(&result.messages).starts_with("Cost guard tripped"));
        assert_eq!(result.session_cost_usd, Some(0.0));
    }

    #[test]
    fn build_agent_config_maps_only_a_usable_session_spend_cap() {
        let mut config = GatewayConfig::default();
        config.agent.max_session_cost_usd = Some(2.5);
        assert_eq!(
            build_agent_config(&config, "openai:dynamic").max_cost_usd,
            Some(2.5)
        );
        for unusable in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            config.agent.max_session_cost_usd = Some(unusable);
            assert_eq!(
                build_agent_config(&config, "openai:dynamic").max_cost_usd,
                None,
                "{unusable} is not a cap"
            );
        }
    }

    #[test]
    fn rpc_harness_autonomy_exposes_dashboard_surface() {
        let cwd = std::env::current_dir().expect("cwd");
        let payload = rpc_harness_autonomy_payload(&cwd);
        let rendered = serde_json::to_string(&payload).expect("render");
        assert!(rendered.contains("ultra_autonomy"));
        assert!(rendered.contains("contextlattice"));
        assert!(rendered.contains("resource_plan"));
    }

    #[test]
    fn resolve_rpc_cwd_stays_within_workspace_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("workspace");
        let sub = root.join("sub");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let canon_root = std::fs::canonicalize(&root).unwrap();
        let canon_sub = std::fs::canonicalize(&sub).unwrap();
        assert_eq!(
            resolve_rpc_cwd(&serde_json::json!({}), &root).unwrap(),
            canon_root
        );
        assert_eq!(
            resolve_rpc_cwd(&serde_json::json!({ "cwd": "sub" }), &root).unwrap(),
            canon_sub
        );
        assert!(resolve_rpc_cwd(&serde_json::json!({ "cwd": outside }), &root).is_err());
        assert!(resolve_rpc_cwd(&serde_json::json!({ "cwd": "../outside" }), &root).is_err());
        assert!(resolve_rpc_cwd(&serde_json::json!({ "cwd": r"\\server\share" }), &root).is_err());
        assert!(resolve_rpc_cwd(&serde_json::json!({ "cwd": r"\\?\UNC\s\p" }), &root).is_err());
        assert!(resolve_rpc_cwd(&serde_json::json!({ "cwd": r"\??\C:\x" }), &root).is_err());
        // Programmatic wildcard origin must not panic in build_cors_layer.
        let _ = build_cors_layer(&["*".to_string()]);
    }

    #[tokio::test]
    async fn router_denies_unlisted_cors_and_cross_origin_ws() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        let state = HttpServerState::build(GatewayConfig::default())
            .await
            .unwrap();
        let mut sec = security::HttpSecurity::from_env();
        sec.allow_unauthenticated = true;
        sec.allowed_origins = vec!["https://allowed.example".to_string()];
        let app = router_with_security(state, sec);
        let preflight = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(axum::http::Method::OPTIONS)
                    .uri("/v1/rpc")
                    .header("origin", "https://evil.example")
                    .header("access-control-request-method", "POST")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(preflight
            .headers()
            .get("access-control-allow-origin")
            .is_none());
        let allowed_preflight = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(axum::http::Method::OPTIONS)
                    .uri("/v1/rpc")
                    .header("origin", "https://allowed.example")
                    .header("access-control-request-method", "POST")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            allowed_preflight
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("https://allowed.example")
        );
        let ws_res = app
            .oneshot(
                Request::builder()
                    .uri("/v1/ws/s1")
                    .header("connection", "upgrade")
                    .header("upgrade", "websocket")
                    .header("sec-websocket-version", "13")
                    .header("sec-websocket-key", "AAAAAAAAAAAAAAAAAAAAAA==")
                    .header("origin", "https://evil.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ws_res.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn build_agent_config_maps_prompt_caching() {
        let mut config = GatewayConfig::default();
        config.prompt.profile = hermes_config::PromptProfile::Minimal;
        config.prompt_caching.cache_ttl = hermes_config::PromptCacheTtl::OneHour;
        config.prompt_caching.keep_alive.max_pings = 3;
        config.prompt_caching.compact_when_cold = true;

        let agent_config = build_agent_config(&config, "anthropic:claude-test");

        assert_eq!(agent_config.prompt_profile, config.prompt.profile);
        assert_eq!(agent_config.prompt_caching, config.prompt_caching);
    }

    #[test]
    fn build_agent_config_maps_preflight_context_compress() {
        let mut config = GatewayConfig::default();
        config.agent.preflight_context_compress = false;

        let agent_config = build_agent_config(&config, "openai:dynamic");

        assert!(!agent_config.preflight_context_compress);
    }

    #[test]
    fn build_agent_config_loads_prefill_messages() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("prefill.json"),
            r#"[{"role":"system","content":"http prefill"},{"role":"user","content":"http example"}]"#,
        )
        .unwrap();
        let config = GatewayConfig {
            home_dir: Some(dir.path().to_string_lossy().to_string()),
            prefill_messages_file: Some("prefill.json".to_string()),
            ..GatewayConfig::default()
        };

        let agent_config = build_agent_config(&config, "openai:dynamic");

        assert_eq!(agent_config.prefill_messages.len(), 2);
        assert_eq!(
            agent_config.prefill_messages[0].content.as_deref(),
            Some("http prefill")
        );
        assert_eq!(
            agent_config.prefill_messages[1].content.as_deref(),
            Some("http example")
        );
    }

    #[test]
    fn build_agent_config_maps_delegation_provider_model_runtime_overrides() {
        let mut config = GatewayConfig::default();
        config.delegation.model = Some(" meta-llama/llama-4-scout ".to_string());
        config.delegation.provider = Some(" openrouter ".to_string());
        config.delegation.base_url = Some(" https://openrouter.ai/api/v1 ".to_string());
        config.delegation.api_key = Some(" sk-or-test ".to_string());
        config.delegation.max_iterations = Some(40);
        config.skills.index_desc_limit = Some(120);

        let agent_config = build_agent_config(&config, "nous:hermes-3");
        assert_eq!(agent_config.delegation_max_iterations, Some(40));
        assert_eq!(agent_config.skills_index_desc_limit, Some(120));

        assert_eq!(
            agent_config.delegation_model.as_deref(),
            Some("meta-llama/llama-4-scout")
        );
        assert_eq!(
            agent_config.delegation_provider.as_deref(),
            Some("openrouter")
        );
        assert_eq!(
            agent_config.delegation_base_url.as_deref(),
            Some("https://openrouter.ai/api/v1")
        );
        assert_eq!(
            agent_config.delegation_api_key.as_deref(),
            Some("sk-or-test")
        );
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "lib_coverage_gen.rs"]
mod coverage_gen;
