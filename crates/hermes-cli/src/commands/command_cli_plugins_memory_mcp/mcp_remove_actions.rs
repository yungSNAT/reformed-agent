#[derive(Clone, Copy, PartialEq, Eq)]
enum JsonRemoveStatus {
    FileMissing,
    NotFound,
    Removed,
}

fn remove_named_server_from_json(servers: &mut serde_json::Value, srv: &str) -> bool {
    let target = srv.trim();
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
                != Some(target)
        });
        return array.len() != before;
    }
    let before = obj.len();
    obj.retain(|key, _| key.trim() != target);
    obj.len() != before
}

fn remove_mcp_server_json_entry_sync(
    mcp_config_path: &Path,
    srv: &str,
) -> Result<JsonRemoveStatus, hermes_core::AgentError> {
    let content = match std::fs::read_to_string(mcp_config_path) {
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
    std::fs::write(mcp_config_path, json)
        .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
    Ok(JsonRemoveStatus::Removed)
}

async fn remove_yaml_mcp_server_if_present(
    config_dir: &Path,
    srv: &str,
) -> Result<bool, hermes_core::AgentError> {
    let dir = config_dir.to_path_buf();
    let target = srv.trim().to_string();
    tokio::task::spawn_blocking(move || {
        let yaml_path = dir.join("config.yaml");
        let (mut cfg, edit) = hermes_config::UserConfigEdit::open(&yaml_path)
            .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
        let before = cfg.mcp_servers.len();
        cfg.mcp_servers.retain(|entry| entry.name.trim() != target);
        if cfg.mcp_servers.len() == before {
            return Ok(false);
        }
        edit.save(&cfg)
            .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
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
    let srv = selected.ok_or_else(|| {
        hermes_core::AgentError::Config(
            "Missing server name. Usage: hermes mcp remove <name>".into(),
        )
    })?;
    let dir = config_dir.to_path_buf();
    let srv_clone = srv.clone();
    let (removed_auth, json_status) = tokio::task::spawn_blocking(move || {
        let mcp_config_path = dir.join("mcp_servers.json");
        let mcp_auth_path = dir.join(mcp_auth::MCP_AUTH_FILENAME);
        let force_lock = mcp_config_path.try_exists().unwrap_or(true);
        mcp_auth::with_mcp_auth_remove_lock_in(
            &dir,
            &mcp_auth_path,
            &srv_clone,
            force_lock,
            || remove_mcp_server_json_entry_sync(&mcp_config_path, &srv_clone),
        )
    })
    .await
    .expect("MCP removal task did not panic")?;
    let removed_yaml = remove_yaml_mcp_server_if_present(config_dir, &srv).await?;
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
