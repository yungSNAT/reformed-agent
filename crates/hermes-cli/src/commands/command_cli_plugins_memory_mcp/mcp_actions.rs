struct McpCoreArgs {
    selected: Option<String>,
    name: Option<String>,
    server: Option<String>,
    url: Option<String>,
    command: Option<String>,
    parallel_tools: bool,
}

struct McpAddSpec {
    entry_name: String,
    entry: serde_json::Value,
    yaml_command: Option<String>,
    yaml_url: Option<String>,
    yaml_parallel: bool,
}

async fn handle_mcp_core_action(
    action: &str,
    config_dir: &Path,
    args: McpCoreArgs,
) -> Result<(), hermes_core::AgentError> {
    match action {
        "list" => handle_mcp_list(&config_dir.join("mcp_servers.json")),
        "add" => handle_mcp_add(config_dir, args).await,
        "remove" => handle_mcp_remove(config_dir, args.selected).await,
        "serve" => handle_mcp_serve().await,
        "test" => handle_mcp_test(config_dir, args.selected).await,
        "configure" => handle_mcp_configure(&config_dir.join("mcp_servers.json"), args.selected),
        _ => handle_mcp_login(config_dir, args.selected).await,
    }
}

fn handle_mcp_list(mcp_config_path: &Path) -> Result<(), hermes_core::AgentError> {
    let Some(config) = load_mcp_config_if_exists(mcp_config_path)? else {
        println!("No MCP servers configured ({})", mcp_config_path.display());
        println!("Add one with `hermes mcp add --server <name-or-url>`.");
        return Ok(());
    };
    if config.servers.is_empty() {
        println!("No MCP servers configured.");
        return Ok(());
    }
    for warning in config.warnings() {
        println!("Warning: {warning}");
    }
    println!("MCP servers ({}):", mcp_config_path.display());
    for entry in &config.servers {
        println!(
            "  \u{2022} {} \u{2014} {}  [{}; enabled:{}; parallel_tool_calls:{}; keepalive:{}]",
            crate::mcp_config::redact_display(&entry.name),
            entry.transport_display(),
            entry.transport_kind().as_str(),
            if entry.enabled { "on" } else { "off" },
            if entry.supports_parallel_tool_calls {
                "on"
            } else {
                "off"
            },
            entry
                .keepalive_interval
                .map(|secs| format!("{secs}s"))
                .unwrap_or_else(|| "default".to_string())
        );
    }
    Ok(())
}

fn named_mcp_add_spec(
    name: &str,
    args: McpCoreArgs,
) -> Result<McpAddSpec, hermes_core::AgentError> {
    let url = args.url.filter(|v| !v.trim().is_empty());
    let command = args.command.filter(|v| !v.trim().is_empty());
    let entry = if let Some(ref url_val) = url {
        serde_json::json!({
            "url": url_val,
            "enabled": true,
            "supports_parallel_tool_calls": args.parallel_tools
        })
    } else if let Some(ref cmd_val) = command {
        serde_json::json!({
            "command": cmd_val,
            "enabled": true,
            "supports_parallel_tool_calls": args.parallel_tools
        })
    } else {
        return Err(hermes_core::AgentError::Config(
            "mcp add with positional name requires --url or --command".into(),
        ));
    };
    Ok(McpAddSpec {
        entry_name: name.to_string(),
        entry,
        yaml_command: command,
        yaml_url: url,
        yaml_parallel: args.parallel_tools,
    })
}

fn build_mcp_add_spec(args: McpCoreArgs) -> Result<McpAddSpec, hermes_core::AgentError> {
    if let Some(name) = args
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    {
        return named_mcp_add_spec(&name, args);
    }
    let srv = args
        .server
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            hermes_core::AgentError::Config(
                "Missing server. Usage: hermes mcp add <name> --url <url> | --command <cmd> [--parallel-tools] (legacy: --server <name-or-url>)".into(),
            )
        })?;
    let entry = serde_json::json!({
        "url": srv,
        "enabled": true,
        "supports_parallel_tool_calls": args.parallel_tools
    });
    Ok(McpAddSpec {
        entry_name: srv.to_string(),
        entry,
        yaml_command: None,
        yaml_url: Some(srv.to_string()),
        yaml_parallel: args.parallel_tools,
    })
}

async fn handle_mcp_add(
    config_dir: &Path,
    args: McpCoreArgs,
) -> Result<(), hermes_core::AgentError> {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let spec = build_mcp_add_spec(args)?;
    // A legacy `--server <url>` entry is named after its URL.
    let shown_name = crate::mcp_config::redact_display(&spec.entry_name);
    println!("Adding MCP server: {shown_name}");
    let mut servers: serde_json::Value = if mcp_config_path.exists() {
        let content = tokio::fs::read_to_string(&mcp_config_path)
            .await
            .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
        serde_json::from_str(&content).unwrap_or(serde_json::json!({}))
    } else {
        serde_json::json!({})
    };
    if let Some(obj) = servers.as_object_mut() {
        obj.insert(spec.entry_name.clone(), spec.entry);
    }
    let json = serde_json::to_string_pretty(&servers)
        .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
    tokio::fs::write(&mcp_config_path, json)
        .await
        .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
    update_yaml_mcp_server(
        config_dir,
        &spec.entry_name,
        spec.yaml_command,
        spec.yaml_url,
        spec.yaml_parallel,
        None,
        false,
    )?;
    println!(
        "MCP server '{shown_name}' added to {}",
        mcp_config_path.display()
    );
    println!(
        "Synced MCP server '{shown_name}' into {}",
        config_dir.join("config.yaml").display()
    );
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JsonRemoveStatus {
    FileMissing,
    NotFound,
    Removed,
}

fn remove_named_server_from_json(servers: &mut serde_json::Value, srv: &str) -> bool {
    let Some(obj) = servers.as_object_mut() else {
        return false;
    };
    if let Some(array) = obj
        .get_mut("servers")
        .and_then(serde_json::Value::as_array_mut)
    {
        let before = array.len();
        array.retain(|item| {
            item.get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                != Some(srv)
        });
        return array.len() != before;
    }
    let before = obj.len();
    obj.retain(|key, _| key.trim() != srv);
    obj.len() != before
}

async fn remove_mcp_server_json_entry(
    mcp_config_path: &Path,
    srv: &str,
) -> Result<JsonRemoveStatus, hermes_core::AgentError> {
    let content = match tokio::fs::read_to_string(mcp_config_path).await {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(JsonRemoveStatus::FileMissing);
        }
        Err(err) => return Err(hermes_core::AgentError::Io(err.to_string())),
    };
    let mut servers: serde_json::Value =
        serde_json::from_str(&content).unwrap_or(serde_json::json!({}));
    if !remove_named_server_from_json(&mut servers, srv) {
        return Ok(JsonRemoveStatus::NotFound);
    }
    let json = serde_json::to_string_pretty(&servers)
        .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
    tokio::fs::write(mcp_config_path, json)
        .await
        .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
    Ok(JsonRemoveStatus::Removed)
}

async fn remove_yaml_mcp_server_if_present(
    config_dir: &Path,
    srv: &str,
) -> Result<bool, hermes_core::AgentError> {
    let dir = config_dir.to_path_buf();
    let name = srv.to_string();
    tokio::task::spawn_blocking(move || {
        let yaml_path = dir.join("config.yaml");
        let cfg = hermes_config::load_user_config_file(&yaml_path)
            .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
        if !cfg.mcp_servers.iter().any(|entry| entry.name == name) {
            return Ok(false);
        }
        update_yaml_mcp_server(&dir, &name, None, None, false, None, true)?;
        Ok(true)
    })
    .await
    .expect("YAML MCP removal task did not panic")
}

fn format_mcp_remove_message(
    srv: &str,
    json_status: JsonRemoveStatus,
    removed_extra: bool,
) -> String {
    let shown = crate::mcp_config::redact_display(srv);
    match (json_status, removed_extra) {
        (JsonRemoveStatus::Removed, _) | (_, true) => format!("MCP server '{shown}' removed."),
        (JsonRemoveStatus::FileMissing, false) => "No MCP config to modify.".to_string(),
        (JsonRemoveStatus::NotFound, false) => format!("MCP server '{shown}' not found."),
    }
}

async fn remove_mcp_server(
    config_dir: &Path,
    selected: Option<String>,
) -> Result<String, hermes_core::AgentError> {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let mcp_auth_path = config_dir.join(mcp_auth::MCP_AUTH_FILENAME);
    let srv = selected.ok_or_else(|| {
        hermes_core::AgentError::Config(
            "Missing server name. Usage: hermes mcp remove <name>".into(),
        )
    })?;
    let json_status = remove_mcp_server_json_entry(&mcp_config_path, &srv).await?;
    let removed_yaml = remove_yaml_mcp_server_if_present(config_dir, &srv).await?;
    let removed_auth = mcp_auth::remove_mcp_auth_entry_async(mcp_auth_path, srv.clone()).await?;
    Ok(format_mcp_remove_message(
        &srv,
        json_status,
        removed_yaml || removed_auth,
    ))
}

async fn handle_mcp_remove(
    config_dir: &Path,
    selected: Option<String>,
) -> Result<(), hermes_core::AgentError> {
    let msg = remove_mcp_server(config_dir, selected).await?;
    println!("{msg}");
    Ok(())
}

async fn handle_mcp_serve() -> Result<(), hermes_core::AgentError> {
    use hermes_skills::{FileSkillStore, SkillManager};
    use hermes_tools::ToolRegistry;

    eprintln!("Starting Reformed Agent as MCP server on stdio...");
    let config = hermes_config::load_config(None)
        .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
    let tool_registry = Arc::new(ToolRegistry::new());
    let terminal_backend = crate::terminal_backend::build_terminal_backend(&config);
    let skill_store = Arc::new(FileSkillStore::new(hermes_config::skills_dir()));
    let skill_provider: Arc<dyn hermes_core::SkillProvider> =
        Arc::new(SkillManager::new(skill_store));
    hermes_tools::register_builtin_tools(&tool_registry, terminal_backend, skill_provider);

    let mcp_server = hermes_mcp::McpServer::new(tool_registry);
    let transport = Box::new(hermes_mcp::ServerStdioTransport::new());
    mcp_server
        .start(transport)
        .await
        .map_err(|e| hermes_core::AgentError::Io(format!("MCP server error: {}", e)))
}

fn print_mcp_server_details(srv: &str, entry: &crate::mcp_config::McpServerEntry) {
    for warning in &entry.warnings {
        println!("Warning: {warning}");
    }
    println!("  Server: {}", crate::mcp_config::redact_display(srv));
    println!("  Transport: {}", entry.transport_kind().as_str());
    println!("  Target: {}", entry.transport_display());
    println!("  Enabled: {}", entry.enabled);
    println!(
        "  Parallel tool calls: {}",
        if entry.supports_parallel_tool_calls {
            "on"
        } else {
            "off"
        }
    );
    println!(
        "  Keepalive interval: {}",
        entry
            .keepalive_interval
            .map(|secs| format!("{secs}s"))
            .unwrap_or_else(|| "default".to_string())
    );
}

async fn handle_mcp_test(
    config_dir: &Path,
    selected: Option<String>,
) -> Result<(), hermes_core::AgentError> {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let mcp_auth_path = config_dir.join(mcp_auth::MCP_AUTH_FILENAME);
    let srv = selected.ok_or_else(|| {
        hermes_core::AgentError::Config("Missing server name. Usage: hermes mcp test <name>".into())
    })?;
    println!(
        "Testing MCP server: {}...",
        crate::mcp_config::redact_display(&srv)
    );
    let Some(config) = load_mcp_config_if_exists(&mcp_config_path)? else {
        println!("No MCP config found.");
        return Ok(());
    };
    let Some(entry) = config.get(&srv) else {
        println!(
            "Server '{}' not found in MCP config.",
            crate::mcp_config::redact_display(&srv)
        );
        return Ok(());
    };
    print_mcp_server_details(&srv, entry);
    if entry.transport_kind() == McpTransportKind::Http {
        let url = entry.url.as_deref().unwrap_or_default();
        mcp_auth::probe_mcp_http_server(&mcp_auth_path, &srv, url).await?;
    } else {
        println!("  Status: stdio transport (not testable via HTTP)");
    }
    Ok(())
}

fn handle_mcp_configure(
    mcp_config_path: &Path,
    selected: Option<String>,
) -> Result<(), hermes_core::AgentError> {
    let srv = selected.ok_or_else(|| {
        hermes_core::AgentError::Config(
            "Missing server name. Usage: hermes mcp configure <name>".into(),
        )
    })?;
    let Some(config) = load_mcp_config_if_exists(mcp_config_path)? else {
        println!("No MCP config found. Add a server first with `hermes mcp add`.");
        return Ok(());
    };
    match config.get(&srv) {
        Some(entry) => {
            for warning in &entry.warnings {
                println!("Warning: {warning}");
            }
            println!(
                "Current config for '{}':",
                crate::mcp_config::redact_display(&srv)
            );
            println!(
                "{}",
                serde_json::to_string_pretty(&entry.redacted()).unwrap_or_default()
            );
            println!("\nEdit {} to modify settings.", mcp_config_path.display());
        }
        None => println!(
            "Server '{}' not found.",
            crate::mcp_config::redact_display(&srv)
        ),
    }
    Ok(())
}

fn read_mcp_login_token(srv: &str) -> Result<String, hermes_core::AgentError> {
    let env_key = format!("MCP_{}_TOKEN", srv.to_uppercase().replace('-', "_"));
    let token_from_env = std::env::var(&env_key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    if let Some(value) = token_from_env {
        return Ok(value);
    }
    use std::io::{self, Write};
    print!("Token for '{}': ", crate::mcp_config::redact_display(srv));
    let _ = io::stdout().flush();
    let mut buf = String::new();
    io::stdin()
        .read_line(&mut buf)
        .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
    Ok(buf.trim().to_string())
}

fn resolve_login_server_url(
    mcp_config_path: &Path,
    srv: &str,
) -> Result<Option<String>, hermes_core::AgentError> {
    if !mcp_config_path.exists() {
        return Err(hermes_core::AgentError::Config(format!(
            "No MCP config found at {}",
            mcp_config_path.display()
        )));
    }
    let config = load_mcp_config(mcp_config_path)?;
    let Some(entry) = config.get(srv) else {
        return Err(hermes_core::AgentError::Config(format!(
            "MCP server '{}' is not configured",
            crate::mcp_config::redact_display(srv)
        )));
    };
    if let Some(ref url) = entry.url {
        mcp_auth::canonicalize_mcp_server_url(url)?;
    }
    Ok(entry.url.clone())
}

async fn handle_mcp_login(
    config_dir: &Path,
    selected: Option<String>,
) -> Result<(), hermes_core::AgentError> {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let mcp_auth_path = config_dir.join(mcp_auth::MCP_AUTH_FILENAME);
    let srv = selected.ok_or_else(|| {
        hermes_core::AgentError::Config(
            "Missing server name. Usage: hermes mcp login <name>".into(),
        )
    })?;
    let server_url = resolve_login_server_url(&mcp_config_path, &srv)?;
    let token = read_mcp_login_token(&srv)?;
    mcp_auth::store_mcp_auth_token_async(mcp_auth_path.clone(), srv.clone(), token, server_url)
        .await?;
    println!(
        "Stored MCP auth token for '{}' in {}",
        crate::mcp_config::redact_display(&srv),
        mcp_auth_path.display()
    );
    Ok(())
}

fn print_unknown_mcp_action(other: &str) {
    println!("MCP action '{}' is not recognized.", other);
    println!(
        "Available actions: list, add, remove, serve, test, configure, login, sentrux, sentrux-status, sentrux-remove, reliquary, reliquary-status, reliquary-remove, unreal-engine, unreal-engine-status, unreal-engine-remove"
    );
}
