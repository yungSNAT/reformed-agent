// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

pub(in crate::tui) fn is_ctrl_c(key: &KeyEvent) -> bool {
    matches!(key.code, crossterm::event::KeyCode::Char('\u{3}'))
        || (key
            .modifiers
            .contains(crossterm::event::KeyModifiers::CONTROL)
            && matches!(key.code, crossterm::event::KeyCode::Char('c' | 'C')))
}

/// The character a key types, or `None` for a shortcut. Windows reports AltGr,
/// which types `@`, `{` or `ę` on many keyboards, as Ctrl+Alt. AltGr types no
/// plain letter or digit, so Ctrl+Alt with one is still a shortcut.
pub(in crate::tui) fn typed_char(key: &KeyEvent) -> Option<char> {
    use crossterm::event::{KeyCode, KeyModifiers};
    let KeyCode::Char(ch) = key.code else {
        return None;
    };
    if ch.is_control() {
        return None;
    }
    let alt_gr = KeyModifiers::CONTROL | KeyModifiers::ALT;
    let held = key.modifiers & !KeyModifiers::SHIFT;
    let typed = held.is_empty() || (held == alt_gr && !ch.is_ascii_alphanumeric());
    typed.then_some(ch)
}

pub(in crate::tui) fn is_submit_shortcut(key: &KeyEvent, _input: &str) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    let mods = key.modifiers;

    // Some PTY harnesses deliver Enter as a raw CR/LF character rather than
    // `KeyCode::Enter`; accept both so interactive smoke tests and terminals
    // with reduced key translation still submit slash commands.
    if matches!(key.code, KeyCode::Char('\r' | '\n')) {
        return true;
    }

    if key.code == KeyCode::Enter {
        if mods.contains(KeyModifiers::SHIFT) {
            return false;
        }
        if mods.is_empty()
            || mods.contains(KeyModifiers::CONTROL)
            || mods.contains(KeyModifiers::ALT)
        {
            return true;
        }
    }

    // Fallback for terminals that encode Ctrl+Enter as Ctrl+M.
    key.code == KeyCode::Char('m') && mods.contains(KeyModifiers::CONTROL)
}

pub(in crate::tui) fn parse_slash_parts(input: &str) -> Option<(String, Vec<String>)> {
    if !commands::is_slash_command(input, None) {
        return None;
    }
    let mut iter = input.split_whitespace();
    let cmd = iter.next()?.to_string();
    let args = iter.map(ToString::to_string).collect::<Vec<_>>();
    Some((cmd, args))
}

#[derive(Debug, Clone)]
pub(in crate::tui) struct InteractiveQuestionRequest {
    pub(in crate::tui) prompt: String,
    pub(in crate::tui) options: Vec<PickerItem>,
}

pub(in crate::tui) fn strip_question_option_marker(line: &str) -> String {
    let trimmed = line.trim();
    if let Some(body) = trimmed.strip_prefix("- ") {
        return body.trim().to_string();
    }
    if let Some(body) = trimmed.strip_prefix("* ") {
        return body.trim().to_string();
    }
    if let Some(body) = trimmed.strip_prefix("+ ") {
        return body.trim().to_string();
    }
    if let Some((_marker, body)) = parse_markdown_numbered_marker(trimmed) {
        return body.trim().to_string();
    }
    trimmed.to_string()
}

pub(in crate::tui) fn parse_question_option(value: &str) -> PickerItem {
    let raw = value.trim();
    if let Some((label, detail)) = raw.split_once("::") {
        return PickerItem {
            label: label.trim().to_string(),
            detail: detail.trim().to_string(),
            value: label.trim().to_string(),
        };
    }
    PickerItem {
        label: raw.to_string(),
        detail: String::new(),
        value: raw.to_string(),
    }
}

pub(in crate::tui) fn parse_interactive_question_request(
    input: &str,
) -> Result<InteractiveQuestionRequest, String> {
    let trimmed = input.trim();
    if !(trimmed.starts_with("/ask") || trimmed.starts_with("/question")) {
        return Err("not an interactive question command".to_string());
    }
    let cmd = trimmed
        .split_whitespace()
        .next()
        .ok_or_else(|| "missing command".to_string())?;
    let rest = trimmed.strip_prefix(cmd).unwrap_or("").trim();
    if rest.is_empty() || rest.eq_ignore_ascii_case("help") {
        return Err("Usage: `/ask <question> | <option 1> | <option 2> [| <option 3> ...]`\nAlternative multiline format:\n`/ask\\n<question>\\n- <option 1>\\n- <option 2>`".to_string());
    }

    if rest.eq_ignore_ascii_case("demo") {
        return Ok(InteractiveQuestionRequest {
            prompt: "How should we proceed?".to_string(),
            options: vec![
                PickerItem {
                    label: "Continue implementation (Recommended)".to_string(),
                    detail: "Keep shipping patches now.".to_string(),
                    value: "Continue implementation".to_string(),
                },
                PickerItem {
                    label: "Pause for diagnosis".to_string(),
                    detail: "Inspect logs and root-cause first.".to_string(),
                    value: "Pause for diagnosis".to_string(),
                },
                PickerItem {
                    label: "Switch model/provider".to_string(),
                    detail: "Try a different runtime profile.".to_string(),
                    value: "Switch model/provider".to_string(),
                },
            ],
        });
    }

    let mut prompt = String::new();
    let mut raw_options: Vec<String> = Vec::new();
    if rest.contains('|') {
        let pieces: Vec<String> = rest
            .split('|')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(ToString::to_string)
            .collect();
        if let Some(first) = pieces.first() {
            prompt = first.clone();
        }
        for piece in pieces.iter().skip(1) {
            raw_options.push(strip_question_option_marker(piece));
        }
    } else {
        let lines: Vec<String> = rest
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToString::to_string)
            .collect();
        if let Some(first) = lines.first() {
            prompt = first.clone();
        }
        for line in lines.iter().skip(1) {
            raw_options.push(strip_question_option_marker(line));
        }
    }

    raw_options.retain(|o| !o.trim().is_empty());
    if prompt.trim().is_empty() {
        return Err("Question prompt is empty. Provide a question before the options.".to_string());
    }
    if raw_options.len() < 2 {
        return Err(
            "Provide at least 2 options. Example: `/ask Pick mode | safe | fast`".to_string(),
        );
    }
    if raw_options.len() > 12 {
        raw_options.truncate(12);
    }
    let options = raw_options
        .iter()
        .map(|value| parse_question_option(value))
        .collect();

    Ok(InteractiveQuestionRequest { prompt, options })
}

/// The variables runs read for `provider`, then the local backends' own.
pub(in crate::tui) fn provider_env_key_hints(provider: &str) -> &'static [&'static str] {
    let provider = provider.trim().to_ascii_lowercase();
    let run_vars = hermes_core::providers::provider_api_key_env_vars(
        &provider,
        &hermes_core::providers::canonical_provider_id(&provider),
    );
    if !run_vars.is_empty() {
        return run_vars;
    }
    match provider.as_str() {
        "ollama-local" => &["OLLAMA_LOCAL_API_KEY", "OLLAMA_API_KEY"],
        "llama-cpp" => &["LLAMA_CPP_API_KEY"],
        "vllm" => &["VLLM_API_KEY"],
        "mlx" => &["MLX_API_KEY"],
        "apple-ane" => &["APPLE_ANE_API_KEY"],
        "sglang" => &["SGLANG_API_KEY"],
        "tgi" => &["TGI_API_KEY"],
        "lmstudio" | "lm-studio" => &["LMSTUDIO_API_KEY"],
        "lmdeploy" | "lm-deploy" => &["LMDEPLOY_API_KEY"],
        "localai" | "local-ai" => &["LOCALAI_API_KEY"],
        "koboldcpp" | "kobold-cpp" => &["KOBOLDCPP_API_KEY"],
        "text-generation-webui" | "oobabooga" => &["TEXT_GENERATION_WEBUI_API_KEY"],
        "tabbyapi" | "tabby-api" | "exllama" | "exllamav2" => &["TABBYAPI_API_KEY"],
        _ => &[],
    }
}

pub(in crate::tui) async fn load_token_store_providers() -> HashSet<String> {
    let path = hermes_config::paths::hermes_home()
        .join("auth")
        .join("tokens.json");
    let Ok(store) = FileTokenStore::new(path).await else {
        return HashSet::new();
    };
    store
        .list_providers()
        .await
        .into_iter()
        .map(|provider| provider.to_ascii_lowercase())
        .collect()
}

fn provider_auth_detail(provider: &str, token_store_providers: &HashSet<String>) -> String {
    let normalized = provider.trim().to_ascii_lowercase();
    let mut sources: Vec<String> = Vec::new();
    for key in provider_env_key_hints(&normalized) {
        if std::env::var(key)
            .ok()
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
        {
            sources.push(format!("env:{key}"));
            break;
        }
    }
    if token_store_providers.contains(&normalized) {
        sources.push("vault".to_string());
    }
    if crate::auth::read_provider_auth_state(&normalized)
        .ok()
        .flatten()
        .is_some()
    {
        sources.push("oauth".to_string());
    }

    if sources.is_empty() {
        let setup_hint = provider_env_key_hints(&normalized)
            .first()
            .copied()
            .unwrap_or("API_KEY");
        format!("auth:missing (setup: /auth {normalized} or {setup_hint})")
    } else {
        format!("auth:{}", sources.join("+"))
    }
}

pub(in crate::tui) async fn disconnect_provider_credentials(provider: &str) -> (bool, bool) {
    let normalized = provider.trim().to_ascii_lowercase();
    let path = hermes_config::paths::hermes_home()
        .join("auth")
        .join("tokens.json");
    let mut removed_vault = false;
    if let Ok(store) = FileTokenStore::new(path).await {
        removed_vault = store
            .list_providers()
            .await
            .into_iter()
            .any(|p| p.eq_ignore_ascii_case(&normalized));
        let _ = store.remove(&normalized).await;
    }
    let removed_oauth = crate::auth::clear_provider_auth_state_async(&normalized)
        .await
        .unwrap_or(false);
    (removed_vault, removed_oauth)
}

pub(in crate::tui) fn format_provider_modal_detail(
    description: &str,
    entry: Option<(usize, &[String])>,
    auth_detail: &str,
) -> String {
    match entry {
        Some((total_models, [])) => {
            format!("{description} • {total_models} models • {auth_detail}")
        }
        Some((total_models, models)) => format!(
            "{description} • {total_models} models • {} • {auth_detail}",
            models.join(", ")
        ),
        None => format!("{description} • catalog unavailable • {auth_detail}"),
    }
}

/// The lines of the provider picker. `entries` is `None` until the model lists are here.
async fn provider_items(entries: Option<&[ProviderCatalogEntry]>) -> Vec<PickerItem> {
    let token_store_providers = load_token_store_providers().await;
    crate::model_switch::curated_provider_slugs()
        .into_iter()
        .map(|provider| {
            let auth_detail = provider_auth_detail(provider, &token_store_providers);
            let description = crate::model_switch::provider_picker_description(provider);
            let detail = match entries {
                None => format!("{description} • {auth_detail}"),
                Some(entries) => {
                    let entry = entries
                        .iter()
                        .find(|entry| entry.provider.eq_ignore_ascii_case(provider));
                    format_provider_modal_detail(
                        description,
                        entry.map(|e| (e.total_models, e.models.as_slice())),
                        &auth_detail,
                    )
                }
            };
            PickerItem {
                label: provider.to_string(),
                detail,
                value: provider.to_string(),
            }
        })
        .collect()
}

fn select_value(modal: &mut PickerModal, value: &str) {
    if let Some(idx) = modal
        .filtered_indices
        .iter()
        .position(|item_idx| modal.items[*item_idx].value.eq_ignore_ascii_case(value))
    {
        modal.selected_filtered = idx;
    }
}

/// Opens the provider picker at once. The model lists can take many seconds, so
/// `show_provider_lists` adds them later.
pub(in crate::tui) async fn open_model_provider_modal(state: &mut TuiState, app: &App) {
    state.provider_lists.get_or_insert_with(|| {
        tokio::spawn(async {
            let providers = crate::model_switch::curated_provider_slugs();
            crate::model_switch::provider_catalog_entries(&providers).await
        })
    });
    let items = provider_items(None).await;
    // In the title, as a filter can hide every line.
    let title = "Select Provider (loading model lists)";
    let mut modal = PickerModal::new(PickerKind::ModelProvider, title, items);
    let (current_provider, _) = app
        .current_model
        .split_once(':')
        .unwrap_or(("openai", app.current_model.as_str()));
    select_value(&mut modal, current_provider);
    state.open_modal(modal);
}

/// Adds the model lists to an open provider picker once they are here, and says whether it did.
pub(in crate::tui) async fn show_provider_lists(state: &mut TuiState) -> bool {
    let Some(lists) = state.provider_lists.take_if(|lists| lists.is_finished()) else {
        return false;
    };
    let entries = lists.await.unwrap_or_default();
    let Some(modal) = state
        .modal
        .as_mut()
        .filter(|modal| matches!(modal.kind, PickerKind::ModelProvider))
    else {
        return false;
    };
    modal.title = "Select Provider".to_string();
    let selected = modal.selected_item().map(|item| item.value.clone());
    modal.items = provider_items(Some(&entries)).await;
    modal.refresh_filter();
    select_value(modal, &selected.unwrap_or_default());
    true
}

/// Opens the model picker of `provider` at once. `show_provider_models` adds the models later.
/// Opening or closing a picker drops the lookup.
pub(in crate::tui) fn open_provider_model_modal(state: &mut TuiState, provider: &str) {
    let name = provider.to_string();
    let kind = PickerKind::ModelForProvider {
        provider: name.clone(),
    };
    let title = format!("Select {provider} model (loading)");
    state.open_modal(PickerModal::new(kind, title, Vec::new()));
    state.provider_models = Some((
        provider.to_string(),
        tokio::spawn(async move { crate::model_switch::provider_model_ids(&name).await }),
    ));
}

/// Adds the models to an open model picker once they are here, and says whether it did.
pub(in crate::tui) async fn show_provider_models(state: &mut TuiState, app: &App) -> bool {
    let lookup = state
        .provider_models
        .take_if(|(_, models)| models.is_finished());
    let Some(((provider, models), modal)) = lookup.zip(state.modal.as_mut()) else {
        return false;
    };
    let models = models.await.unwrap_or_default();
    modal.title = if models.is_empty() {
        format!("No models available for {provider}")
    } else {
        format!("Select {provider} model")
    };
    modal.items = models
        .into_iter()
        .map(|model| PickerItem {
            label: model.clone(),
            detail: format!("{provider}:{model}"),
            value: model,
        })
        .collect();
    modal.refresh_filter();
    let (_, current_model_id) = app
        .current_model
        .split_once(':')
        .unwrap_or(("openai", app.current_model.as_str()));
    select_value(modal, current_model_id);
    state.models_usable_from = Some(approval_prompt::list_usable_from());
    true
}

pub(in crate::tui) fn open_personality_modal(state: &mut TuiState, app: &App) {
    let descriptions = hermes_agent::builtin_personality_descriptions();
    let mut items = Vec::with_capacity(descriptions.len());
    for (name, detail) in descriptions {
        items.push(PickerItem {
            label: (*name).to_string(),
            detail: (*detail).to_string(),
            value: (*name).to_string(),
        });
    }
    let mut modal = PickerModal::new(PickerKind::Personality, "Select Personality", items);
    if let Some(current) = app.current_personality.as_deref() {
        if let Some(idx) = modal
            .filtered_indices
            .iter()
            .position(|item_idx| modal.items[*item_idx].value.eq_ignore_ascii_case(current))
        {
            modal.selected_filtered = idx;
        }
    }
    state.open_modal(modal);
}

pub(in crate::tui) fn open_skin_modal(state: &mut TuiState) {
    let home = hermes_config::hermes_home();
    let skins = crate::skin_engine::available_skins(&home);
    let mut items = Vec::with_capacity(skins.len());
    for (name, detail) in skins {
        items.push(PickerItem {
            label: name.clone(),
            detail,
            value: name,
        });
    }
    let mut modal = PickerModal::new(PickerKind::Skin, "Select Skin", items);
    let active_canonical = crate::skin_engine::active_skin_name();
    if let Some(idx) = modal.filtered_indices.iter().position(|item_idx| {
        modal.items[*item_idx]
            .value
            .eq_ignore_ascii_case(&active_canonical)
    }) {
        modal.selected_filtered = idx;
    }
    state.open_modal(modal);
}

pub(in crate::tui) fn open_interactive_question_modal(
    state: &mut TuiState,
    request: InteractiveQuestionRequest,
) {
    let mut modal = PickerModal::new(
        PickerKind::InteractiveQuestion {
            prompt: request.prompt,
        },
        "Interactive Question",
        request.options,
    );
    modal.page_size = 8;
    modal.refresh_filter();
    state.open_modal(modal);
}

pub(in crate::tui) async fn process_modal_disconnect(
    state: &mut TuiState,
    app: &mut App,
) -> Result<(), AgentError> {
    let Some(modal) = state.modal.clone() else {
        return Ok(());
    };
    let Some(item) = modal.selected_item().cloned() else {
        state.status_message = "No provider selected".to_string();
        return Ok(());
    };
    if !matches!(modal.kind, PickerKind::ModelProvider) {
        state.status_message = "Disconnect is only supported in provider picker".to_string();
        return Ok(());
    }
    let provider = item.value.trim().to_ascii_lowercase();
    let (removed_vault, removed_oauth) = disconnect_provider_credentials(&provider).await;
    if removed_vault || removed_oauth {
        state.status_message = format!(
            "Disconnected `{provider}` (vault={}, oauth={})",
            removed_vault, removed_oauth
        );
        app.push_ui_assistant(format!(
            "Disconnected provider `{}` (vault={}, oauth={}).",
            provider, removed_vault, removed_oauth
        ));
    } else {
        state.status_message = format!("No stored credential found for `{provider}` to disconnect");
    }
    open_model_provider_modal(state, app).await;
    Ok(())
}

pub(in crate::tui) async fn process_modal_confirm(
    state: &mut TuiState,
    app: &mut App,
) -> Result<(), AgentError> {
    if approval_prompt::enter_is_early(&mut state.models_usable_from) {
        return Ok(());
    }
    let Some(modal) = state.modal.clone() else {
        return Ok(());
    };
    let Some(item) = modal.selected_item().cloned() else {
        state.status_message = "Nothing selected".to_string();
        return Ok(());
    };
    match modal.kind {
        PickerKind::ModelProvider => {
            open_provider_model_modal(state, &item.value);
            state.status_message = format!("Provider selected: {}", item.value);
        }
        PickerKind::ModelForProvider { provider } => {
            let provider_model = format!("{provider}:{}", item.value.trim());
            let warning = app.model_switch_preflight_warning(&provider_model);
            if let Err(err) = app.try_switch_model(&provider_model) {
                let previous = app.current_model.clone();
                let notice = hermes_config::i18n::t(
                    "gateway.model.err_switch_failed",
                    &[
                        ("model", &provider_model),
                        ("error", &err),
                        ("current", &previous),
                    ],
                );
                app.push_ui_assistant(notice.clone());
                state.close_modal();
                state.status_message = notice;
                return Ok(());
            }
            let mut notice = format!("Model switched to: {}", provider_model);
            if let Some(warning) = warning.as_deref() {
                notice.push('\n');
                notice.push_str(warning);
            }
            app.push_ui_assistant(notice);
            state.close_modal();
            state.status_message =
                warning.unwrap_or_else(|| format!("Switched model to {}", provider_model));
        }
        PickerKind::Personality => {
            let (notice, status) = match app.switch_personality(&item.value) {
                Ok(()) => (
                    format!("Switched personality to `{}`.", item.value),
                    format!("Personality: {}", item.value),
                ),
                Err(err) => {
                    let notice = format!("Personality not changed: {err}");
                    (notice.clone(), notice)
                }
            };
            app.push_ui_assistant(notice);
            state.close_modal();
            state.status_message = status;
        }
        PickerKind::Skin => {
            let home = hermes_config::hermes_home();
            let skin = crate::skin_engine::resolve_skin_name(&home, item.value.as_str())
                .unwrap_or_else(|| crate::skin_engine::DEFAULT_SKIN.to_string());
            std::env::set_var("HERMES_THEME", &skin);
            app.request_theme_change(&skin);
            app.push_ui_assistant(format!("Switched skin to `{}`.", skin));
            state.close_modal();
            state.status_message = format!("Skin: {}", skin);
        }
        PickerKind::InteractiveQuestion { prompt } => {
            let chosen = item.value.trim().to_string();
            state.put_before_message(format!("{prompt}\nAnswer: {chosen}"));
            state.close_modal();
            state.status_message = "Interactive answer inserted. Press Enter to send.".to_string();
            state.refresh_completions_for_app(Some(app));
        }
        PickerKind::Backtrack => state.backtrack_begin_edit(app, &item.value),
        PickerKind::SubAgents => {}
    }
    Ok(())
}

/// The line the conversation shows for a stopped turn, as `App::run_agent` words it.
pub(in crate::tui) const INTERRUPTED_NOTICE: &str = "[Agent execution interrupted]";
/// What the activity list says of a stopped turn, before its duration.
pub(in crate::tui) const INTERRUPTED_ACTIVITY: &str = "⏹ interrupted after";

fn run_error_message(error: String) -> String {
    let detail = error.trim_start_matches("LLM API error: ");
    let Some(response) = detail
        .strip_prefix("API error ")
        .or_else(|| detail.strip_prefix("Bedrock API error "))
    else {
        if detail.starts_with("Authentication failed: Bedrock authorization failed:") {
            return "Bedrock denied access. Check your credentials and model permissions.".into();
        }
        if detail.starts_with("HTTP request failed") {
            if detail.contains("Refused cross-origin redirect") {
                return "The model provider redirected to another site. Check its address.".into();
            }
            return "Could not reach the model provider. Check its address and your connection."
                .into();
        }
        let includes_body = [
            "response failed:",
            "No choices in response (",
            "Empty choices array (",
            "Invalid Bedrock response shape:",
            "Invalid Bedrock ConverseStream shape:",
            "Bedrock model overloaded:",
        ]
        .into_iter()
        .any(|prefix| detail.starts_with(prefix));
        if includes_body || detail.contains(" | failover attempts failed:") {
            return "The model provider could not finish the response. Try again.".into();
        }
        return error;
    };

    // The status is useful, but the response body can contain a whole page or private data.
    let code = response.split([' ', ':']).next().unwrap_or_default();
    let Ok(status) = reqwest::StatusCode::from_bytes(code.as_bytes()) else {
        return "The model provider rejected the request. Check your provider settings.".into();
    };
    let hint = match status.as_u16() {
        401 | 403 => "Check your sign-in and access to this model.",
        429 => "Wait a moment before trying again.",
        500..=599 => "Try again shortly.",
        _ => "Check the model name and provider settings.",
    };
    format!("Model provider returned HTTP {code}. {hint}")
}

fn finish_failed_run(app: &mut App, state: &mut TuiState, error: String) {
    let message = run_error_message(error);
    state.finish_processing_cycle("✖ failed after");
    state.status_message = format!("Error: {message}");
    state.push_activity(format!("✖ {message}"));
    app.push_ui_assistant(state.status_message.clone());
}

fn handle_agent_run_complete(
    app: &mut App,
    state: &mut TuiState,
    result: Result<AgentResult, String>,
    elapsed_secs: f64,
) {
    match result {
        Ok(agent_result) => {
            let total_turns = agent_result.total_turns;
            let interrupted = agent_result.interrupted;
            let finished_naturally = agent_result.finished_naturally;
            let cut_notice = agent_result.cut_reply_notice();
            app.count_run_cost(&agent_result);
            if let Err(err) = app.apply_agent_result_and_persist(agent_result) {
                tracing::warn!("session autosave skipped: {}", err);
                state.push_activity(format!("⚠ autosave skipped: {}", err));
            }
            state.finish_processing_cycle(if interrupted {
                INTERRUPTED_ACTIVITY
            } else {
                "✔ completed in"
            });
            state.status_message.clear();
            state.push_activity(format!(
                "run finished in {:.2}s (total_turns={})",
                elapsed_secs, total_turns
            ));
            if interrupted {
                app.push_ui_assistant(INTERRUPTED_NOTICE);
            } else if !finished_naturally {
                state.push_activity("run stopped before natural finish".to_string());
                if let Some(note) = app.cost_guard_note().or(cut_notice).map(str::to_string) {
                    app.push_ui_assistant(format!("[{note}]"));
                }
            }
        }
        Err(err) => finish_failed_run(app, state, err),
    }
    state.stream_buffer.clear();
    state.stream_muted = false;
    state.stream_needs_break = false;
    state.active_tools.clear();
    state.awaiting_run_complete = false;
}

fn handle_managed_app_run_complete(
    app: &mut App,
    state: &mut TuiState,
    result: Result<Box<App>, String>,
    elapsed_secs: f64,
) {
    match result {
        Ok(completed_app) => {
            *app = *completed_app;
            let interrupted = app.last_run_interrupted;
            state.finish_processing_cycle(if interrupted {
                INTERRUPTED_ACTIVITY
            } else {
                "✔ completed in"
            });
            state.status_message.clear();
            state.push_activity(format!("managed run finished in {:.2}s", elapsed_secs));
        }
        Err(err) => {
            keep_managed_prompt(app, state);
            finish_failed_run(app, state, err);
        }
    }
    state.stream_buffer.clear();
    state.stream_muted = false;
    state.stream_needs_break = false;
    state.active_tools.clear();
    state.awaiting_run_complete = false;
}

pub(in crate::tui) fn finalize_interrupted_tui_session(
    app: &mut App,
    state: &mut TuiState,
    reason: &str,
) {
    let partial_assistant = if state.stream_buffer.trim().is_empty() {
        None
    } else {
        Some(state.stream_buffer.clone())
    };
    if let Err(err) = app.finalize_interrupted_tui_session(partial_assistant.as_deref(), reason) {
        tracing::warn!(reason, error = %err, "interrupted TUI session autosave skipped");
        state.push_activity(format!("⚠ interrupted autosave skipped: {}", err));
    } else if !app.messages.is_empty() {
        state.push_activity("interrupted session snapshot flushed".to_string());
    }
    state.awaiting_run_complete = false;
}

pub(in crate::tui) fn extract_file_like_hints(text: &str, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    for token in text.split_whitespace() {
        if out.len() >= limit {
            break;
        }
        let cleaned = token
            .trim_matches(|c: char| {
                c == '"' || c == '\'' || c == ',' || c == ';' || c == ')' || c == '('
            })
            .to_string();
        if cleaned.len() < 4 {
            continue;
        }
        let looks_like_path = cleaned.contains('/')
            || cleaned.ends_with(".rs")
            || cleaned.ends_with(".py")
            || cleaned.ends_with(".toml")
            || cleaned.ends_with(".md")
            || cleaned.ends_with(".json")
            || cleaned.ends_with(".yaml")
            || cleaned.ends_with(".yml");
        if !looks_like_path {
            continue;
        }
        if !out.iter().any(|v| v == &cleaned) {
            out.push(cleaned);
        }
    }
    out
}

pub(in crate::tui) fn stream_chunk_has_progress(chunk: &StreamChunk) -> bool {
    if let Some(delta) = chunk.delta.as_ref() {
        let has_content = delta
            .content
            .as_ref()
            .is_some_and(|text| !text.trim().is_empty());
        let has_tool_calls = delta
            .tool_calls
            .as_ref()
            .is_some_and(|calls| !calls.is_empty());
        let has_extra_event = delta.extra.as_ref().is_some_and(|extra| match extra {
            serde_json::Value::Null => false,
            serde_json::Value::Object(map) => !map.is_empty(),
            _ => true,
        });
        if has_content || has_tool_calls || has_extra_event {
            return true;
        }
    }
    chunk
        .finish_reason
        .as_ref()
        .is_some_and(|reason| !reason.trim().is_empty())
        || chunk.usage.is_some()
}

pub(in crate::tui) fn process_stream_lane_event(
    app: &mut App,
    state: &mut TuiState,
    event: Event,
) -> bool {
    match event {
        Event::StreamDelta(delta) => {
            if !delta.is_empty() {
                state.stream_chunk_count = state.stream_chunk_count.saturating_add(1);
                state.stream_char_count = state
                    .stream_char_count
                    .saturating_add(delta.chars().count());
                if !state.saw_first_token {
                    state.saw_first_token = true;
                    let first_token_ms = state
                        .processing_started_at
                        .map(|t| t.elapsed().as_millis())
                        .unwrap_or_default();
                    state.push_activity(format!("↧ first token in {}ms", first_token_ms));
                }
            }
            state.stream_buffer.push_str(&delta);
            true
        }
        Event::StreamChunk(chunk) => {
            if stream_chunk_has_progress(&chunk) {
                state.stream_chunk_count = state.stream_chunk_count.saturating_add(1);
            }
            if let Some(delta) = chunk.delta {
                if let Some(content) = delta.content.as_ref().filter(|text| !text.is_empty()) {
                    state.stream_char_count = state
                        .stream_char_count
                        .saturating_add(content.chars().count());
                }
                if let Some(extra) = delta.extra.as_ref() {
                    state.todos.on_event(extra);
                    if let Some(control) = extra.get("control").and_then(|v| v.as_str()) {
                        if control == "mute_post_response" {
                            state.stream_muted = extra
                                .get("enabled")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                        } else if control == "stream_break" {
                            state.stream_needs_break = true;
                        }
                    }
                    if let Some(ui_event) = extra.get("ui_event").and_then(|v| v.as_str()) {
                        match ui_event {
                            "tool_start" => {
                                let tool = extra["tool"].as_str().unwrap_or("tool");
                                let tool = tool.trim().to_string();
                                if !tool.is_empty()
                                    && !state.active_tools.iter().any(|t| t == &tool)
                                {
                                    state.active_tools.push(tool.clone());
                                }
                                let args_preview = extra
                                    .get("args_preview")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .trim();
                                if args_preview.is_empty() {
                                    state.push_activity(format!("▶ {}", tool));
                                } else {
                                    state.push_activity(format!("▶ {} {}", tool, args_preview));
                                }
                                state.push_activity(format!(
                                    "Δtools active={}",
                                    state.active_tools.len()
                                ));
                            }
                            "tool_complete" => {
                                let tool = extra
                                    .get("tool")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("tool")
                                    .trim()
                                    .to_string();
                                if let Some(idx) =
                                    state.active_tools.iter().position(|t| t == &tool)
                                {
                                    state.active_tools.remove(idx);
                                }
                                let result_preview = extra
                                    .get("result_preview")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .trim();
                                if result_preview.is_empty() {
                                    state.push_activity(format!("✓ {}", tool));
                                } else {
                                    state.push_activity(format!("✓ {} {}", tool, result_preview));
                                    let file_hints = extract_file_like_hints(result_preview, 3);
                                    if !file_hints.is_empty() {
                                        state.push_activity(format!(
                                            "Δfiles {}",
                                            file_hints.join(", ")
                                        ));
                                    }
                                }
                            }
                            "status" => {
                                let event_type = extra
                                    .get("event_type")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("status")
                                    .trim();
                                let message = extra
                                    .get("message")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .trim();
                                if !message.is_empty() {
                                    state.push_activity(format!("[{}] {}", event_type, message));
                                }
                            }
                            "phase" => {
                                let phase = extra
                                    .get("phase")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("phase");
                                let label =
                                    extra.get("label").and_then(|v| v.as_str()).unwrap_or("");
                                let progress_pct = extra
                                    .get("progress_pct")
                                    .and_then(|v| v.as_u64())
                                    .and_then(|v| u8::try_from(v).ok());
                                state.update_processing_phase(phase, label, progress_pct);
                            }
                            "lifecycle" => {
                                let message = extra
                                    .get("message")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .trim();
                                if !message.is_empty() {
                                    state.push_activity(format!("⟡ {}", message));
                                    let lower = message.to_ascii_lowercase();
                                    if lower.contains("mismatch")
                                        || lower.contains("remediation")
                                        || lower.contains("auto-refresh")
                                        || lower.contains("retrying")
                                        || lower.contains("fallback")
                                    {
                                        state.processing_degraded = true;
                                        state.degraded_notes.push(truncate_chars(message, 120));
                                        if state.degraded_notes.len() > 4 {
                                            let drop_count = state.degraded_notes.len() - 4;
                                            state.degraded_notes.drain(0..drop_count);
                                        }
                                    }
                                }
                            }
                            "thinking" => {
                                if let Some(text) = extra.get("text").and_then(|v| v.as_str()) {
                                    state.append_live_thinking(text);
                                }
                            }
                            "moa_reference" => {
                                let label = extra
                                    .get("label")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("reference")
                                    .trim();
                                let text = extra
                                    .get("text")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .trim();
                                let index =
                                    extra.get("index").and_then(|v| v.as_u64()).unwrap_or(0);
                                let count =
                                    extra.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
                                if !text.is_empty() {
                                    let heading = if index > 0 && count > 0 {
                                        format!("MoA reference {index}/{count} {label}")
                                    } else {
                                        format!("MoA reference {label}")
                                    };
                                    state.push_activity(heading.clone());
                                    state.append_live_thinking(&format!("{heading}: {text}"));
                                }
                            }
                            _ => {}
                        }
                    }
                    if let Some(thinking) = extra.get("thinking").and_then(|v| v.as_str()) {
                        state.append_live_thinking(thinking);
                    }
                }
                if let Some(content) = delta.content {
                    if !state.stream_muted {
                        if state.stream_needs_break {
                            state.stream_buffer.push_str("\n\n");
                            state.stream_needs_break = false;
                        }
                        state.stream_buffer.push_str(&content);
                        if !state.saw_first_token {
                            state.saw_first_token = true;
                            let first_token_ms = state
                                .processing_started_at
                                .map(|t| t.elapsed().as_millis())
                                .unwrap_or_default();
                            state.push_activity(format!("↧ first token in {}ms", first_token_ms));
                        }
                        if state.auto_follow_transcript {
                            state.scroll_offset = 0;
                        }
                    }
                }
            }
            if let Some(usage) = chunk.usage {
                state.last_usage = Some((
                    usage.prompt_tokens,
                    usage.completion_tokens,
                    usage.total_tokens,
                ));
                let previous = state.last_usage_total_emitted.unwrap_or(0);
                if usage.total_tokens >= previous.saturating_add(64)
                    || state.last_usage_total_emitted.is_none()
                {
                    let delta_total = usage.total_tokens.saturating_sub(previous);
                    state.push_activity(format!(
                        "Δtokens p={} c={} t={} (+{})",
                        usage.prompt_tokens,
                        usage.completion_tokens,
                        usage.total_tokens,
                        delta_total
                    ));
                    state.last_usage_total_emitted = Some(usage.total_tokens);
                }
            }
            true
        }
        Event::AgentDone => {
            if state.awaiting_run_complete {
                state.push_activity("finalizing transcript writeback…".to_string());
                state.status_message = "Finalizing response…".to_string();
            } else {
                state.finish_processing_cycle("✔ completed in");
                state.stream_buffer.clear();
                state.stream_muted = false;
                state.stream_needs_break = false;
                state.active_tools.clear();
                state.status_message.clear();
            }
            true
        }
        Event::AgentRunComplete {
            result,
            elapsed_secs,
        } => {
            let normally = matches!(&result, Ok(run) if run.finished_naturally && !run.interrupted);
            if let Ok(run) = &result {
                queued_messages::forget_kept_redirects(state, run);
            }
            handle_agent_run_complete(app, state, result, elapsed_secs);
            queued_messages::reply_ended(app, state, normally);
            true
        }
        Event::ManagedAppRunComplete {
            result,
            elapsed_secs,
        } => {
            let normally = result.as_ref().is_ok_and(|done| done.last_run_finished);
            handle_managed_app_run_complete(app, state, result, elapsed_secs);
            queued_messages::reply_ended(app, state, normally);
            true
        }
        _ => false,
    }
}

#[test]
fn provider_errors_keep_the_status_and_omit_response_bodies() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::modals_events::modal_runtime::provider_errors_keep_the_status_and_omit_response_bodies",
    ) {
        return;
    }
    let mut app = crate::tui::tests::build_test_app(&hermes_config::hermes_home());
    let history = app.messages.clone();
    let retry = "The model provider could not finish the response. Try again.";
    for (error, expected) in [
        (
            "LLM API error: LLM API error: API error 520 <unknown status code>: <html>private</html>",
            "Model provider returned HTTP 520. Try again shortly.",
        ),
        (
            "LLM API error: API error 503 Service Unavailable: private response\nsecond line",
            "Model provider returned HTTP 503. Try again shortly.",
        ),
        (
            "LLM API error: API error 400: private data",
            "Model provider returned HTTP 400. Check the model name and provider settings.",
        ),
        (
            "LLM API error: API error 401 Unauthorized: private",
            "Model provider returned HTTP 401. Check your sign-in and access to this model.",
        ),
        (
            "LLM API error: Bedrock API error 403: private",
            "Model provider returned HTTP 403. Check your sign-in and access to this model.",
        ),
        (
            "LLM API error: API error 429 Too Many Requests: private",
            "Model provider returned HTTP 429. Wait a moment before trying again.",
        ),
        (
            "LLM API error: API error 500: private | failover attempts failed: private",
            "Model provider returned HTTP 500. Try again shortly.",
        ),
        ("API error 599", "Model provider returned HTTP 599. Try again shortly."),
        (
            "LLM API error: API error invalid: private data",
            "The model provider rejected the request. Check your provider settings.",
        ),
        (
            "LLM API error: Authentication failed: Bedrock authorization failed: private",
            "Bedrock denied access. Check your credentials and model permissions.",
        ),
        (
            "LLM API error: HTTP request failed: Refused cross-origin redirect from private",
            "The model provider redirected to another site. Check its address.",
        ),
        (
            "LLM API error: HTTP request failed after reconnect retry: private",
            "Could not reach the model provider. Check its address and your connection.",
        ),
        ("LLM API error: response failed: private", retry),
        ("LLM API error: Invalid Bedrock response shape: private", retry),
        ("LLM API error: Bedrock model overloaded: private", retry),
        ("LLM API error: timeout | failover attempts failed: private", retry),
        ("LLM API error: No choices in response (error=private details)", retry),
        ("LLM API error: Empty choices array (message=private details)", retry),
        ("LLM API error: Invalid Bedrock ConverseStream shape: private details", retry),
        ("Local session error", "Local session error"),
    ] {
        for event in [
            Event::AgentRunComplete {
                result: Err(error.into()),
                elapsed_secs: 0.25,
            },
            Event::ManagedAppRunComplete {
                result: Err(error.into()),
                elapsed_secs: 0.25,
            },
        ] {
            let mut state = TuiState {
                processing: true,
                awaiting_run_complete: true,
                ..TuiState::default()
            };
            let before = app.ui_messages.len();
            assert!(process_stream_lane_event(&mut app, &mut state, event));
            assert!(!state.processing);
            assert!(!state.awaiting_run_complete);
            assert_eq!(state.status_message, format!("Error: {expected}"));
            assert!(state.recent_activity.iter().any(|s| s.ends_with(expected)));
            assert_eq!(app.ui_messages.len(), before + 1);
            assert_eq!(
                app.ui_messages.last().unwrap().message.content.as_deref(),
                Some(state.status_message.as_str())
            );
            assert_eq!(app.messages, history);
        }
    }
}
