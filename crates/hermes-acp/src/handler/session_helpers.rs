fn params_obj(params: &Option<Value>) -> Option<&serde_json::Map<String, Value>> {
    params.as_ref()?.as_object()
}

fn param_str<'a>(p: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    p.get(key)?.as_str()
}

fn param_str_any<'a>(p: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| param_str(p, key))
}

const MAX_SESSION_PROFILE_LEN: usize = 64;
const MAX_SESSION_HOME_LEN: usize = 4096;
const MAX_SESSION_BASE_URL_LEN: usize = 2048;
const MAX_SESSION_FIELD_LEN: usize = 512;

fn validate_session_field(field: &str, raw: &str) -> Result<String, String> {
    if raw.len() > MAX_SESSION_FIELD_LEN {
        return Err(format!("invalid {field}: exceeds maximum length"));
    }
    if raw.chars().any(char::is_control) {
        return Err(format!("invalid {field}: contains control characters"));
    }
    Ok(raw.to_string())
}

fn opt_validated_field(
    p: &serde_json::Map<String, Value>,
    field: &str,
    keys: &[&str],
) -> Result<Option<String>, String> {
    param_str_any(p, keys)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| validate_session_field(field, value))
        .transpose()
}

fn validate_session_home(raw: &str) -> Result<String, String> {
    if raw.len() > MAX_SESSION_HOME_LEN {
        return Err("invalid home: exceeds maximum length".to_string());
    }
    if raw.chars().any(char::is_control) {
        return Err("invalid home: contains control characters".to_string());
    }
    if raw.starts_with("//") || raw.starts_with(r"\\") {
        return Err("invalid home: UNC and device paths are not allowed".to_string());
    }
    if Path::new(raw)
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
        || raw.split(['/', '\\']).any(|segment| segment == "..")
    {
        return Err("invalid home: parent directory traversal is not allowed".to_string());
    }
    Ok(raw.to_string())
}

fn validate_session_base_url(raw: &str) -> Result<String, String> {
    if raw.len() > MAX_SESSION_BASE_URL_LEN {
        return Err("invalid baseUrl: exceeds maximum length".to_string());
    }
    if raw.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err("invalid baseUrl: contains control or whitespace characters".to_string());
    }
    let parsed = Url::parse(raw).map_err(|_| "invalid baseUrl: malformed URL".to_string())?;
    let host_ok = parsed.host_str().is_some_and(|host| !host.is_empty());
    if !matches!(parsed.scheme(), "http" | "https") || !host_ok {
        return Err("invalid baseUrl: require http or https with non-empty host".to_string());
    }
    let authority = raw
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(rest))
        .unwrap_or_default();
    if authority.contains('@') {
        return Err("invalid baseUrl: embedded credentials are not allowed".to_string());
    }
    Ok(raw.to_string())
}

fn session_meta_from_params(
    p: &serde_json::Map<String, Value>,
) -> Result<SessionMetaUpdate, String> {
    let model = opt_validated_field(p, "model", &["model", "modelId", "model_id"])?;
    let provider = opt_validated_field(p, "provider", &["provider"])?;
    let api_mode = opt_validated_field(p, "apiMode", &["apiMode", "api_mode"])?;
    let base_url = param_str_any(p, &["baseUrl", "base_url"])
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(validate_session_base_url)
        .transpose()?;
    let profile = match param_str(p, "profile").map(str::trim) {
        Some("") | None => None,
        Some(profile) if valid_session_profile(profile) => Some(profile.to_string()),
        Some(profile) => {
            return Err(format!(
                "invalid profile '{profile}': start with ASCII alphanumeric, max {MAX_SESSION_PROFILE_LEN} chars, allow '-', '_', '.' without '..'"
            ))
        }
    };
    let home = param_str_any(
        p,
        &["home", "homeDir", "home_dir", "profileHome", "profile_home"],
    )
    .map(str::trim)
    .filter(|home| !home.is_empty())
    .map(validate_session_home)
    .transpose()?;
    let title = opt_validated_field(p, "title", &["title"])?;
    let mut config_options = HashMap::new();
    for (key, aliases) in [
        (
            "reasoning_effort",
            &["reasoningEffort", "reasoning_effort"][..],
        ),
        ("service_tier", &["serviceTier", "service_tier"][..]),
    ] {
        if let Some(value) = opt_validated_field(p, key, aliases)? {
            config_options.insert(key.to_string(), value);
        }
    }
    Ok(SessionMetaUpdate {
        model,
        provider,
        api_mode,
        base_url,
        profile,
        home,
        title,
        config_options,
        ..SessionMetaUpdate::default()
    })
}

fn valid_session_profile(profile: &str) -> bool {
    let mut chars = profile.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    profile.len() <= MAX_SESSION_PROFILE_LEN
        && first.is_ascii_alphanumeric()
        && !profile.contains("..")
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

fn context_usage_percent(used: u64, size: u64) -> f64 {
    if size == 0 {
        0.0
    } else {
        (used as f64 / size as f64) * 100.0
    }
}

fn param_value_as_string(p: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    let value = p.get(key)?;
    if let Some(s) = value.as_str() {
        Some(s.to_string())
    } else {
        Some(value.to_string())
    }
}

fn param_value_as_string_any(p: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| param_value_as_string(p, key))
}

fn slash_command_parts(text: &str) -> Option<(String, &str)> {
    let trimmed = text.trim_start();
    let rest = trimmed.strip_prefix('/')?;
    let (cmd, args) = rest
        .split_once(char::is_whitespace)
        .map(|(cmd, args)| (cmd, args.trim()))
        .unwrap_or((rest, ""));
    let cmd = cmd.split('@').next().unwrap_or(cmd).trim();
    (!cmd.is_empty()).then(|| (cmd.to_ascii_lowercase().replace('-', "_"), args))
}

fn content_value_to_text(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return Some(text.to_string());
    }
    if let Some(parts) = value.as_array() {
        let text = parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        return (!text.trim().is_empty()).then_some(text);
    }
    None
}

fn latest_user_prompt_text(history: &[Value]) -> Option<String> {
    history.iter().rev().find_map(|message| {
        (message.get("role").and_then(Value::as_str) == Some("user"))
            .then(|| message.get("content").and_then(content_value_to_text))
            .flatten()
    })
}

fn flatten_history_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| {
                if let Some(text) = part.as_str() {
                    return Some(text.trim());
                }
                let text = part
                    .get("text")
                    .or_else(|| {
                        (part.get("type").and_then(Value::as_str) == Some("text"))
                            .then(|| part.get("content"))
                            .flatten()
                    })
                    .and_then(Value::as_str)?;
                Some(text.trim())
            })
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn history_message_text(message: &Value) -> String {
    flatten_history_text(message.get("content"))
}

fn history_reasoning_text(message: &Value) -> String {
    ["reasoning_content", "reasoning"]
        .iter()
        .map(|key| flatten_history_text(message.get(*key)))
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

fn history_tool_call_arguments(tool_call: &Value) -> Option<Value> {
    let raw = tool_call
        .get("function")
        .and_then(|function| function.get("arguments"))
        .or_else(|| tool_call.get("arguments"))?;
    match raw {
        Value::String(text) => serde_json::from_str(text)
            .ok()
            .or_else(|| Some(json!(text))),
        Value::Null => None,
        other => Some(other.clone()),
    }
}

fn history_tool_call_name(tool_call: &Value) -> String {
    tool_call
        .get("function")
        .and_then(|function| function.get("name"))
        .or_else(|| tool_call.get("name"))
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("tool")
        .to_string()
}

fn session_info_refresh_timestamp() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .to_string()
}

fn merge_usage(left: Option<Usage>, right: Option<Usage>) -> Option<Usage> {
    match (left, right) {
        (None, None) => None,
        (Some(usage), None) | (None, Some(usage)) => Some(usage),
        (Some(mut left), Some(right)) => {
            left.input_tokens += right.input_tokens;
            left.output_tokens += right.output_tokens;
            left.total_tokens += right.total_tokens;
            left.thought_tokens = match (left.thought_tokens, right.thought_tokens) {
                (Some(a), Some(b)) => Some(a + b),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            left.cached_read_tokens = match (left.cached_read_tokens, right.cached_read_tokens) {
                (Some(a), Some(b)) => Some(a + b),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            Some(left)
        }
    }
}

fn prompt_response_value(stop_reason: StopReason, usage: Option<Usage>) -> Value {
    serde_json::to_value(PromptResponse { stop_reason, usage }).unwrap_or_else(|_| json!({}))
}

fn session_id_response(session_id: &str) -> Value {
    json!({"sessionId": session_id})
}

fn format_token_count_plain(value: u64) -> String {
    let raw = value.to_string();
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (idx, ch) in raw.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn session_title_from_history(history: &[Value]) -> Option<String> {
    history.iter().find_map(|message| {
        let role = message.get("role").and_then(Value::as_str)?;
        if role != "user" {
            return None;
        }
        let content = message.get("content")?;
        let text = if let Some(text) = content.as_str() {
            text.to_string()
        } else if let Some(parts) = content.as_array() {
            parts
                .iter()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            String::new()
        };
        let title = text.split_whitespace().collect::<Vec<_>>().join(" ");
        (!title.is_empty()).then(|| {
            if title.chars().count() > 80 {
                format!("{}...", title.chars().take(77).collect::<String>())
            } else {
                title
            }
        })
    })
}

fn session_display_title(session: &SessionState) -> Option<String> {
    session
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| session_title_from_history(&session.history))
}

fn session_info_value(session: &SessionState) -> Value {
    json!({
        "sessionId": session.session_id,
        "session_id": session.session_id,
        "cwd": session.cwd,
        "model": session.model,
        "provider": session.provider,
        "apiMode": session.api_mode,
        "baseUrl": session.base_url,
        "profile": session.profile,
        "home": session.home,
        "phase": session.phase,
        "historyLen": session.history.len(),
        "createdAt": session.created_at.to_string(),
        "updatedAt": session.updated_at.to_string(),
        "title": session_display_title(session),
    })
}
