// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `config edit` and `config migrate`.

use std::path::Path;

use hermes_core::AgentError;

const MAX_LEGACY_CONFIG_BYTES: usize = 1024 * 1024;

/// The editor and its arguments: `$VISUAL`, else `$EDITOR`, else one the system has.
fn resolve_editor_command() -> Vec<String> {
    ["VISUAL", "EDITOR"]
        .iter()
        .filter_map(|key| std::env::var(key).ok())
        .map(|value| editor_words(value.trim()))
        .find(|words| words.first().is_some_and(|program| !program.is_empty()))
        .unwrap_or_else(|| vec![if cfg!(windows) { "notepad" } else { "vi" }.to_string()])
}

/// Splits an editor command line as a shell does. An existing file is one word, spaces and all,
/// and so is text with unpaired quotes.
fn editor_words(line: &str) -> Vec<String> {
    let whole = || vec![line.to_string()];
    if Path::new(line).is_file() {
        return whole();
    }
    // A Windows path's backslashes are not escapes.
    #[cfg(windows)]
    let split = shlex::split(&line.replace('\\', r"\\"));
    #[cfg(not(windows))]
    let split = shlex::split(line);
    split.unwrap_or_else(whole)
}

/// The file `program` names. `Command` looks for `.exe` only, and `code` is a `code.cmd`.
#[cfg(windows)]
fn editor_program(program: &str) -> std::path::PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| ["exe", "cmd", "bat"].map(|ext| dir.join(format!("{program}.{ext}"))))
        .find(|file| file.is_file())
        .unwrap_or_else(|| program.into())
}

#[cfg(not(windows))]
fn editor_program(program: &str) -> &str {
    program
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

/// Open `config.yaml` under `base` in the user's editor, following a symlinked config.
pub(crate) fn run_config_edit(base: &Path) -> Result<(), AgentError> {
    let cfg_path = base.join("config.yaml");
    let words = resolve_editor_command();
    let editor = words.join(" ");
    println!("Opening {} with {}...", cfg_path.display(), editor);
    let status = std::process::Command::new(editor_program(&words[0]))
        .args(&words[1..])
        .arg(&cfg_path)
        .status()
        .map_err(|e| AgentError::Config(format!("Could not launch editor '{editor}': {e}")))?;
    if !status.success() {
        return Err(AgentError::Config(format!("Editor exited with: {status}")));
    }
    println!("Config saved.");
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
