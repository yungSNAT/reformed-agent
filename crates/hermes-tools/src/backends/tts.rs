//! Real TTS backends: ElevenLabs and OpenAI TTS.
//!
//! Zero-Python: Edge TTS (which required the `edge-tts` Python CLI) is no
//! longer supported. Callers that want free / no-key TTS should use local
//! ONNX models via the forthcoming `LocalOnnxTtsBackend` (Sprint 6) or
//! OpenAI's cheap `tts-1` endpoint.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use serde_json::{json, Value};
use tokio::process::Command;
#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
use tokio::time::timeout;

use crate::tools::tts::TtsBackend;
use crate::tts_streaming::minimax::MiniMaxTtsBackend;
use hermes_config::managed_gateway::selection::is_truthy_str;
use hermes_config::managed_gateway::{
    resolve_managed_tool_gateway, resolve_openai_audio_api_key, ManagedToolGatewayConfig,
    ResolveOptions,
};
use hermes_core::ToolError;

mod http_guard;
#[cfg(test)]
mod http_security_tests;
mod process_guard;
#[cfg(test)]
mod process_security_tests;
#[cfg(test)]
mod tests;

pub const FALLBACK_MAX_TEXT_LENGTH: usize = 4_000;
pub const DEFAULT_COMMAND_TTS_MAX_TEXT_LENGTH: usize = 15_000;
pub const DEFAULT_COMMAND_TTS_OUTPUT_FORMAT: &str = "mp3";
pub const DEFAULT_COMMAND_TTS_TIMEOUT_SECONDS: u64 = 60;
const MAX_COMMAND_TTS_TIMEOUT_SECONDS: f64 = 3_600.0;
pub const COMMAND_TTS_OUTPUT_FORMATS: &[&str] = &["mp3", "wav", "ogg", "flac"];

const BUILTIN_TTS_PROVIDERS: &[&str] = &[
    "elevenlabs",
    "openai",
    "minimax",
    "piper",
    // Reserved upstream/Python provider names. Reformed Agent must not
    // let a command provider silently shadow names that are built in upstream
    // or intentionally unsupported by the Rust-only runtime.
    "edge",
    "edge_tts",
    "edge-tts",
    "neutts",
    "kittentts",
    "mistral",
    "gemini",
    "xai",
];

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CommandTtsProviderConfig {
    pub name: String,
    pub command: String,
    pub config: Value,
}

fn normalize_provider_name(provider: Option<&str>) -> Option<String> {
    provider
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
}

fn find_object_key_case_insensitive<'a>(
    object: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Option<(&'a str, &'a Value)> {
    object
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
        .map(|(k, v)| (k.as_str(), v))
}

fn named_tts_provider_config<'a>(tts_config: &'a Value, provider: &str) -> Option<&'a Value> {
    let object = tts_config.as_object()?;
    if let Some(providers) = object.get("providers").and_then(|v| v.as_object()) {
        if let Some((_name, value)) = find_object_key_case_insensitive(providers, provider) {
            return Some(value);
        }
    }
    find_object_key_case_insensitive(object, provider).map(|(_name, value)| value)
}

fn is_reserved_tts_provider(provider: &str) -> bool {
    BUILTIN_TTS_PROVIDERS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(provider))
}

pub(crate) fn is_command_provider_config(value: &Value) -> bool {
    let object = match value.as_object() {
        Some(object) => object,
        None => return false,
    };
    let command = object
        .get("command")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if command.is_empty() {
        return false;
    }
    let kind = object
        .get("type")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("command");
    kind.eq_ignore_ascii_case("command")
}

pub(crate) fn resolve_command_provider_config(
    provider: &str,
    tts_config: &Value,
) -> Option<CommandTtsProviderConfig> {
    if is_reserved_tts_provider(provider) {
        return None;
    }
    let (name, value) = {
        let object = tts_config.as_object()?;
        if let Some(providers) = object.get("providers").and_then(|v| v.as_object()) {
            if let Some((name, value)) = find_object_key_case_insensitive(providers, provider) {
                (name.to_string(), value)
            } else if let Some((name, value)) = find_object_key_case_insensitive(object, provider) {
                (name.to_string(), value)
            } else {
                return None;
            }
        } else if let Some((name, value)) = find_object_key_case_insensitive(object, provider) {
            (name.to_string(), value)
        } else {
            return None;
        }
    };
    if !is_command_provider_config(value) {
        return None;
    }
    let command = value
        .get("command")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    Some(CommandTtsProviderConfig {
        name,
        command,
        config: value.clone(),
    })
}

#[cfg(test)]
pub(crate) fn iter_command_providers(tts_config: &Value) -> Vec<CommandTtsProviderConfig> {
    let mut providers = BTreeMap::new();
    if let Some(object) = tts_config.as_object() {
        for (name, value) in object
            .get("providers")
            .and_then(|v| v.as_object())
            .into_iter()
            .flatten()
        {
            if let Some(cfg) = resolve_command_provider_config(name, tts_config) {
                providers.insert(name.to_ascii_lowercase(), cfg);
            } else if !is_reserved_tts_provider(name) && is_command_provider_config(value) {
                let command = value["command"].as_str().unwrap_or("").trim().to_string();
                providers.insert(
                    name.to_ascii_lowercase(),
                    CommandTtsProviderConfig {
                        name: name.clone(),
                        command,
                        config: value.clone(),
                    },
                );
            }
        }
        for (name, value) in object {
            if name == "providers"
                || is_reserved_tts_provider(name)
                || !is_command_provider_config(value)
            {
                continue;
            }
            providers
                .entry(name.to_ascii_lowercase())
                .or_insert_with(|| CommandTtsProviderConfig {
                    name: name.clone(),
                    command: value["command"].as_str().unwrap_or("").trim().to_string(),
                    config: value.clone(),
                });
        }
    }
    providers.into_values().collect()
}

fn positive_usize(value: Option<&Value>) -> Option<usize> {
    match value? {
        Value::Number(n) => n
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .filter(|v| *v > 0),
        _ => None,
    }
}

pub(crate) fn resolve_max_text_length(provider: Option<&str>, tts_config: &Value) -> usize {
    let provider = match normalize_provider_name(provider) {
        Some(provider) => provider,
        None => return FALLBACK_MAX_TEXT_LENGTH,
    };
    if let Some(cfg) = named_tts_provider_config(tts_config, &provider) {
        if let Some(v) = positive_usize(cfg.get("max_text_length")) {
            return v;
        }
    }
    if resolve_command_provider_config(&provider, tts_config).is_some() {
        return DEFAULT_COMMAND_TTS_MAX_TEXT_LENGTH;
    }
    match provider.as_str() {
        "openai" => 4_096,
        "xai" => 15_000,
        "minimax" => 10_000,
        "mistral" => 10_000,
        "gemini" => 32_000,
        "piper" => 5_000,
        "kittentts" => 5_000,
        "edge" | "edge_tts" | "edge-tts" | "neutts" => FALLBACK_MAX_TEXT_LENGTH,
        "elevenlabs" => elevenlabs_max_text_length(tts_config),
        _ => FALLBACK_MAX_TEXT_LENGTH,
    }
}

fn elevenlabs_max_text_length(tts_config: &Value) -> usize {
    let cfg = named_tts_provider_config(tts_config, "elevenlabs");
    if let Some(v) = cfg.and_then(|cfg| positive_usize(cfg.get("max_text_length"))) {
        return v;
    }
    let model = cfg
        .and_then(|cfg| cfg.get("model_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("eleven_multilingual_v2");
    match model {
        "eleven_flash_v2_5" => 40_000,
        "eleven_flash_v2" => 30_000,
        "eleven_v3" => 5_000,
        "eleven_multilingual_v2" => 10_000,
        _ => 10_000,
    }
}

fn number_from_config(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

pub(crate) fn tts_speed_for_provider(
    provider: &str,
    tts_config: &Value,
    explicit_speed: Option<f64>,
) -> Option<f64> {
    let raw = explicit_speed
        .or_else(|| {
            named_tts_provider_config(tts_config, provider)
                .and_then(|cfg| number_from_config(cfg.get("speed")))
        })
        .or_else(|| number_from_config(tts_config.get("speed")));
    raw.map(|speed| speed.clamp(0.25, 4.0))
}

/// `tts.use_gateway` is truthy (Python's `is_truthy_value`): the managed
/// Nous selection, whatever `provider` names.
fn tts_uses_gateway(tts_config: &Value) -> bool {
    match tts_config.get("use_gateway") {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => is_truthy_str(text),
        Some(Value::Number(number)) => number.as_f64() != Some(0.0),
        _ => false,
    }
}

fn resolve_tts_provider_name(
    explicit_provider: Option<&str>,
    tts_config: &Value,
    elevenlabs_available: bool,
) -> String {
    // The managed route is the openai-audio gateway; `openai_tts` keeps it managed-only.
    if tts_uses_gateway(tts_config) {
        return "openai".to_string();
    }
    let configured_provider = tts_config
        .get("provider")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    explicit_provider
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(configured_provider)
        .unwrap_or(if elevenlabs_available {
            "elevenlabs"
        } else {
            "openai"
        })
        .to_ascii_lowercase()
}

fn command_tts_timeout(config: &Value) -> Duration {
    let seconds = number_from_config(config.get("timeout_seconds"))
        .or_else(|| number_from_config(config.get("timeout")))
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.min(MAX_COMMAND_TTS_TIMEOUT_SECONDS))
        .unwrap_or(DEFAULT_COMMAND_TTS_TIMEOUT_SECONDS as f64);
    Duration::from_secs_f64(seconds)
}

fn command_tts_output_format(config: &Value, output_path: Option<&Path>) -> &'static str {
    if let Some(path) = output_path {
        if let Some(ext) = path
            .extension()
            .and_then(|v| v.to_str())
            .map(|v| v.to_ascii_lowercase())
        {
            if let Some(format) = COMMAND_TTS_OUTPUT_FORMATS
                .iter()
                .copied()
                .find(|format| *format == ext)
            {
                return format;
            }
        }
    }
    config
        .get("output_format")
        .or_else(|| config.get("format"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .and_then(|v| {
            COMMAND_TTS_OUTPUT_FORMATS
                .iter()
                .copied()
                .find(|format| format.eq_ignore_ascii_case(v))
        })
        .unwrap_or(DEFAULT_COMMAND_TTS_OUTPUT_FORMAT)
}

fn command_tts_voice_compatible(config: &Value) -> bool {
    match config.get("voice_compatible") {
        Some(Value::Bool(v)) => *v,
        Some(Value::String(s)) => matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        _ => false,
    }
}

#[cfg(any(not(windows), test))]
fn shell_quote_context(template: &str, placeholder_start: usize) -> Option<char> {
    let mut single = false;
    let mut double = false;
    let mut escape = false;
    for (idx, ch) in template.char_indices() {
        if idx >= placeholder_start {
            break;
        }
        if escape {
            escape = false;
            continue;
        }
        if ch == '\\' && double {
            escape = true;
            continue;
        }
        match ch {
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            _ => {}
        }
    }
    if single {
        Some('\'')
    } else if double {
        Some('"')
    } else {
        None
    }
}

#[cfg(any(not(windows), test))]
fn posix_shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    let safe = value.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'_' | b'-' | b'.' | b'/' | b':' | b'=' | b',' | b'@')
    });
    if safe {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[cfg(any(not(windows), test))]
fn quote_placeholder_for_context(template: &str, start: usize, value: &str) -> String {
    match shell_quote_context(template, start) {
        Some('\'') => value.replace('\'', "'\\''"),
        Some('"') => value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('$', "\\$")
            .replace('`', "\\`"),
        _ => posix_shell_quote(value),
    }
}

#[cfg(any(not(windows), test))]
fn render_command_tts_template(template: &str, placeholders: &BTreeMap<&str, String>) -> String {
    render_tts_template(template, placeholders, |start, value| {
        quote_placeholder_for_context(template, start, value)
    })
}

fn render_tts_template(
    template: &str,
    placeholders: &BTreeMap<&str, String>,
    substitute: impl Fn(usize, &str) -> String,
) -> String {
    let mut out = String::with_capacity(template.len());
    let mut idx = 0;
    while idx < template.len() {
        let rest = &template[idx..];
        if rest.starts_with("{{") {
            out.push('{');
            idx += 2;
            continue;
        }
        if rest.starts_with("}}") {
            out.push('}');
            idx += 2;
            continue;
        }
        if rest.starts_with('{') {
            if let Some(close) = rest.find('}') {
                let key = &rest[1..close];
                if let Some(value) = placeholders.get(key) {
                    out.push_str(&substitute(idx, value));
                    idx += close + 1;
                    continue;
                }
            }
        }
        let ch = rest.chars().next().expect("non-empty rest");
        out.push(ch);
        idx += ch.len_utf8();
    }
    out
}

#[cfg(not(windows))]
fn command_tts_process(
    template: &str,
    placeholders: &BTreeMap<&str, String>,
) -> Result<Command, ToolError> {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(render_command_tts_template(template, placeholders));
    Ok(command)
}

#[cfg(windows)]
fn command_tts_process(
    template: &str,
    placeholders: &BTreeMap<&str, String>,
) -> Result<Command, ToolError> {
    let invalid = || {
        ToolError::ExecutionFailed(
        "Windows TTS commands require an executable and arguments. Put shell syntax in a helper and invoke its executable directly.".into(),
    )
    };
    let words = shlex::split(template).ok_or_else(invalid)?;
    let (program, args) = words.split_first().ok_or_else(invalid)?;
    let mut program = PathBuf::from(program);
    if program.extension().is_none() {
        program.set_extension("exe");
    }
    // The Windows process launcher can run batch files through cmd.exe. Require a native
    // executable so caller-supplied values stay arguments throughout process creation.
    if !program
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        || program
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("cmd.exe"))
        || args
            .iter()
            .any(|arg| matches!(arg.as_str(), "<" | ">" | ">>" | "|" | "&" | "&&" | "||"))
    {
        return Err(invalid());
    }
    let mut command = Command::new(program);
    command.args(
        args.iter()
            .map(|arg| render_tts_template(arg, placeholders, |_, value| value.to_owned())),
    );
    Ok(command)
}

fn load_tts_config_from_env_or_file() -> Value {
    if let Ok(raw) = std::env::var("HERMES_TTS_CONFIG_JSON") {
        if let Ok(value) = serde_json::from_str::<Value>(&raw) {
            return value;
        }
    }
    hermes_config::load_config_keeping_env(None)
        .map(|cfg| cfg.tts)
        .unwrap_or(Value::Null)
}

#[cfg(test)]
async fn save_tts_audio_response(
    response: reqwest::Response,
    output_path: Option<&str>,
    service: &str,
) -> Result<(PathBuf, usize), ToolError> {
    http_guard::save_tts_audio_response_bounded(
        response,
        output_path,
        service,
        http_guard::TTS_MAX_ERROR_BODY_BYTES,
        http_guard::TTS_MAX_AUDIO_BYTES,
        None,
    )
    .await
}

struct TempOutputGuard {
    path: PathBuf,
    auto_remove: bool,
}

impl TempOutputGuard {
    fn new(path: PathBuf, auto_remove: bool) -> Self {
        Self { path, auto_remove }
    }

    fn disarm(&mut self) {
        self.auto_remove = false;
    }
}

impl Drop for TempOutputGuard {
    fn drop(&mut self) {
        if self.auto_remove {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn resolve_piper_model(voice: Option<&str>) -> Result<String, ToolError> {
    let model = voice
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("PIPER_MODEL")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
        .ok_or_else(|| {
            ToolError::ExecutionFailed(
                "Piper requires a model. Set provider='piper' with voice='<model-path-or-name>' \
                 or set PIPER_MODEL."
                    .into(),
            )
        })?;
    if model.starts_with('-') || model.chars().any(char::is_control) {
        return Err(ToolError::InvalidParams(
            "Invalid piper model identifier: must not start with '-' or contain control characters"
                .into(),
        ));
    }
    Ok(model)
}

fn resolve_piper_binary() -> String {
    std::env::var("PIPER_BINARY")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "piper".to_string())
}

fn build_piper_command(binary: &str, model: &str, output_path: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.arg("--model")
        .arg(model)
        .arg("--output_file")
        .arg(output_path)
        .env_clear()
        .envs(hermes_core::subprocess_env::hermes_subprocess_env(false));
    for (env_key, flag) in [
        ("PIPER_CONFIG", "--config"),
        ("PIPER_SPEAKER", "--speaker"),
        ("PIPER_LENGTH_SCALE", "--length_scale"),
        ("PIPER_NOISE_SCALE", "--noise_scale"),
        ("PIPER_NOISE_W", "--noise_w"),
    ] {
        if let Ok(v) = std::env::var(env_key) {
            let v = v.trim();
            if !v.is_empty() {
                cmd.arg(flag).arg(v);
            }
        }
    }
    cmd
}

fn map_command_input_result(
    res: Result<std::io::Result<tempfile::TempPath>, tokio::task::JoinError>,
) -> Result<tempfile::TempPath, ToolError> {
    let io_res =
        res.map_err(|e| ToolError::ExecutionFailed(format!("prepare TTS command input: {e}")))?;
    io_res.map_err(|e| ToolError::ExecutionFailed(format!("write TTS command input: {e}")))
}

async fn write_command_tts_input(text: String) -> Result<tempfile::TempPath, ToolError> {
    // Keep creation, writing and cleanup ownership in one task, even if the caller cancels.
    let res = tokio::task::spawn_blocking(move || {
        let mut input = tempfile::Builder::new()
            .prefix("hermes_tts_input_")
            .suffix(".txt")
            .tempfile()?;
        std::io::Write::write_all(&mut input, text.as_bytes())?;
        Ok::<_, std::io::Error>(input.into_temp_path())
    })
    .await;
    map_command_input_result(res)
}

fn build_command_placeholders(
    input_path: &Path,
    output_path: &Path,
    format: &str,
    voice: Option<&str>,
    provider: &CommandTtsProviderConfig,
    tts_config: &Value,
    speed: Option<f64>,
) -> BTreeMap<&'static str, String> {
    let mut placeholders = BTreeMap::new();
    placeholders.insert("input_path", input_path.display().to_string());
    placeholders.insert("text_path", input_path.display().to_string());
    placeholders.insert("output_path", output_path.display().to_string());
    placeholders.insert("format", format.to_string());
    placeholders.insert("voice", voice.unwrap_or("").to_string());
    placeholders.insert(
        "model",
        provider
            .config
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    );
    placeholders.insert(
        "speed",
        speed
            .or_else(|| tts_speed_for_provider(&provider.name, tts_config, None))
            .unwrap_or(1.0)
            .to_string(),
    );
    placeholders
}

fn format_exit_detail(prefix: String, stderr: &str) -> ToolError {
    let suffix = if stderr.is_empty() {
        String::new()
    } else {
        format!(": {stderr}")
    };
    ToolError::ExecutionFailed(format!("{prefix}{suffix}"))
}

fn unsupported_provider_error(provider: &str) -> ToolError {
    if matches!(
        provider,
        "edge" | "edge_tts" | "edge-tts" | "neutts" | "kittentts"
    ) {
        return ToolError::InvalidParams(format!(
            "{provider} is not supported in hermes-agent-rust (zero-Python). \
             Use provider='openai' (HERMES_OPENAI_API_KEY or OPENAI_API_KEY), \
             'elevenlabs' (ELEVENLABS_API_KEY), 'minimax' (MINIMAX_API_KEY), \
             or 'piper' (local piper binary + PIPER_MODEL)."
        ));
    }
    ToolError::InvalidParams(format!(
        "Unknown TTS provider: '{provider}'. Use 'openai', 'elevenlabs', 'minimax', or 'piper'.",
    ))
}

fn truncate_tts_text<'a>(text: &'a str, provider: &str, tts_config: &Value) -> Cow<'a, str> {
    let max_len = resolve_max_text_length(Some(provider), tts_config);
    if text.chars().count() > max_len {
        tracing::warn!(provider, max_len, "truncating TTS input to provider limit");
        Cow::Owned(text.chars().take(max_len).collect())
    } else {
        Cow::Borrowed(text)
    }
}

/// TTS backend that dispatches to ElevenLabs, OpenAI, or MiniMax based on
/// the `provider` argument. Defaults to `openai` when no API keys hint at a
/// preferred provider.
pub struct MultiTtsBackend {
    remote_client: OnceLock<Result<Client, String>>,
    loopback_client: OnceLock<Result<Client, String>>,
    elevenlabs_key: Option<String>,
    elevenlabs_base_url: String,
    openai_base_url: String,
    minimax: MiniMaxTtsBackend,
    minimax_available: bool,
    tts_config: Value,
    http_limits: http_guard::TtsHttpLimits,
    process_limits: process_guard::ProcessLimits,
}

impl MultiTtsBackend {
    pub fn new() -> Self {
        let http_limits = http_guard::TtsHttpLimits::default();
        let minimax_available = std::env::var("MINIMAX_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .is_some();
        Self {
            remote_client: OnceLock::new(),
            loopback_client: OnceLock::new(),
            elevenlabs_key: std::env::var("ELEVENLABS_API_KEY").ok(),
            elevenlabs_base_url: "https://api.elevenlabs.io/v1".to_string(),
            openai_base_url: std::env::var("OPENAI_BASE_URL")
                .unwrap_or_else(|_| "https://api.openai.com/v1".to_string()),
            minimax: MiniMaxTtsBackend::from_env(),
            minimax_available,
            tts_config: load_tts_config_from_env_or_file(),
            http_limits,
            process_limits: process_guard::ProcessLimits::default(),
        }
    }

    #[cfg(test)]
    fn with_tts_config(tts_config: Value) -> Self {
        Self {
            tts_config,
            ..Self::new()
        }
    }

    #[cfg(test)]
    fn with_http_limits(mut self, http_limits: http_guard::TtsHttpLimits) -> Self {
        self.remote_client = OnceLock::new();
        self.loopback_client = OnceLock::new();
        self.http_limits = http_limits;
        self
    }

    #[cfg(test)]
    fn with_process_limits(mut self, process_limits: process_guard::ProcessLimits) -> Self {
        self.process_limits = process_limits;
        self
    }

    fn select_http_client(&self, is_loopback: bool) -> Result<&Client, ToolError> {
        let cell = if is_loopback {
            &self.loopback_client
        } else {
            &self.remote_client
        };
        cell.get_or_init(|| {
            http_guard::build_tts_http_client(
                is_loopback,
                self.http_limits.connect_timeout,
                self.http_limits.request_timeout,
            )
        })
        .as_ref()
        .map_err(|e| ToolError::ExecutionFailed(e.clone()))
    }

    async fn elevenlabs_tts(
        &self,
        text: &str,
        voice: &str,
        output_path: Option<&str>,
    ) -> Result<String, ToolError> {
        let safe_voice = http_guard::validate_elevenlabs_voice(voice)?;
        let api_key = self
            .elevenlabs_key
            .as_ref()
            .ok_or_else(|| ToolError::ExecutionFailed("ELEVENLABS_API_KEY not set".into()))?;
        let (base_url, is_loopback) =
            http_guard::validate_tts_endpoint_url(&self.elevenlabs_base_url, "ElevenLabs")?;
        let endpoint = http_guard::format_elevenlabs_endpoint(&base_url, safe_voice);
        let client = self.select_http_client(is_loopback)?;
        let body = json!({
            "text": text,
            "model_id": "eleven_monolingual_v1",
        });
        let resp = client
            .post(endpoint)
            .header("xi-api-key", api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| http_guard::format_request_send_error("ElevenLabs", e, Some(api_key)))?;
        let (output_path, byte_count) = http_guard::save_tts_audio_response_bounded(
            resp,
            output_path,
            "ElevenLabs",
            self.http_limits.max_error_bytes,
            self.http_limits.max_audio_bytes,
            Some(api_key),
        )
        .await?;
        Ok(json!({
            "provider": "elevenlabs",
            "file": output_path.display().to_string(),
            "voice": safe_voice,
            "bytes": byte_count,
        })
        .to_string())
    }

    fn resolve_openai_transport(&self) -> Result<(String, String, &'static str, bool), ToolError> {
        // Resolve transport in priority order:
        // 1. Managed Nous gateway (HERMES_ENABLE_NOUS_MANAGED_TOOLS + Nous token)
        // 2. Direct OpenAI with VOICE_TOOLS_OPENAI_KEY override, then
        //    HERMES_OPENAI_API_KEY, then legacy OPENAI_API_KEY.
        // `tts.use_gateway: true` allows only the managed gateway.
        match resolve_managed_tool_gateway("openai-audio", ResolveOptions::default()) {
            Some(cfg) => {
                let (endpoint, token, kind) = Self::openai_audio_managed_endpoint(&cfg);
                let (url, is_loopback) =
                    http_guard::validate_tts_endpoint_url(&endpoint, "OpenAI TTS")?;
                Ok((url.into(), token, kind, is_loopback))
            }
            None if tts_uses_gateway(&self.tts_config) => Err(ToolError::ExecutionFailed(
                "tts is configured to use nous (set via reformed tools), but the Nous Tool \
                 Gateway is not available (not entitled or unreachable). Run 'reformed \
                 tools' to change it."
                    .into(),
            )),
            None => {
                let key = resolve_openai_audio_api_key();
                if key.is_empty() {
                    return Err(ToolError::ExecutionFailed(
                        "HERMES_OPENAI_API_KEY (or OPENAI_API_KEY / VOICE_TOOLS_OPENAI_KEY) \
                         not set, and no managed openai-audio gateway is configured."
                            .into(),
                    ));
                }
                let (base_url, is_loopback) =
                    http_guard::validate_tts_endpoint_url(&self.openai_base_url, "OpenAI TTS")?;
                let endpoint = format!("{}/audio/speech", base_url.as_str().trim_end_matches('/'));
                Ok((endpoint, key, "direct", is_loopback))
            }
        }
    }

    async fn openai_tts(
        &self,
        text: &str,
        voice: &str,
        output_path: Option<&str>,
        speed: Option<f64>,
    ) -> Result<String, ToolError> {
        let (endpoint, bearer, transport, is_loopback) = self.resolve_openai_transport()?;
        let client = self.select_http_client(is_loopback)?;
        let mut body = json!({
            "model": "tts-1",
            "input": text,
            "voice": voice,
        });
        if let Some(speed) = tts_speed_for_provider("openai", &self.tts_config, speed) {
            body["speed"] = json!(speed);
        }
        let resp = client
            .post(&endpoint)
            .header("Authorization", format!("Bearer {bearer}"))
            .json(&body)
            .send()
            .await
            .map_err(|e| http_guard::format_request_send_error("OpenAI TTS", e, Some(&bearer)))?;
        let (output_path, byte_count) = http_guard::save_tts_audio_response_bounded(
            resp,
            output_path,
            "OpenAI TTS",
            self.http_limits.max_error_bytes,
            self.http_limits.max_audio_bytes,
            Some(&bearer),
        )
        .await?;
        Ok(json!({
            "provider": "openai",
            "transport": transport,
            "file": output_path.display().to_string(),
            "voice": voice,
            "bytes": byte_count,
        })
        .to_string())
    }

    async fn piper_tts(
        &self,
        text: &str,
        voice: Option<&str>,
        output_path: Option<&str>,
    ) -> Result<String, ToolError> {
        let binary = resolve_piper_binary();
        let model = resolve_piper_model(voice)?;
        let is_auto_temp = output_path.is_none();
        let output_path = output_path.map(PathBuf::from).unwrap_or_else(|| {
            std::env::temp_dir().join(format!("hermes_tts_{}.wav", uuid::Uuid::new_v4()))
        });
        let mut temp_guard = TempOutputGuard::new(output_path.clone(), is_auto_temp);
        let cmd = build_piper_command(&binary, &model, &output_path);
        let payload = format!("{text}\n");
        let limits = process_guard::ProcessLimits {
            timeout: named_tts_provider_config(&self.tts_config, "piper")
                .map_or(self.process_limits.timeout, command_tts_timeout),
            ..self.process_limits
        };
        let output = process_guard::run_bounded_process(cmd, Some(payload.as_bytes()), limits)
            .await
            .map_err(|e| process_guard::map_piper_error(e, &binary))?;
        if !output.status.success() {
            let stderr =
                process_guard::format_bounded_stderr(&output.stderr, output.stderr_truncated);
            return Err(format_exit_detail(
                format!("piper exited with status {}", output.status),
                &stderr,
            ));
        }
        let metadata = tokio::fs::metadata(&output_path).await.map_err(|e| {
            ToolError::ExecutionFailed(format!(
                "piper completed but failed reading output {}: {e}",
                output_path.display()
            ))
        })?;
        temp_guard.disarm();
        Ok(json!({
            "provider": "piper",
            "transport": "local",
            "file": output_path.display().to_string(),
            "voice": model,
            "bytes": metadata.len(),
        })
        .to_string())
    }

    async fn command_tts(
        &self,
        text: &str,
        voice: Option<&str>,
        provider: &CommandTtsProviderConfig,
        output_path: Option<&str>,
        speed: Option<f64>,
    ) -> Result<String, ToolError> {
        let output_hint = output_path.map(PathBuf::from);
        let is_auto_temp = output_hint.is_none();
        let format = command_tts_output_format(&provider.config, output_hint.as_deref());
        let output_path = output_hint.unwrap_or_else(|| {
            std::env::temp_dir().join(format!("hermes_tts_{}.{}", uuid::Uuid::new_v4(), format))
        });
        let mut temp_guard = TempOutputGuard::new(output_path.clone(), is_auto_temp);
        let input_path = write_command_tts_input(text.to_owned()).await?;
        let placeholders = build_command_placeholders(
            &input_path,
            &output_path,
            format,
            voice,
            provider,
            &self.tts_config,
            speed,
        );
        let cmd = command_tts_process(&provider.command, &placeholders)?;
        let limits = process_guard::ProcessLimits {
            timeout: command_tts_timeout(&provider.config),
            ..self.process_limits
        };
        let output = process_guard::run_bounded_process(cmd, None, limits)
            .await
            .map_err(|e| process_guard::map_command_error(e, &provider.name))?;
        drop(input_path);
        if !output.status.success() {
            let stderr =
                process_guard::format_bounded_stderr(&output.stderr, output.stderr_truncated);
            let code = output.status.code().unwrap_or(-1);
            let prefix = format!(
                "TTS command provider '{}' exited with code {code}",
                provider.name
            );
            return Err(format_exit_detail(prefix, &stderr));
        }
        let result = Self::finish_command_tts_output(provider, &output_path, format, voice).await?;
        temp_guard.disarm();
        Ok(result)
    }

    async fn finish_command_tts_output(
        provider: &CommandTtsProviderConfig,
        output_path: &Path,
        format: &str,
        voice: Option<&str>,
    ) -> Result<String, ToolError> {
        let metadata = tokio::fs::metadata(output_path).await.map_err(|e| {
            ToolError::ExecutionFailed(format!(
                "TTS command provider '{}' produced no output at {}: {e}",
                provider.name,
                output_path.display()
            ))
        })?;
        if metadata.len() == 0 {
            return Err(ToolError::ExecutionFailed(format!(
                "TTS command provider '{}' produced no output",
                provider.name
            )));
        }
        let voice_compatible = command_tts_voice_compatible(&provider.config);
        let tag_prefix = if voice_compatible {
            "[[audio_as_voice]]"
        } else {
            "[[audio]]"
        };
        Ok(json!({
            "provider": provider.name,
            "transport": "command",
            "file": output_path.display().to_string(),
            "file_path": output_path.display().to_string(),
            "format": format,
            "voice": voice.unwrap_or(""),
            "bytes": metadata.len(),
            "voice_compatible": voice_compatible,
            "media_tag": format!("{tag_prefix}{}", output_path.display()),
        })
        .to_string())
    }

    /// Compose the OpenAI-audio gateway endpoint + bearer for a resolved
    /// managed config. Public visibility kept tight (`pub(crate)`) so the
    /// `tts_premium` handler can reuse it later if needed.
    pub(crate) fn openai_audio_managed_endpoint(
        cfg: &ManagedToolGatewayConfig,
    ) -> (String, String, &'static str) {
        let base = cfg.gateway_origin.trim_end_matches('/');
        (
            format!("{base}/audio/speech"),
            cfg.nous_user_token.clone(),
            "managed",
        )
    }

    /// Public accessor so other tool handlers (e.g. `tts_premium`) can reuse
    /// the ElevenLabs HTTP path without instantiating a second client.
    pub async fn synthesize_elevenlabs(
        &self,
        text: &str,
        voice: &str,
    ) -> Result<String, ToolError> {
        self.elevenlabs_tts(text, voice, None).await
    }
}

impl Default for MultiTtsBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl TtsBackend for MultiTtsBackend {
    async fn synthesize(
        &self,
        text: &str,
        voice: Option<&str>,
        provider: Option<&str>,
        output_path: Option<&str>,
        speed: Option<f64>,
    ) -> Result<String, ToolError> {
        // Default provider preference:
        // 1. ELEVENLABS_API_KEY set -> elevenlabs (highest quality)
        // 2. Otherwise OpenAI (cheapest HTTP-only path)
        // Zero-Python: edge_tts removed entirely - callers asking for
        // "edge_tts" receive a clear migration error.
        let resolved_provider_key =
            resolve_tts_provider_name(provider, &self.tts_config, self.elevenlabs_key.is_some());
        let resolved_provider = resolved_provider_key.as_str();
        let text = truncate_tts_text(text, resolved_provider, &self.tts_config);
        let text = text.as_ref();

        if let Some(command_provider) =
            resolve_command_provider_config(resolved_provider, &self.tts_config)
        {
            return self
                .command_tts(text, voice, &command_provider, output_path, speed)
                .await;
        }

        match resolved_provider {
            "elevenlabs" => {
                let voice = voice.unwrap_or("21m00Tcm4TlvDq8ikWAM"); // Rachel
                self.elevenlabs_tts(text, voice, output_path).await
            }
            "openai" => {
                let voice = voice.unwrap_or("alloy");
                self.openai_tts(text, voice, output_path, speed).await
            }
            "minimax" => {
                if !self.minimax_available {
                    return Err(ToolError::ExecutionFailed("MINIMAX_API_KEY not set".into()));
                }
                self.minimax
                    .synthesize(text, voice, Some(resolved_provider), output_path, speed)
                    .await
            }
            "piper" => self.piper_tts(text, voice, output_path).await,
            other => Err(unsupported_provider_error(other)),
        }
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "tts_coverage_gen.rs"]
mod coverage_gen;
