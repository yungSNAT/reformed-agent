// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// ---------------------------------------------------------------------------
// CLI subcommand handlers (dispatched from main.rs)
// ---------------------------------------------------------------------------

type ToolStartCallback = Box<dyn Fn(&str, &serde_json::Value) + Send + Sync>;
type ToolCompleteCallback = Box<dyn Fn(&str, &str) + Send + Sync>;

fn resolve_cli_chat_provider_model(
    config: &GatewayConfig,
    model_override: Option<&str>,
    provider_override: Option<&str>,
) -> Result<String, AgentError> {
    let configured_providers = provider_slugs_for_config(config);
    resolve_cli_chat_provider_model_for_config_with(
        config,
        model_override,
        provider_override,
        &configured_providers,
        |model| {
            normalize_provider_model_for_providers(model, &configured_providers, provider_override)
        },
    )
}

async fn query_mode_remediation_target(provider_model: &str) -> Option<QueryModelRemediation> {
    if hermes_agent::provider::is_openai_dynamic_model_alias(provider_model) {
        return None;
    }
    let (provider, model_id) = split_provider_model(provider_model);
    let provider = provider.trim().to_ascii_lowercase();
    if provider.is_empty() || model_id.trim().is_empty() {
        return None;
    }
    if model_id.trim().eq_ignore_ascii_case("dynamic")
        || provider_model.trim().eq_ignore_ascii_case("dynamic")
    {
        return None;
    }
    let runtime_provider = crate::app::normalize_runtime_provider_name(provider.as_str());
    if matches!(
        runtime_provider.as_str(),
        "openai" | "openai-codex" | "codex"
    ) && hermes_agent::provider::is_openai_dynamic_model_alias(model_id)
    {
        return None;
    }
    let catalog = provider_model_ids(&provider).await;
    if catalog.is_empty() {
        return None;
    }
    query_mode_remediation_target_from_catalog(provider_model, &catalog)
}

/// Resolves `hermes chat --query -`, which reads the query from `stdin`, so
/// a caller can pass text that should stay off the command line; any other
/// query is returned as given.
pub fn read_chat_query(
    query: Option<String>,
    mut stdin: impl std::io::Read,
) -> Result<Option<String>, hermes_core::AgentError> {
    if query.as_deref() != Some("-") {
        return Ok(query);
    }
    let mut text = String::new();
    stdin.read_to_string(&mut text).map_err(|e| {
        hermes_core::AgentError::Io(format!("Failed to read the query from standard input: {e}"))
    })?;
    let text = text.trim();
    if text.is_empty() {
        return Err(hermes_core::AgentError::Config(
            "`--query -` read an empty query from standard input.".to_string(),
        ));
    }
    Ok(Some(text.to_string()))
}

/// Largest prompt `--query-file` reads, in bytes, so a huge or endless source fails early.
pub const MAX_QUERY_FILE_BYTES: usize = 4 << 20;

const STDIN_PROMPT_END: &str = if cfg!(windows) {
    "Ctrl-Z then Enter"
} else {
    "Ctrl-D"
};

/// Tells someone at a terminal that the prompt is being read from standard input, which
/// would otherwise wait silently for end of input.
pub fn announce_stdin_prompt(stdin_is_terminal: bool, mut out: impl std::io::Write) {
    if stdin_is_terminal {
        let _ = writeln!(
            out,
            "Reading the prompt from standard input; end it with {STDIN_PROMPT_END}."
        );
    }
}

/// Reads a prompt from a file, or from standard input when the path is `-`, as UTF-8 text
/// with an optional BOM and universal newlines, so the same bytes give the same prompt by
/// either route. Surrounding whitespace is preserved.
pub fn read_chat_query_file(
    path: &std::path::Path,
    stdin: impl std::io::Read,
) -> Result<String, hermes_core::AgentError> {
    use std::io::Read;
    let cannot_read = |reason: &dyn std::fmt::Display| {
        hermes_core::AgentError::Io(format!(
            "Cannot read --query-file {}: {reason}",
            path.display()
        ))
    };
    let limit = MAX_QUERY_FILE_BYTES as u64 + 1;
    let mut bytes = Vec::new();
    if path.as_os_str() == "-" {
        stdin.take(limit).read_to_end(&mut bytes)
    } else {
        std::fs::File::open(path).and_then(|file| file.take(limit).read_to_end(&mut bytes))
    }
    .map_err(|e| cannot_read(&e))?;
    if bytes.len() > MAX_QUERY_FILE_BYTES {
        return Err(cannot_read(&format_args!(
            "larger than {MAX_QUERY_FILE_BYTES} bytes"
        )));
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let text = std::str::from_utf8(bytes)
        .map_err(|e| cannot_read(&format_args!("not UTF-8 text ({e})")))?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if text.trim().is_empty() {
        return Err(hermes_core::AgentError::Config(format!(
            "--query-file {} is empty",
            path.display()
        )));
    }
    Ok(text)
}

/// Resolve the requested skill with the same filters and security checks as skill commands.
pub(crate) fn preload_chat_skill(config: &mut GatewayConfig, name: &str) -> Result<(), AgentError> {
    let mut skills = hermes_agent::SkillOrchestrator::new(hermes_config::skills_dir());
    skills.set_enabled_disabled(&config.skills.enabled, &config.skills.disabled);
    skills.scan_skill_commands();
    let (prompt, loaded, _) = skills.build_preloaded_skills_prompt(&[name.to_owned()]);
    if loaded.is_empty() {
        return Err(AgentError::Config(format!(
            "Cannot preload skill {name:?} (--preload-skill): missing, disabled or blocked."
        )));
    }
    let system = config.system_prompt.get_or_insert_with(String::new);
    if !system.is_empty() {
        system.push_str("\n\n");
    }
    system.push_str(&prompt);
    Ok(())
}

/// Handle `hermes chat [--query ...] [--preload-skill ...] [--yolo]`. A query run that the
/// installed [`crate::cli::RunLimitArgs`] stopped, or whose `--max-cost` could not be enforced,
/// returns the exit code and the line to print on stderr.
pub async fn handle_cli_chat(
    query: Option<String>,
    preload_skill: Option<String>,
    yolo: bool,
    model_override: Option<String>,
    provider_override: Option<String>,
    allow_tools_flag: bool,
) -> Result<Option<(i32, String)>, hermes_core::AgentError> {
    handle_cli_chat_with_output(
        query,
        preload_skill,
        yolo,
        model_override,
        provider_override,
        allow_tools_flag,
        crate::cli::QueryOutput::Text,
    )
    .await
}

/// Run a query with the selected stdout format and the usual exit codes.
pub async fn handle_cli_chat_with_output(
    query: Option<String>,
    preload_skill: Option<String>,
    yolo: bool,
    model_override: Option<String>,
    provider_override: Option<String>,
    allow_tools_flag: bool,
    format: crate::cli::QueryOutput,
) -> Result<Option<(i32, String)>, hermes_core::AgentError> {
    use crate::cli::QueryOutput;
    use crate::runtime_tool_wiring::{
        connect_configured_mcp_servers, register_cronjob_tool, wire_stdio_clarify_backend,
    };
    use crate::terminal_backend::build_terminal_backend;
    use hermes_cli_ui::tool_preview::{build_tool_preview_from_value, tool_emoji};
    use hermes_config::load_config;
    use hermes_skills::{FileSkillStore, SkillManager};
    use hermes_tools::ToolRegistry;

    let notice = |message: std::fmt::Arguments<'_>| {
        if format == QueryOutput::Text {
            println!("{message}");
        } else {
            eprintln!("{message}");
        }
    };
    let mut config =
        load_config(None).map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;

    if let Some(skill) = preload_skill {
        preload_chat_skill(&mut config, &skill)?;
    }
    if yolo {
        let state = hermes_tools::approval::approval_state_from_env();
        notice(format_args!(
            "[YOLO mode requested. {}]",
            settings_commands::approval_state_text(state)
        ));
    }
    let run_limits = crate::cli::RunLimitArgs::installed();
    run_limits.apply(&mut config);
    if run_limits.max_turns.is_some() {
        // The loop reads this variable itself, so it would lift the flag's limit.
        std::env::remove_var("HERMES_MAX_TURNS_UNLIMITED");
    }

    let query_mode = query.is_some();
    let tools_enabled = query_mode_tools_enabled(query_mode, allow_tools_flag);
    if query_mode && !tools_enabled {
        notice(format_args!(
            "[Query mode tools are disabled by {}=1. Unset it or pass --allow-tools to re-enable.]",
            QUERY_DISABLE_TOOLS_ENV_KEY
        ));
    }

    let current_model = resolve_cli_chat_provider_model(
        &config,
        model_override.as_deref(),
        provider_override.as_deref(),
    )?;
    apply_cli_chat_runtime_env(&current_model);

    let tool_registry = Arc::new(ToolRegistry::new());
    let tool_schemas = if tools_enabled {
        let terminal_backend = build_terminal_backend(&config);
        let skill_store = Arc::new(FileSkillStore::new(hermes_config::skills_dir()));
        let skill_provider: Arc<dyn hermes_core::SkillProvider> =
            Arc::new(SkillManager::new(skill_store));
        hermes_tools::register_builtin_tools(&tool_registry, terminal_backend, skill_provider);
        let kanban_binding = crate::kanban::KanbanWorkerBinding::from_env();
        crate::kanban::register_kanban_tools(&tool_registry, &config, kanban_binding.clone());
        wire_stdio_clarify_backend(&tool_registry);
        connect_configured_mcp_servers(&config, &hermes_config::hermes_home(), &tool_registry)
            .await;
        let cron_data_dir = hermes_config::cron_dir();
        tokio::fs::create_dir_all(&cron_data_dir)
            .await
            .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
        let cron_scheduler = Arc::new(build_runtime_cron_scheduler(
            &config,
            &current_model,
            cron_data_dir,
            &tool_registry,
        ));
        cron_scheduler
            .load_persisted_jobs()
            .await
            .map_err(|e| hermes_core::AgentError::Config(format!("cron load: {e}")))?;
        // An agent job runs its own loop, which the run limits do not count, so under either flag
        // no due job is polled and the tool's `run` is refused.
        let cron_backend = hermes_cron::ScheduledCronjobBackend::new(Arc::clone(&cron_scheduler))
            .with_creator(crate::runtime_tool_wiring::local_cron_owner(&config));
        let cron_backend = if run_limits.any() {
            cron_backend.refusing_run(
                "`run` is refused under --max-turns or --max-cost: an agent job runs its own \
                 loop, which the limits do not count.",
            )
        } else {
            cron_scheduler.start().await;
            cron_backend
        };
        register_cronjob_tool(&tool_registry, cron_backend);
        let mut schemas = hermes_tool_planning::resolve_query_tool_schemas(
            &crate::app::with_active_model(&config, &current_model),
            &tool_registry,
            query.as_deref(),
        );
        crate::kanban::offer_kanban_worker_tools(&mut schemas, kanban_binding.as_ref());
        schemas
    } else {
        Vec::new()
    };
    let agent_tool_registry = Arc::new(crate::app::bridge_offered_tools(
        &tool_registry,
        &tool_schemas,
    ));

    let build_query_callbacks = || {
        let on_tool_start: ToolStartCallback =
            Box::new(move |name: &str, args: &serde_json::Value| {
                let emoji = tool_emoji(name);
                let preview = build_tool_preview_from_value(name, args, 56).unwrap_or_default();
                if preview.is_empty() {
                    println!("┊ {emoji} {name}");
                } else {
                    println!("┊ {emoji} {name:<16} {preview}");
                }
            });
        let on_tool_complete: ToolCompleteCallback = Box::new(move |name: &str, result: &str| {
            println!(
                "{}",
                format_tool_complete_line(name, result, tool_emoji(name))
            );
        });
        hermes_agent::AgentCallbacks {
            on_tool_start: Some(on_tool_start),
            on_tool_complete: Some(on_tool_complete),
            ..Default::default()
        }
    };

    match query {
        Some(q) => {
            let active_model = current_model;
            let failure = Arc::new(std::sync::OnceLock::new());
            let callbacks = match format {
                QueryOutput::Text => build_query_callbacks(),
                QueryOutput::Json => Default::default(),
                QueryOutput::Ndjson => query_output::tool_events(Arc::clone(&failure)),
            };
            let outcome = match run_noninteractive_query(
                &config,
                &active_model,
                &q,
                Arc::clone(&agent_tool_registry),
                tool_schemas,
                callbacks,
                crate::app::build_provider,
            )
            .await
            {
                Ok(outcome) => outcome,
                Err(err) => {
                    let remediation = if query_mode_model_not_found(&err) {
                        query_mode_remediation_target(&active_model).await
                    } else {
                        None
                    };
                    return Err(annotate_model_not_found_error(
                        err,
                        &active_model,
                        remediation,
                    ));
                }
            };
            let stop = run_limit_stop(run_limits, &outcome.result);
            let written = if format == QueryOutput::Text {
                println!("{}", outcome.reply);
                Ok(())
            } else if let Some(err) = failure.get() {
                Err(std::io::Error::new(err.kind(), err.to_string()))
            } else {
                query_output::write_result(&outcome, stop.as_ref().map_or(0, |s| s.0))
            };
            // Scripts parse one-shot stdout and exit codes, so a failed save
            // only warns on stderr, and a failed warning is ignored.
            let warning = match crate::app::save_oneshot_session(
                &hermes_config::hermes_home(),
                &outcome.active_model,
                config.personality.clone(),
                &outcome.result.messages,
                &outcome.result.compressed_transcripts,
            ) {
                Ok(true) => None,
                Ok(false) => Some(
                    "Warning: one-shot session saved for session search but not kept in `sessions list`: the session snapshot limits are full."
                        .to_string(),
                ),
                Err(err) => Some(format!("Warning: one-shot session not saved: {err}")),
            };
            if let Some(warning) = warning {
                use std::io::Write as _;
                let _ = writeln!(std::io::stderr(), "{warning}");
            }
            written?;
            Ok(stop)
        }
        None => Err(AgentError::Config(
            "A non-interactive chat needs a query.".into(),
        )),
    }
}

/// The exit code and stderr line when a limit set by `--max-turns` or `--max-cost` stopped the
/// run (3), when `--max-cost` could not stop it because the run was priced at $0 (1), when the
/// model finished without any reply text (1), or when a cost cap set only in config stopped it
/// (0, with the guard's note, as the reply printed may be partial). A reply still cut off at the
/// output limit, even before any text, is also a limit stop (3). The loop's own checks stop
/// it; this reads which one did. A flag replaces the config value, so a set flag is the limit the
/// loop enforced. The turn stop is known by the notice it adds, so a run another guard ended on
/// the same turn count (invalid tools, the tool-loop guard) keeps its old exit code.
fn run_limit_stop(
    limits: crate::cli::RunLimitArgs,
    result: &hermes_core::AgentResult,
) -> Option<(i32, String)> {
    let spent = result.session_cost_usd.unwrap_or(0.0);
    let cap = limits.max_cost.filter(|usd| *usd > 0.0);
    if let Some(usd) = cap.filter(|_| spent <= 0.0 && !result.interrupted) {
        return Some((
            1,
            format!(
                "Error: --max-cost {usd} was not enforced: the estimated spend stayed $0 (no usage or price was reported for its replies, or their price is $0)."
            ),
        ));
    }
    if result.interrupted {
        return None;
    }
    if result.finished_naturally {
        let blank = result
            .messages
            .iter()
            .rev()
            .find(|message| message.role == hermes_core::MessageRole::Assistant)
            .and_then(|message| message.content.as_deref())
            .is_none_or(|text| text.trim().is_empty());
        return blank.then(|| (1, "Error: the model returned no reply text.".to_string()));
    }
    let turn_notice = Some(hermes_agent::AgentLoop::MAX_TURNS_NOTICE);
    if result.messages.iter().any(|message| {
        message.role == hermes_core::MessageRole::System
            && message.content.as_deref() == turn_notice
    }) {
        return limits
            .max_turns
            .map(|turns| (3, format!("Stopped: --max-turns {turns} reached.")));
    }
    if let Some(usd) = cap.filter(|usd| spent >= *usd) {
        return Some((
            3,
            format!("Stopped: --max-cost {usd} reached (estimated spend ${spent:.4})."),
        ));
    }
    if let Some(notice) = result.cut_reply_notice() {
        return Some((3, notice.to_string()));
    }
    result
        .messages
        .last()
        .filter(|message| message.role == hermes_core::MessageRole::System)
        .and_then(|message| message.content.clone())
        .filter(|note| note.starts_with("Cost guard tripped"))
        .map(|note| (0, note))
}

/// Handle `hermes skills [action] [name] [--extra ...]`.
fn repo_root_for_skill_sync_from(discovered: Option<PathBuf>) -> PathBuf {
    discovered.unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    })
}

fn repo_root_for_skill_sync() -> PathBuf {
    repo_root_for_skill_sync_from(discover_repo_root_for_about())
}

fn env_path_or_default(env_key: &str, default: PathBuf) -> PathBuf {
    std::env::var(env_key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or(default)
}

fn skill_sync_config_for(skills_dir: &Path) -> hermes_skills::SkillSyncConfig {
    let repo_root = repo_root_for_skill_sync();
    let bundled_dir = env_path_or_default("HERMES_BUNDLED_SKILLS", repo_root.join("skills"));
    let optional_dir =
        env_path_or_default("HERMES_OPTIONAL_SKILLS", repo_root.join("optional-skills"));
    hermes_skills::SkillSyncConfig::new(bundled_dir, optional_dir, skills_dir.to_path_buf())
}

fn skills_extra_has_flag(extra: Option<&str>, flag: &str) -> bool {
    extra
        .unwrap_or_default()
        .split_whitespace()
        .any(|part| part == flag)
}

fn print_skill_sync_summary(result: &hermes_skills::SkillSyncResult) {
    if result.skipped_opt_out {
        println!(
            "Skipped bundled skill sync: profile opted out via {}.",
            hermes_skills::NO_BUNDLED_SKILLS_MARKER
        );
        return;
    }
    println!(
        "Skills sync complete: {} new, {} updated, {} unchanged, {} user-modified kept, {} manifest entries cleaned, {} total bundled.",
        result.copied.len(),
        result.updated.len(),
        result.skipped,
        result.user_modified.len(),
        result.cleaned.len(),
        result.total_bundled
    );
    if !result.copied.is_empty() {
        println!("  Copied: {}", result.copied.join(", "));
    }
    if !result.updated.is_empty() {
        println!("  Updated: {}", result.updated.join(", "));
    }
    if !result.user_modified.is_empty() {
        println!("  User-modified kept: {}", result.user_modified.join(", "));
    }
    if !result.collisions.is_empty() {
        println!("  Collisions kept: {}", result.collisions.join(", "));
    }
    if !result.errors.is_empty() {
        println!("  Errors: {}", result.errors.join("; "));
    }
}

fn format_tool_complete_line(name: &str, result: &str, emoji: &str) -> String {
    let mut snippet: String = result.trim().chars().take(96).collect();
    if result.trim().chars().count() > 96 {
        snippet.push_str("...");
    }
    if snippet.is_empty() {
        format!("┊ {emoji} {name:<16} done")
    } else {
        format!("┊ {emoji} {name:<16} done: {snippet}")
    }
}

fn format_remediation_matches(matches: &[String]) -> String {
    if matches.is_empty() {
        "(none)".to_string()
    } else {
        matches.join(", ")
    }
}

fn annotate_model_not_found_error(
    err: hermes_core::AgentError,
    active_model: &str,
    remediation: Option<QueryModelRemediation>,
) -> hermes_core::AgentError {
    let Some(remediation) = remediation else {
        return err;
    };
    hermes_core::AgentError::Config(format!(
        "{}\nModel remediation suggestion: {} -> {} (close matches: {})",
        err,
        active_model,
        remediation.next_model,
        format_remediation_matches(&remediation.close_matches),
    ))
}

/// Whether a question printed on `output` can be seen, and answered on `input`. A piped or
/// scheduled run would otherwise wait for an answer that nobody can give.
fn can_ask(input: &impl std::io::IsTerminal, output: &impl std::io::IsTerminal) -> bool {
    input.is_terminal() && output.is_terminal()
}

/// Asks `question` before skill files are deleted, unless `yes` already answers it.
///
/// # Errors
///
/// Returns an error when the answer is not yes, or when there is no terminal to ask on.
fn confirm_skill_removal(yes: bool, question: &str) -> Result<(), AgentError> {
    let stdin = std::io::stdin();
    let interactive = can_ask(&stdin, &std::io::stdout());
    confirm_skill_removal_from(&mut stdin.lock(), interactive, yes, question)
}

fn confirm_skill_removal_from(
    reader: &mut impl std::io::BufRead,
    interactive: bool,
    yes: bool,
    question: &str,
) -> Result<(), AgentError> {
    if yes {
        return Ok(());
    }
    if !interactive {
        return Err(AgentError::Config(
            "there is no terminal to confirm on, so nothing was deleted. Add --yes to go ahead."
                .into(),
        ));
    }
    print!("{question} [y/N]: ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    // A failed read leaves the answer empty, which is a no.
    let _ = reader.read_line(&mut answer);
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Ok(()),
        _ => Err(AgentError::Interrupted {
            message: Some("nothing was deleted".into()),
        }),
    }
}

/// The folder of skill `name`, which may include its category.
///
/// # Errors
///
/// Returns an error when `name` could point at the skills folder itself or outside it, at a hidden
/// folder such as `.hub`, or at a category that holds other skills.
fn skill_dir_to_remove(
    skills_dir: &Path,
    name: &str,
) -> Result<std::path::PathBuf, hermes_core::AgentError> {
    let target = skills_dir.join(name);
    // Outside Windows a folder may keep an old name such as `essay.`, which must stay removable.
    // On Windows a short name such as `HUB~1` can stand for a folder with another name.
    let named = name.split('/').all(|part| {
        !part.is_empty()
            && !part.starts_with('.')
            && (cfg!(unix) || (skill_snapshot::is_safe_segment(part) && !part.contains('~')))
    });
    // Removing a skill through a linked category would delete from the folder it links to.
    let linked = target
        .ancestors()
        .skip(1)
        .take_while(|dir| *dir != skills_dir)
        .any(Path::is_symlink);
    if !named || linked {
        return Err(hermes_core::AgentError::Config(format!(
            "Invalid skill name {name:?}: use a folder inside {} that is not hidden or behind a link",
            skills_dir.display()
        )));
    }
    // Removing a link leaves the folder it links to.
    if !target.is_symlink() && !target.join("SKILL.md").is_file() && contains_nested_skill(&target)
    {
        return Err(hermes_core::AgentError::Config(format!(
            "{} is a category that holds other skills, so it was left alone",
            target.display()
        )));
    }
    Ok(target)
}

fn contains_nested_skill(root: &Path) -> bool {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let child = entry.path();
            if child.join("SKILL.md").is_file() {
                return true;
            }
            stack.push(child);
        }
    }
    false
}

/// The folder that the record `entry` names.
///
/// # Errors
///
/// Returns an error when that folder is not the skill's own, by its folder name or the name in its
/// `SKILL.md`, because a record can be edited or imported and could name another skill's folder.
fn recorded_skill_dir(
    skills_dir: &Path,
    entry: &SkillHubInstalledEntry,
) -> Result<PathBuf, AgentError> {
    let target = skill_dir_to_remove(skills_dir, &entry.install_path)?;
    let folder = target.file_name().unwrap_or_default().to_string_lossy();
    let declared = hermes_skills::read_skill_name(&target.join("SKILL.md"), &folder);
    if !target.exists() || folder == entry.name || declared == entry.name {
        return Ok(target);
    }
    Err(AgentError::Config(format!(
        "The record of skill '{}' names the folder of another skill, {}, so it was left alone. If that folder is this skill's own, remove it with `hermes skills uninstall {}`",
        entry.name,
        target.display(),
        entry.install_path
    )))
}

/// The folder, below `skills_dir`, of the installed skill that `skills list` shows as `name`.
///
/// # Errors
///
/// Returns an error when more than one skill has that name.
fn named_skill_folder(skills_dir: &Path, name: &str) -> Result<Option<String>, AgentError> {
    let mut folders: Vec<String> = collect_local_skill_summaries(skills_dir)
        .into_iter()
        .filter(|summary| summary.name == name)
        .map(|summary| summary.relative_dir)
        .collect();
    if folders.len() > 1 {
        return Err(AgentError::Config(format!(
            "More than one skill is named '{name}', so nothing was deleted. Name its folder: {}",
            folders.join(", ")
        )));
    }
    Ok(folders.pop())
}

/// The folders that `skills check` reports: each installed skill, and each top-level folder that
/// holds none.
fn skill_folders_to_check(skills_dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect_local_skill_files(skills_dir, &mut files);
    let mut folders: Vec<PathBuf> = files
        .iter()
        .filter_map(|skill_md| skill_md.parent().map(Path::to_path_buf))
        .collect();
    for entry in std::fs::read_dir(skills_dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        if path.is_dir() && !hidden && !folders.iter().any(|folder| folder.starts_with(&path)) {
            folders.push(path);
        }
    }
    folders.sort();
    folders
}

/// Removes the folder of each record named `name`, or `<skills_dir>/<name>` when there is none, and
/// returns what to tell the user. A record that cannot be read or updated does not stop the removal.
/// Asks before it deletes anything, unless `yes` already answers that.
fn uninstall_skill(skills_dir: &Path, name: &str, yes: bool) -> Result<String, AgentError> {
    let recorded = read_skills_hub_lock(skills_dir)
        .unwrap_or_default()
        .installed;
    let mut targets = recorded
        .iter()
        .filter(|entry| entry.name == name)
        .map(|entry| recorded_skill_dir(skills_dir, entry))
        .collect::<Result<Vec<_>, _>>()?;
    if targets.is_empty() {
        let mut target = skill_dir_to_remove(skills_dir, name)?;
        if target.symlink_metadata().is_err() {
            if let Some(folder) = named_skill_folder(skills_dir, name)? {
                target = skill_dir_to_remove(skills_dir, &folder)?;
            }
        }
        targets.push(target);
    }
    let mut present = Vec::new();
    let mut deletes = Vec::new();
    for target in targets {
        // 2 records may name the same folder.
        if present.contains(&target) {
            continue;
        }
        let is_link = target.is_symlink();
        let exists = target.try_exists();
        if is_link || exists.map_err(|e| skill_io_err("Failed to check", &target, e))? {
            let what = if is_link {
                "only the link"
            } else {
                "everything in"
            };
            deletes.push(format!("{what} {}", target.display()));
            present.push(target);
        }
    }
    if !present.is_empty() {
        let question = format!(
            "Uninstall '{name}'? This deletes {}.",
            deletes.join(" and ")
        );
        confirm_skill_removal(yes, &question)?;
    }
    for target in &present {
        remove_skill_folder(target)
            .map_err(|e| AgentError::Io(format!("Failed to remove skill: {e}")))?;
    }
    let (removed, warning) = match record_skill_uninstall_in_hub_lock(skills_dir, name) {
        Ok(removed) => (removed, String::new()),
        Err(e) => {
            let path = skills_hub_lock_path(skills_dir);
            let path = path.display();
            let warning = format!("\nWarning: the record at {path} could not be updated. {e}");
            (Vec::new(), warning)
        }
    };
    let outcome = match (!present.is_empty(), removed.first()) {
        (true, Some(entry)) => format!(
            "Skill '{name}' uninstalled (source={}, id={}).",
            entry.source, entry.identifier
        ),
        (true, None) => format!("Skill '{name}' uninstalled."),
        (false, Some(entry)) => format!(
            "Skill '{name}' not found locally, but removed stale lock entry (source={}, id={}).",
            entry.source, entry.identifier
        ),
        (false, None) => format!("Skill '{name}' not found."),
    };
    Ok(outcome + &warning)
}

/// Replaces the installed skill `entry` with `files`, in the folder its record names.
fn install_skill_update(
    skills_dir: &Path,
    entry: &SkillHubInstalledEntry,
    files: &[(String, Bytes)],
) -> Result<PathBuf, AgentError> {
    let target = recorded_skill_dir(skills_dir, entry)?;
    let category = target.parent().unwrap_or(skills_dir);
    std::fs::create_dir_all(category).map_err(|e| skill_io_err("Failed to create", category, e))?;
    let target = replace_skill_files(skills_dir, &entry.install_path, files)?;
    let provenance = SkillInstallProvenance {
        source: entry.source.clone(),
        identifier: entry.identifier.clone(),
        trust_level: entry.trust_level.clone(),
        metadata: entry.metadata.clone(),
    };
    record_skill_install_in_hub_lock(skills_dir, &entry.name, &target, files, &provenance)?;
    Ok(target)
}

pub async fn handle_cli_skills(
    action: Option<String>,
    name: Option<String>,
    extra: Option<String>,
    remove: bool,
    yes: bool,
    sync_now: bool,
) -> Result<(), hermes_core::AgentError> {
    let requested_action = action.as_deref().unwrap_or("list");
    if !skills_tier_bypass_enabled() {
        let tier = skills_execution_tier();
        let tier_name = match requested_action {
            "opt-out" if remove || skills_extra_has_flag(extra.as_deref(), "--remove") => {
                Some("--remove")
            }
            "opt-in" if sync_now || skills_extra_has_flag(extra.as_deref(), "--sync") => {
                Some("--sync")
            }
            _ => name.as_deref(),
        };
        let denied = skills_action_blocked_by_tier(tier, requested_action, tier_name);

        if denied {
            return Err(hermes_core::AgentError::Config(format!(
                "skills action '{}' is blocked by skills tier '{}'. Use `/ops skills-tier open` or set HERMES_SKILLS_TIER_BYPASS=1 to override intentionally.",
                requested_action,
                tier.as_str()
            )));
        }
    }

    let home = hermes_config::hermes_home();
    let skills_dir = home.join("skills");

    match action.as_deref().unwrap_or("list") {
        "list" => {
            if !skills_dir.exists() {
                println!(
                    "No skills directory found at {}. Run `reformed setup` first.",
                    skills_dir.display()
                );
                return Ok(());
            }
            let skills = collect_local_skill_summaries(&skills_dir);
            println!("Installed skills ({}):", skills_dir.display());
            for summary in &skills {
                println!(
                    "  • {} — {}",
                    format_skill_display_name(summary),
                    summary.title
                );
            }
            if skills.is_empty() {
                println!("  (no skills installed)");
            }
        }
        "sync" => {
            let cfg = skill_sync_config_for(&skills_dir);
            let result = hermes_skills::sync_skills(&cfg, true)?;
            print_skill_sync_summary(&result);
        }
        "opt-out" => {
            let cfg = skill_sync_config_for(&skills_dir);
            let remove_pristine = remove || skills_extra_has_flag(extra.as_deref(), "--remove");
            let skip_confirm = yes
                || skills_extra_has_flag(extra.as_deref(), "--yes")
                || skills_extra_has_flag(extra.as_deref(), "-y");
            let marker = hermes_skills::set_bundled_skills_opt_out(&cfg.hermes_home(), true)?;
            println!("{}", marker.message);
            println!("Marker: {}", marker.marker);

            if !remove_pristine {
                println!(
                    "Existing skills on disk were left in place. Re-run with `--remove` to delete only unmodified bundled skills."
                );
                return Ok(());
            }

            let preview = hermes_skills::remove_pristine_bundled_skills(&cfg, true)?;
            if preview.removed.is_empty() {
                println!(
                    "No pristine bundled skills to remove (nothing tracked, or all are user-modified/local)."
                );
                if !preview.skipped.is_empty() {
                    println!("Kept {} skill(s).", preview.skipped.len());
                }
                return Ok(());
            }

            println!(
                "Will remove {} unmodified bundled skill(s): {}",
                preview.removed.len(),
                preview.removed.join(", ")
            );
            if !preview.skipped.is_empty() {
                let kept = preview
                    .skipped
                    .iter()
                    .map(|item| format!("{} ({})", item.name, item.reason))
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("Keeping {} skill(s): {}", preview.skipped.len(), kept);
            }
            let question = format!(
                "Delete {} pristine bundled skill(s)? User-modified and local/hub skills are kept.",
                preview.removed.len()
            );
            if let Err(reason) = confirm_skill_removal(skip_confirm, &question) {
                println!("Marker kept; no skills deleted. {reason}");
                return Ok(());
            }

            let removed = hermes_skills::remove_pristine_bundled_skills(&cfg, false)?;
            println!("{}", removed.message);
            if !removed.removed.is_empty() {
                println!("Removed: {}", removed.removed.join(", "));
            }
            if !removed.skipped.is_empty() {
                let kept = removed
                    .skipped
                    .iter()
                    .map(|item| format!("{} ({})", item.name, item.reason))
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("Kept: {}", kept);
            }
        }
        "opt-in" => {
            let cfg = skill_sync_config_for(&skills_dir);
            let sync_requested = sync_now || skills_extra_has_flag(extra.as_deref(), "--sync");
            let marker = hermes_skills::set_bundled_skills_opt_out(&cfg.hermes_home(), false)?;
            println!("{}", marker.message);
            println!("Marker: {}", marker.marker);
            if sync_requested {
                let result = hermes_skills::sync_skills(&cfg, true)?;
                print_skill_sync_summary(&result);
            }
        }
        "browse" => {
            if !skills_dir.exists() {
                println!("No skills directory found.");
                return Ok(());
            }
            println!("Skills Browser");
            println!("==============\n");
            let mut categories: std::collections::HashMap<String, Vec<(String, String)>> =
                std::collections::HashMap::new();
            for entry in read_dir_entries(&skills_dir).await.unwrap_or_default() {
                let path = entry.path();
                let skill_md = path.join("SKILL.md");
                if path.is_dir() && skill_md.exists() {
                    let dir_name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    let content = tokio::fs::read_to_string(&skill_md)
                        .await
                        .unwrap_or_default();
                    let first_line = content
                        .lines()
                        .find(|l| l.starts_with('#'))
                        .map(|l| l.trim_start_matches('#').trim().to_string())
                        .unwrap_or_else(|| "(no description)".to_string());
                    let category = path
                        .parent()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "general".to_string());
                    categories
                        .entry(category)
                        .or_default()
                        .push((dir_name, first_line));
                }
            }
            for (category, skills) in &categories {
                println!("[{}]", category);
                for (name, desc) in skills {
                    println!("  • {} — {}", name, desc);
                }
                println!();
            }
            if categories.is_empty() {
                println!("  (no skills installed)");
            }
        }
        "search" => {
            skill_search::search(
                &name.unwrap_or_default(),
                &home,
                [
                    HERMES_SKILLS_INDEX_URL,
                    "https://skills.hermes.run/api/search",
                ],
                reqwest::Client::new,
                reqwest::Client::clone,
                |line| println!("{line}"),
            )
            .await?;
        }
        "install" => include!("command_cli_chat_skills/install.rs"),
        "reset" => {
            let skill_name = name.ok_or_else(|| {
                hermes_core::AgentError::Config(
                    "Missing skill name. Usage: reformed skills reset <name>".into(),
                )
            })?;
            let target = skill_dir_to_remove(&skills_dir, &skill_name)?;
            if target.exists() {
                let question = format!(
                    "Reset '{skill_name}'? This deletes everything in {} and leaves a placeholder SKILL.md.",
                    target.display()
                );
                confirm_skill_removal(yes, &question)?;
                tokio::fs::remove_dir_all(&target).await.map_err(|e| {
                    hermes_core::AgentError::Io(format!("Failed to remove skill dir: {}", e))
                })?;
            }
            tokio::fs::create_dir_all(&target).await.map_err(|e| {
                hermes_core::AgentError::Io(format!("Failed to create skill dir: {}", e))
            })?;
            tokio::fs::write(
                target.join("SKILL.md"),
                format!(
                    "# {}\n\nReset by CLI. Replace with canonical skill contents.\n",
                    skill_name
                ),
            )
            .await
            .map_err(|e| hermes_core::AgentError::Io(format!("Failed to write SKILL.md: {}", e)))?;
            println!("Skill '{}' reset at {}", skill_name, target.display());
        }
        "subscribe" => {
            let source = name.ok_or_else(|| {
                hermes_core::AgentError::Config(
                    "Missing source. Usage: reformed skills subscribe <name-or-url>".into(),
                )
            })?;
            skill_sources::check_source(&source)?;
            tokio::fs::create_dir_all(&skills_dir)
                .await
                .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
            let subscriptions_path = skills_dir.join("subscriptions.json");
            let mut subscriptions: Vec<serde_json::Value> = if subscriptions_path.exists() {
                let raw = tokio::fs::read_to_string(&subscriptions_path)
                    .await
                    .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
                serde_json::from_str(&raw).unwrap_or_default()
            } else {
                Vec::new()
            };
            let normalized = source.trim().to_string();
            if normalized.is_empty() {
                return Err(hermes_core::AgentError::Config(
                    "skills subscribe: source cannot be empty".into(),
                ));
            }
            let exists = subscriptions.iter().any(|item| {
                item.get("source")
                    .and_then(|v| v.as_str())
                    .map(|s| s == normalized)
                    .unwrap_or(false)
            });
            if exists {
                println!("Skill subscription already exists: {}", normalized);
                return Ok(());
            }
            subscriptions.push(serde_json::json!({
                "source": normalized,
                "added_at": hermes_core::time::now_rfc3339(),
                "options": extra.as_deref().unwrap_or(""),
            }));
            tokio::fs::write(
                &subscriptions_path,
                serde_json::to_string_pretty(&subscriptions)
                    .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?,
            )
            .await
            .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
            println!(
                "Subscribed to skill source '{}'. Registry: {}",
                source,
                subscriptions_path.display()
            );
        }
        "inspect" => {
            let skill_name = name.unwrap_or_default();
            if let Some(skill_md) = find_local_skill_markdown(&skills_dir, &skill_name) {
                let content = tokio::fs::read_to_string(&skill_md)
                    .await
                    .map_err(|e| hermes_core::AgentError::Io(format!("Read error: {}", e)))?;
                println!("{}", content);
            } else {
                println!(
                    "Skill '{}' not found under {}",
                    skill_name,
                    skills_dir.display()
                );
            }
        }
        "uninstall" => {
            let skill_name = name.ok_or_else(|| {
                hermes_core::AgentError::Config(
                    "Missing skill name. Usage: reformed skills uninstall <name>".into(),
                )
            })?;
            println!("{}", uninstall_skill(&skills_dir, &skill_name, yes)?);
        }
        "check" => {
            let skill_name = name.unwrap_or_default();
            if skill_name.is_empty() {
                println!("Checking all installed skills...");
                let mut ok = 0u32;
                let mut issues = 0u32;
                for path in skill_folders_to_check(&skills_dir) {
                    let dir_name =
                        path_to_forward_slashes(path.strip_prefix(&skills_dir).unwrap_or(&path));
                    let skill_md = path.join("SKILL.md");
                    if !skill_md.exists() {
                        println!("  ✗ {} — missing SKILL.md", dir_name);
                        issues += 1;
                    } else {
                        let content = tokio::fs::read_to_string(&skill_md)
                            .await
                            .unwrap_or_default();
                        if content.trim().is_empty() {
                            println!("  ⚠ {} — SKILL.md is empty", dir_name);
                            issues += 1;
                        } else {
                            println!("  ✓ {}", dir_name);
                            ok += 1;
                        }
                    }
                }
                println!("\n{} healthy, {} with issues.", ok, issues);
            } else {
                let mut skill_path = skills_dir.join(&skill_name);
                if !tokio::fs::try_exists(&skill_path).await.unwrap_or(false) {
                    let found = find_local_skill_markdown(&skills_dir, &skill_name);
                    if let Some(folder) = found.as_deref().and_then(Path::parent) {
                        skill_path = folder.to_path_buf();
                    }
                }
                let skill_md = skill_path.join("SKILL.md");
                if !skill_path.exists() {
                    println!("Skill '{}' not found.", skill_name);
                } else if !skill_md.exists() {
                    println!("Skill '{}': MISSING SKILL.md", skill_name);
                } else {
                    let content = tokio::fs::read_to_string(&skill_md)
                        .await
                        .unwrap_or_default();
                    let lines = content.lines().count();
                    let has_frontmatter = content.starts_with("---");
                    println!("Skill '{}': OK", skill_name);
                    println!("  Path: {}", skill_path.display());
                    println!("  SKILL.md: {} lines", lines);
                    println!(
                        "  Frontmatter: {}",
                        if has_frontmatter { "yes" } else { "no" }
                    );
                }
            }
        }
        "update" => include!("command_cli_chat_skills/update.rs"),
        "publish" => include!("command_cli_chat_skills/publish.rs"),
        "snapshot" => include!("command_cli_chat_skills/snapshot.rs"),
        "tap" => include!("command_cli_chat_skills/tap.rs"),
        "config" => include!("command_cli_chat_skills/config.rs"),
        "quality" => include!("command_cli_chat_skills/quality.rs"),
        "audit" => include!("command_cli_chat_skills/audit.rs"),
        other => {
            println!("Skills action '{}' is not recognized.", other);
            println!("Available actions: list, browse, search, install, inspect, uninstall, check, update, sync, opt-out, opt-in, publish, snapshot, tap, config, quality, audit");
        }
    }
    Ok(())
}

fn package_skill_tarball_into<W: std::io::Write>(
    writer: W,
    skill_name: &str,
    skill_path: &std::path::Path,
) -> Result<(), hermes_core::AgentError> {
    let mut tar_builder = tar::Builder::new(writer);
    tar_builder
        .append_dir_all(skill_name, skill_path)
        .map_err(|e| hermes_core::AgentError::Io(format!("Tar error: {}", e)))?;
    tar_builder
        .finish()
        .map_err(|e| hermes_core::AgentError::Io(format!("Tar finish error: {}", e)))?;
    Ok(())
}

#[path = "command_cli_chat_skills/search.rs"]
mod skill_search;

#[path = "command_cli_chat_skills/snapshot_ops.rs"]
mod skill_snapshot;

#[path = "command_cli_chat_skills/update_apply.rs"]
mod skill_update;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "command_cli_chat_skills_coverage_gen.rs"]
mod coverage_gen_commands_command_cli_chat_skills;

#[cfg(test)]
#[path = "command_cli_chat_skills/install_record_tests.rs"]
mod install_record_tests;

#[cfg(test)]
mod cli_chat_skills_extra_tests {
    use super::*;

    #[tokio::test]
    async fn cli_chat_skills_and_subcommands_cover_remaining_branches() {
        const ENV: &str = "HERMES_CLI_CHAT_SKILLS_EXTRA_SANDBOX";
        let Ok(sandbox) = std::env::var(ENV) else {
            let dir = tempfile::tempdir().unwrap();
            let (_, module) = module_path!().split_once("::").unwrap();
            let test_name =
                format!("{module}::cli_chat_skills_and_subcommands_cover_remaining_branches");
            let output = std::process::Command::new(std::env::current_exe().unwrap()) // nosemgrep: rust.lang.security.current-exe.current-exe
                .args(["--exact", &test_name, "--test-threads=1"])
                .env(ENV, dir.path())
                .env("HERMES_HOME", dir.path())
                .env("HOME", dir.path())
                .env("USERPROFILE", dir.path())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "isolated cli_chat_skills test failed:\n{stdout}\n{stderr}"
            );
            return;
        };

        let home = std::path::PathBuf::from(sandbox);
        std::env::set_current_dir(&home).unwrap();

        use clap::Parser;
        let cli = crate::cli::Cli::try_parse_from([
            "reformed",
            "chat",
            "--preload-skill",
            "missing-interactive-skill",
        ])
        .unwrap();
        assert!(matches!(crate::App::new(cli).await,
            Err(AgentError::Config(message)) if message.contains("missing-interactive-skill")
        ));

        assert!(query_mode_remediation_target("openai:openai:dynamic")
            .await
            .is_none());
        assert!(format_tool_complete_line("tool", "  ", "🔧").ends_with("done"));
        assert!(format_tool_complete_line("tool", "ok", "🔧").ends_with("done: ok"));
        assert_eq!(format_remediation_matches(&[]), "(none)");
        assert_eq!(
            format_remediation_matches(&["a".into(), "b".into()]),
            "a, b"
        );
        let annotated = annotate_model_not_found_error(
            hermes_core::AgentError::Config("missing".into()),
            "openai:bad",
            Some(QueryModelRemediation {
                next_model: "openai:gpt-4o".into(),
                close_matches: vec![],
            }),
        );
        assert!(annotated
            .to_string()
            .contains("Model remediation suggestion"));
        assert!(!repo_root_for_skill_sync().as_os_str().is_empty());

        let mut sync_res = hermes_skills::SkillSyncResult::default();
        sync_res.errors.push("boom".into());
        print_skill_sync_summary(&sync_res);

        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": "chatcmpl-1",
                    "object": "chat.completion",
                    "created": 1,
                    "model": "gpt-4o",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "hi"},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                })),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(wiremock::ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "error": {"message": "The model `gpt-4o` does not exist", "code": "model_not_found"}
            })))
            .mount(&server)
            .await;
        std::env::set_var("OPENAI_API_KEY", "sk-test");
        std::env::set_var("OPENAI_BASE_URL", format!("{}/v1", server.uri()));
        std::env::set_var("NO_PROXY", "127.0.0.1");
        std::fs::write(home.join("sessions"), "block-oneshot-save").unwrap();
        assert!(handle_cli_chat(
            Some("hello".into()),
            None,
            true,
            Some("openai:gpt-4o-typo-xyz".into()),
            None,
            false,
        )
        .await
        .unwrap()
        .is_none());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        assert!(handle_cli_chat(
            Some("hello".into()),
            None,
            false,
            Some("openai:gpt-4o".into()),
            None,
            false,
        )
        .await
        .is_err());
        let error = handle_cli_chat(None, None, false, None, None, false)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("needs a query"), "{error}");
        assert!(handle_cli_chat(
            Some("hello".into()),
            None,
            false,
            Some("bad:model".into()),
            Some("unknown-provider-xyz".into()),
            false,
        )
        .await
        .is_err());
        assert!(
            handle_cli_chat(None, None, false, Some("list".into()), None, false,)
                .await
                .is_err()
        );
        assert!(handle_cli_chat(
            Some("hello".into()),
            None,
            false,
            Some("openai:dynamic".into()),
            None,
            false,
        )
        .await
        .is_err());

        std::env::set_var("HERMES_SKILLS_TIER_BYPASS", "1");
        handle_cli_skills(Some("browse".into()), None, None, false, false, false)
            .await
            .unwrap();
        let skills_dir = home.join("skills");
        std::fs::create_dir_all(&skills_dir).unwrap();
        handle_cli_skills(Some("list".into()), None, None, false, false, false)
            .await
            .unwrap();
        handle_cli_skills(Some("opt-in".into()), None, None, false, false, false)
            .await
            .unwrap();

        let bundled = home.join("bundled");
        std::fs::create_dir_all(bundled.join("clean-skill")).unwrap();
        std::fs::write(
            bundled.join("clean-skill").join("SKILL.md"),
            "---\nname: clean-skill\ndescription: clean\n---\n# Clean\n",
        )
        .unwrap();
        std::env::set_var("HERMES_BUNDLED_SKILLS", &bundled);
        std::env::set_var("HERMES_OPTIONAL_SKILLS", home.join("optional-empty"));
        handle_cli_skills(Some("sync".into()), None, None, false, false, false)
            .await
            .unwrap();
        handle_cli_skills(Some("opt-out".into()), None, None, true, true, false)
            .await
            .unwrap();

        assert!(
            handle_cli_skills(Some("install".into()), None, None, false, false, false)
                .await
                .is_err()
        );
        assert!(handle_cli_skills(
            Some("install".into()),
            Some("github/bad".into()),
            None,
            false,
            false,
            false,
        )
        .await
        .is_err());
        let closed = tokio::net::TcpSocket::new_v4().expect("socket");
        closed
            .bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
            .expect("bind");
        let proxy = format!("http://{}", closed.local_addr().unwrap());
        // macOS drops, not refuses, a connection to a port that is not listening.
        #[cfg(target_os = "macos")]
        drop(closed);
        std::env::set_var("HTTPS_PROXY", &proxy);
        std::env::remove_var("NO_PROXY");
        assert!(handle_cli_skills(
            Some("install".into()),
            Some("owner/repo@demo".into()),
            None,
            false,
            false,
            false,
        )
        .await
        .is_err());

        assert!(
            handle_cli_skills(Some("publish".into()), None, None, false, false, false)
                .await
                .is_err()
        );
        let pub_dir = skills_dir.join("pub-skill");
        std::fs::create_dir_all(pub_dir.join("SKILL.md")).unwrap();
        let read_err = handle_cli_skills(
            Some("publish".into()),
            Some("pub-skill".into()),
            None,
            false,
            false,
            false,
        )
        .await
        .unwrap_err();
        assert!(read_err.to_string().contains("Read error:"));
        std::fs::remove_dir_all(pub_dir.join("SKILL.md")).unwrap();
        std::fs::write(
            pub_dir.join("SKILL.md"),
            "---\nname: pub-skill\nversion: 1.0.0\ndescription: demo\ncategory: tools\n---\n# Pub\n",
        )
        .unwrap();
        handle_cli_skills(
            Some("publish".into()),
            Some("pub-skill".into()),
            None,
            false,
            false,
            false,
        )
        .await
        .unwrap();

        let token_path = home.join("hub_token");
        std::fs::create_dir_all(&token_path).unwrap();
        let token_err = handle_cli_skills(
            Some("publish".into()),
            Some("pub-skill".into()),
            None,
            false,
            false,
            false,
        )
        .await
        .unwrap_err();
        assert!(token_err.to_string().contains("Token read error:"));
        std::fs::remove_dir_all(&token_path).unwrap();

        struct FailOnTrailerWriter;
        impl std::io::Write for FailOnTrailerWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if buf.len() == 1024 && buf.iter().all(|&b| b == 0) {
                    return Err(std::io::Error::other("finish boom"));
                }
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut trailer_writer = FailOnTrailerWriter;
        assert!(std::io::Write::flush(&mut trailer_writer).is_ok());
        let tar_err = package_skill_tarball_into(Vec::new(), "missing", &home.join("no-such-dir"))
            .unwrap_err();
        assert!(tar_err.to_string().contains("Tar error:"));
        let empty_skill = home.join("empty-skill");
        std::fs::create_dir_all(&empty_skill).unwrap();
        let finish_err =
            package_skill_tarball_into(trailer_writer, "empty-skill", &empty_skill).unwrap_err();
        assert!(finish_err.to_string().contains("Tar finish error:"));

        std::fs::write(skills_dir.join("not-a-dir"), "file").unwrap();
        for action in ["reset", "uninstall"] {
            let err = handle_cli_skills(
                Some(action.into()),
                Some("not-a-dir".into()),
                None,
                false,
                true,
                false,
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("Failed to remove skill"), "{err}");
        }
        let outside = home.join("outside");
        let nested = skills_dir.join("writing/essay");
        tokio::fs::create_dir_all(outside.join("essay"))
            .await
            .unwrap();
        #[cfg(unix)]
        tokio::fs::symlink(&outside, skills_dir.join("linked"))
            .await
            .unwrap();
        tokio::fs::create_dir_all(&nested).await.unwrap();
        for action in ["reset", "uninstall"] {
            for name in [
                "",
                "..",
                "../outside",
                "writing/../..",
                ".hub",
                #[cfg(unix)]
                "linked/essay",
                outside.to_str().unwrap(),
            ] {
                let err = handle_cli_skills(
                    Some(action.into()),
                    Some(name.into()),
                    None,
                    false,
                    false,
                    false,
                )
                .await
                .unwrap_err();
                assert!(err.to_string().contains("Invalid skill name"), "{err}");
            }
        }
        assert!(tokio::fs::try_exists(outside.join("essay")).await.unwrap());
        // Standard input here is not a terminal, so nobody can answer the question.
        tokio::fs::write(nested.join("SKILL.md"), "# My essay\n")
            .await
            .unwrap();
        let run = |action: &str, yes| {
            handle_cli_skills(
                Some(action.into()),
                Some("writing/essay".into()),
                None,
                false,
                yes,
                false,
            )
        };
        for action in ["reset", "uninstall"] {
            let err = run(action, false).await.unwrap_err();
            assert!(err.to_string().contains("Add --yes"), "{action}: {err}");
            assert_eq!(
                tokio::fs::read_to_string(nested.join("SKILL.md"))
                    .await
                    .unwrap(),
                "# My essay\n"
            );
        }
        run("reset", true).await.unwrap();
        assert!(tokio::fs::read_to_string(nested.join("SKILL.md"))
            .await
            .unwrap()
            .contains("Reset by CLI."));
        run("uninstall", true).await.unwrap();
        assert!(!tokio::fs::try_exists(&nested).await.unwrap());
        // Outside Windows a folder may keep an old name that ends in a dot.
        #[cfg(unix)]
        {
            let old = skills_dir.join("essay.");
            tokio::fs::create_dir_all(&old).await.unwrap();
            handle_cli_skills(
                Some("uninstall".into()),
                Some("essay.".into()),
                None,
                false,
                true,
                false,
            )
            .await
            .unwrap();
            assert!(!tokio::fs::try_exists(&old).await.unwrap());

            // Only the link goes, whether or not its target is still there.
            let link = skills_dir.join("heron");
            tokio::fs::write(outside.join("essay/SKILL.md"), "# Essay\n")
                .await
                .unwrap();
            for linked_to in [outside.join("gone"), outside.clone()] {
                tokio::fs::symlink(&linked_to, &link).await.unwrap();
                let uninstall = |yes| {
                    handle_cli_skills(
                        Some("uninstall".into()),
                        Some("heron".into()),
                        None,
                        false,
                        yes,
                        false,
                    )
                };
                let err = uninstall(false).await.unwrap_err();
                assert!(err.to_string().contains("Add --yes"), "{err}");
                assert!(link.is_symlink());
                uninstall(true).await.unwrap();
                assert!(!link.is_symlink(), "{}", linked_to.display());
                assert!(tokio::fs::try_exists(outside.join("essay")).await.unwrap());
            }
        }

        std::fs::remove_dir_all(&skills_dir).unwrap();
        std::fs::write(&skills_dir, "blocked").unwrap();
        assert!(handle_cli_skills(
            Some("reset".into()),
            Some("new-skill".into()),
            None,
            false,
            false,
            false,
        )
        .await
        .is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_question_needs_a_terminal_for_the_prompt_and_for_the_answer() {
        // Opening this device gives one end of a new pseudoterminal, which counts as a terminal.
        let terminal = std::fs::File::open("/dev/ptmx").unwrap();
        let file = tempfile::tempfile().unwrap();
        assert!(can_ask(&terminal, &terminal));
        for (input, output) in [(&terminal, &file), (&file, &terminal), (&file, &file)] {
            assert!(!can_ask(input, output), "{input:?} {output:?}");
        }
    }

    #[test]
    fn skill_removal_needs_a_yes_from_a_terminal_or_the_flag() {
        // Without a terminal, or with the flag, the input is never read.
        let mut input = &b"n\n"[..];
        for interactive in [false, true] {
            confirm_skill_removal_from(&mut input, interactive, true, "Delete?").unwrap();
        }
        let err = confirm_skill_removal_from(&mut input, false, false, "Delete?").unwrap_err();
        assert!(err.to_string().contains("Add --yes"), "{err}");
        assert_eq!(input, b"n\n");

        for (answer, expected) in [
            ("y\n", true),
            (" YES \n", true),
            ("n\n", false),
            ("\n", false),
            ("", false),
        ] {
            let asked = confirm_skill_removal_from(&mut answer.as_bytes(), true, false, "Delete?");
            assert_eq!(asked.is_ok(), expected, "{answer:?}");
            if let Err(err) = asked {
                assert!(err.to_string().contains("nothing was deleted"), "{err}");
            }
        }
    }

    #[test]
    fn repo_root_for_skill_sync_from_falls_back_to_manifest_workspace_root() {
        let fallback = repo_root_for_skill_sync_from(None);
        assert!(fallback.join("Cargo.toml").is_file());
    }
}
