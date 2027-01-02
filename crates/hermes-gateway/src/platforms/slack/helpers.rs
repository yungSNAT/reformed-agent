// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// ---------------------------------------------------------------------------
// Utility functions
// ---------------------------------------------------------------------------

use std::collections::VecDeque;
use std::sync::{LazyLock, RwLock};

use super::*;

const SLACK_MENTION_CACHE_CAPACITY: usize = 64;

struct CachedSlackMentionPatterns {
    configured: Vec<String>,
    env_fallback: Option<Option<String>>,
    compiled: Arc<[Regex]>,
}

static SLACK_MENTION_PATTERN_CACHE: LazyLock<RwLock<VecDeque<CachedSlackMentionPatterns>>> =
    LazyLock::new(|| RwLock::new(VecDeque::new()));

pub(super) fn reactions_toggle_enabled(raw: Option<&str>, default_enabled: bool) -> bool {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(value) => {
            let lowered = value.to_ascii_lowercase();
            !matches!(lowered.as_str(), "false" | "0" | "no")
        }
        None => default_enabled,
    }
}

pub(super) fn slack_event_is_dm(envelope: &SocketModeEnvelope, channel_id: &str) -> bool {
    let channel_type = envelope
        .payload
        .as_ref()
        .and_then(|payload| payload.get("event"))
        .and_then(|event| event.get("channel_type"))
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    matches!(channel_type, "im" | "mpim") || channel_id.starts_with('D')
}

pub(super) fn slack_value_string(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub(super) fn parse_slack_scope_header(raw: &str) -> BTreeSet<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|scope| !scope.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

pub(super) fn slack_mime_key(raw: &str) -> String {
    raw.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn slack_filename_ext(file_name: &str) -> Option<String> {
    Path::new(file_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{}", ext.to_ascii_lowercase()))
}

fn slack_stt_extension_supported(ext: &str) -> bool {
    SLACK_STT_SUPPORTED_EXTS.contains(&ext)
}

pub(super) fn resolve_slack_audio_ext(file_name: Option<&str>, mimetype: Option<&str>) -> String {
    if let Some(ext) = file_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .and_then(slack_filename_ext)
        .filter(|ext| slack_stt_extension_supported(ext))
    {
        return ext;
    }

    let mime_key = mimetype.map(slack_mime_key).unwrap_or_default();
    if let Some((_, ext)) = SLACK_AUDIO_MIME_TO_EXT
        .iter()
        .find(|(known, _)| *known == mime_key)
    {
        return (*ext).to_string();
    }

    ".m4a".to_string()
}

pub(super) fn slack_audio_mime_for_ext(ext: &str) -> &'static str {
    SLACK_EXT_TO_AUDIO_MIME
        .iter()
        .find_map(|(known, mime)| (*known == ext).then_some(*mime))
        .unwrap_or("audio/mp4")
}

pub(super) fn slack_file_is_voice_clip(name: Option<&str>, subtype: Option<&str>) -> bool {
    if subtype
        .map(str::trim)
        .map(|s| s.eq_ignore_ascii_case("slack_audio"))
        .unwrap_or(false)
    {
        return true;
    }

    name.map(str::trim)
        .map(|s| s.to_ascii_lowercase())
        .map(|s| s.starts_with("audio_message"))
        .unwrap_or(false)
}

pub(super) fn slack_media_kind(
    name: Option<&str>,
    mimetype: Option<&str>,
    subtype: Option<&str>,
) -> SlackMediaKind {
    let mime_key = mimetype.map(slack_mime_key).unwrap_or_default();
    let ext = name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .and_then(slack_filename_ext);
    let voice_clip = slack_file_is_voice_clip(name, subtype);

    if mime_key.starts_with("audio/") || voice_clip {
        return SlackMediaKind::Audio;
    }

    if matches!(
        ext.as_deref(),
        Some(".m4a" | ".mp3" | ".mpeg" | ".mpga" | ".wav" | ".ogg" | ".aac" | ".flac")
    ) {
        return SlackMediaKind::Audio;
    }

    if mime_key.starts_with("video/")
        || matches!(ext.as_deref(), Some(".mp4" | ".m4v" | ".mov" | ".webm"))
    {
        return SlackMediaKind::Video;
    }

    if mime_key.starts_with("image/")
        || matches!(
            ext.as_deref(),
            Some(".png" | ".jpg" | ".jpeg" | ".gif" | ".webp")
        )
    {
        return SlackMediaKind::Image;
    }

    if mime_key.starts_with("application/")
        || mime_key.starts_with("text/")
        || matches!(
            ext.as_deref(),
            Some(".pdf" | ".md" | ".txt" | ".csv" | ".json" | ".docx" | ".xlsx" | ".pptx" | ".zip")
        )
    {
        return SlackMediaKind::Document;
    }

    SlackMediaKind::Unsupported
}

pub(super) fn parse_slack_media_files(event: &serde_json::Value) -> Vec<SlackMediaFile> {
    event
        .get("files")
        .and_then(|files| files.as_array())
        .map(|files| {
            files
                .iter()
                .filter_map(SlackMediaFile::from_value)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn parse_slack_mention_pattern_values(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        match value {
            serde_json::Value::Array(values) => {
                return values
                    .into_iter()
                    .filter_map(|value| match value {
                        serde_json::Value::String(s) => Some(s),
                        serde_json::Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            serde_json::Value::String(s) => {
                return s
                    .trim()
                    .split(',')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            _ => {}
        }
    }

    trimmed
        .replace('\n', ",")
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_configured_slack_patterns(configured: &[String]) -> Vec<String> {
    configured
        .iter()
        .flat_map(|pattern| parse_slack_mention_pattern_values(pattern))
        .collect()
}

fn compile_slack_regex_list(sources: Vec<String>) -> Vec<Regex> {
    sources
        .into_iter()
        .filter_map(
            |pattern| match RegexBuilder::new(&pattern).case_insensitive(true).build() {
                Ok(regex) => Some(regex),
                Err(err) => {
                    warn!(pattern = %pattern, error = %err, "Invalid Slack mention pattern");
                    None
                }
            },
        )
        .collect()
}

fn lookup_cached_slack_patterns(
    configured: &[String],
    env_cache: &mut Option<Option<String>>,
    read_env: &mut impl FnMut() -> Option<String>,
) -> Option<Arc<[Regex]>> {
    let cache = SLACK_MENTION_PATTERN_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = cache
        .iter()
        .find(|entry| entry.configured.as_slice() == configured)?;
    match &entry.env_fallback {
        None => Some(Arc::clone(&entry.compiled)),
        Some(expected_env) => {
            let current_env = env_cache.get_or_insert_with(read_env);
            (expected_env == current_env).then(|| Arc::clone(&entry.compiled))
        }
    }
}

fn store_cached_slack_patterns(
    configured: &[String],
    env_fallback: Option<Option<String>>,
    compiled: Arc<[Regex]>,
) {
    let mut cache = SLACK_MENTION_PATTERN_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.retain(|entry| entry.configured.as_slice() != configured);
    if cache.len() >= SLACK_MENTION_CACHE_CAPACITY {
        cache.pop_front();
    }
    cache.push_back(CachedSlackMentionPatterns {
        configured: configured.to_vec(),
        env_fallback,
        compiled,
    });
}

fn cached_slack_mention_patterns_with(
    configured: &[String],
    mut read_env: impl FnMut() -> Option<String>,
) -> Arc<[Regex]> {
    let mut env_cache = None;
    if let Some(compiled) = lookup_cached_slack_patterns(configured, &mut env_cache, &mut read_env)
    {
        return compiled;
    }
    let mut sources = parse_configured_slack_patterns(configured);
    let env_fallback = if sources.is_empty() {
        let env_val = env_cache.unwrap_or_else(read_env);
        if let Some(raw) = env_val.as_deref() {
            sources = parse_slack_mention_pattern_values(raw);
        }
        Some(env_val)
    } else {
        None
    };
    let compiled: Arc<[Regex]> = Arc::from(compile_slack_regex_list(sources));
    store_cached_slack_patterns(configured, env_fallback, Arc::clone(&compiled));
    compiled
}

fn cached_slack_mention_patterns(configured: &[String]) -> Arc<[Regex]> {
    cached_slack_mention_patterns_with(configured, || std::env::var("SLACK_MENTION_PATTERNS").ok())
}

#[cfg(test)]
pub(super) fn compile_slack_mention_patterns(configured: &[String]) -> Vec<Regex> {
    cached_slack_mention_patterns(configured).to_vec()
}

pub(super) fn slack_message_matches_mention_patterns(text: &str, configured: &[String]) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    cached_slack_mention_patterns(configured)
        .iter()
        .any(|pattern| pattern.is_match(text))
}

fn contains_slack_bot_mention(text: &str, bot_user_id: &str) -> bool {
    let mut rest = text;
    while let Some(idx) = rest.find("<@") {
        let after = &rest[idx + 2..];
        if let Some(tail) = after.strip_prefix(bot_user_id) {
            if tail.starts_with('>') {
                return true;
            }
        }
        rest = after;
    }
    false
}

pub(super) fn slack_message_is_addressed(
    text: &str,
    bot_user_id: Option<&str>,
    mention_patterns: &[String],
) -> bool {
    if let Some(bot_user_id) = bot_user_id.map(str::trim).filter(|s| !s.is_empty()) {
        if contains_slack_bot_mention(text, bot_user_id) {
            return true;
        }
    }
    slack_message_matches_mention_patterns(text, mention_patterns)
}

/// Split a message into chunks that fit within the given max length.
pub(super) fn split_message(text: &str, max_len: usize) -> Vec<String> {
    if text.len() <= max_len {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut start = 0;

    while start < text.len() {
        // Cut on a character boundary; a cut inside a multi-byte character
        // panics. Take at least one character so a tiny limit still advances.
        let mut end = text.floor_char_boundary((start + max_len).min(text.len()));
        if end == start {
            end = text.ceil_char_boundary(start + 1);
        }

        if end >= text.len() {
            chunks.push(text[start..].to_string());
            break;
        }

        let break_at = text[start..end]
            .rfind('\n')
            .map(|pos| start + pos + 1)
            .unwrap_or(end);

        chunks.push(text[start..break_at].to_string());
        start = break_at;
    }

    chunks
}

pub(super) fn slack_image_url_blocks(
    image_url: &str,
    caption: Option<&str>,
) -> (serde_json::Value, String) {
    let caption = caption.map(str::trim).filter(|s| !s.is_empty());
    let mut blocks = Vec::new();

    if let Some(text) = caption {
        blocks.push(serde_json::json!({
            "type": "section",
            "text": { "type": "mrkdwn", "text": text }
        }));
    }

    blocks.push(serde_json::json!({
        "type": "image",
        "image_url": image_url,
        "alt_text": caption.unwrap_or("image")
    }));

    let fallback = caption.unwrap_or(image_url).to_string();
    (serde_json::Value::Array(blocks), fallback)
}

#[cfg(test)]
#[path = "helpers_mention_tests.rs"]
mod mention_tests;
