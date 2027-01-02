// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// Extract the last user and assistant content from a message slice for memory sync.
fn extract_last_user_assistant(messages: &[Message]) -> (String, String) {
    let user = latest_prompt_text(messages, ImageMarkers::Keep)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_default();
    let assistant = messages
        .iter()
        .rev()
        .find(|m| matches!(m.role, hermes_core::MessageRole::Assistant))
        .and_then(|m| m.content.clone())
        .unwrap_or_default();
    (user, assistant)
}

/// Guards should judge the request without asking the reply to name staged images.
fn latest_user_content(messages: &[Message]) -> Option<std::borrow::Cow<'_, str>> {
    latest_prompt_text(messages, ImageMarkers::Omit)
}

enum ImageMarkers {
    Keep,
    Omit,
}

fn latest_prompt_text(
    messages: &[Message],
    markers: ImageMarkers,
) -> Option<std::borrow::Cow<'_, str>> {
    let content = messages
        .iter()
        .rev()
        .find(|m| matches!(m.role, hermes_core::MessageRole::User))
        .and_then(|m| m.content.as_deref())?;
    let Some(parts) = crate::provider::parse_acp_multimodal_parts(content) else {
        return Some(std::borrow::Cow::Borrowed(content));
    };
    let mut words = parts
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    if matches!(markers, ImageMarkers::Omit) {
        let _ = STAGED_IMAGE_MARKERS.try_with(|suffix| {
            if let Some(end) = words.strip_suffix(suffix.as_str()).map(str::len) {
                crate::budget::truncate_utf8(&mut words, end);
            }
        });
    }
    Some(std::borrow::Cow::Owned(words))
}

tokio::task_local! {
    static STAGED_IMAGE_MARKERS: String;
}

impl AgentLoop {
    /// Exclude the exact suffix the desktop added to this turn from intent checks.
    /// The model, transcript and memory still receive the full prompt.
    pub async fn with_staged_image_markers<F: std::future::Future>(
        markers: String,
        turn: F,
    ) -> F::Output {
        STAGED_IMAGE_MARKERS.scope(markers, turn).await
    }
}

fn extract_session_objective(messages: &[Message]) -> Option<String> {
    messages
        .iter()
        .find(|m| matches!(m.role, hermes_core::MessageRole::System))
        .and_then(|m| m.content.as_deref())
        .and_then(|content| content.strip_prefix(SESSION_OBJECTIVE_PREFIX))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn detect_repo_review_intent(messages: &[Message]) -> bool {
    repo_report_intent::repo_review_request(messages).is_some()
}

fn objective_mode_active(messages: &[Message]) -> bool {
    let user = latest_user_content(messages)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let objective = extract_session_objective(messages)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let combined = format!("{} {}", user, objective);
    let objective_active = !objective.is_empty()
        || user.contains("/objective")
        || user.contains("objective:")
        || user.contains("goal:");
    let repo_like = detect_repo_review_intent(messages)
        || combined.contains("plan")
        || combined.contains("analysis")
        || combined.contains("review");
    objective_active && repo_like
}

fn detect_communication_intent(messages: &[Message]) -> bool {
    let text = latest_user_content(messages)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let comm_terms = [
        "telegram",
        "discord",
        "slack",
        "whatsapp",
        "signal",
        "notify",
        "notification",
        "send message",
        "message me",
        "dm",
    ];
    comm_terms.iter().any(|needle| text.contains(needle))
}

fn detect_tool_profile_escape_hatch(messages: &[Message]) -> bool {
    let text = latest_user_content(messages)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let escape_terms = [
        "allow all tools",
        "disable narrowing",
        "open tool profile",
        "no tool filtering",
        "bypass tool profile",
    ];
    escape_terms.iter().any(|needle| text.contains(needle))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepoReviewToolProfileMode {
    Off,
    Balanced,
    Focus,
}

impl RepoReviewToolProfileMode {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "open" => Some(Self::Off),
            "balanced" | "default" => Some(Self::Balanced),
            "focus" | "strict" => Some(Self::Focus),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Balanced => "balanced",
            Self::Focus => "focus",
        }
    }
}

fn repo_review_tool_profile_mode() -> RepoReviewToolProfileMode {
    std::env::var("HERMES_REPO_REVIEW_TOOL_PROFILE_MODE")
        .ok()
        .as_deref()
        .and_then(RepoReviewToolProfileMode::parse)
        .unwrap_or(RepoReviewToolProfileMode::Balanced)
}

fn terminal_command_system_hint(tool_schemas: &[ToolSchema]) -> Option<&'static str> {
    if !tool_schemas.iter().any(|tool| tool.name == "terminal") {
        return None;
    }
    Some(
        "[SYSTEM] Terminal command contract: the `terminal` tool already executes commands through the configured shell. \
         Do not wrap commands in `bash -lc`, `sh -c`, or `zsh -c`; those shell-string wrappers require explicit approval. \
         Prefer direct commands and separate terminal calls for read-only probes.",
    )
}

fn detect_google_workspace_intent(messages: &[Message]) -> bool {
    let user = messages
        .iter()
        .filter(|message| matches!(message.role, MessageRole::User))
        .filter_map(|message| message.content.as_deref())
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();
    let objective = extract_session_objective(messages)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let combined = format!("{} {}", user, objective);
    combined.contains("gmail")
        || combined.contains("google workspace")
        || combined.contains("google cli")
        || combined.contains("@gmail.com")
        || (combined.contains("google") && combined.contains("email"))
}

fn history_includes_google_workspace_auth_blocker(messages: &[Message]) -> bool {
    messages.iter().any(|m| {
        if !matches!(m.role, MessageRole::Tool) || m.name.as_deref() != Some("terminal") {
            return false;
        }
        let content = m
            .content
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        content.contains("not_authenticated")
            || content.contains("not authenticated")
            || content.contains("no token at")
            || content.contains("run the setup script first")
    })
}
