{
            const MAX_SKILL_CONFIG_BYTES: usize = 256 * 1024;
            let skill_name = name.ok_or_else(|| {
                hermes_core::AgentError::Config(
                    "Missing skill name. Usage: hermes skills config <name> [key] [value]".into(),
                )
            })?;
            let skill_dir =
                hermes_config::join_confined(&skills_dir, &skill_name).ok_or_else(|| {
                    hermes_core::AgentError::Config(format!(
                        "Invalid or unconfined skill name '{}'.",
                        skill_name
                    ))
                })?;
            let config_file =
                hermes_config::join_confined(&skill_dir, "config.json").ok_or_else(|| {
                    hermes_core::AgentError::Config(format!(
                        "Invalid or missing skill directory for '{}'.",
                        skill_name
                    ))
                })?;
            let existing = match crate::pairing_store::read_regular_file_bounded_utf8(
                &config_file,
                MAX_SKILL_CONFIG_BYTES,
            ) {
                Ok(content) => Some(content),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) => return Err(hermes_core::AgentError::Io(err.to_string())),
            };
            if let Some(key) = extra {
                if let Some((cfg_key, cfg_val)) = key.split_once('=') {
                    let mut config: serde_json::Value = existing
                        .as_deref()
                        .and_then(|c| serde_json::from_str::<serde_json::Value>(c).ok())
                        .filter(serde_json::Value::is_object)
                        .unwrap_or_else(|| serde_json::json!({}));
                    config[cfg_key] = serde_json::Value::String(cfg_val.to_string());
                    let json = serde_json::to_string_pretty(&config)?;
                    hermes_config::atomic_write_owner_only(&config_file, json.as_bytes())
                        .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
                    println!("Set {} = {} for skill '{}'", cfg_key, cfg_val, skill_name);
                } else if let Some(c) = existing {
                    let config: serde_json::Value =
                        serde_json::from_str(&c).unwrap_or_else(|_| serde_json::json!({}));
                    match config.get(&key) {
                        Some(v) => println!("{} = {}", key, v),
                        None => println!("Key '{}' not found in skill config.", key),
                    }
                } else {
                    println!("No config for skill '{}'.", skill_name);
                }
            } else if let Some(content) = existing {
                println!("Config for skill '{}':", skill_name);
                println!("{}", content);
            } else {
                println!("No config for skill '{}'.", skill_name);
            }
        }
