//! Operator-selected Gemini Transcribe. This route never uses an OpenAI gateway.

use super::env_trimmed;
use base64::Engine;
use hermes_core::ToolError;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use tokio::io::AsyncReadExt;

const MODEL: &str = "gemini-transcribe-1";
const ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1beta/interactions";
// Leave room for base64 and JSON in a 20 MB inline request.
const MAX_BYTES: usize = 14 * 1024 * 1024;

pub(super) struct Options {
    model: String,
    language: Option<String>,
    smart: bool,
}

fn field<'a>(section: &'a Value, name: &str) -> Option<&'a str> {
    section
        .get(name)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_gemini(value: &str) -> bool {
    value.eq_ignore_ascii_case("gemini")
}

pub(super) fn profile(home: &Path, environment: Option<&str>) -> Option<Value> {
    let read = || hermes_config::try_load_effective_config_yaml_value(&home.join("config.yaml"));
    let settings = match hermes_config::managed_scope_dir() {
        Some(dir) => hermes_config::managed_config::with_managed_config(&dir, read).ok()?,
        None => read(),
    }
    .ok()?
    .unwrap_or_default();
    let stt = &settings["stt"];
    if !(stt.is_null() || stt.is_object())
        || !(stt["provider"].is_null() || stt["provider"].is_string())
    {
        return None;
    }
    // A relative home can point at a project's settings. Never take a new
    // audio destination from that file. Keep other providers' routing intact.
    let selected = field(stt, "provider").is_some_and(is_gemini);
    if home.is_relative() && selected {
        return None;
    }
    if !selected && !environment.is_some_and(is_gemini) {
        return Some(Value::Null);
    }
    // Keep only routing fields. The profile may contain unrelated credentials.
    let gemini = &stt["gemini"];
    if !(gemini.is_null() || gemini.is_object())
        || !(stt["language"].is_null() || stt["language"].is_string())
        || ["model", "language", "mode", "base_url"]
            .iter()
            .any(|&key| !gemini[key].is_null() && !gemini[key].is_string())
    {
        return None;
    }
    Some(json!({
        "provider": field(stt, "provider"),
        "language": field(stt, "language"),
        "gemini": {
            "model": field(gemini, "model"),
            "language": field(gemini, "language"),
            "mode": field(gemini, "mode"),
            "base_url": field(gemini, "base_url"),
        }
    }))
}

pub(super) fn select(
    stt: &Value,
    environment: Option<&str>,
    requested: Option<&str>,
    model: Option<&str>,
) -> Result<Option<Options>, ToolError> {
    let profile = field(stt, "provider");
    if !environment.is_some_and(is_gemini) && !profile.is_some_and(is_gemini) {
        if requested.is_some_and(is_gemini)
            || model.is_some_and(|m| m.to_ascii_lowercase().starts_with("gemini-transcribe-"))
        {
            return Err(ToolError::InvalidParams(
                "Select gemini in stt.provider or HERMES_STT_PROVIDER first".into(),
            ));
        }
        return Ok(None);
    }
    if [profile, environment, requested]
        .into_iter()
        .flatten()
        .any(|s| !is_gemini(s))
    {
        return Err(ToolError::InvalidParams(
            "Conflicting speech providers for Gemini".into(),
        ));
    }
    let config = &stt["gemini"];
    if field(config, "base_url").is_some_and(|url| {
        url.trim_end_matches('/') != "https://generativelanguage.googleapis.com/v1beta"
    }) {
        return Err(ToolError::InvalidParams(
            "Custom Gemini transcription endpoints are not supported".into(),
        ));
    }
    let pinned = field(config, "model").unwrap_or(MODEL);
    if model.is_some_and(|m| m != pinned)
        || !pinned.starts_with("gemini-transcribe-")
        || !pinned
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return Err(ToolError::InvalidParams(
            "Use the configured Gemini transcription model".into(),
        ));
    }
    let smart = match field(config, "mode")
        .unwrap_or("verbatim")
        .to_ascii_lowercase()
        .as_str()
    {
        "verbatim" => false,
        "smart" => true,
        _ => {
            return Err(ToolError::InvalidParams(
                "Use verbatim or smart for stt.gemini.mode".into(),
            ))
        }
    };
    Ok(Some(Options {
        model: pinned.to_owned(),
        language: field(config, "language")
            .or_else(|| field(stt, "language"))
            .map(str::to_owned),
        smart,
    }))
}

fn api_key() -> Result<String, ToolError> {
    env_trimmed("GEMINI_API_KEY")
        .or_else(|| env_trimmed("GOOGLE_API_KEY"))
        .ok_or_else(|| {
            ToolError::ExecutionFailed(
                "Gemini Transcribe requires GEMINI_API_KEY or GOOGLE_API_KEY".into(),
            )
        })
}

fn mime_type(format: &str) -> Result<&'static str, ToolError> {
    match format.trim_start_matches('.').to_ascii_lowercase().as_str() {
        "mp3" => Ok("audio/mp3"),
        "mpga" | "mpeg" => Ok("audio/mpeg"),
        "wav" => Ok("audio/wav"),
        "m4a" | "mp4" => Ok("audio/m4a"),
        "aac" => Ok("audio/aac"),
        "flac" => Ok("audio/flac"),
        "oga" | "ogg" => Ok("audio/ogg"),
        "opus" => Ok("audio/opus"),
        "webm" => Ok("audio/webm"),
        "aif" | "aiff" => Ok("audio/aiff"),
        _ => Err(ToolError::InvalidParams(
            "Unsupported audio format for Gemini".into(),
        )),
    }
}

fn payload(
    bytes: &[u8],
    format: &str,
    language: Option<&str>,
    smart: bool,
    model: &str,
) -> Result<Value, ToolError> {
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return Err(ToolError::InvalidParams(
            "Gemini Transcribe needs a non-empty audio clip of at most 14 MiB".into(),
        ));
    }
    let mime = mime_type(format)?;
    let mut options = json!({"mode":{"type":"verbatim"}});
    if let Some(code) = language
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "auto")
    {
        if code.len() > 64 || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(ToolError::InvalidParams(
                "Invalid speech language code".into(),
            ));
        }
        options["language_codes"] = json!([code]);
    }
    if smart {
        options["mode"] = "smart".into();
    }
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(json!({
        "model": model,
        "store": false,
        "generation_config":{"transcription_config":options},
        "input": [{"type":"audio", "mime_type":mime, "data":data}]
    }))
}

async fn post(endpoint: &str, key: &str, body: Value) -> Result<String, ToolError> {
    let failed = |_| ToolError::ExecutionFailed("Gemini transcription request failed".into());
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(failed)?;
    let response = client
        .post(endpoint)
        .header("x-goog-api-key", key)
        .json(&body)
        .send()
        .await
        .map_err(failed)?;
    if !response.status().is_success() {
        return Err(ToolError::ExecutionFailed(format!(
            "Gemini transcription failed (HTTP {})",
            response.status().as_u16()
        )));
    }
    let body = response.json::<Value>().await.map_err(failed)?;
    hermes_intelligence::transcription::gemini_transcript_text(&body).ok_or_else(|| {
        ToolError::ExecutionFailed("Gemini returned an incomplete transcription".into())
    })
}

/// Transcribe an explicitly selected gateway voice input without consulting CLI settings.
pub async fn transcribe(
    audio: &[u8],
    format: &str,
    language: Option<&str>,
    smart: bool,
) -> Result<String, ToolError> {
    post(
        ENDPOINT,
        &api_key()?,
        payload(audio, format, language, smart, MODEL)?,
    )
    .await
}

impl Options {
    pub(super) async fn transcribe_file(
        &self,
        path: &str,
        language: Option<&str>,
        response_format: Option<&str>,
    ) -> Result<String, ToolError> {
        if response_format.is_some_and(|f| !matches!(f, "text" | "json")) {
            return Err(ToolError::InvalidParams(
                "Gemini supports text or json transcripts".into(),
            ));
        }
        self.send_file(path, language, response_format, ENDPOINT, &api_key()?)
            .await
    }

    async fn send_file(
        &self,
        path: &str,
        language: Option<&str>,
        response_format: Option<&str>,
        endpoint: &str,
        key: &str,
    ) -> Result<String, ToolError> {
        let format = Path::new(path)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        mime_type(format)?;
        let read_error = |e| ToolError::ExecutionFailed(format!("Cannot read audio file: {e}"));
        let file = tokio::fs::File::open(path).await.map_err(read_error)?;
        let mut bytes = Vec::new();
        file.take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(read_error)?;
        let body = payload(
            &bytes,
            format,
            language.or(self.language.as_deref()),
            self.smart,
            &self.model,
        )?;
        let text = post(endpoint, key, body).await?;
        Ok(json!({
            "audio_path": path,
            "model": self.model,
            "provider": "gemini",
            "text": text,
            "response_format": response_format.unwrap_or("json"),
            "transport": "direct",
            "status": "transcribed",
        })
        .to_string())
    }
}

#[cfg(test)]
mod tests;
