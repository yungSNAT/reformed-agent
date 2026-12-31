// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[derive(Debug, Clone, PartialEq, Eq)]
struct SkillsSlashInvocation {
    action: Option<String>,
    name: Option<String>,
    extra: Option<String>,
}

fn parse_skills_slash_invocation(args: &[&str]) -> Result<SkillsSlashInvocation, String> {
    if args.is_empty() {
        return Ok(SkillsSlashInvocation {
            action: None,
            name: None,
            extra: None,
        });
    }

    let action = args[0].to_ascii_lowercase();
    let rest = &args[1..];

    let build_joined = |values: &[&str]| -> Option<String> {
        let joined = values.join(" ").trim().to_string();
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    };

    let parsed = match action.as_str() {
        "list" | "browse" | "audit" | "quality" => SkillsSlashInvocation {
            action: Some(action),
            name: build_joined(rest),
            extra: None,
        },
        "search" | "install" | "inspect" | "remove" | "publish" | "subscribe" => {
            SkillsSlashInvocation {
                action: Some(action),
                name: build_joined(rest),
                extra: None,
            }
        }
        "uninstall" | "reset" => {
            let (yes, name): (Vec<&str>, Vec<&str>) = rest
                .iter()
                .copied()
                .partition(|value| matches!(value.to_ascii_lowercase().as_str(), "--yes" | "-y"));
            SkillsSlashInvocation {
                action: Some(action),
                name: build_joined(&name),
                extra: (!yes.is_empty()).then(|| "--yes".to_string()),
            }
        }
        "sync" => SkillsSlashInvocation {
            action: Some(action),
            name: None,
            extra: None,
        },
        "opt-out" | "opt-in" => SkillsSlashInvocation {
            action: Some(action),
            name: None,
            extra: build_joined(rest),
        },
        "check" => SkillsSlashInvocation {
            action: Some(action),
            name: rest.first().map(|s| s.to_string()),
            extra: None,
        },
        "update" => {
            let mut name = None;
            let mut flags = Vec::new();
            for value in rest {
                match value.to_ascii_lowercase().as_str() {
                    "--apply" | "-a" => flags.push("--apply"),
                    "--force" => flags.push("--force"),
                    flag if flag.starts_with('-') => {}
                    _ => name = name.or(Some(value.to_string())),
                }
            }
            SkillsSlashInvocation {
                action: Some(action),
                name,
                extra: build_joined(&flags),
            }
        }
        "snapshot" => SkillsSlashInvocation {
            action: Some(action),
            name: rest.first().map(|s| s.to_string()),
            extra: build_joined(if rest.len() > 1 { &rest[1..] } else { &[] }),
        },
        "tap" => SkillsSlashInvocation {
            action: Some(action),
            name: rest.first().map(|s| s.to_ascii_lowercase()),
            extra: build_joined(if rest.len() > 1 { &rest[1..] } else { &[] }),
        },
        "config" => SkillsSlashInvocation {
            action: Some(action),
            name: rest.first().map(|s| s.to_string()),
            extra: build_joined(if rest.len() > 1 { &rest[1..] } else { &[] }),
        },
        _ => {
            return Err(format!(
                "Unknown /skills subcommand '{}'. Use `/skills list`, `/skills sync`, `/skills opt-out`, `/skills opt-in`, `/skills quality`, or `/skills search <query>`.",
                action
            ))
        }
    };

    Ok(parsed)
}

/// The CLI call for a `/skills` command. The call has no terminal to ask on, so `uninstall` and
/// `reset` are refused unless the user typed `--yes`.
fn skills_cli_command(exe: &Path, invocation: &SkillsSlashInvocation) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(exe);
    cmd.arg("skills");
    if let Some(action) = invocation.action.as_deref() {
        cmd.arg(action);
    }
    if let Some(name) = invocation.name.as_deref() {
        cmd.arg(name);
    }
    if let Some(extra) = invocation.extra.as_deref() {
        if matches!(
            invocation.action.as_deref(),
            Some("opt-out" | "opt-in" | "update" | "uninstall" | "reset")
        ) {
            for arg in extra.split_whitespace() {
                cmd.arg(arg);
            }
        } else {
            cmd.arg("--extra").arg(extra);
        }
    }
    cmd
}

async fn run_skills_subcommand_via_cli(
    invocation: &SkillsSlashInvocation,
) -> Result<String, AgentError> {
    let exe = std::env::current_exe()
        .map_err(|e| AgentError::Io(format!("Could not determine current executable: {}", e)))?;
    let cmd = skills_cli_command(&exe, invocation);
    skills_cli_runner::run_skills_cli(cmd, invocation.action.as_deref()).await
}

fn format_skills_cli_output(success: bool, status: &str, stdout: &[u8], stderr: &[u8]) -> String {
    let stdout = String::from_utf8_lossy(stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(stderr).trim().to_string();
    let mut combined = String::new();
    if !stdout.is_empty() {
        combined.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !combined.is_empty() {
            combined.push_str("\n\n");
        }
        combined.push_str(&format!("stderr:\n{}", stderr));
    }
    if combined.is_empty() {
        combined = if success {
            "No output.".to_string()
        } else {
            format!("Command failed with status {}.", status)
        };
    }
    if !success {
        combined = format!("(exit: {})\n{}", status, combined);
    }
    combined
}

async fn handle_skills_command(app: &mut App, args: &[&str]) -> Result<CommandResult, AgentError> {
    if !args.is_empty() {
        let invocation = match parse_skills_slash_invocation(args) {
            Ok(v) => v,
            Err(msg) => {
                emit_command_output(app, msg);
                return Ok(CommandResult::Handled);
            }
        };
        let output = run_skills_subcommand_via_cli(&invocation).await?;
        emit_command_output(app, output);
        return Ok(CommandResult::Handled);
    }

    let skills_dir = hermes_config::hermes_home().join("skills");
    if !skills_dir.exists() {
        emit_command_output(
            app,
            format!(
                "No skills directory found at {}. Run `reformed setup` first.",
                skills_dir.display()
            ),
        );
        return Ok(CommandResult::Handled);
    }

    let skills = collect_local_skill_summaries(&skills_dir);

    if skills.is_empty() {
        emit_command_output(
            app,
            format!(
                "No installed skills found in {}.\nInstall skills with `reformed skills install <name>`.",
                skills_dir.display()
            ),
        );
    } else {
        let mut out = format!("Installed skills ({}):\n", skills.len());
        for summary in &skills {
            out.push_str(&format!(
                "- `{}` — {}\n",
                format_skill_display_name(summary),
                summary.title
            ));
        }
        out.push_str("\nUse `reformed skills inspect <name>` for details.");
        out.push_str("\nUse `/skills quality` for score + fallback recommendations.");
        emit_command_output(app, out.trim_end());
    }
    Ok(CommandResult::Handled)
}

fn handle_tools_command(app: &mut App, args: &[&str]) -> Result<CommandResult, AgentError> {
    if args.first().is_some_and(|sub| {
        sub.eq_ignore_ascii_case("enable") || sub.eq_ignore_ascii_case("disable")
    }) {
        return handle_tools_toggle_command(app, args);
    }

    if args
        .first()
        .is_some_and(|sub| sub.eq_ignore_ascii_case("trust"))
    {
        let counters = app.tool_registry.policy_counters();
        let tools = app.tool_registry.list_tools();
        let mut risk: Vec<(String, i32, String)> = tools
            .iter()
            .map(|tool| {
                let mut score = 100i32;
                if !tool.env_deps.is_empty() {
                    score -= 15;
                }
                if matches!(
                    tool.name.as_str(),
                    "terminal" | "execute_code" | "shell_exec" | "bash" | "python_exec"
                ) {
                    score -= 35;
                }
                if tool.toolset.eq_ignore_ascii_case("network")
                    || tool.name.contains("webhook")
                    || tool.name.contains("http")
                {
                    score -= 20;
                }
                if tool.name.contains("secrets")
                    || tool.name.contains("token")
                    || tool.name.contains("oauth")
                {
                    score -= 25;
                }
                score = score.clamp(0, 100);
                let tier = if score >= 80 {
                    "low-risk"
                } else if score >= 55 {
                    "moderate-risk"
                } else {
                    "high-risk"
                };
                (tool.name.clone(), score, tier.to_string())
            })
            .collect();
        risk.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut out = String::new();
        out.push_str("Tool trust scorecard (heuristic)\n");
        out.push_str("--------------------------------\n");
        let _ = writeln!(
            out,
            "policy_counters: allow={} deny={} audit_only={} simulate={} would_block={}",
            counters.allow,
            counters.deny,
            counters.audit_only,
            counters.simulate,
            counters.would_block
        );
        let _ = writeln!(out, "registered_tools={}", risk.len());
        for (name, score, tier) in risk.iter().take(20) {
            let _ = writeln!(out, "- {name:<28} score={score:>3} tier={tier}");
        }
        out.push_str("\nUse `/ops status` and `/raw trace verify` for live enforcement + trace integrity signals.");
        emit_command_output(app, out.trim_end());
        return Ok(CommandResult::Handled);
    }

    let tools = app.tool_registry.list_tools();
    if tools.is_empty() {
        emit_command_output(app, "No tools registered.");
    } else {
        let mut out = format!("Registered tools ({}):\n", tools.len());
        for tool in &tools {
            let offered = app.tool_schemas.iter().any(|schema| schema.name == tool.name);
            let state = if offered {
                "enabled"
            } else {
                "disabled"
            };
            out.push_str(&format!(
                "- `{}` [{}] — {}\n",
                tool.name, state, tool.description
            ));
        }
        out.push_str(
            "\n\nUse `/tools trust` for a risk/score summary, `/tools enable <name>` to enable, or `/tools disable <name>` to disable.",
        );
        emit_command_output(app, out.trim_end());
    }
    Ok(CommandResult::Handled)
}

fn handle_tools_toggle_command(app: &mut App, args: &[&str]) -> Result<CommandResult, AgentError> {
    let action = args[0].to_ascii_lowercase();
    let tool_name = args.get(1..).unwrap_or_default().join(" ");
    let tool_name = tool_name.trim();
    if tool_name.is_empty() {
        emit_command_output(
            app,
            "Usage: /tools [list] [filter] | /tools enable <name> | /tools disable <name>",
        );
        return Ok(CommandResult::Handled);
    }

    let cfg_path = app.state_root.join("config.yaml");
    let (mut disk, edit) = hermes_config::UserConfigEdit::open(&cfg_path)
        .map_err(|e| AgentError::Config(e.to_string()))?;
    if action == "enable" {
        if !disk.tools_config.enabled.iter().any(|t| t == tool_name) {
            disk.tools_config.enabled.push(tool_name.to_string());
        }
        disk.tools_config.disabled.retain(|t| t != tool_name);
    } else {
        if !disk.tools_config.disabled.iter().any(|t| t == tool_name) {
            disk.tools_config.disabled.push(tool_name.to_string());
        }
        disk.tools_config.enabled.retain(|t| t != tool_name);
    }
    edit.save(&disk)
        .map_err(|e| AgentError::Config(e.to_string()))?;

    {
        let config = Arc::make_mut(&mut app.config);
        config.tools_config = disk.tools_config.clone();
    }
    crate::runtime_tool_wiring::rescope_cli_mcp_gateway(&app.config, &app.tool_registry);
    // Replans the tool list and rebuilds the agent's tools to match it.
    let refresh = app.refresh_agent_tool_snapshot();
    if let Some(err) = refresh.rebuild_error {
        return Err(AgentError::Config(err));
    }

    let state = if action == "enable" {
        "Enabled"
    } else {
        "Disabled"
    };
    emit_command_output(
        app,
        format!(
            "{state} tool `{tool_name}` for this session and saved it to {}.",
            cfg_path.display()
        ),
    );
    Ok(CommandResult::Handled)
}

fn handle_config_command(app: &mut App, args: &[&str]) -> Result<CommandResult, AgentError> {
    if args.is_empty() {
        // Show full config
        let (mut shown, masked) = crate::config_view::masked_json(&app.config)?;
        if masked {
            shown.push_str(
                "\n\nSecret values, and values that Reformed does not recognise, show as ***.",
            );
        }
        emit_command_output(app, shown);
    } else {
        match args[0] {
            "get" => {
                if args.len() < 2 {
                    emit_command_output(app, "Usage: /config get <key>");
                } else {
                    let key = args[1];
                    let value = get_config_value(app, key);
                    match value {
                        Some(v) => emit_command_output(
                            app,
                            format!("{} = {}", key, crate::mcp_config::redact_display(&v)),
                        ),
                        None => emit_command_output(
                            app,
                            format!("Key '{}' not found in configuration.", key),
                        ),
                    }
                }
            }
            "set" => {
                if args.len() < 3 {
                    emit_command_output(app, "Usage: /config set <key> <value>");
                } else {
                    let key = args[1];
                    if key == "personality" {
                        return handle_personality_command(app, &args[2..]);
                    }
                    let value = args[2..].join(" ");
                    if set_config_value(app, key, &value) {
                        emit_command_output(app, format!("Set {} = {}", key, value));
                    } else {
                        emit_command_output(app, format!("Unknown configuration key: {}", key));
                    }
                }
            }
            _ => {
                emit_command_output(
                    app,
                    format!("Unknown config action '{}'. Use 'get' or 'set'.", args[0]),
                );
            }
        }
    }
    Ok(CommandResult::Handled)
}

/// Get a configuration value by dotted key path.
fn get_config_value(app: &App, key: &str) -> Option<String> {
    match key {
        "model" => app.config.model.clone(),
        "personality" => app.current_personality.clone(),
        "max_turns" => Some(app.config.max_turns.to_string()),
        "system_prompt" => app.config.system_prompt.clone(),
        _ => None,
    }
}

/// Set a configuration value by dotted key path.
fn set_config_value(app: &mut App, key: &str, value: &str) -> bool {
    match key {
        "model" => {
            let value = &app
                .config
                .keep_settings_provider(Some(&app.current_model), value);
            app.config = Arc::new({
                let mut cfg = (*app.config).clone();
                cfg.model = Some(value.to_string());
                cfg
            });
            app.switch_model(value);
            true
        }
        "max_turns" => {
            if let Ok(turns) = value.parse::<u32>() {
                app.config = Arc::new({
                    let mut cfg = (*app.config).clone();
                    cfg.max_turns = turns;
                    cfg
                });
                // The agent reads it only when it is built.
                app.rebuild_agent_for_active_session();
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "skills_tools_config_coverage_gen.rs"]
mod coverage_gen_commands_command_dispatch_model_skills_config_compress_skills_tools_config;

#[cfg(test)]
#[path = "skills_tools_config_unit_tests.rs"]
mod skills_tools_config_unit_tests;
