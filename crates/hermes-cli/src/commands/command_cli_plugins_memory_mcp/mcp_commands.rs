// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

include!("mcp_presets.rs");
include!("mcp_actions.rs");

/// Handle `hermes mcp [action] [--server ...]`.
pub async fn handle_cli_mcp(
    action: Option<String>,
    name: Option<String>,
    server: Option<String>,
    url: Option<String>,
    command: Option<String>,
    parallel_tools: bool,
) -> Result<(), hermes_core::AgentError> {
    let config_dir = hermes_config::hermes_home();
    let selected = name.clone().or(server.clone());
    let action = action.as_deref().unwrap_or("list");
    match action {
        "sentrux" | "setup-sentrux" | "sentrux-setup" | "sentrux-status" | "sentrux-remove" => {
            handle_mcp_sentrux_action(action, &config_dir)
        }
        "reliquary" | "setup-reliquary" | "reliquary-setup" => {
            handle_mcp_reliquary_action(action, &config_dir)
        }
        "reliquary-status" | "reliquary-remove" => handle_mcp_reliquary_action(action, &config_dir),
        "unreal-engine" | "setup-unreal" | "unreal-setup" => {
            handle_mcp_unreal_action(action, &config_dir)
        }
        "unreal-engine-status" | "unreal-engine-remove" => {
            handle_mcp_unreal_action(action, &config_dir)
        }
        "list" | "add" | "remove" | "serve" | "test" | "configure" | "login" => {
            let args = McpCoreArgs {
                selected,
                name,
                server,
                url,
                command,
                parallel_tools,
            };
            handle_mcp_core_action(action, &config_dir, args).await
        }
        other => {
            print_unknown_mcp_action(other);
            Ok(())
        }
    }
}

fn command_on_path(command: &str) -> bool {
    if command.trim().is_empty() {
        return false;
    }
    if is_node_family_command(command) && find_node_executable(command).is_some() {
        return true;
    }
    let candidate = Path::new(command);
    if candidate.components().count() > 1 {
        return candidate.exists();
    }
    std::env::var_os("PATH").is_some_and(|path_var| {
        std::env::split_paths(&path_var)
            .map(|p| p.join(command))
            .any(|p| p.exists())
    })
}

fn is_node_family_command(command: &str) -> bool {
    let base = command
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(command)
        .trim()
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "node" | "node.exe" | "npm" | "npm.cmd" | "npm.exe" | "npx" | "npx.cmd" | "npx.exe"
    )
}

fn sentrux_entry() -> serde_json::Value {
    serde_json::json!({
        "command": SENTRUX_MCP_COMMAND,
        "args": [SENTRUX_MCP_ARG],
        "enabled": true,
        "supports_parallel_tool_calls": true
    })
}

fn reliquary_mcp_paths(config_dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = config_dir.join("reliquary");
    (dir.join("workspace.rel"), dir.join("reliquary.cfg"))
}

fn reliquary_mcp_entry(rel_path: &Path, cfg_path: &Path) -> serde_json::Value {
    serde_json::json!({
        "command": RELIQUARY_MCP_COMMAND,
        "args": [
            "mcp",
            "--rel",
            rel_path.to_string_lossy(),
            "--config",
            cfg_path.to_string_lossy()
        ],
        "enabled": true,
        "supports_parallel_tool_calls": false
    })
}

fn unreal_mcp_entry() -> serde_json::Value {
    serde_json::json!({
        "url": UNREAL_MCP_URL,
        "enabled": true,
        "supports_parallel_tool_calls": false,
        "keepalive_interval": 10
    })
}

fn update_yaml_mcp_server(
    config_dir: &Path,
    name: &str,
    command: Option<String>,
    url: Option<String>,
    supports_parallel_tool_calls: bool,
    keepalive_interval: Option<u64>,
    remove: bool,
) -> Result<(), hermes_core::AgentError> {
    let cfg_path = config_dir.join("config.yaml");
    let (mut cfg, edit) = hermes_config::UserConfigEdit::open(&cfg_path)
        .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
    cfg.mcp_servers.retain(|entry| entry.name != name);
    if !remove {
        cfg.mcp_servers.push(hermes_config::McpServerEntry {
            name: name.to_string(),
            command,
            stdio_mode: None,
            modern_http: None,
            url,
            // Re-adding a server redefines it: headers written for its old
            // target are not carried to a new one.
            headers: Default::default(),
            supports_parallel_tool_calls,
            keepalive_interval,
            allowed_tools: None,
            denied_tools: Vec::new(),
        });
        cfg.mcp_servers.sort_by(|a, b| a.name.cmp(&b.name));
    }
    edit.save(&cfg)
        .map_err(|e| hermes_core::AgentError::Config(e.to_string()))
}

fn upsert_mcp_preset(
    config_dir: &Path,
    name: &str,
    entry: serde_json::Value,
    update_yaml: impl FnOnce() -> Result<(), hermes_core::AgentError>,
) -> Result<(), hermes_core::AgentError> {
    let path = config_dir.join("mcp_servers.json");
    let (previous, mut servers) = match read_mcp_servers_object(&path)? {
        Some((raw, map)) => (Some(raw), map),
        None => (None, serde_json::Map::new()),
    };
    servers.insert(name.to_owned(), entry);
    write_mcp_servers_with_yaml_rollback(&path, previous.as_deref(), &servers, update_yaml)
}

fn upsert_sentrux_mcp_profile(config_dir: &Path) -> Result<bool, hermes_core::AgentError> {
    upsert_mcp_preset(config_dir, SENTRUX_MCP_SERVER_NAME, sentrux_entry(), || {
        update_yaml_mcp_server(
            config_dir,
            SENTRUX_MCP_SERVER_NAME,
            Some(format!("{SENTRUX_MCP_COMMAND} {SENTRUX_MCP_ARG}")),
            None,
            true,
            None,
            false,
        )
    })?;
    Ok(command_on_path(SENTRUX_MCP_COMMAND))
}

type RawMcpServersObject = (String, serde_json::Map<String, serde_json::Value>);

fn read_mcp_servers_object(
    mcp_config_path: &Path,
) -> Result<Option<RawMcpServersObject>, hermes_core::AgentError> {
    let content = match std::fs::read_to_string(mcp_config_path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(hermes_core::AgentError::Io(e.to_string())),
    };
    let parsed: serde_json::Value = serde_json::from_str(&content)
        .map_err(|e| hermes_core::AgentError::Config(format!("invalid mcp_servers.json: {e}")))?;
    match parsed {
        serde_json::Value::Object(map) => Ok(Some((content, map))),
        _ => Err(hermes_core::AgentError::Config(
            "mcp_servers.json root must be a JSON object".into(),
        )),
    }
}

fn write_mcp_servers_with_yaml_rollback(
    mcp_config_path: &Path,
    previous: Option<&str>,
    servers: &serde_json::Map<String, serde_json::Value>,
    update_yaml: impl FnOnce() -> Result<(), hermes_core::AgentError>,
) -> Result<(), hermes_core::AgentError> {
    let json = serde_json::to_string_pretty(&serde_json::Value::Object(servers.clone()))
        .expect("serializing JSON object cannot fail");
    std::fs::write(mcp_config_path, json)
        .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
    if let Err(err) = update_yaml() {
        let rollback = match previous {
            Some(raw) => std::fs::write(mcp_config_path, raw),
            None => std::fs::remove_file(mcp_config_path),
        };
        if let Err(rb_err) = rollback {
            return Err(hermes_core::AgentError::Io(format!(
                "{err} (and failed to restore mcp_servers.json: {rb_err})"
            )));
        }
        return Err(err);
    }
    Ok(())
}

fn upsert_reliquary_mcp_profile(config_dir: &Path) -> Result<bool, hermes_core::AgentError> {
    let (rel_path, cfg_path) = reliquary_mcp_paths(config_dir);
    let rel_str = rel_path.to_string_lossy();
    let cfg_str = cfg_path.to_string_lossy();
    if rel_str.chars().any(char::is_whitespace) || cfg_str.chars().any(char::is_whitespace) {
        return Err(hermes_core::AgentError::Config(
            "Reliquary MCP paths cannot contain whitespace because config.yaml splits command strings on whitespace; use a whitespace-free HERMES_HOME or configure mcp_servers.json directly".into(),
        ));
    }
    upsert_mcp_preset(
        config_dir,
        RELIQUARY_MCP_SERVER_NAME,
        reliquary_mcp_entry(&rel_path, &cfg_path),
        || {
            update_yaml_mcp_server(
                config_dir,
                RELIQUARY_MCP_SERVER_NAME,
                Some(format!(
                    "{RELIQUARY_MCP_COMMAND} mcp --rel {rel_str} --config {cfg_str}"
                )),
                None,
                false,
                None,
                false,
            )
        },
    )?;
    Ok(command_on_path(RELIQUARY_MCP_COMMAND))
}

fn upsert_unreal_mcp_profile(config_dir: &Path) -> Result<(), hermes_core::AgentError> {
    upsert_mcp_preset(
        config_dir,
        UNREAL_MCP_SERVER_NAME,
        unreal_mcp_entry(),
        || {
            update_yaml_mcp_server(
                config_dir,
                UNREAL_MCP_SERVER_NAME,
                None,
                Some(UNREAL_MCP_URL.to_string()),
                false,
                Some(10),
                false,
            )
        },
    )
}

fn remove_mcp_preset(config_dir: &Path, name: &str) -> Result<(), hermes_core::AgentError> {
    let path = config_dir.join("mcp_servers.json");
    let update_yaml = || update_yaml_mcp_server(config_dir, name, None, None, false, None, true);
    if let Some((previous, mut servers)) = read_mcp_servers_object(&path)? {
        if servers.remove(name).is_some() {
            return write_mcp_servers_with_yaml_rollback(
                &path,
                Some(&previous),
                &servers,
                update_yaml,
            );
        }
    }
    update_yaml()
}

fn remove_sentrux_mcp_profile(config_dir: &Path) -> Result<(), hermes_core::AgentError> {
    remove_mcp_preset(config_dir, SENTRUX_MCP_SERVER_NAME)
}

fn remove_reliquary_mcp_profile(config_dir: &Path) -> Result<(), hermes_core::AgentError> {
    remove_mcp_preset(config_dir, RELIQUARY_MCP_SERVER_NAME)
}

fn remove_unreal_mcp_profile(config_dir: &Path) -> Result<(), hermes_core::AgentError> {
    remove_mcp_preset(config_dir, UNREAL_MCP_SERVER_NAME)
}

fn mcp_preset_status(config_dir: &Path, name: &str) -> (bool, bool) {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let from_json = std::fs::read_to_string(&mcp_config_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get(name).cloned())
        .is_some();
    let from_yaml = hermes_config::load_user_config_file(&config_dir.join("config.yaml"))
        .ok()
        .map(|cfg| cfg.mcp_servers.iter().any(|entry| entry.name == name))
        .unwrap_or(false);
    (from_json, from_yaml)
}

fn sentrux_mcp_status(config_dir: &Path) -> (bool, bool, bool) {
    let (from_json, from_yaml) = mcp_preset_status(config_dir, SENTRUX_MCP_SERVER_NAME);
    (command_on_path(SENTRUX_MCP_COMMAND), from_json, from_yaml)
}

fn reliquary_yaml_status(yaml_path: &Path) -> &'static str {
    if let Err(err) = std::fs::read_to_string(yaml_path) {
        return if err.kind() == std::io::ErrorKind::NotFound {
            "no"
        } else {
            "error"
        };
    }
    match hermes_config::load_user_config_file(yaml_path) {
        Ok(cfg)
            if cfg
                .mcp_servers
                .iter()
                .any(|entry| entry.name == RELIQUARY_MCP_SERVER_NAME) =>
        {
            "yes"
        }
        Ok(_) => "no",
        Err(_) => "error",
    }
}

fn reliquary_mcp_status(config_dir: &Path) -> (bool, &'static str, &'static str) {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let json_status = match read_mcp_servers_object(&mcp_config_path) {
        Ok(Some((_, map))) if map.contains_key(RELIQUARY_MCP_SERVER_NAME) => "yes",
        Ok(_) => "no",
        Err(_) => "error",
    };
    let yaml_status = reliquary_yaml_status(&config_dir.join("config.yaml"));
    (
        command_on_path(RELIQUARY_MCP_COMMAND),
        json_status,
        yaml_status,
    )
}

fn unreal_mcp_status(config_dir: &Path) -> (bool, bool) {
    mcp_preset_status(config_dir, UNREAL_MCP_SERVER_NAME)
}

#[cfg(test)]
#[path = "mcp_auth_cli_tests.rs"]
mod mcp_auth_cli_tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "mcp_commands_coverage_gen.rs"]
mod coverage_gen_commands_command_cli_plugins_memory_mcp_mcp_commands;

#[cfg(test)]
mod mcp_preset_tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn mcp_preset_removal_and_setup_preserve_invalid_servers() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let json = dir.join("mcp_servers.json");
        let yaml = dir.join("config.yaml");
        let original = "other: unchanged\n";
        std::fs::write(&yaml, original).unwrap();
        for raw in [r#"{"other":"#, "[]"] {
            std::fs::write(&json, raw).unwrap();
            assert!(remove_sentrux_mcp_profile(dir).is_err());
            assert!(remove_unreal_mcp_profile(dir).is_err());
            assert!(upsert_sentrux_mcp_profile(dir).is_err());
            assert!(upsert_unreal_mcp_profile(dir).is_err());
            assert_eq!(std::fs::read_to_string(&json).unwrap(), raw);
            assert_eq!(std::fs::read_to_string(&yaml).unwrap(), original);
        }
    }

    #[tokio::test]
    async fn mcp_add_refuses_a_servers_file_it_cannot_read() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let json = dir.join("mcp_servers.json");
        let args = || McpCoreArgs {
            selected: None,
            name: Some("remote".into()),
            server: None,
            url: Some("http://127.0.0.1:1/x".into()),
            command: None,
            parallel_tools: false,
        };
        for raw in [r#"{"good":{"command":"srv","args":["a"]},}"#, "[]"] {
            tokio::fs::write(&json, raw).await.unwrap();
            let err = handle_mcp_add(dir, args()).await.unwrap_err().to_string();
            assert!(err.contains("mcp_servers.json"), "{err}");
            assert_eq!(tokio::fs::read_to_string(&json).await.unwrap(), raw);
            assert!(!tokio::fs::try_exists(dir.join("config.yaml")).await.unwrap());
        }

        tokio::fs::write(&json, r#"{"good":{"command":"srv","args":["a"]}}"#).await.unwrap();
        handle_mcp_add(dir, args()).await.unwrap();
        let servers: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&json).await.unwrap()).unwrap();
        assert_eq!(servers["good"]["args"][0], "a");
        assert_eq!(servers["remote"]["url"], "http://127.0.0.1:1/x");
    }

    #[test]
    fn removing_a_yaml_only_preset_preserves_other_json_servers() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        upsert_sentrux_mcp_profile(dir).unwrap();
        let json = dir.join("mcp_servers.json");
        let original = r#"{ "other": {} }"#;
        std::fs::write(&json, original).unwrap();
        let yaml = dir.join("config.yaml");
        let servers = || {
            hermes_config::load_user_config_file(&yaml)
                .unwrap()
                .mcp_servers
        };
        assert_eq!(servers()[0].name, SENTRUX_MCP_SERVER_NAME);

        remove_sentrux_mcp_profile(dir).unwrap();

        assert!(servers().is_empty());
        assert_eq!(std::fs::read_to_string(json).unwrap(), original);
    }

    #[test]
    fn mcp_preset_removal_rolls_back_on_invalid_yaml() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let json = dir.join("mcp_servers.json");
        let original = serde_json::json!({
            (SENTRUX_MCP_SERVER_NAME): {},
            (UNREAL_MCP_SERVER_NAME): {},
            "other": {}
        })
        .to_string();
        std::fs::write(&json, &original).unwrap();
        std::fs::write(dir.join("config.yaml"), "broken: [").unwrap();
        assert!(remove_sentrux_mcp_profile(dir).is_err());
        assert!(remove_unreal_mcp_profile(dir).is_err());
        assert_eq!(std::fs::read_to_string(&json).unwrap(), original);
    }
}
