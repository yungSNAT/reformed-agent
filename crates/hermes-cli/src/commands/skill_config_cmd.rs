// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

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
        write_skill_config(&config_file, existing.as_deref(), cfg_key, cfg_val)?;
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

fn write_skill_config(
    path: &Path,
    existing: Option<&str>,
    key: &str,
    value: &str,
) -> Result<(), AgentError> {
    let mut config: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(existing.unwrap_or("{}")).map_err(|_| {
            AgentError::Config("Existing skill config must be a JSON object".into())
        })?;
    config.insert(key.into(), serde_json::Value::String(value.into()));
    let json = serde_json::to_vec_pretty(&config)?;
    if json.len() > MAX_SKILL_CONFIG_BYTES {
        return Err(AgentError::Config(format!(
            "Skill config exceeds {MAX_SKILL_CONFIG_BYTES} bytes"
        )));
    }
    hermes_config::atomic_write_owner_only_in_existing_dir(path, &json)
        .map_err(|e| AgentError::Io(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_skills_root_is_not_a_missing_config() {
        let result = run_skill_config(Path::new("bad\0root"), Some("demo".into()), None);
        assert!(matches!(result, Err(AgentError::Config(_))));
    }

    #[test]
    fn invalid_config_updates_preserve_the_original_bytes() {
        let dir = tempfile::tempdir().expect("create skills folder");
        let skill = dir.path().join("demo");
        std::fs::create_dir(&skill).expect("create skill");
        let path = skill.join("config.json");
        for invalid in ["{", "[]", "null", "42"] {
            std::fs::write(&path, invalid).expect("write invalid config");
            let result = run_skill_config(dir.path(), Some("demo".into()), Some("k=v".into()));
            assert!(matches!(result, Err(AgentError::Config(_))));
            assert_eq!(
                std::fs::read_to_string(&path).expect("read config"),
                invalid
            );
        }
    }

    #[test]
    fn oversized_config_update_preserves_the_readable_file() {
        let dir = tempfile::tempdir().expect("create skills folder");
        let skill = dir.path().join("demo");
        std::fs::create_dir(&skill).expect("create skill");
        let path = skill.join("config.json");
        let overhead = serde_json::to_vec_pretty(&serde_json::json!({"k": ""}))
            .expect("serialize empty value")
            .len();
        let value = "x".repeat(MAX_SKILL_CONFIG_BYTES - overhead);
        let set = |value: &str| {
            run_skill_config(dir.path(), Some("demo".into()), Some(format!("k={value}")))
        };
        set(&value).expect("save at limit");
        let original = std::fs::read(&path).expect("read at limit");
        assert_eq!(original.len(), 262_144);
        assert!(matches!(
            set(&format!("{value}x")),
            Err(AgentError::Config(_))
        ));
        assert!(std::fs::read(&path).expect("read after failure") == original);
    }

    #[test]
    fn write_skill_config_does_not_recreate_removed_skill_dir() {
        let dir = tempfile::tempdir().expect("create skills folder");
        let removed_skill = dir.path().join("removed-skill");
        let path = removed_skill.join("config.json");
        let result = write_skill_config(&path, None, "k", "v");
        assert!(matches!(result, Err(AgentError::Io(_))));
        assert!(!removed_skill.exists());
    }
}
