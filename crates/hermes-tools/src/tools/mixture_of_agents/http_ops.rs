//! Hardened HTTP transport, URL validation, and schema helpers for Mixture of Agents.

use std::time::{Duration, Instant};

use futures::future::join_all;
use indexmap::IndexMap;
use serde_json::{json, Value};

use crate::backends::browser::http_guard::{
    self, BoundedHttpBody, LoopbackTarget, MAX_ERROR_BODY_BYTES, MAX_JSON_RESPONSE_BYTES,
};
use hermes_core::{tool_schema, JsonSchema, ToolError, ToolSchema};

use super::{
    chat_completion, chat_response_content, construct_aggregator_prompt, env_csv, env_f64,
    env_nonempty, env_u32, env_u64, env_usize, f64_param, is_moa_virtual_slot, moa_failure_json,
    moa_success_json, model_list_from_params, run_reference_model_safe, string_param, u32_param,
    u64_param, usize_param, MoaRuntimeConfig, DEFAULT_AGGREGATOR_MAX_TOKENS,
    DEFAULT_AGGREGATOR_MODEL, DEFAULT_AGGREGATOR_TEMPERATURE, DEFAULT_MAX_RETRIES,
    DEFAULT_MIN_SUCCESSFUL_REFERENCES, DEFAULT_MOA_BASE_URL, DEFAULT_REFERENCE_MAX_TOKENS,
    DEFAULT_REFERENCE_MODELS, DEFAULT_REFERENCE_TEMPERATURE, DEFAULT_REQUEST_TIMEOUT_SECS,
};

pub(super) struct ReferenceLayerSummary {
    pub(super) successful_references: Vec<Value>,
    pub(super) successful_responses: Vec<String>,
    pub(super) failed_models: Vec<Value>,
}

pub(super) struct ChatCompletionArgs<'a> {
    pub(super) base_url: &'a str,
    pub(super) api_key: &'a str,
    pub(super) model: &'a str,
    pub(super) messages: Vec<Value>,
    pub(super) temperature: f64,
    pub(super) max_tokens: u32,
}

pub(super) fn build_moa_schema() -> ToolSchema {
    let mut props = IndexMap::new();
    props.insert(
        "prompt".into(),
        json!({"type":"string","description":"Complex query or problem to solve with a two-layer mixture-of-agents workflow."}),
    );
    props.insert(
        "reference_models".into(),
        json!({"type":"array","items":{"type":"string"},"description":"Optional OpenAI-compatible reference models for the parallel first layer."}),
    );
    props.insert(
        "agents".into(),
        json!({"type":"array","items":{"type":"string"},"description":"Alias for reference_models, retained for older Hermes tool calls."}),
    );
    props.insert(
        "aggregator_model".into(),
        json!({"type":"string","description":"Optional OpenAI-compatible model used to synthesize reference responses."}),
    );
    props.insert(
        "base_url".into(),
        json!({"type":"string","description":"Optional OpenAI-compatible base URL. Defaults to Nous inference API or HERMES_MOA_BASE_URL."}),
    );
    props.insert(
        "min_successful_references".into(),
        json!({"type":"integer","minimum":1,"description":"Minimum successful reference responses required before aggregation."}),
    );
    props.insert(
        "max_retries".into(),
        json!({"type":"integer","minimum":1,"description":"Retry attempts per reference model."}),
    );
    props.insert(
        "reference_temperature".into(),
        json!({"type":"number","description":"Sampling temperature for reference models. Defaults to 0.6."}),
    );
    props.insert(
        "aggregator_temperature".into(),
        json!({"type":"number","description":"Sampling temperature for the aggregator model. Defaults to 0.4."}),
    );
    tool_schema(
        "mixture_of_agents",
        "Run a Rust-native mixture-of-agents reasoning workflow through OpenAI-compatible chat completions.",
        JsonSchema::object(props, vec!["prompt".into()]),
    )
}

pub(super) fn resolve_reference_models(params: &Value) -> Result<Vec<String>, ToolError> {
    let reference_models = model_list_from_params(params, "reference_models")
        .or_else(|| model_list_from_params(params, "agents"))
        .or_else(|| env_csv(&["HERMES_MOA_REFERENCE_MODELS", "MOA_REFERENCE_MODELS"]))
        .unwrap_or_else(|| {
            DEFAULT_REFERENCE_MODELS
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        });
    if reference_models.is_empty() {
        return Err(ToolError::InvalidParams(
            "reference_models must contain at least one model".into(),
        ));
    }
    if let Some(model) = reference_models
        .iter()
        .find(|model| is_moa_virtual_slot(model))
    {
        return Err(ToolError::InvalidParams(format!(
            "reference_models must not include the MoA virtual provider ({})",
            model.trim()
        )));
    }
    Ok(reference_models)
}

pub(super) fn resolve_aggregator_model(params: &Value) -> Result<String, ToolError> {
    let aggregator_model = string_param(params, "aggregator_model")
        .or_else(|| env_nonempty(&["HERMES_MOA_AGGREGATOR_MODEL", "MOA_AGGREGATOR_MODEL"]))
        .unwrap_or_else(|| DEFAULT_AGGREGATOR_MODEL.to_string());
    if is_moa_virtual_slot(&aggregator_model) {
        return Err(ToolError::InvalidParams(format!(
            "aggregator_model must not be the MoA virtual provider ({})",
            aggregator_model.trim()
        )));
    }
    Ok(aggregator_model.trim().to_string())
}

pub(super) fn resolve_retry_and_threshold(
    params: &Value,
    reference_count: usize,
) -> Result<(usize, usize), ToolError> {
    let min_successful = usize_param(params, "min_successful_references")
        .or_else(|| {
            env_usize(&[
                "HERMES_MOA_MIN_SUCCESSFUL_REFERENCES",
                "MOA_MIN_SUCCESSFUL_REFERENCES",
            ])
        })
        .unwrap_or(DEFAULT_MIN_SUCCESSFUL_REFERENCES);
    if min_successful == 0 {
        return Err(ToolError::InvalidParams(
            "min_successful_references must be at least 1".into(),
        ));
    }
    if min_successful > reference_count {
        return Err(ToolError::InvalidParams(format!(
            "min_successful_references ({min_successful}) exceeds reference model count ({reference_count})"
        )));
    }
    let max_retries = usize_param(params, "max_retries")
        .or_else(|| env_usize(&["HERMES_MOA_MAX_RETRIES", "MOA_MAX_RETRIES"]))
        .unwrap_or(DEFAULT_MAX_RETRIES);
    if max_retries == 0 {
        return Err(ToolError::InvalidParams(
            "max_retries must be at least 1".into(),
        ));
    }
    Ok((min_successful, max_retries))
}

fn raw_nonblank_str(raw: &str) -> Option<String> {
    (raw.chars().any(char::is_control) || !raw.trim().is_empty()).then(|| raw.to_string())
}

pub(super) fn resolve_validated_base_url_with<F>(
    params: &Value,
    mut lookup_env: F,
) -> Result<(String, LoopbackTarget), ToolError>
where
    F: FnMut(&str) -> Option<String>,
{
    let raw = params
        .get("base_url")
        .and_then(Value::as_str)
        .and_then(raw_nonblank_str)
        .or_else(|| {
            ["HERMES_MOA_BASE_URL", "MOA_TOOLS_BASE_URL", "NOUS_BASE_URL"]
                .iter()
                .find_map(|key| lookup_env(key).and_then(|v| raw_nonblank_str(&v)))
        })
        .unwrap_or_else(|| DEFAULT_MOA_BASE_URL.to_string());
    let validated = http_guard::validate_endpoint_url(&raw, false)
        .map_err(|err| ToolError::InvalidParams(format!("Invalid base_url: {err}")))?;
    let normalized = validated.url.as_str().trim_end_matches('/').to_string();
    Ok((normalized, validated.loopback))
}

pub(super) fn resolve_validated_base_url(
    params: &Value,
) -> Result<(String, LoopbackTarget), ToolError> {
    resolve_validated_base_url_with(params, |key| std::env::var(key).ok())
}

pub(super) fn moa_client_builder(
    loopback: LoopbackTarget,
    request_timeout: Duration,
) -> reqwest::ClientBuilder {
    http_guard::configure_api_client_builder(loopback, request_timeout)
}

pub(super) async fn run_reference_layer(
    client: &reqwest::Client,
    config: &MoaRuntimeConfig,
    prompt: &str,
) -> ReferenceLayerSummary {
    let futures = config.reference_models.iter().cloned().map(|model| {
        run_reference_model_safe(client.clone(), config.clone(), model, prompt.to_string())
    });
    let model_results = join_all(futures).await;
    let successful_references = model_results
        .iter()
        .filter_map(|outcome| {
            outcome
                .content
                .as_ref()
                .map(|content| json!({"model": outcome.model, "content": content}))
        })
        .collect();
    let successful_responses = model_results
        .iter()
        .filter_map(|outcome| outcome.content.clone())
        .collect();
    let failed_models = model_results
        .iter()
        .filter(|outcome| !outcome.is_success())
        .map(|outcome| {
            json!({
                "model": outcome.model,
                "error": outcome.error.clone().unwrap_or_else(|| "unknown error".to_string()),
            })
        })
        .collect();
    ReferenceLayerSummary {
        successful_references,
        successful_responses,
        failed_models,
    }
}

pub(super) struct MoaSamplingSettings {
    pub(super) reference_temperature: f64,
    pub(super) aggregator_temperature: f64,
    pub(super) reference_max_tokens: u32,
    pub(super) aggregator_max_tokens: u32,
    pub(super) request_timeout: Duration,
}

pub(super) fn resolve_sampling_settings(params: &Value) -> MoaSamplingSettings {
    MoaSamplingSettings {
        reference_temperature: f64_param(params, "reference_temperature")
            .or_else(|| {
                env_f64(&[
                    "HERMES_MOA_REFERENCE_TEMPERATURE",
                    "MOA_REFERENCE_TEMPERATURE",
                ])
            })
            .unwrap_or(DEFAULT_REFERENCE_TEMPERATURE),
        aggregator_temperature: f64_param(params, "aggregator_temperature")
            .or_else(|| {
                env_f64(&[
                    "HERMES_MOA_AGGREGATOR_TEMPERATURE",
                    "MOA_AGGREGATOR_TEMPERATURE",
                ])
            })
            .unwrap_or(DEFAULT_AGGREGATOR_TEMPERATURE),
        reference_max_tokens: u32_param(params, "reference_max_tokens")
            .or_else(|| {
                env_u32(&[
                    "HERMES_MOA_REFERENCE_MAX_TOKENS",
                    "MOA_REFERENCE_MAX_TOKENS",
                ])
            })
            .unwrap_or(DEFAULT_REFERENCE_MAX_TOKENS),
        aggregator_max_tokens: u32_param(params, "aggregator_max_tokens")
            .or_else(|| {
                env_u32(&[
                    "HERMES_MOA_AGGREGATOR_MAX_TOKENS",
                    "MOA_AGGREGATOR_MAX_TOKENS",
                ])
            })
            .unwrap_or(DEFAULT_AGGREGATOR_MAX_TOKENS),
        request_timeout: Duration::from_secs(
            u64_param(params, "timeout_secs")
                .or_else(|| env_u64(&["HERMES_MOA_TIMEOUT_SECS", "MOA_TIMEOUT_SECS"]))
                .unwrap_or(DEFAULT_REQUEST_TIMEOUT_SECS),
        ),
    }
}

pub(super) async fn aggregate_reference_layer(
    client: &reqwest::Client,
    config: &MoaRuntimeConfig,
    started: Instant,
    prompt: &str,
    layer: ReferenceLayerSummary,
) -> Result<String, ToolError> {
    let aggregator_system_prompt = construct_aggregator_prompt(&layer.successful_responses);
    match chat_completion(
        client,
        config,
        &config.aggregator_model,
        vec![
            json!({"role": "system", "content": aggregator_system_prompt}),
            json!({"role": "user", "content": prompt}),
        ],
        config.aggregator_temperature,
        config.aggregator_max_tokens,
    )
    .await
    {
        Ok(final_response) => moa_success_json(
            config,
            started,
            final_response,
            layer.successful_responses.len(),
            layer.successful_references,
            layer.failed_models,
        ),
        Err(error) => moa_failure_json(
            config,
            started,
            format!("Aggregator model failed: {error}"),
            layer.successful_responses.len(),
            layer.failed_models,
        ),
    }
}

pub(super) async fn send_chat_completion(
    client: &reqwest::Client,
    args: ChatCompletionArgs<'_>,
) -> Result<String, String> {
    send_chat_completion_with_limits(client, args, MAX_JSON_RESPONSE_BYTES, MAX_ERROR_BODY_BYTES)
        .await
}

pub(super) async fn send_chat_completion_with_limits(
    client: &reqwest::Client,
    args: ChatCompletionArgs<'_>,
    max_json_bytes: usize,
    max_err_bytes: usize,
) -> Result<String, String> {
    let url = format!("{}/chat/completions", args.base_url);
    let body = json!({
        "model": args.model,
        "messages": args.messages,
        "temperature": args.temperature,
        "max_tokens": args.max_tokens,
    });
    let response = client
        .post(url)
        .bearer_auth(args.api_key.trim())
        .json(&body)
        .send()
        .await
        .map_err(|err| format!("request failed: {}", err.without_url()))?;
    let bytes = match http_guard::read_bounded_status_body(
        response,
        max_json_bytes,
        max_err_bytes,
        "failed to read response",
    )
    .await?
    {
        BoundedHttpBody::HttpError { status, body } => {
            return Err(format!("API error ({status}): {body}"));
        }
        BoundedHttpBody::Success(bytes) => bytes,
    };
    let payload: Value = serde_json::from_slice(&bytes)
        .map_err(|err| format!("failed to parse chat completion response: {err}"))?;
    chat_response_content(&payload)
        .ok_or_else(|| "chat completion response missing message.content".to_string())
}
