// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// Handle `reformed tools [action]`.
async fn run_tools(
    cli: Cli,
    action: Option<String>,
    name: Option<String>,
    platform: Option<String>,
    summary: bool,
) -> Result<(), AgentError> {
    let runtime_config =
        load_config(cli.config_dir.as_deref()).map_err(|e| AgentError::Config(e.to_string()))?;
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let terminal_backend = build_terminal_backend(&runtime_config);
    let skill_store = Arc::new(FileSkillStore::new(hermes_config::skills_dir()));
    let skill_provider: Arc<dyn hermes_core::SkillProvider> =
        Arc::new(SkillManager::new(skill_store));
    hermes_tools::register_builtin_tools(&registry, terminal_backend, skill_provider);
    let tools = registry.list_tools();
    let base: PathBuf = cli
        .config_dir
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(hermes_home);
    let cfg_path = base.join("config.yaml");
    let (mut disk, edit) = hermes_config::UserConfigEdit::open(&cfg_path)
        .map_err(|e| AgentError::Config(e.to_string()))?;

    match action.as_deref() {
        None | Some("list") => {
            let scope =
                hermes_tool_planning::normalize_platform_key(platform.as_deref().unwrap_or("cli"));
            if summary {
                let disabled: Vec<_> = runtime_config.disabled_tools_for(&scope).collect();
                let enabled: Vec<_> = runtime_config
                    .enabled_tools_for(&scope)
                    .filter(|name| !disabled.contains(name))
                    .collect();
                println!("Tool summary (platform={scope}):");
                for (key, names) in [("enabled", enabled), ("disabled", disabled)] {
                    let mut names: Vec<_> = names.into_iter().map(String::as_str).collect();
                    names.sort_unstable();
                    names.dedup();
                    if names.is_empty() {
                        names.push("(none)");
                    }
                    println!("  {key}: {}", names.join(", "));
                }
                return Ok(());
            }

            println!("Registered tools ({}):", tools.len());
            let offered = offered_tool_names(&runtime_config, &scope, &registry);
            for tool in &tools {
                let state = if offered.contains(&tool.name) {
                    "enabled"
                } else {
                    "disabled"
                };
                println!("  • {} [{}] — {}", tool.name, state, tool.description);
            }
            println!("\nScope: {}", platform.as_deref().unwrap_or("cli"));
        }
        Some(action @ ("enable" | "disable")) => {
            let name = name.ok_or_else(|| {
                AgentError::Config(format!(
                    "tools {action}: usage `reformed tools {action} <name>`"
                ))
            })?;
            let name = name.trim();
            let enable = action == "enable";
            let toolset = registry.get_tool(name).is_none();
            if toolset
                && !(enable
                    && platform.is_none()
                    && hermes_tool_planning::is_cli_toolset(name, &registry))
            {
                return Err(AgentError::Config(format!(
                    "tools {action}: expected a registered tool name, got '{name}'. See `reformed tools list`."
                )));
            }
            let scope = if let Some(platform) = platform {
                let key = hermes_tool_planning::normalize_platform_key(&platform);
                check_tool_platform(runtime_config, &key, name, enable, &registry)?;
                disk.tools_config
                    .platform_overrides
                    .entry(key.clone())
                    .or_default()
                    .insert(name.to_string(), enable);
                format!("for platform '{key}'")
            } else {
                set_global_tool(&mut disk.tools_config, name, enable);
                "in global settings".to_string()
            };
            edit.save(&disk)
                .map_err(|e| AgentError::Config(e.to_string()))?;
            let state = if enable { "Enabled" } else { "Disabled" };
            let kind = if toolset { "toolset" } else { "tool" };
            println!("{state} {kind} '{name}' {scope}.");
        }
        Some(other) => {
            println!(
                "Unknown tools action: {}. Use 'list', 'enable', or 'disable'.",
                other
            );
        }
    }
    Ok(())
}

fn offered_tool_names(
    config: &hermes_config::GatewayConfig,
    key: &str,
    registry: &Arc<hermes_tools::ToolRegistry>,
) -> Vec<String> {
    let mut names = hermes_tool_planning::resolve_platform_tool_names(config, key, registry);
    if key == "cron" {
        let scope = hermes_cron::configured_cron_tool_scope(config);
        names.retain(|name| scope.binary_search(name).is_ok());
    }
    names
}

fn check_tool_platform(
    mut config: hermes_config::GatewayConfig,
    key: &str,
    name: &str,
    enable: bool,
    registry: &Arc<hermes_tools::ToolRegistry>,
) -> Result<(), AgentError> {
    if key.is_empty()
        || !(hermes_tool_planning::default_platform_toolsets().contains_key(key)
            || config.platform_toolsets.contains_key(key)
            || config.platforms.contains_key(key))
    {
        return Err(AgentError::Config(format!("Unknown platform '{key}'")));
    }
    if enable {
        config
            .tools_config
            .platform_overrides
            .entry(key.to_string())
            .or_default()
            .insert(name.to_string(), true);
        if !offered_tool_names(&config, key, registry)
            .iter()
            .any(|tool| tool == name)
        {
            return Err(AgentError::Config(format!(
                "Cannot enable '{name}' on '{key}' under the current tool restrictions."
            )));
        }
    }
    Ok(())
}

fn set_global_tool(config: &mut hermes_config::config::ToolsSettings, name: &str, enabled: bool) {
    let (add, remove) = if enabled {
        (&mut config.enabled, &mut config.disabled)
    } else {
        (&mut config.disabled, &mut config.enabled)
    };
    remove.retain(|tool| tool.trim() != name);
    if !add.iter().any(|tool| tool.trim() == name) {
        add.push(name.to_string());
    }
}

async fn run_tools_setup_wizard(cli: &Cli) -> Result<(), AgentError> {
    let runtime_config =
        load_config(cli.config_dir.as_deref()).map_err(|e| AgentError::Config(e.to_string()))?;
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let terminal_backend = build_terminal_backend(&runtime_config);
    let skill_store = Arc::new(FileSkillStore::new(hermes_config::skills_dir()));
    let skill_provider: Arc<dyn hermes_core::SkillProvider> =
        Arc::new(SkillManager::new(skill_store));
    hermes_tools::register_builtin_tools(&registry, terminal_backend, skill_provider);
    let mut tools = registry.list_tools();
    tools.sort_by(|a, b| a.name.cmp(&b.name));

    let cfg_path = hermes_state_root(cli).join("config.yaml");
    let (mut disk, edit) = hermes_config::UserConfigEdit::open(&cfg_path).map_err(|e| AgentError::Config(e.to_string()))?;
    let offered =
        hermes_tool_planning::resolve_platform_tool_names(&runtime_config, "cli", &registry);

    let mut pre_selected: HashSet<usize> = HashSet::new();
    let mut rows: Vec<String> = Vec::with_capacity(tools.len());
    let summarize = |text: &str| -> String {
        let flattened: String = text
            .chars()
            .map(|ch| match ch {
                '\n' | '\r' | '\t' => ' ',
                c if c.is_control() => ' ',
                c => c,
            })
            .collect();
        let compact = flattened.split_whitespace().collect::<Vec<_>>().join(" ");
        let max_chars = 120usize;
        if compact.chars().count() <= max_chars {
            compact
        } else {
            let mut out = compact
                .chars()
                .take(max_chars.saturating_sub(1))
                .collect::<String>();
            out.push('…');
            out
        }
    };
    for (idx, tool) in tools.iter().enumerate() {
        let currently_enabled = offered.contains(&tool.name);
        if currently_enabled {
            pre_selected.insert(idx);
        }
        rows.push(format!(
            "{:<24} {:<8} {}",
            tool.name,
            if currently_enabled {
                "enabled"
            } else {
                "disabled"
            },
            summarize(&tool.description)
        ));
    }

    let result = hermes_cli::curses_checklist(
        "Select enabled tools",
        &rows,
        &pre_selected,
        Some(&|selected| format!("{} selected", selected.len())),
    );
    if !result.confirmed {
        println!("Tools setup cancelled.");
        return Ok(());
    }

    // Save only what the user changed. These lists apply to every platform, so
    // recording the rest would take tools away from chat platforms.
    let tools_config = &mut disk.tools_config;
    for (idx, tool) in tools.iter().enumerate() {
        let selected = result.selected.contains(&idx);
        if selected == pre_selected.contains(&idx) {
            continue;
        }
        set_global_tool(tools_config, &tool.name, selected);
    }

    edit.save(&disk).map_err(|e| AgentError::Config(e.to_string()))?;
    println!(
        "Updated tools setup: {} enabled, {} disabled (config: {}).",
        result.selected.len(),
        tools.len() - result.selected.len(),
        cfg_path.display()
    );
    Ok(())
}

/// One line for each `platform_toolsets` entry that names no built-in toolset
/// or tool and no configured MCP server, after one for an unreadable
/// `mcp_servers.json`.
///
/// An MCP server's toolset and tools exist only once the server is connected,
/// so the names a configured server answers to are accepted unchecked.
fn stale_platform_toolset_diagnostics(
    config: &hermes_config::GatewayConfig,
    home: &std::path::Path,
) -> Vec<String> {
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let skill_store = Arc::new(FileSkillStore::new(hermes_config::skills_dir()));
    let skill_provider: Arc<dyn hermes_core::SkillProvider> =
        Arc::new(SkillManager::new(skill_store));
    hermes_tools::register_builtin_tools(&registry, build_terminal_backend(config), skill_provider);

    let mut diagnostics = Vec::new();
    let json_path = home.join("mcp_servers.json");
    let json_servers = match hermes_cli::mcp_config::load_mcp_config_if_exists(&json_path) {
        Ok(servers) => servers.unwrap_or_default(),
        Err(error) => {
            diagnostics.push(format!(
                "MCP servers were not read, so their names are not recognised below: {error}"
            ));
            Default::default()
        }
    };
    let mut mcp_names = std::collections::HashSet::new();
    let mut mcp_tool_prefixes = Vec::new();
    for name in config
        .mcp_servers
        .iter()
        .map(|server| &server.name)
        .chain(json_servers.servers.iter().map(|server| &server.name))
    {
        let safe = hermes_mcp::sanitize_mcp_name_component(name);
        mcp_tool_prefixes.push(format!("mcp_{safe}_"));
        mcp_names.insert(format!("mcp-{safe}"));
        mcp_names.insert(safe);
        mcp_names.insert(name.clone());
    }

    diagnostics.extend(
        hermes_tool_planning::unknown_platform_toolset_tokens(config, &registry)
            .into_iter()
            .filter(|(_, token)| {
                !mcp_names.contains(token)
                    && !mcp_tool_prefixes
                        .iter()
                        .any(|prefix| token.starts_with(prefix))
            })
            .map(|(platform, token)| {
                format!(
                    "platform_toolsets.{platform} names '{token}', which is not a built-in toolset \
                     or tool or a configured MCP server. Run `reformed config edit` to remove or \
                     replace it."
                )
            }),
    );
    diagnostics
}

/// Prints the settings as JSON. The note about masked values goes to stderr, so stdout parses.
fn print_config(config: &GatewayConfig) -> Result<(), AgentError> {
    let (json, masked) = if secret_stdout_allowed() {
        serde_json::to_string_pretty(config).map(|json| (json, false))
    } else {
        hermes_cli::config_view::masked_json(config)
    }
    .map_err(|e| AgentError::Config(e.to_string()))?;
    if masked {
        eprintln!(
            "Secret values, and values that Reformed does not recognise, show as ***. To see them, set HERMES_ALLOW_SECRET_STDOUT=1 and run this again. Do not share that output."
        );
    }
    println!("{json}");
    Ok(())
}

/// Handle `reformed config [action] [key] [value]`.
fn run_config(
    cli: Cli,
    action: Option<String>,
    key: Option<String>,
    value: Option<String>,
) -> Result<(), AgentError> {
    let config =
        load_config(cli.config_dir.as_deref()).map_err(|e| AgentError::Config(e.to_string()))?;

    match action.as_deref() {
        None | Some("show") => print_config(&config)?,
        Some("get") => {
            let key = key.ok_or_else(|| {
                AgentError::Config("Missing key. Usage: reformed config get <key>".into())
            })?;
            match user_config_field_display(&config, &key) {
                Ok(s) => println!("{}", s),
                Err(_) => println!("Unknown config key: {}", key),
            }
        }
        Some("set") => {
            let key = key.ok_or_else(|| {
                AgentError::Config("Missing key. Usage: reformed config set <key> <value>".into())
            })?;
            let value = value.ok_or_else(|| {
                AgentError::Config("Missing value. Usage: reformed config set <key> <value>".into())
            })?;
            let base: PathBuf = cli
                .config_dir
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_else(hermes_home);
            let kept = config.keep_startup_provider(config.model.as_deref(), &value);
            if key.trim() == "model" && kept != value {
                let cfg_path = base.join("config.yaml");
                hermes_config::persist_model_selection(&cfg_path, &kept)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                println!("Saved {key} = {kept} -> {}", cfg_path.display());
                return Ok(());
            }
            let outcome = set_user_config_value(&base, &key, &value)
                .map_err(|e| AgentError::Config(e.to_string()))?;
            if let (Some(cfg_path), Some(env_path), Some(env_key)) = (
                outcome.config_path.as_ref(),
                outcome.env_path.as_ref(),
                outcome.env_key.as_ref(),
            ) {
                println!(
                    "Saved {} = {} -> {} and {} -> {}",
                    key,
                    value,
                    cfg_path.display(),
                    env_key,
                    env_path.display()
                );
            } else if let Some(cfg_path) = outcome.config_path.as_ref() {
                println!("Saved {} = {} -> {}", key, value, cfg_path.display());
            } else if let (Some(env_path), Some(env_key)) =
                (outcome.env_path.as_ref(), outcome.env_key.as_ref())
            {
                println!("Saved {} -> {}", env_key, env_path.display());
            }
        }
        Some("path") => {
            let base: PathBuf = cli
                .config_dir
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_else(hermes_home);
            let cfg_path = base.join("config.yaml");
            println!("{}", cfg_path.display());
        }
        Some("env-path") => {
            let base = cli
                .config_dir
                .as_deref()
                .map_or_else(hermes_home, PathBuf::from);
            let env_path = base.join(".env");
            println!("{}", env_path.display());
            if env_path.exists() {
                println!("(exists)");
            } else {
                println!("(not found — create it to set environment overrides)");
            }
        }
        Some("check") | Some("validate") => {
            println!("Validating configuration...");
            let base = cli
                .config_dir
                .as_deref()
                .map_or_else(hermes_home, PathBuf::from);
            if !hermes_config::loader::user_config_ignored() {
                let cfg_path = base.join("config.yaml");
                let present = !matches!(
                    cfg_path.symlink_metadata(),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound
                );
                if present {
                    if let Some(problem) = config_yaml_problem(&cfg_path) {
                        return Err(AgentError::Config(format!(
                            "config.yaml was not used: {problem}"
                        )));
                    }
                }
            }
            println!("Configuration is valid. ✓");
            let stale = stale_platform_toolset_diagnostics(&config, &base);
            if !stale.is_empty() {
                println!("Platform toolset warnings:");
                for diagnostic in &stale {
                    println!("  ⚠ {diagnostic}");
                }
            }
        }
        Some("edit") => {
            let base = cli
                .config_dir
                .as_deref()
                .map_or_else(hermes_home, PathBuf::from);
            config_cmd::run_config_edit(&base)?;
        }
        Some("migrate") => {
            let base = cli
                .config_dir
                .as_deref()
                .map_or_else(hermes_home, PathBuf::from);
            config_cmd::run_config_migrate(&base)?;
        }
        Some(other) => {
            println!("Unknown config action: '{}'.", other);
            println!("Available: show, get, set, path, env-path, check, edit, migrate");
        }
    }
    Ok(())
}

include!("tools_config_part2.rs");

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "tools_config_coverage_gen.rs"]
mod coverage_gen_main_tools_config;
