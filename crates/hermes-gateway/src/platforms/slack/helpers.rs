// ---------------------------------------------------------------------------
// Utility functions
// ---------------------------------------------------------------------------

use super::*;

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

fn slack_mention_pattern_sources(configured: &[String]) -> Vec<String> {
    let mut patterns: Vec<String> = configured
        .iter()
        .flat_map(|pattern| parse_slack_mention_pattern_values(pattern))
        .collect();
    if patterns.is_empty() {
        if let Ok(raw) = std::env::var("SLACK_MENTION_PATTERNS") {
            patterns = parse_slack_mention_pattern_values(&raw);
        }
    }
    patterns
}

const SLACK_MENTION_REGEX_SIZE_LIMIT: usize = 256 * 1024;
const SLACK_MENTION_CACHE_MAX_ENTRIES: usize = 32;

struct MentionPatternCache {
    order: std::collections::VecDeque<Vec<String>>,
    map: std::collections::HashMap<Vec<String>, Arc<Vec<Regex>>>,
}

impl MentionPatternCache {
    fn new() -> Self {
        Self {
            order: std::collections::VecDeque::new(),
            map: std::collections::HashMap::new(),
        }
    }

    fn get(&self, key: &[String]) -> Option<Arc<Vec<Regex>>> {
        self.map.get(key).cloned()
    }

    fn insert(&mut self, key: Vec<String>, compiled: Arc<Vec<Regex>>) {
        if self.map.contains_key(&key) {
            return;
        }
        if self.map.len() >= SLACK_MENTION_CACHE_MAX_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, compiled);
    }
}

static SLACK_MENTION_PATTERN_CACHE: std::sync::LazyLock<Mutex<MentionPatternCache>> =
    std::sync::LazyLock::new(|| Mutex::new(MentionPatternCache::new()));

pub(super) fn compile_slack_mention_patterns(configured: &[String]) -> Arc<Vec<Regex>> {
    let sources = slack_mention_pattern_sources(configured);
    if let Some(cached) = SLACK_MENTION_PATTERN_CACHE
        .lock()
        .ok()
        .and_then(|cache| cache.get(&sources))
    {
        return cached;
    }

    let compiled: Arc<Vec<Regex>> = Arc::new(
        sources
            .iter()
            .filter_map(|pattern| {
                match RegexBuilder::new(pattern)
                    .case_insensitive(true)
                    .size_limit(SLACK_MENTION_REGEX_SIZE_LIMIT)
                    .dfa_size_limit(SLACK_MENTION_REGEX_SIZE_LIMIT)
                    .build()
                {
                    Ok(regex) => Some(regex),
                    Err(err) => {
                        warn!(pattern = %pattern, error = %err, "Invalid Slack mention pattern");
                        None
                    }
                }
            })
            .collect(),
    );

    if let Ok(mut cache) = SLACK_MENTION_PATTERN_CACHE.lock() {
        cache.insert(sources, Arc::clone(&compiled));
    }
    compiled
}

pub(super) fn slack_message_matches_mention_patterns(text: &str, configured: &[String]) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    compile_slack_mention_patterns(configured)
        .iter()
        .any(|pattern| pattern.is_match(text))
}

pub(super) fn slack_message_is_addressed(
    text: &str,
    bot_user_id: Option<&str>,
    mention_patterns: &[String],
) -> bool {
    if let Some(bot_user_id) = bot_user_id.map(str::trim).filter(|s| !s.is_empty()) {
        if text.contains(&format!("<@{bot_user_id}>")) {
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
mod mention_cache_tests {
    use super::*;

    #[test]
    fn mention_pattern_cache_reuses_and_bounds_entries() {
        let patterns = vec!["hermes_cache_hit_test".to_string()];
        let first = compile_slack_mention_patterns(&patterns);
        let second = compile_slack_mention_patterns(&patterns);
        assert!(Arc::ptr_eq(&first, &second));
        assert!(slack_message_matches_mention_patterns(
            "ping HERMES_CACHE_HIT_TEST",
            &patterns
        ));

        for idx in 0..(SLACK_MENTION_CACHE_MAX_ENTRIES + 8) {
            let unique = vec![format!("hermes_evict_pattern_{idx}")];
            let _ = compile_slack_mention_patterns(&unique);
        }
        let mut cache = SLACK_MENTION_PATTERN_CACHE.lock().expect("cache lock");
        assert!(cache.map.len() <= SLACK_MENTION_CACHE_MAX_ENTRIES);
        assert!(cache.order.len() <= SLACK_MENTION_CACHE_MAX_ENTRIES);
        if let Some((existing_key, existing_val)) = cache
            .map
            .iter()
            .next()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
        {
            cache.insert(existing_key, existing_val);
        }
    }

    #[test]
    fn mention_pattern_cache_ignores_a_repeated_key() {
        let mut cache = MentionPatternCache::new();
        let key = vec!["hermes_repeat".to_string()];
        cache.insert(key.clone(), Arc::new(Vec::new()));
        cache.insert(key, Arc::new(Vec::new()));
        assert_eq!(cache.order.len(), 1);
        assert_eq!(cache.map.len(), 1);
    }

    #[test]
    fn mention_pattern_cache_evicts_only_when_full() {
        let mut cache = MentionPatternCache::new();
        let keys: Vec<Vec<String>> = (0..=SLACK_MENTION_CACHE_MAX_ENTRIES)
            .map(|idx| vec![format!("hermes_bound_{idx}")])
            .collect();
        for (idx, key) in keys.iter().enumerate() {
            cache.insert(key.clone(), Arc::new(Vec::new()));
            let expected = (idx + 1).min(SLACK_MENTION_CACHE_MAX_ENTRIES);
            assert_eq!(cache.map.len(), expected, "after {} inserts", idx + 1);
        }
        assert!(cache.get(&keys[0]).is_none());
        assert!(cache.get(&keys[1]).is_some());
    }

    #[test]
    fn mention_pattern_compiler_enforces_regex_size_limit() {
        let oversized = vec!["a{1000}{1000}".to_string()];
        let compiled = compile_slack_mention_patterns(&oversized);
        assert!(compiled.is_empty());
    }
}
