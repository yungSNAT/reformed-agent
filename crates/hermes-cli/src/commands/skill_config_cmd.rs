//! `skills config <name> [key[=value]]`: a skill's `config.json`, kept below the skills folder.

use std::path::{Path, PathBuf};

use hermes_core::AgentError;

const MAX_SKILL_CONFIG_BYTES: usize = 256 * 1024;

/// `base/rel` kept below `base`, or `None` when `base` does not exist yet.
fn confined_child(
    base: &Path,
    rel: &str,
    refusal: impl FnOnce() -> String,
) -> Result<Option<PathBuf>, AgentError> {
    if let Some(path) = hermes_config::join_confined(base, rel) {
        return Ok(Some(path));
    }
    match std::fs::symlink_metadata(base) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(AgentError::Config(refusal())),
    }
}

/// Show, read or set a skill's config. A skill with no folder yet has no config.
pub(super) fn run_skill_config(
    skills_dir: &Path,
    name: Option<String>,
    extra: Option<String>,
) -> Result<(), AgentError> {
    let skill_name = name.ok_or_else(|| {
        AgentError::Config(
            "Missing skill name. Usage: hermes skills config <name> [key] [value]".into(),
        )
    })?;
    let config_file = match confined_child(skills_dir, &skill_name, || {
        format!("Invalid or unconfined skill name '{}'.", skill_name)
    })? {
        Some(skill_dir) => confined_child(&skill_dir, "config.json", || {
            format!("Invalid skill config path for '{}'.", skill_name)
        })?,
        None => None,
    };
    let existing = match config_file
        .as_deref()
        .map(|path| crate::fs_bounded::read_regular_file_bounded_utf8(path, MAX_SKILL_CONFIG_BYTES))
    {
        Some(Ok(content)) => Some(content),
        Some(Err(err)) if err.kind() != std::io::ErrorKind::NotFound => {
            return Err(AgentError::Io(err.to_string()))
        }
        _ => None,
    };
    let Some(key) = extra else {
        match existing {
            Some(content) => println!("Config for skill '{}':\n{}", skill_name, content),
            None => println!("No config for skill '{}'.", skill_name),
        }
        return Ok(());
    };
    if let Some((cfg_key, cfg_val)) = key.split_once('=') {
        let config_file = config_file
            .ok_or_else(|| AgentError::Io(format!("No skill directory for '{}'.", skill_name)))?;
        let mut config: serde_json::Value = existing
            .as_deref()
            .and_then(|c| serde_json::from_str::<serde_json::Value>(c).ok())
            .filter(serde_json::Value::is_object)
            .unwrap_or_else(|| serde_json::json!({}));
        config[cfg_key] = serde_json::Value::String(cfg_val.to_string());
        let json =
            serde_json::to_string_pretty(&config).expect("JSON Value serialization is infallible");
        hermes_config::atomic_write_owner_only(&config_file, json.as_bytes())
            .map_err(|e| AgentError::Io(e.to_string()))?;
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
    Ok(())
}
