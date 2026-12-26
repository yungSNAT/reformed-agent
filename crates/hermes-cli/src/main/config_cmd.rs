// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! `config edit` and `config migrate`.

use std::path::Path;

use hermes_core::AgentError;

const MAX_LEGACY_CONFIG_BYTES: usize = 1024 * 1024;

fn resolve_editor_command() -> String {
    std::env::var("EDITOR")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "vi".to_string())
}

fn create_migrated_config(path: &Path, yaml: String) -> Result<(), AgentError> {
    hermes_config::loader::create_new_owner_only_text(path, yaml)
        .map(drop)
        .map_err(|e| AgentError::Io(e.to_string()))
}

/// Whether `config.yaml` is still to be written. Any existing entry, including a
/// symlink to a live file, counts as present; a dangling symlink is refused.
fn ensure_migration_target_absent(new_yaml: &Path) -> Result<bool, AgentError> {
    match std::fs::symlink_metadata(new_yaml) {
        Ok(meta) if meta.file_type().is_symlink() && std::fs::metadata(new_yaml).is_err() => {
            Err(AgentError::Config(format!(
                "Refusing to migrate into symlinked path: {}",
                new_yaml.display()
            )))
        }
        Ok(_) => {
            println!("config.yaml already exists. No migration needed.");
            Ok(false)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(err) => Err(AgentError::Io(format!(
            "Could not inspect {}: {}",
            new_yaml.display(),
            err
        ))),
    }
}

/// Open `config.yaml` under `base` in `$EDITOR`, following a symlinked config.
pub(crate) fn run_config_edit(base: &Path) -> Result<(), AgentError> {
    let cfg_path = base.join("config.yaml");
    let editor = resolve_editor_command();
    println!("Opening {} with {}...", cfg_path.display(), editor);
    let status = std::process::Command::new(&editor).arg(&cfg_path).status();
    match status {
        Ok(s) if s.success() => println!("Config saved."),
        Ok(s) => println!("Editor exited with: {}", s),
        Err(e) => println!("Could not launch editor '{}': {}", editor, e),
    }
    Ok(())
}

/// Convert a legacy `config.json` under `base` to an owner-only `config.yaml`.
pub(crate) fn run_config_migrate(base: &Path) -> Result<(), AgentError> {
    println!("Config Migration");
    println!("----------------");
    let old_json = base.join("config.json");
    let new_yaml = base.join("config.yaml");
    if !ensure_migration_target_absent(&new_yaml)? {
        return Ok(());
    }
    let content = match hermes_cli::fs_bounded::read_regular_file_bounded_utf8(
        &old_json,
        MAX_LEGACY_CONFIG_BYTES,
    ) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            println!("No legacy config.json found. Nothing to migrate.");
            return Ok(());
        }
        Err(err) => {
            println!("Could not read config.json: {}", err);
            return Ok(());
        }
    };
    println!("Found legacy config.json - converting to config.yaml...");
    let Some(yaml) = serde_json::from_str::<serde_json::Value>(&content)
        .ok()
        .and_then(|val| serde_yaml::to_string(&val).ok())
    else {
        println!("Could not parse config.json as JSON.");
        return Ok(());
    };
    create_migrated_config(&new_yaml, yaml)?;
    println!("Migrated config.json -> config.yaml");
    println!("The old config.json was preserved.");
    Ok(())
}

#[cfg(test)]
#[path = "config_cmd_tests.rs"]
mod tests;
